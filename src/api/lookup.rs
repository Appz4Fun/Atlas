//! A small rotating index of pointers to published blocks. Never retain a second copy of headers.
use super::{ApiResponse, Request, fresh, read_form};
use crate::nxv_store::segment::{ENTRY_LEN, Entry, Segment};
use anyhow::{Context, Result, ensure};
use nntp_xover_engine::{AlignedBytes, NxvBlockView};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
const SLOTS: usize = 8;
const MAX: usize = 4 << 20;
type Sources = HashMap<String, Option<String>>;
#[derive(serde::Serialize, serde::Deserialize)]
struct Pointer {
    group: String,
    stem: String,
    seq: u32,
    at: Option<u64>,
    manifest: Vec<u8>,
}
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
pub(crate) fn note(segment: &Segment, entry: Entry) -> Result<()> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = segment.arena_path.parent().context("group")?;
    let state = dir.parent().context("root")?.join("_state");
    let p = Pointer {
        group: dir.file_name().context("group")?.to_str().context("encoding")?.into(),
        stem: segment.arena_path.file_stem().context("segment")?.to_str().context("encoding")?.into(),
        seq: entry.seq,
        at: Some(now()),
        manifest: entry.to_bytes().to_vec(),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(&state)?;
    serde_json::to_writer(&mut tmp, &p)?;
    tmp.persist(state.join(format!("overview-{}", NEXT.fetch_add(1, Ordering::Relaxed) % SLOTS)))?;
    Ok(())
}
fn read_block(root: &Path, p: &Pointer) -> Result<(Entry, Vec<u8>)> {
    for part in [&p.group, &p.stem] {
        ensure!(!part.starts_with(['.', '_']) && !part.is_empty() && !part.contains(['/', '\\', ':']));
    }
    let dir = root.join(&p.group);
    let index = dir.join(format!("{}.nxvi", p.stem));
    let mut manifest = File::open(&index)?;
    manifest.seek(SeekFrom::Start(u64::from(p.seq) * ENTRY_LEN as u64))?;
    let mut bytes = [0; ENTRY_LEN];
    manifest.read_exact(&mut bytes)?;
    ensure!(bytes.as_slice() == p.manifest);
    let e = Entry::from_bytes(&bytes);
    ensure!(e.seq == p.seq && e.len as usize <= MAX);
    let mut arena = File::open(dir.join(format!("{}.nxv", p.stem)))?;
    arena.seek(SeekFrom::Start(e.offset))?;
    let mut data = vec![0; e.len as usize];
    arena.read_exact(&mut data)?;
    ensure!(index.is_file());
    Ok((e, data))
}
fn observe(
    root: &Path,
    p: &Pointer,
    sources: &Sources,
    ids: &[String],
    found: &mut [Vec<Value>],
    ttl: u64,
) -> Result<()> {
    let (entry, data) = read_block(root, p)?;
    let aligned = AlignedBytes::from_slice(&data);
    let view = NxvBlockView::from_mmap_slice(&aligned)?;
    ensure!(!view.is_cold() && view.verify_body());
    ensure!(view.store_meta().server_id == entry.server && view.store_meta().slab_gen == entry.slab_gen);
    let mut servers = String::new();
    File::open(root.join("_state/servers"))?.take(65537).read_to_string(&mut servers)?;
    ensure!(servers.len() <= 65536);
    let name = servers
        .split_inclusive('\n')
        .nth(usize::from(entry.server).checked_sub(1).context("server")?)
        .and_then(|s| s.strip_suffix('\n'))
        .context("server")?;
    let Some(source) = sources.get(name) else { return Ok(()) };
    for (id, out) in ids.iter().zip(found) {
        let Some(row) = view.find_row_by_msgid(id.as_bytes()) else { continue };
        let raw = view.reconstruct_row_vec(row)?;
        ensure!(raw.len() <= 4096);
        let f: Vec<_> = std::str::from_utf8(&raw)?.split('\t').collect();
        ensure!(f.len() >= 7 && f[4] == id && f[1..4].iter().all(|s| s.len() <= 512 && !s.contains(['\r', '\n'])));
        ensure!(p.at.is_none_or(|at| now().checked_sub(at).is_some_and(|age| age < ttl)));
        out.push(json!({"at":p.at,"source":source,"subject":f[1],"poster":f[2],"date":f[3],"bytes":f[6].parse::<u64>().ok()}));
    }
    Ok(())
}
fn query(root: &Path, sources: &Sources, ids: Vec<String>, ttl: u64) -> Result<String> {
    let mut found = vec![Vec::new(); ids.len()];
    let mut partial = false;
    for slot in 0..SLOTS {
        let file = match File::open(root.join(format!("_state/overview-{slot}"))) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                partial = true;
                continue;
            }
        };
        let Ok(p) = serde_json::from_reader::<_, Pointer>(file.take(4096)) else {
            partial = true;
            continue;
        };
        if p.at.is_some_and(|at| now().checked_sub(at).is_none_or(|age| age >= ttl)) {
            continue;
        }
        if observe(root, &p, sources, &ids, &mut found, ttl).is_err() {
            partial = true
        }
    }
    let results: Vec<_> = ids
        .into_iter()
        .zip(found)
        .map(|(id, mut observations)| {
            observations
                .retain(|v| v["at"].as_u64().is_none_or(|at| now().checked_sub(at).is_some_and(|age| age < ttl)));
            let status = if partial {
                "incomplete"
            } else if observations.is_empty() {
                "unknown"
            } else {
                "observed"
            };
            json!({"id":id,"observations":observations,"status":status})
        })
        .collect();
    let body = json!({"results":results}).to_string();
    ensure!(body.len() <= 512 * 1024);
    Ok(body)
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    ids: Vec<String>,
}
fn parse(raw: &str) -> Option<Vec<String>> {
    let Batch { ids } = serde_json::from_str(raw).ok()?;
    ((1..=24).contains(&ids.len())
        && ids.iter().all(|id| {
            let Some(inner) = id.strip_prefix('<').and_then(|s| s.strip_suffix('>')) else { return false };
            id.len() <= 254
                && inner.split_once('@').is_some_and(|(l, r)| !l.is_empty() && !r.is_empty() && !r.contains('@'))
                && inner.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>'))
        }))
    .then_some(ids)
}
fn authorized(key: &str, value: Option<&str>) -> bool {
    !key.is_empty() && value.and_then(|s| s.strip_prefix("Bearer ")) == Some(key)
}
fn run(req: &mut Request, key: &str, storage: &crate::pg::StorageConfig) -> Result<String, u16> {
    if req.method() != &tiny_http::Method::Post {
        return Err(405);
    }
    if !authorized(key, req.headers().iter().find(|h| h.field.equiv("Authorization")).map(|h| h.value.as_str())) {
        return Err(401);
    }
    let ids = parse(&read_form(req)?).ok_or(400u16)?;
    let sources: Sources =
        serde_json::from_str(&std::env::var("ATLAS_OVERVIEW_SOURCES").map_err(|_| 404u16)?).map_err(|_| 503u16)?;
    let cfg = crate::config::header_store_config();
    if !cfg.enabled
        || crate::config::remux_tiers_only()
        || sources.values().flatten().any(|s| {
            s.is_empty() || s.len() > 64 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
    {
        return Err(403);
    }
    let ttl = crate::config::header_store_retention().map_or(28800, |t| t.as_secs().min(28800));
    let root = fresh::read(storage, |v| Ok(v.header_config(&cfg)?.root())).map_err(|_| 503u16)?;
    query(&root, &sources, ids, ttl).map_err(|_| 503)
}
pub(super) fn handle(req: &mut Request, key: &str, storage: &crate::pg::StorageConfig) -> ApiResponse {
    let mut resp = match run(req, key, storage) {
        Ok(body) => ApiResponse::xml(200, body),
        Err(code) => ApiResponse::xml(code, "{}".into()),
    };
    resp.content_type = Some("application/json");
    resp.headers.push(("Cache-Control".into(), "private, no-store".into()));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use nntp_xover_engine::container::{BlockMeta, NxvBlockBuilder};
    use std::fs;

    #[test]
    fn batch_access() {
        assert!(!authorized("", Some("Bearer ")));
        assert!(!authorized("key", None));
        assert!(!authorized("key", Some("Bearer other")));
        assert!(authorized("key", Some("Bearer key")));
        for ids in [vec![], vec!["<a@b>"; 25], vec!["a@b"], vec!["<a@b>\n"], vec!["<a@@b>"]] {
            assert!(parse(&json!({"ids":ids}).to_string()).is_none())
        }
        assert!(parse(&json!({"ids":[format!("<{}@b>","a".repeat(251))]}).to_string()).is_none());
    }

    #[test]
    fn catalogue_observations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("_state")).unwrap();
        fs::create_dir(root.join("group")).unwrap();
        fs::write(root.join("_state/servers"), "a\nb\n").unwrap();
        let sources = HashMap::from([("a".into(), Some("one".into())), ("b".into(), None)]);
        let read = |path: &Path| -> Value {
            let ids = parse(r#"{"ids":["<a@b>","<a@b>","<A@b>"]}"#).unwrap();
            serde_json::from_str::<Value>(&query(path, &sources, ids, 60).unwrap()).unwrap()["results"].clone()
        };
        for (slot, at) in [Some(now()), None, Some(now() - 90)].into_iter().enumerate() {
            let server_id = if slot == 1 { 2 } else { 1 };
            let data = NxvBlockBuilder::build_hot_block_meta(
                &[b"1\tsubject\tfrom@x\tSun, 08 Nov 2026 10:00:00 +0000\t<a@b>\t\t42\t2".as_slice()],
                BlockMeta { server_id, slab_gen: 1 },
            )
            .unwrap();
            let manifest = crate::nxv_store::segment::entry_for(&data, 0, 0, 0).unwrap().to_bytes().to_vec();
            fs::write(root.join(format!("group/{slot}.nxv")), data).unwrap();
            fs::write(root.join(format!("group/{slot}.nxvi")), &manifest).unwrap();
            let p = Pointer { group: "group".into(), stem: slot.to_string(), seq: 0, at, manifest };
            fs::write(root.join(format!("_state/overview-{slot}")), serde_json::to_vec(&p).unwrap()).unwrap();
        }
        let rows = read(root);
        assert_eq!(rows[0], rows[1]);
        assert_eq!(rows[2]["status"], "unknown");
        let hits = &rows[0]["observations"];
        assert_eq!(hits.as_array().unwrap().len(), 2, "{rows}");
        assert_eq!(hits[0]["bytes"], 42);
        assert_eq!(hits[0]["source"], "one");
        assert!(hits[1]["at"].is_null() && hits[1]["source"].is_null());
        assert_eq!(read(tempfile::tempdir().unwrap().path())[0]["status"], "unknown");
        fs::remove_file(root.join("group/0.nxv")).unwrap();
        assert_eq!(read(root)[0]["status"], "incomplete");
    }
}

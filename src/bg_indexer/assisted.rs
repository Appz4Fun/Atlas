//! Private operator inbox. A complete, ordered map supplies the boundaries
//! missing from rotating headers. No public upload or provider lookup.
use super::Scheduler;
use crate::indexer::Db;
use crate::parser::{Article, Release};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const LIMIT: u64 = 16 * 1024 * 1024;

fn parse(text: &str, schema: &str) -> Option<Release> {
    let (digest, body) = text.split_once('\n')?;
    if digest != format!("{:x}", Sha256::digest(body)) {
        return None;
    }
    let mut lines = body.lines();
    let mut header = lines.next()?.split('\t');
    let target = header.next()?;
    let file = header.next()?;
    let group = header.next()?;
    let posted: i64 = header.next()?.parse().ok()?;
    let parts: i64 = header.next()?.parse().ok()?;
    let (source, poster) = match header.next() {
        None => ("assisted", "NZB-assisted"),
        Some("par2-v1") => ("par2-v1", "PAR2-recovered"),
        Some("xover-v1") => ("xover-v1", "XOVER-recovered"),
        _ => return None,
    };
    if target != schema
        || header.next().is_some()
        || !(1..=150_000).contains(&parts)
        || !(1..=chrono::Utc::now().timestamp()).contains(&posted)
        || group.len() > 200
        || !group.starts_with("alt.binaries.")
        || !group.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        || file.len() > 200
        || !file.is_ascii()
        || file.chars().any(|c| c.is_control())
        || file.contains(['/', '\\', '"'])
        || !file.to_ascii_lowercase().ends_with(".mkv")
        || !crate::remux::matches(file)
    {
        return None;
    }
    let date = chrono::DateTime::from_timestamp(posted, 0)?.to_rfc2822();
    let mut release = Release {
        name: file.into(),
        display_name: Some(file.into()),
        group: group.into(),
        collection: Some(format!("{source}\0{digest}")),
        poster: poster.into(),
        date: date.clone(),
        ..Release::default()
    };
    let mut seen = HashSet::new();
    for part in 1..=parts {
        let mut fields = lines.next()?.split('\t');
        let number: i64 = fields.next()?.parse().ok()?;
        let bytes: i64 = fields.next()?.parse().ok()?;
        let id = fields.next()?;
        let (local, domain) = id.split_once('@')?;
        if fields.next().is_some()
            || number != part
            || !(1..=16_777_216).contains(&bytes)
            || id.len() > 256
            || local.is_empty()
            || domain.is_empty()
            || domain.contains('@')
            || id.contains(['<', '>'])
            || !id.bytes().all(|b| b.is_ascii_graphic())
            || !seen.insert(id)
        {
            return None;
        }
        release.size += bytes;
        release.articles.push(Article {
            subject: format!("[1/1] - \"{file}\" yEnc ({part}/{parts})"),
            author: release.poster.clone(),
            date: date.clone(),
            posted_utc: Some(posted),
            message_id: format!("<{id}>"),
            bytes,
            filename: Some(file.into()),
            release_name: Some(file.into()),
            part: Some(part),
            total_parts: Some(parts),
            file_index: Some(1),
            file_total: Some(1),
            ..Article::default()
        });
    }
    lines.next().is_none().then_some(release)
}

pub(super) fn read(path: &Path, schema: &str) -> Option<Release> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path).ok()?.take(LIMIT + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 != meta.len() {
        return None;
    }
    parse(&text, schema)
}

pub(super) async fn run(sched: Arc<Scheduler>, db: Db, schema: String) {
    let dir = crate::paths::app_dir().join("remux-maps");
    let ready = dir.join("ready");
    let active = dir.join("active");
    while !sched.stopping() {
        super::nap(Duration::from_secs(10), || sched.stopping()).await;
        if sched.stopping() || !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        // One owner, one immutable slot. Resume an interrupted save before
        // accepting another map. A lost commit reply replays the same identity.
        let absent = |p: &Path| p.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if !absent(&dir.join("saved")) || !absent(&dir.join("rejected")) {
            continue;
        }
        if absent(&active) && std::fs::rename(&ready, &active).is_err() {
            continue;
        }
        let path = active.clone();
        let target = schema.clone();
        let Ok(input) = tokio::task::spawn_blocking(move || read(&path, &target)).await else {
            continue;
        };
        let allowed =
            |r: &Release| sched.groups.read().unwrap().contains(&r.group) && !crate::filters::group_blocked(&r.group);
        let result = match input.filter(allowed) {
            Some(r) => {
                if sched.stopping() || db.save(vec![r]).await.is_err() {
                    continue;
                }
                "saved"
            }
            _ => "rejected",
        };
        if std::fs::rename(&active, dir.join(result)).is_err() {
            eprintln!("assisted map receipt failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(rows: &str) -> String {
        let body = format!("test\tFilm.2160p.REMUX-FraMeSToR.mkv\talt.binaries.test\t1700000000\t2\n{rows}");
        format!("{:x}\n{body}", Sha256::digest(&body))
    }

    #[test]
    fn ordered_map_preserves_parts_and_replay_identity() {
        let text = record("1\t123\ta@example.invalid\n2\t234\tb@example.invalid\n");
        let r = parse(&text, "test").unwrap();
        assert_eq!(r.size, 357);
        assert_eq!(r.articles[1].message_id, "<b@example.invalid>");
        assert_eq!(r.articles[1].part, Some(2));
        assert_eq!(r.articles[1].total_parts, Some(2));
        assert_eq!(r.collection, parse(&text, "test").unwrap().collection);
        assert!(parse(&text, "other").is_none());
        assert!(parse(&text.replace("234", "235"), "test").is_none());
        let changed = text.split_once('\n').unwrap().1.replace("REMUX", "WEB-DL");
        assert!(parse(&format!("{:x}\n{changed}", Sha256::digest(&changed)), "test").is_none());
    }

    #[test]
    fn assisted_posting_time_survives_non_utc_export() {
        // Isolate the host timezone from concurrent tests.
        if std::env::var_os("ATLAS_ASSISTED_TZ_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("assisted_posting_time_survives_non_utc_export")
                .env("TZ", "America/Chicago")
                .env("ATLAS_ASSISTED_TZ_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let text = record("1\t123\ta@example.invalid\n2\t234\tb@example.invalid\n");
        let r = parse(&text, "test").unwrap();
        assert_eq!(crate::dates::explicit_utc_timestamp(&r.date), Some(1_700_000_000));
        assert_eq!(crate::dates::article_timestamp(&r.date), 1_700_000_000);
        assert_eq!(r.articles[0].date, r.date);
    }

    #[test]
    fn independent_maps_have_distinct_provenance() {
        let text = record("1\t123\ta@example.invalid\n2\t234\tb@example.invalid\n");
        let body = text.split_once('\n').unwrap().1;
        let tagged = body.replacen('\n', "\tpar2-v1\n", 1);
        let map = format!("{:x}\n{tagged}", Sha256::digest(&tagged));
        let recovered = parse(&map, "test").unwrap();
        assert_eq!(recovered.poster, "PAR2-recovered");
        assert_ne!(recovered.collection, parse(&text, "test").unwrap().collection);
        let overview = tagged.replace("par2-v1", "xover-v1");
        let map = format!("{:x}\n{overview}", Sha256::digest(&overview));
        let named = parse(&map, "test").unwrap();
        assert_eq!(named.poster, "XOVER-recovered");
        assert_ne!(named.collection, recovered.collection);
        assert_ne!(named.collection, parse(&text, "test").unwrap().collection);
        let bad = tagged.replace("par2-v1", "unknown");
        assert!(parse(&format!("{:x}\n{bad}", Sha256::digest(&bad)), "test").is_none());
    }

    #[test]
    fn malformed_map_cannot_publish_a_prefix() {
        for rows in [
            "1\t1\ta@b",
            "1\t1\ta@b\n2\t2\ta@b",
            "2\t1\ta@b\n1\t2\tc@d",
            "1\t16777217\ta@b\n2\t2\tc@d",
            "1\t0\ta@b\n2\t2\tc@d",
            "1\t1\ta@b\n2\t2\tc@d\nextra",
            "1\t1\ta@b\n2\t2\tc@d\rBAD",
        ] {
            assert!(parse(&record(rows), "test").is_none());
        }
    }
}

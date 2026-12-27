//! Rotating subjects and posters provide no cross-article identity. Only join
//! a validated multipart yEnc layout with the same opaque name in this group.
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use regex::Regex;
use sha2::{Digest, Sha256};

use crate::nntp::{Overview, Pool};
use crate::parser::{Article, Release};

static SUBJECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^"([A-Za-z0-9]{10,64})" yEnc \(([0-9]{1,8})/([0-9]{1,8})\)$"#).unwrap());
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^=ybegin part=([0-9]+) total=([0-9]+) line=[0-9]+ size=([0-9]+) name=([A-Za-z0-9]{10,64})(\.vol[0-9]+\+[0-9]+\.par2)?\r?\n=ypart begin=([0-9]+) end=([0-9]+)$").unwrap()
});

fn mixed(token: &str) -> bool {
    token.bytes().any(|b| b.is_ascii_uppercase()) && token.bytes().any(|b| b.is_ascii_lowercase())
}

fn candidate(subject: &str) -> Option<(i64, i64)> {
    let m = SUBJECT.captures(subject)?;
    let part = m[2].parse().ok()?;
    let total = m[3].parse().ok()?;
    ((2..=crate::parser::MAX_PARTS).contains(&total) && (1..=total).contains(&part)).then_some((part, total))
}

fn identity(group: &str, (part, total): (i64, i64), body: &[u8]) -> Option<String> {
    let prefix = &body[..body.len().min(512)];
    let end = prefix.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(1)?.0;
    let m = HEADER.captures(std::str::from_utf8(&prefix[..end]).ok()?.trim_end_matches('\r'))?;
    let number = |i: usize| m[i].parse::<i64>().ok();
    if number(1)? != part || number(2)? != total || !mixed(&m[4]) {
        return None;
    }
    let (size, start, last) = (number(3)?, number(6)?, number(7)?);
    if start < 1 || last < start || last > size {
        return None;
    }
    let stride = if part == 1 { last } else { (start - 1) / (part - 1) };
    if stride == 0
        || (size - 1) / stride + 1 != total
        || (part - 1).checked_mul(stride)? != start - 1
        || last != if part == total { size } else { part.checked_mul(stride)? }
    {
        return None;
    }
    let name = &m[4];
    let suffix = m.get(5).map_or("", |s| s.as_str());
    Some(format!("{:x}", Sha256::digest(format!("opaque-yenc-v1\0{group}\0{name}{suffix}\0{size}\0{stride}\0{total}"))))
}

fn append(
    files: &mut std::collections::BTreeMap<String, Release>,
    key: String,
    mut a: Article,
    (part, total): (i64, i64),
) {
    let file = files.entry(key.clone()).or_insert_with(|| Release {
        name: key.clone(),
        collection: Some(format!("opaque-yenc:{key}")),
        is_obfuscated: true,
        ..Default::default()
    });
    // Keep the extension hidden so LinkStep still requires sealed PAR2 evidence.
    a.filename = Some(key.clone());
    a.release_name = Some(key);
    a.part = Some(part);
    a.total_parts = Some(total);
    file.size += a.bytes;
    file.articles.push(a);
}

pub(super) async fn resolve(
    pool: &Pool,
    group: &str,
    headers: Vec<Overview>,
    stop: &AtomicBool,
) -> Result<(Vec<Overview>, Vec<Release>)> {
    let mut normal = Vec::new();
    let mut files = std::collections::BTreeMap::new();
    for h in headers {
        let Some(counter) = candidate(&h.subject) else {
            normal.push(h);
            continue;
        };
        // Bound both pool admission and wire time while holding unsaved room.
        // Fail the slice on transient failures so its cursor cannot skip a part.
        let read = pool.fetch_control_lines(&h.message_id);
        let response = tokio::select! {
            biased;
            () = async {
                while !stop.load(Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            } => bail!("stopped during opaque yEnc lookup"),
            result = tokio::time::timeout(Duration::from_secs(60), read) => result,
        };
        anyhow::ensure!(!stop.load(Ordering::Acquire), "stopped during opaque yEnc lookup");
        let body = match response {
            Ok(Ok(body)) => body,
            Ok(Err(e)) if crate::nntp::says_absent(&e) => None,
            _ => bail!("opaque yEnc lookup failed for article {} in {group}", h.number),
        };
        if let Some(key) = body.as_deref().and_then(|b| identity(group, counter, b)) {
            append(&mut files, key, h.into_article(), counter);
        } else {
            normal.push(h);
        }
    }
    Ok((normal, files.into_values().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postprocess::rules::{
        BodyGate, FileSummary, RowFacts, Rules, Verdict, body_gate, judge_files, judge_row,
    };

    fn header(part: i64, total: i64, size: i64, name: &str) -> String {
        format!(
            "=ybegin part={part} total={total} line=128 size={size} name={name}\r\n=ypart begin={} end={}\r\n",
            (part - 1) * 768000 + 1,
            (part * 768000).min(size)
        )
    }

    #[test]
    fn opaque_reads_drain_the_response_and_join_across_slices() {
        mock_slice(false);
    }

    #[test]
    fn opaque_stop_aborts_slice_before_second_body() {
        mock_slice(true);
    }

    fn mock_slice(cancel: bool) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut server =
                crate::config::UsenetServer::new("127.0.0.1", "u", "p", listener.local_addr().unwrap().port());
            server.ssl = Some(false);
            server.compress = Some(false);
            server.connections = Some(1);
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let signal = stop.clone();
            let task = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let (input, mut output) = socket.into_split();
                output.write_all(b"200 ready\r\n").await.unwrap();
                let mut lines = BufReader::new(input).lines();
                let mut part = 0;
                while let Some(line) = lines.next_line().await.unwrap() {
                    let reply = if line.starts_with("AUTHINFO USER") {
                        "381 password\r\n".into()
                    } else if line.starts_with("AUTHINFO PASS") {
                        "281 accepted\r\n".into()
                    } else if line.starts_with("BODY ") {
                        part += 1;
                        if cancel {
                            signal.store(true, Ordering::Release);
                        }
                        format!(
                            "222 ok\r\n{}..stuffed\r\n=yend size=1\r\n.\r\n",
                            header(part, 2, 800000, "aBCdEFgh123")
                        )
                    } else {
                        "500 unknown\r\n".into()
                    };
                    output.write_all(reply.as_bytes()).await.unwrap();
                    if part == 2 {
                        break;
                    }
                }
                assert_eq!(part, if cancel { 1 } else { 2 });
            });
            let pool = Pool::new(&[server]);
            let mut rows = Vec::new();
            let overview = |part| Overview {
                subject: format!("\"zAbCdeFgH{part}\" yEnc ({part}/2)"),
                message_id: format!("<p{part}@example.invalid>"),
                ..Default::default()
            };
            if cancel {
                let headers = vec![overview(1), overview(2)];
                assert!(resolve(&pool, "example", headers, &stop).await.is_err());
                drop(pool);
                task.await.unwrap();
                return;
            }
            for part in 1..=2 {
                let (rest, mut releases) = resolve(&pool, "example", vec![overview(part)], &stop).await.unwrap();
                assert!(rest.is_empty());
                rows.push(releases.pop().unwrap());
            }
            task.await.unwrap();
            assert!(rows[0].collection.is_some());
            assert_eq!(rows[0].collection, rows[1].collection);
            assert_eq!(rows[0].articles[0].filename, rows[1].articles[0].filename);
            assert_eq!(rows[1].articles[0].part, Some(2));
        });
    }

    #[test]
    fn nine_opaque_files_survive_rotation_and_reach_body_steps() {
        let group = "alt.binaries.example";
        let mut files = std::collections::BTreeMap::new();
        let rules = Rules::new(&crate::config::PostprocessConfig {
            body_min_size_bytes: 1048576,
            min_completion_percent: 95,
            ..Default::default()
        });
        for (total, size) in [
            (13473, 10347129078_i64),
            (456, 349483348),
            (449, 344107280),
            (225, 172073104),
            (113, 86056016),
            (57, 43047472),
            (29, 21543200),
            (15, 10791064),
            (8, 5414996),
        ] {
            let name =
                if total == 13473 { "aBcDeFGh123".to_string() } else { format!("xYzABC{total:05}.vol001+002.par2") };
            for part in (1..=total).rev() {
                let subject = format!("\"{:0width$}\" yEnc ({part}/{total})", part, width = 10 + (part % 21) as usize);
                let counter = candidate(&subject).unwrap();
                let key = identity(group, counter, header(part, total, size, &name).as_bytes()).unwrap();
                append(
                    &mut files,
                    key,
                    Article {
                        author: format!("poster{part}"),
                        subject,
                        bytes: 793000,
                        message_id: format!("{part}-{total}"),
                        ..Default::default()
                    },
                    counter,
                );
            }
        }
        let mut releases: Vec<_> = files.into_values().collect();
        crate::remux::retain(&mut releases);
        assert_eq!(releases.len(), 9);
        for r in releases {
            assert!(crate::parser::is_complete(&r.articles));
            assert!(crate::parser::is_obfuscated(&r.name));
            let parts = r.articles.len() as i64;
            let row = RowFacts { group, name: &r.name, size: r.size, parts, complete: true, file_total: None };
            let s = FileSummary {
                files: 1,
                present: parts,
                wanted: parts,
                single_expected: Some(parts),
                single_part: Some(1),
                single_subject: Some(r.articles.last().unwrap().subject.clone()),
                ..Default::default()
            };
            assert_eq!(judge_row(&rules, &row), None);
            assert_eq!(judge_files(&rules, &row, &s, 1000000), Verdict::Pass);
            assert_eq!(body_gate(&rules, &row, &s), BodyGate::Open);
            let first = RowFacts { parts: 1, size: 793000, complete: false, ..row };
            assert_eq!(body_gate(&rules, &first, &FileSummary { present: 1, ..s }), BodyGate::Outside);
        }
    }

    #[test]
    fn opaque_identity_requires_consistent_evidence() {
        let h = header(2, 8, 5414996, "xYzABC12345");
        let get = |h: &str| identity("a", (2, 8), h.as_bytes());
        let key = get(&h).unwrap();
        assert_eq!(identity("a", (1, 8), header(1, 8, 5414996, "xYzABC12345").as_bytes()).unwrap(), key);
        assert_ne!(get(&h.replace("12345", "98765")).unwrap(), key);
        assert_ne!(get(&h.replace("5414996", "5414997")).unwrap(), key);
        assert_ne!(identity("b", (2, 8), h.as_bytes()).unwrap(), key);
        for bad in ["part=2", "total=8", "begin=768001", "end=1536000", "xYzABC12345", "\n"] {
            assert!(get(&h.replace(bad, "")).is_none());
        }
        assert!(get(&h.replace("768001", "768002")).is_none());
        assert!(candidate("\"video.mkv\" yEnc (1/8)").is_none());
    }
}

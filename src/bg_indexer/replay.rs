//! Disposable test catalogue. No normal sweep, chunk, or assisted workers run here.
use super::{Config, NativeRuntime, Pool, assisted, nap};
use crate::indexer::opaque;
use crate::nxv_store::{Clamp, KeepSet, Store, StoreConfig};
use anyhow::{Context, Result, ensure};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const STEP: i64 = 300;
const WINDOW: i64 = 1800;
const CACHE: &str = "replay-cache";

pub(super) fn enabled() -> bool {
    std::env::var_os("ATLAS_DISPOSABLE_REPLAY").is_some()
}

fn root() -> PathBuf {
    crate::paths::app_dir().join(CACHE)
}

fn reset(path: &Path) -> Result<()> {
    if path.try_exists()? {
        ensure!(path.symlink_metadata()?.is_dir(), "invalid replay directory");
        ensure!(path.join(".owned").is_file(), "refusing unmarked replay directory");
        fs::remove_dir_all(path)?;
    }
    fs::create_dir(path)?;
    File::create_new(path.join(".owned"))?;
    fs::create_dir(path.join("ready"))?;
    Ok(())
}

pub(super) fn initialize(config: &Config, native: &NativeRuntime) -> Result<()> {
    let target = std::env::var("ATLAS_DISPOSABLE_REPLAY")?;
    ensure!(target == native.schema() && config.remux_tiers_only, "requires matching remux schema");
    ensure!(!crate::config::article_store_config().enabled, "keep published segments in PostgreSQL");
    ensure!(!config.tracked_groups().is_empty(), "no monitored groups");
    reset(&root())?;
    native.owner.with(|client| {
        let mut tx = client.transaction()?;
        let actual: String = tx.query_one("select current_schema()::text", &[])?.get(0);
        ensure!(actual == target, "unexpected catalogue");
        tx.batch_execute(include_str!("replay_reset.sql"))?;
        tx.commit()?;
        Ok(())
    })
}

#[derive(Clone, Copy)]
struct Position {
    server: usize,
    next: u64,
    // Earliest date among the five consecutive boundary rows, on this server only.
    quiet_until: i64,
}

fn resume(cursor: Option<Position>, server: usize, low: u64, high: u64) -> Option<u64> {
    let pos = cursor?;
    (pos.server == server && pos.next >= low && pos.next <= high.saturating_add(1)).then_some(pos.next)
}

// A lone future Date amid older rows must not strand the entire group behind it.
// Re-read the boundary row next time instead of consuming the rest of the page.
fn boundary(stamps: &[Option<i64>], end: i64) -> usize {
    for (i, stamp) in stamps.iter().enumerate() {
        if stamp.is_some_and(|t| t >= end) {
            let mut nearby = stamps[i + 1..].iter().take(4).flatten();
            if nearby.all(|&t| t >= end) {
                return i;
            }
        }
    }
    stamps.len()
}

// A cold seek only needs a conservative lower bound. Use one short listing per
// bisection and let capture read the final page. Keep the gap-aware search for
// sparse ranges, where a short probe cannot determine which side to keep.
async fn seek(pool: &Pool, server: usize, group: &str, low: u64, high: u64, start: i64) -> Result<u64> {
    let (mut left, mut right) = (low, high);
    while right - left > 512 {
        let mid = u64::midpoint(left, right);
        let rows = match pool.xover_on(server, group, mid, mid + 99).await {
            Err(e) if e.is_empty_range() => Vec::new(),
            result => result?,
        };
        let dates = rows.iter().filter_map(|r| crate::nntp::plausible_post_time(&r.date));
        let Some(newest) = dates.max() else {
            return Ok(pool.article_at(server, group, low, high, start).await?);
        };
        if newest < start {
            left = mid;
        } else {
            right = mid + 99;
        }
    }
    Ok(left)
}

fn narrower(width: u64) -> Option<u64> {
    (width > 64).then(|| (width / 4).max(64))
}

fn confirmed_until(stamps: &[Option<i64>]) -> i64 {
    match stamps {
        [Some(a), Some(b), Some(c), Some(d), Some(e), ..] => *a.min(b).min(c).min(d).min(e),
        _ => 0,
    }
}

// Only fan out after ramping up on dense traffic. Never cross the GROUP high
// water mark. The caller consumes replies strictly in article order.
fn extra_page(last: u64, high: u64, width: u64) -> Option<(u64, u64)> {
    (width == 4096 && last < high).then(|| (last + 1, last.saturating_add(width).min(high)))
}

fn named_subject(subject: &str) -> Option<String> {
    let (head, counter) = subject.rsplit_once(" (")?;
    let head = head.trim_end();
    let head = head
        .rsplit_once(' ')
        .filter(|(_, size)| !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit()))
        .map_or(head, |(rest, _)| rest.trim_end());
    let (payload, encoding) = head.rsplit_once(' ')?;
    if !encoding.eq_ignore_ascii_case("yenc") {
        return None;
    }
    let payload = payload.trim_end();
    let (prefix, name) = match payload.strip_suffix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => ("", payload),
    };
    if name.len() > 200
        || !name.is_ascii()
        || name.contains(['/', '\\', '"'])
        || !name.to_ascii_lowercase().ends_with(".mkv")
        || !crate::remux::matches(name)
    {
        return None;
    }
    Some(format!("{prefix}\\"{name}\\" yEnc ({counter}"))
}

async fn capture(
    source: (&Pool, usize),
    group: &str,
    cursor: Option<Position>,
    end: i64,
    store: &Arc<Store>,
    stage: &mut BufWriter<File>,
    stop: &AtomicBool,
) -> Result<Position> {
    let (pool, server) = source;
    let (count, low, high, _) = pool.group_on(server, group).await?;
    if count == 0 || high < low {
        return Ok(Position { server, next: 0, quiet_until: 0 });
    }
    let resumed = resume(cursor, server, low, high).filter(|&n| n > 0);
    if let Some(pos) = cursor
        && resumed.is_some_and(|n| high.saturating_sub(n) >= 4)
        && pos.quiet_until >= end
    {
        return Ok(pos);
    }
    let mut next = match resumed {
        Some(n) => n,
        _ => seek(pool, server, group, low, high, end - STEP).await.context("seek")?,
    };
    let mut width = 512;
    let mut quiet_until = 0;
    let mut buffered = None;
    let mut probes = 0;
    while next <= high {
        ensure!(!stop.load(Ordering::Acquire), "stopped");
        let last = next.saturating_add(width - 1).min(high);
        let reply = if let Some(saved) = buffered.take() {
            saved
        } else if let Some((a, b)) = extra_page(last, high, width)
            && pool.connections(server) > 1
        {
            let first = pool.xover_on(server, group, next, last);
            let second = pool.xover_on(server, group, a, b);
            let (first, second) = tokio::join!(first, second);
            if first.as_ref().is_ok_and(|rows| !rows.is_empty()) {
                buffered = Some(second);
            }
            first
        } else {
            pool.xover_on(server, group, next, last).await
        };
        let rows = match reply {
            Err(e) if e.is_empty_range() => Vec::new(),
            Err(e) if e.code().is_none() && narrower(width).is_some() => {
                width = narrower(width).unwrap();
                continue;
            }
            result => result.context("page")?,
        };
        width = (width * 2).min(if rows.is_empty() { 32768 } else { 4096 });
        let stamps: Vec<_> = rows.iter().map(|r| crate::nntp::plausible_post_time(&r.date)).collect();
        let split = boundary(&stamps, end);
        quiet_until = 0;
        if let Some(five) = rows[split..].get(..5)
            && five.windows(2).all(|w| w[0].number.checked_add(1) == Some(w[1].number))
        {
            quiet_until = confirmed_until(&stamps[split..]);
        }
        let boundary = rows.get(split).map(|r| r.number);
        let mut lines = Vec::with_capacity(split);
        for (r, stamp) in rows.into_iter().zip(stamps).take(split) {
            if resumed.is_none() && stamp.is_some_and(|t| t < end - STEP) {
                continue;
            }
            let line = format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                r.number, r.subject, r.from, r.date, r.message_id, r.references, r.bytes, r.lines
            );
            if stamp.is_some_and(|stamp| (end - STEP..end).contains(&stamp)) {
                if let Some(subject) = named_subject(&r.subject) {
                    writeln!(
                        stage,
                        "{group}\t{}\t{subject}\t{}\t{}\t{}\t\t{}\t{}",
                        r.number, r.from, r.date, r.message_id, r.bytes, r.lines
                    )?;
                } else if probes < 4 && r.bytes >= 256_000 && opaque::replay_probe(&r.subject) {
                    probes += 1;
                    let read = pool.fetch_control_lines(&r.message_id);
                    let sample = tokio::time::timeout(Duration::from_secs(8), read).await;
                    if let Ok(Ok(Some(body))) = sample
                        && let Some((subject, key)) = opaque::replay_evidence(&r.subject, &body)
                    {
                        let evidence = format!("yenc-{key} {subject}");
                        writeln!(
                            stage,
                            "{group}\t{}\t{evidence}\t{}\t{}\t{}\t\t{}\t{}",
                            r.number, r.from, r.date, r.message_id, r.bytes, r.lines
                        )?;
                    }
                }
            }
            lines.push(line.into_bytes());
        }
        if !lines.is_empty() {
            let clamp = Clamp::Replay { start: end - STEP, end };
            store.record_live(&pool.host(server), group, lines, clamp, None).await?;
        }
        if let Some(number) = boundary {
            next = number;
            break;
        }
        next = last.checked_add(1).context("provider numbering exhausted")?;
    }
    Ok(Position { server, next, quiet_until })
}

async fn group_slice(
    pool: &Pool,
    group: &str,
    index: usize,
    cursor: Option<Position>,
    end: i64,
    dir: &Path,
    stop: &AtomicBool,
) -> Result<Position> {
    let mut servers = pool.indexing_servers();
    ensure!(!servers.is_empty(), "missing indexing server");
    let preferred = cursor.and_then(|pos| servers.iter().position(|&s| s == pos.server));
    let preferred = preferred.unwrap_or(index % servers.len());
    servers.rotate_left(preferred);
    let stopped = || stop.load(Ordering::Acquire);
    loop {
        for &server in &servers {
            ensure!(!stopped(), "stopped");
            let mut cfg = StoreConfig::new(dir);
            cfg.bucket_secs = STEP;
            cfg.memory_budget = 64 << 20;
            cfg.sealers = 1;
            let (store, _) = Store::open(cfg, KeepSet::default())?;
            let mut stage = BufWriter::new(File::create_new(dir.join("parts"))?);
            let source = (pool, server);
            let result = capture(source, group, cursor, end, &store, &mut stage, stop).await;
            stage.flush()?;
            drop(stage);
            tokio::task::spawn_blocking(move || store.close()).await??;
            match result {
                Ok(pos) => return Ok(pos),
                Err(error) => {
                    let Some(err) = error.downcast_ref::<crate::nntp::NntpError>() else { return Err(error) };
                    let code = err.code().unwrap_or_default();
                    let kind = crate::nntp::failure_kind(err);
                    let phase = match error.to_string().as_str() {
                        "seek" => "seek",
                        "page" => "page",
                        _ => "group",
                    };
                    crate::ui::warn(&format!(
                        "replay group {index} provider {server} failed {phase} ({kind} {code}), retrying"
                    ));
                    // Never mix one provider's partial rows with another's numbering.
                    fs::remove_dir_all(dir)?;
                }
            }
        }
        nap(Duration::from_secs(30), stopped).await;
    }
}

fn process(path: &Path, schema: &str, end: i64) -> Result<()> {
    let input = path.join("input");
    let status = std::process::Command::new("python3")
        .args(["-E", "-s", "-B", "/usr/local/lib/atlas/window_stage.py"])
        .arg(path)
        .arg(schema)
        .arg(end.to_string())
        .stdin(File::open(&input)?)
        .status()?;
    ensure!(status.success(), "SQLite replay staging failed");
    fs::remove_file(input)?;
    Ok(())
}

pub(super) async fn run(config: &Config, pool: Arc<Pool>, native: &NativeRuntime) -> Result<()> {
    ensure!(crate::nxv_store::live::handle().is_none(), "unexpected global header capture");
    let path = root();
    let groups = config.tracked_groups();
    let mut cursors = vec![None; groups.len()];
    let stopped = || native.owner.stop.load(Ordering::Acquire);
    let now = || chrono::Utc::now().timestamp();
    let mut start = now() - 30 * 86400;
    while !stopped() {
        let end = start + STEP;
        if end > now() {
            nap(Duration::from_secs(10), stopped).await;
            continue;
        }
        let expired = path.join((start - WINDOW).to_string());
        if expired.try_exists()? {
            fs::remove_dir_all(expired)?;
        }
        let slice = path.join(start.to_string());
        fs::create_dir(&slice)?;
        let mut pending = vec![None; groups.len()];
        let mut tasks = tokio::task::JoinSet::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(pool.indexing_connections().clamp(1, 5)));
        for (index, group) in groups.iter().enumerate() {
            let group = group.clone();
            let cursor = cursors[index];
            let stop = native.owner.stop.clone();
            let pool = pool.clone();
            let dir = slice.join(index.to_string());
            let slots = slots.clone();
            tasks.spawn(async move {
                let _permit = slots.acquire().await?;
                let next = group_slice(&pool, &group, index, cursor, end, &dir, &stop).await?;
                Ok::<_, anyhow::Error>((index, next))
            });
        }
        while let Some(result) = tasks.join_next().await {
            let (index, next) = result??;
            pending[index] = Some(next);
        }
        let staging = path.clone();
        let schema = native.schema().to_owned();
        let count = groups.len();
        tokio::task::spawn_blocking(move || {
            let mut input = File::create_new(staging.join("input"))?;
            for index in 0..count {
                let parts = slice.join(index.to_string()).join("parts");
                std::io::copy(&mut File::open(&parts)?, &mut input)?;
                fs::remove_file(parts)?;
            }
            drop(input);
            process(&staging, &schema, end)
        })
        .await??;
        for entry in fs::read_dir(path.join("ready"))? {
            let file = entry?.path();
            let release = assisted::read(&file, native.schema()).context("invalid staged release")?;
            ensure!(release.poster == "XOVER-recovered" && groups.contains(&release.group), "unexpected source");
            native.db.save_native_at(vec![release], end).await?;
            fs::remove_file(file)?;
        }
        crate::atomic::write_atomic(&path.join("cursor"), end.to_string())?;
        cursors = pending;
        start = end;
        println!("remux replay through {end} across {} groups", groups.len());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_candidates_keep_prefix_and_require_a_tier() {
        let film = "Example.2024.2160p.BluRay.REMUX-FraMeSToR.mkv";
        let canonical = format!("\"{film}\" yEnc (1/2)");
        let plain = format!("{film} yEnc 700000 (1/2)");
        assert_eq!(named_subject(&plain), Some(canonical.clone()));
        let prefixed = format!("[1/1] {canonical}");
        assert_eq!(named_subject(&prefixed), Some(prefixed));
        assert!(named_subject(&canonical.replace("FraMeSToR", "Other")).is_none());
    }

    #[test]
    fn replay_lookahead_respects_provider_bounds() {
        assert_eq!(extra_page(4096, 9000, 4096), Some((4097, 8192)));
        assert_eq!(extra_page(4096, 4100, 4096), Some((4097, 4100)));
        assert_eq!(extra_page(512, 9000, 512), None);
        assert_eq!(extra_page(u64::MAX, u64::MAX, 4096), None);
        assert_eq!(extra_page(u64::MAX - 1, u64::MAX, 4096), Some((u64::MAX, u64::MAX)));
    }

    #[test]
    fn quiet_groups_require_the_full_boundary() {
        let mut stamps = [Some(1200); 5];
        assert_eq!(confirmed_until(&stamps[..4]), 0);
        stamps[3] = Some(700);
        assert_eq!(confirmed_until(&stamps), 700);
        stamps[1] = None;
        assert_eq!(confirmed_until(&stamps), 0);
    }

    #[test]
    fn replay_page_retries_are_bounded() {
        let widths = std::iter::successors(Some(4096), |&w| narrower(w)).collect::<Vec<_>>();
        assert_eq!(widths, [4096, 1024, 256, 64]);
        assert_eq!(narrower(128), Some(64));
    }

    #[test]
    fn replay_boundary_holds_next_page_without_stalling_on_an_outlier() {
        assert_eq!(boundary(&[Some(900), Some(500), Some(600), Some(601)], 600), 2);
        assert_eq!(boundary(&[Some(600)], 600), 0);
        assert_eq!(boundary(&[None, Some(500)], 600), 2);
    }

    #[test]
    fn replay_numbers_are_provider_local() {
        let cursor = Some(Position { server: 1, next: 52, quiet_until: 0 });
        assert_eq!(resume(cursor, 1, 1, 51), Some(52));
        assert_eq!(resume(cursor, 0, 1, 51), None);
        assert_eq!(resume(cursor, 1, 53, 60), None);
        assert_eq!(resume(cursor, 1, 1, 10), None);
        let clamp = Clamp::Replay { start: 300, end: 600 };
        assert_eq!(clamp.bounds(&[1000; 100]), (300, 599));
    }

    #[test]
    fn reset_only_owns_its_private_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE);
        fs::create_dir(&path).unwrap();
        assert!(reset(&path).is_err());
        fs::remove_dir(&path).unwrap();
        reset(&path).unwrap();
        let stale = path.join("candidates.sqlite");
        File::create_new(&stale).unwrap();
        reset(&path).unwrap();
        assert!(!stale.exists());
    }

    #[test]
    fn release_reset_preserves_catalogue_and_privacy_key() {
        let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
        let mut conn = schema.pool.get().unwrap();
        let mut tx = conn.transaction().unwrap();
        tx.batch_execute(
            "insert into releases(group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated)
             values ('g',false,'x','fixture','poster','2026-01-01',false);
             delete from word_queue;
             update meta set value=99 where key='archive_name_bytes'",
        )
        .unwrap();
        tx.batch_execute(include_str!("replay_reset.sql")).unwrap();
        let quota = "select value from meta where key='archive_name_bytes'";
        assert_eq!(tx.query_one(quota, &[]).unwrap().get::<_, i64>(0), 0);
        let queued = "select count(*) from word_queue";
        assert_eq!(tx.query_one(queued, &[]).unwrap().get::<_, i64>(0), 1);
        let sql = "select (select count(*) from releases), (select count(*) from meta where key='key_salt')";
        let row = tx.query_one(sql, &[]).unwrap();
        assert_eq!(row.get::<_, i64>(0), 0);
        assert_eq!(row.get::<_, i64>(1), 1);
    }
}

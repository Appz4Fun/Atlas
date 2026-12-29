//! Disposable test catalogue. No normal sweep, chunk, or assisted workers run here.
use super::{Config, NativeRuntime, Pool, assisted, nap};
use crate::nxv_store::{Clamp, KeepSet, Store, StoreConfig};
use anyhow::{Context, Result, ensure};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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

async fn retry<T, F>(stop: &AtomicBool, mut request: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = crate::nntp::Result<T>>,
{
    let stopped = || stop.load(Ordering::Acquire);
    loop {
        ensure!(!stopped(), "replay stopped");
        match request().await {
            Ok(value) => return Ok(value),
            Err(_) => {
                crate::ui::warn("holding replay cursor after provider failure");
                nap(Duration::from_secs(30), stopped).await;
            }
        }
    }
}

async fn capture(
    source: (&Pool, usize),
    group: &str,
    cursor: Option<u64>,
    end: i64,
    store: &Arc<Store>,
    stage: &Mutex<BufWriter<File>>,
    stop: &AtomicBool,
) -> Result<u64> {
    let (pool, server) = source;
    let (count, low, high, _) = retry(stop, || pool.group_on(server, group)).await?;
    if count == 0 || high < low {
        return Ok(cursor.unwrap_or(0));
    }
    let mut next = match cursor {
        Some(n) if n > 0 => n,
        _ => retry(stop, || pool.article_at(server, group, low, high, end - STEP)).await?,
    };
    ensure!(next >= low && next <= high + 1, "provider numbering changed");
    if next > high {
        return Ok(next);
    }
    let limit = retry(stop, || pool.article_at(server, group, next, high, end)).await?;
    while next < limit {
        ensure!(!stop.load(Ordering::Acquire), "stopped");
        let last = (next + 4095).min(limit - 1);
        let rows = retry(stop, || async {
            match pool.xover_on(server, group, next, last).await {
                Err(e) if e.is_empty_range() => Ok(Vec::new()),
                result => result,
            }
        })
        .await?;
        let mut lines = Vec::with_capacity(rows.len());
        for r in rows {
            let line = format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                r.number, r.subject, r.from, r.date, r.message_id, r.references, r.bytes, r.lines
            );
            if let Some(name) = r.subject.split('"').nth(1)
                && crate::remux::matches(name)
                && !name.contains(['/', '\\'])
            {
                writeln!(stage.lock().unwrap(), "{group}\t{line}")?;
            }
            lines.push(line.into_bytes());
        }
        if !lines.is_empty() {
            let clamp = Clamp::Live { now: end };
            store.record_live(&pool.host(server), group, lines, clamp, None).await?;
        }
        next = last + 1;
    }
    Ok(next)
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
    let server = *pool.indexing_servers().first().context("missing indexing server")?;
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
        let mut cfg = StoreConfig::new(path.join(start.to_string()));
        cfg.bucket_secs = STEP;
        let (store, _) = Store::open(cfg, KeepSet::default())?;
        let input = File::create_new(path.join("input"))?;
        let stage = Arc::new(Mutex::new(BufWriter::new(input)));
        let mut pending = vec![None; groups.len()];
        let mut tasks = tokio::task::JoinSet::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(pool.connections(server).clamp(1, 8)));
        for (index, group) in groups.iter().enumerate() {
            let group = group.clone();
            let cursor = cursors[index];
            let stop = native.owner.stop.clone();
            let pool = pool.clone();
            let store = store.clone();
            let stage = stage.clone();
            let slots = slots.clone();
            tasks.spawn(async move {
                let _permit = slots.acquire().await?;
                let source = (&*pool, server);
                let next = capture(source, &group, cursor, end, &store, &stage, &stop).await?;
                Ok::<_, anyhow::Error>((index, next))
            });
        }
        while let Some(result) = tasks.join_next().await {
            let (index, next) = result??;
            pending[index] = Some(next);
        }
        stage.lock().unwrap().flush()?;
        drop(stage);
        let staging = path.clone();
        let schema = native.schema().to_owned();
        tokio::task::spawn_blocking(move || {
            store.close()?;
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

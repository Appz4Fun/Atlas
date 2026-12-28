//! Black-box acceptance and E2E tests for the rolling `.nxv` local article store
//! and sub-day `header-store` (`nxv_store`) retention (AT-1..AT-8).

use atlas as atlas_api;
#[path = "common/nntp.rs"]
mod nntp;

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime};

use atlas::config::{
    ArticleStoreConfig, DEFAULT_ARTICLE_STORE_RETENTION_HOURS, DEFAULT_HEADER_STORE_RETENTION_HOURS,
    DEFAULT_ROLLING_RETENTION_HOURS, DEFAULT_SEGMENT_HOURS, DEFAULT_SEGMENT_SECS, DEFAULT_SWEEP_INTERVAL_SECS,
    MAX_SEGMENT_SECS, MIN_SEGMENT_SECS,
};
use atlas::nxv_store::segment::{entry_for_span, parse_segment_name};
use atlas::nxv_store::{Clamp, KeepSet, Store, StoreConfig};
use atlas::pg::header_blocks::{Block, append as append_header_blocks, read_page_bucket};
use nntp::{GROUP, Post, Server, post, spawn_server};
use nntp_rs::xover::container::NxvBlockBuilder;

const DAY: i64 = 86_400;

struct OwnedChild(Child);

impl OwnedChild {
    fn stop_sigterm(&mut self) -> std::process::ExitStatus {
        if let Ok(Some(status)) = self.0.try_wait() {
            return status;
        }
        unsafe {
            libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.0.kill();
                return self.0.wait().unwrap();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct PgSchema {
    client: postgres::Client,
    name: String,
    url: String,
}

impl PgSchema {
    fn try_open(prefix: &str) -> Option<Self> {
        let url = std::env::var("ATLAS_PG_TEST_URL").ok().filter(|u| !u.trim().is_empty())?;
        let mut cfg: postgres::Config = url.parse().expect("valid ATLAS_PG_TEST_URL");
        cfg.connect_timeout(Duration::from_secs(5));
        cfg.tcp_user_timeout(Duration::from_secs(5));
        cfg.options("-c statement_timeout=15000 -c lock_timeout=2000");
        let mut client = cfg.connect(postgres::NoTls).expect("connect ATLAS_PG_TEST_URL");
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).expect("schema nonce");
        let name = format!("{prefix}_{}_{:016x}", std::process::id(), u64::from_le_bytes(nonce));
        atlas::pg::migrate::run(&mut client, &name).expect("migrate test schema");
        client.batch_execute(&format!("set search_path to \"{name}\"")).expect("set search_path");
        Some(Self { client, name, url })
    }
}

impl Drop for PgSchema {
    fn drop(&mut self) {
        let _ = self.client.batch_execute(&format!("drop schema if exists \"{}\" cascade", self.name));
    }
}

fn private_file(path: &Path) -> File {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path).unwrap()
}

fn write_config(path: &Path, value: &serde_json::Value) {
    let text = toml_edit::ser::to_string_pretty(value).expect("serialize toml");
    let mut file = private_file(path);
    file.write_all(text.as_bytes()).unwrap();
}

fn free_loopback_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn http_get(port: u16, path_and_query: &str) -> (u16, Vec<u8>) {
    let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    sock.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(sock, "GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
    sock.flush().unwrap();
    let mut raw = Vec::new();
    sock.take(2 * 1024 * 1024)
        .read_to_end(&mut raw)
        .unwrap_or_else(|e| panic!("http_get({path_and_query}) read failed after {} bytes: {e}", raw.len()));
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http header split");
    let head = std::str::from_utf8(&raw[..split]).unwrap();
    let status: u16 = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, raw[split + 4..].to_vec())
}

fn spawn_atlas(home: &Path, args: &[&str], log_name: &str) -> OwnedChild {
    let log = private_file(&home.join(log_name));
    let child = Command::new(env!("CARGO_BIN_EXE_atlas"))
        .args(args)
        .env_clear()
        .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
        .env("ATLAS_HOME", home)
        .env("ATLAS_NO_KEYRING", "1")
        .env("ATLAS_SAB_DIR", home.join("no-sab"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn atlas binary");
    OwnedChild(child)
}

fn wait_until(timeout: Duration, description: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {description}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn assert_no_sqlite_anywhere(dir: &Path) {
    if !dir.exists() {
        return;
    }
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_no_sqlite_anywhere(&path);
        } else {
            let mut prefix = [0u8; 16];
            let n = File::open(&path).unwrap().read(&mut prefix).unwrap();
            assert_ne!(&prefix[..n], b"SQLite format 3\0", "unexpected SQLite file at {}", path.display());
        }
    }
}

fn overview_line(art: u64, subject: &str, author: &str, date: &str, mid: &str, bytes: u64) -> Vec<u8> {
    format!("{art}\t{subject}\t{author}\t{date}\t{mid}\t\t{bytes}\t10").into_bytes()
}

fn store_cfg(root: &Path, retention_hours: Option<u64>, bucket_secs: i64) -> StoreConfig {
    let mut cfg = StoreConfig::new(root);
    cfg.seal_idle = Duration::from_secs(60);
    cfg.sync_every = Duration::from_millis(10);
    cfg.writer_idle = Duration::from_secs(60);
    cfg.sealers = 2;
    cfg.bucket_secs = bucket_secs;
    cfg.retention = retention_hours.map(|h| Duration::from_secs(h * 3600));
    cfg
}

fn open_store_retry(cfg: StoreConfig, keep: KeepSet) -> Arc<Store> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Store::open(cfg.clone(), keep.clone()) {
            Ok((store, _)) => return store,
            Err(err) => {
                assert!(Instant::now() < deadline, "reopen header-store failed: {err:#}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}
fn age_segment(root: &Path, group: &str, stem: &str, age: Duration) {
    let ts = SystemTime::now() - age;
    for ext in ["nxv", "nxvi"] {
        let p = root.join(group).join(format!("{stem}.{ext}"));
        let f = OpenOptions::new().write(true).open(&p).unwrap_or_else(|e| panic!("open {}: {e}", p.display()));
        f.set_modified(ts).unwrap();
    }
}

#[test]
fn config_and_example_toml_enforce_calibrated_rolling_defaults() {
    assert_eq!(DEFAULT_ROLLING_RETENTION_HOURS, 8.0);
    assert_eq!(DEFAULT_HEADER_STORE_RETENTION_HOURS, 8.0);
    assert_eq!(DEFAULT_ARTICLE_STORE_RETENTION_HOURS, 8.0);
    assert_eq!(DEFAULT_SEGMENT_HOURS, 1.0);
    assert_eq!(DEFAULT_SEGMENT_SECS, 3600);
    assert_eq!(MIN_SEGMENT_SECS, 300);
    assert_eq!(MAX_SEGMENT_SECS, 43_200);
    assert_eq!(DEFAULT_SWEEP_INTERVAL_SECS, 60);

    let def = ArticleStoreConfig::default();
    assert!(!def.enabled);
    assert_eq!(def.retention_hours, 8.0);
    assert_eq!(def.segment_hours, 1.0);
    assert_eq!(def.sweep_interval_secs, 60);
    assert_eq!(def.retention(), Some(Duration::from_secs(8 * 3600)));
    assert_eq!(def.segment_secs(), 3600);

    let example: serde_json::Value =
        toml_edit::de::from_str(include_str!("../config.example.toml")).expect("parse config.example.toml");
    assert_eq!(example["article_store"]["retention_hours"].as_f64(), Some(8.0));
    assert_eq!(example["article_store"]["segment_hours"].as_f64(), Some(1.0));
    assert_eq!(example["article_store"]["sweep_interval_secs"].as_i64(), Some(60));
    assert_eq!(example["header_store"]["retention_hours"].as_f64(), Some(8.0));
    assert_eq!(example["header_store"]["segment_hours"].as_f64(), Some(1.0));
}

#[test]
fn header_store_rolling_subday_expiry_before_utc_midnight_and_cli_stats() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("header-store");
    let keep_all = KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() };

    let t10 = chrono::DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z").unwrap().timestamp();
    let t15 = chrono::DateTime::parse_from_rfc3339("2026-12-25T15:00:00Z").unwrap().timestamp();
    {
        let (store, _) = Store::open(store_cfg(&root, Some(8), 3600), keep_all.clone()).unwrap();
        let batch_10: Vec<Vec<u8>> = (1..=6)
            .map(|n| {
                overview_line(
                    n,
                    &format!("{n:032x}"),
                    "poster-a@example.invalid",
                    "Fri, 25 Dec 2026 10:05:00 +0000",
                    &format!("<ten-{n}@example.invalid>"),
                    700_000,
                )
            })
            .collect();
        let batch_15: Vec<Vec<u8>> = (101..=106)
            .map(|n| {
                overview_line(
                    n,
                    &format!("{n:032x}"),
                    "poster-b@example.invalid",
                    "Fri, 25 Dec 2026 15:05:00 +0000",
                    &format!("<fifteen-{n}@example.invalid>"),
                    700_000,
                )
            })
            .collect();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (_, t1) =
            rt.block_on(store.record_live("srv", GROUP, batch_10, Clamp::Unknown { now: t10 }, None)).unwrap();
        t1.wait(Duration::from_secs(5)).unwrap();
        let (_, t2) =
            rt.block_on(store.record_live("srv", GROUP, batch_15, Clamp::Unknown { now: t15 }, None)).unwrap();
        t2.wait(Duration::from_secs(5)).unwrap();
        store.flush_spans(&[(t10, 3600), (t15, 3600)], Duration::from_secs(5)).unwrap();
        assert_eq!(store.bucket_segments().len(), 2);
        store.close().unwrap();
    }

    let seg10_nxv = root.join(GROUP).join("2026-12-25T1000p60m.nxv");
    let seg10_nxvi = root.join(GROUP).join("2026-12-25T1000p60m.nxvi");
    let seg15_nxv = root.join(GROUP).join("2026-12-25T1500p60m.nxv");
    assert!(seg10_nxv.exists() && seg10_nxvi.exists() && seg15_nxv.exists());

    // Simulate sweep at 19:01 UTC (same UTC day, 9h after 10:00 bucket, 4h after 15:00 bucket).
    age_segment(&root, GROUP, "2026-12-25T1000p60m", Duration::from_secs(9 * 3600));
    age_segment(&root, GROUP, "2026-12-25T1500p60m", Duration::from_secs(4 * 3600));

    let store = open_store_retry(store_cfg(&root, Some(8), 3600), keep_all);
    let report = store.retention_sweep(SystemTime::now());
    assert_eq!(report.removed, 1);
    assert!(!seg10_nxv.exists() && !seg10_nxvi.exists(), "10:00 segment must expire before UTC 00:00");
    assert!(seg15_nxv.exists(), "15:00 segment on same UTC day must remain intact");
    assert!(store.blocks(GROUP, t10, t10 + 3599).is_empty());
    assert_eq!(store.blocks(GROUP, t15, t15 + 3599).len(), 1);

    let retired = std::fs::read_to_string(root.join("_state/retention-retired")).unwrap();
    let last_col = retired.lines().next().unwrap().split('\t').next_back().unwrap();
    assert_eq!(last_col, GROUP, "5-column retention-retired must keep group last: {retired}");
    store.close().unwrap();
    drop(store);

    // Verify `atlas --header-store stats` reports sub-day segments cleanly.
    let out = Command::new(env!("CARGO_BIN_EXE_atlas"))
        .args(["--header-store", "stats", "--store"])
        .arg(&root)
        .output()
        .expect("run atlas --header-store stats");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stats failed: stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("1 sub-day, 0 day"), "unexpected stats output: {stdout}");
    assert_no_sqlite_anywhere(&root);
}

#[test]
fn header_store_subday_cross_group_linking_works_without_utc_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("header-store");
    let keep_all = KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() };

    let t10 = chrono::DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z").unwrap().timestamp();
    let t11 = t10 + 3600;
    let store = open_store_retry(store_cfg(&root, Some(8), 3600), keep_all);

    // Two groups holding parts of one obfuscated upload posted by the same poster at 10:10 & 11:05.
    let mut g1_rows = Vec::new();
    let mut g2_rows = Vec::new();
    for i in 1..=20u64 {
        g1_rows.push(overview_line(
            i,
            &format!("{i:032x}"),
            "same-poster@example.invalid",
            "Fri, 25 Dec 2026 10:10:00 +0000",
            &format!("<g1-{i}@example.invalid>"),
            700_000,
        ));
        g2_rows.push(overview_line(
            i,
            &format!("{:032x}", i + 100),
            "same-poster@example.invalid",
            "Fri, 25 Dec 2026 11:05:00 +0000",
            &format!("<g2-{i}@example.invalid>"),
            700_000,
        ));
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (_, t_a) =
        rt.block_on(store.record_live("srv", "alt.binaries.one", g1_rows, Clamp::Unknown { now: t10 }, None)).unwrap();
    t_a.wait(Duration::from_secs(5)).unwrap();
    let (_, t_b) =
        rt.block_on(store.record_live("srv", "alt.binaries.two", g2_rows, Clamp::Unknown { now: t11 }, None)).unwrap();
    t_b.wait(Duration::from_secs(5)).unwrap();
    store.flush_spans(&[(t10, 3600), (t11, 3600)], Duration::from_secs(5)).unwrap();
    store.close().unwrap();
    drop(store);

    let out = Command::new(env!("CARGO_BIN_EXE_atlas"))
        .args([
            "--header-store",
            "link",
            "--store",
            root.to_str().unwrap(),
            "--from",
            &t10.to_string(),
            "--to",
            &(t11 + 3599).to_string(),
        ])
        .output()
        .expect("run atlas --header-store link");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "link cli failed: stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("40 obfuscated articles kept"), "unexpected link output: {stdout}");
    assert!(
        stdout.contains("uploads starting in the span: 1 (1 across groups)"),
        "expected cross-group link: {stdout}"
    );
}

#[test]
fn retired_sqlite_cli_commands_are_refused_without_opening_storage() {
    let dir = tempfile::tempdir().unwrap();
    for flag in ["--reset-shards", "--compact", "--convert", "--import-main", "--replay-raw-predb"] {
        let out = Command::new(env!("CARGO_BIN_EXE_atlas"))
            .arg(flag)
            .env_clear()
            .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
            .env("ATLAS_HOME", dir.path())
            .env("ATLAS_NO_KEYRING", "1")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{flag} must be refused");
        assert_no_sqlite_anywhere(dir.path());
    }
}

#[test]
fn pg_subday_header_blocks_clean_cutover_and_registration_refusal() {
    let Some(hb_schema) = PgSchema::try_open("t_rr_hb") else {
        return;
    };

    // AT-8 (0023_subday_segments.sql): distinct seg_span values share a bucket index without colliding.
    {
        let mut conn = postgres::Client::connect(&hb_schema.url, postgres::NoTls).unwrap();
        conn.batch_execute(&format!("set search_path to \"{}\"", hb_schema.name)).unwrap();
        let line =
            b"1\tExample\tposter@example.invalid\tFri, 25 Dec 2026 12:00:00 +0000\t<subday@example.invalid>\t\t1024\t8";
        let bytes = NxvBlockBuilder::build_hot_block(&[line.as_slice()]).unwrap();
        let bucket_3600 = (20_812 * DAY + 12 * 3600) / 3600;
        let entry_3600 = entry_for_span(&bytes, 0, 0, bucket_3600 * 3600, 3600).unwrap();
        let blk_3600 = Block::new_bucket(GROUP, bucket_3600, 3600, entry_3600, &bytes).unwrap();
        assert_eq!(append_header_blocks(&mut conn, "subday-src", &[blk_3600]).unwrap(), 1);
        assert_eq!(read_page_bucket(&mut conn, "subday-src", GROUP, bucket_3600, 3600, 0, 10).unwrap().len(), 1);
        assert!(read_page_bucket(&mut conn, "subday-src", GROUP, bucket_3600, 1800, 0, 10).unwrap().is_empty());
    }
    drop(hb_schema);

    let mut schema = PgSchema::try_open("t_rr_cutover").unwrap();

    // AT-1: Bootstrap catalog identity, inject legacy PG meta('article_store') + SQLite dummy files,
    // then restart bg-indexer with [article_store] enabled and verify clean cutover.
    let home = tempfile::tempdir().unwrap();
    let gate_entered = Arc::new(AtomicBool::new(false));
    let gate_release = Arc::new(AtomicBool::new(false));
    let entered_flag = gate_entered.clone();
    let release_flag = gate_release.clone();
    let mut gated_server = Server::new(vec![]);
    Arc::get_mut(&mut gated_server).unwrap().before_connection = Some(Arc::new(move || {
        entered_flag.store(true, Ordering::Release);
        wait_until(Duration::from_secs(20), "bootstrap gate release", || release_flag.load(Ordering::Acquire));
    }));
    let gated_port = spawn_server(gated_server);

    let article_dir = home.path().join("article-store");
    let header_dir = home.path().join("header-store");
    let cfg_path = home.path().join("config.toml");
    let base_config = |port: u16, art_enabled: bool, art_dir: &Path, api_port: u16| {
        serde_json::json!({
            "usenet_servers": [{
                "host": "127.0.0.1", "port": port, "username": "fixture", "password": "secret",
                "ssl": false, "connections": 1, "priority": 1
            }],
            "group": GROUP,
            "groups": [GROUP],
            "index_mode": "dynamic",
            "batch_size": 50,
            "request_size": 20,
            "parallel_groups": 1,
            "auto_run_compact": false,
            "inferred_parts": false,
            "api_host": "127.0.0.1",
            "api_port": api_port,
            "api_key": "rolling-retention-test-key",
            "postprocess": {"enabled": false},
            "predb": {"enabled": false},
            "spots": {"enabled": false},
            "archive": {"enabled": false},
            "metrics": {"enabled": false},
            "media": {"tvmaze": {"enabled": false}, "allocine": {"enabled": false}, "details_per_minute": 0},
            "header_store": {"enabled": true, "dir": header_dir, "retention_hours": 8.0, "segment_hours": 1.0},
            "article_store": {
                "enabled": art_enabled,
                "dir": art_dir,
                "retention_hours": 8.0,
                "segment_hours": 1.0,
                "sweep_interval_secs": 60
            },
            "storage": {
                "backend": "postgres", "url": schema.url, "schema": schema.name,
                "max_connections": 4, "allow_plaintext": true
            }
        })
    };

    write_config(&cfg_path, &base_config(gated_port, false, &article_dir, free_loopback_port()));
    let mut boot = spawn_atlas(home.path(), &["--bg-indexer"], "boot.log");
    wait_until(Duration::from_secs(15), "native_catalog_identity bootstrap", || {
        gate_entered.load(Ordering::Acquire)
            && schema
                .client
                .query_one("select count(*) from native_catalog_identity where singleton", &[])
                .map(|r| r.get::<_, i64>(0) == 1)
                .unwrap_or(false)
    });
    gate_release.store(true, Ordering::Release);
    assert!(boot.stop_sigterm().success(), "bootstrap bg-indexer failed");

    // Seed legacy SQLite files on disk + legacy hex id in PostgreSQL meta('article_store').
    std::fs::create_dir_all(&article_dir).unwrap();
    let sentinel = b"LEGACY-SQLITE-SENTINEL-UNTOUCHED";
    let legacy_files = ["articles.db", "articles.db-wal", "articles.db-shm", "articles.s0.db"];
    for name in legacy_files {
        std::fs::write(article_dir.join(name), sentinel).unwrap();
    }
    schema
        .client
        .execute(
            "insert into meta (key, text_value) values ('article_store', 'deadbeef0123456789abcdef01234567')
             on conflict (key) do update set text_value = excluded.text_value",
            &[],
        )
        .unwrap();

    // Start real bg-indexer with [article_store] enabled and live NNTP posts.
    let posts: Vec<Post> =
        (1..=3).map(|n| post(n, &format!(r#""Cutover.Movie.2026.part1.rar" yEnc ({n}/3)"#), 1024, vec![])).collect();
    let server = Server::new(posts);
    let nntp_port = spawn_server(server);
    write_config(&cfg_path, &base_config(nntp_port, true, &article_dir, free_loopback_port()));

    let mut cutover = spawn_atlas(home.path(), &["--bg-indexer"], "cutover.log");
    wait_until(Duration::from_secs(20), "clean cutover + release ingest", || {
        let count: i64 = schema.client.query_one("select count(*) from releases", &[]).unwrap().get(0);
        let meta_id: Option<String> = schema
            .client
            .query_opt("select text_value from meta where key = 'article_store'", &[])
            .unwrap()
            .and_then(|r| r.get(0));
        count == 1 && meta_id.as_deref().is_some_and(|s| s.starts_with("nxv:"))
    });
    assert!(cutover.stop_sigterm().success(), "cutover bg-indexer failed");

    // Verify clean cutover invariants.
    let pg_id: String =
        schema.client.query_one("select text_value from meta where key = 'article_store'", &[]).unwrap().get(0);
    assert!(pg_id.starts_with("nxv:"), "expected nxv: id, got {pg_id}");
    let store_meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(article_dir.join("store.meta")).unwrap()).unwrap();
    assert_eq!(store_meta["format"].as_str(), Some("nxv-article-v1"));
    assert_eq!(store_meta["id"].as_str(), Some(pg_id.as_str()));
    assert_eq!(store_meta["imported"].as_str(), Some("0"));
    assert_eq!(store_meta["bucket_secs"].as_i64(), Some(3600));

    for name in legacy_files {
        assert_eq!(std::fs::read(article_dir.join(name)).unwrap(), sentinel, "{name} was modified");
    }
    let pg_segments: i64 = schema.client.query_one("select count(*) from segments", &[]).unwrap().get(0);
    assert_eq!(pg_segments, 0, "articles must live in local .nxv segments, not PG segments");

    let seg_stems: Vec<String> = std::fs::read_dir(article_dir.join("segments"))
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.strip_suffix(".nxv")).map(str::to_owned))
        .collect();
    assert!(!seg_stems.is_empty(), "expected at least one .nxv segment in article-store");
    for stem in &seg_stems {
        let (_, span) = parse_segment_name(stem).expect("valid sub-day segment filename");
        assert_eq!(span, 3600, "expected 1h sub-day segment, got {stem}");
    }

    // AT-2: Store-registration refusal on mismatched directory or disabled [article_store].
    let rel_id: i64 = schema.client.query_one("select id from releases limit 1", &[]).unwrap().get(0);
    let wrong_dir = home.path().join("wrong-article-store");
    std::fs::create_dir_all(&wrong_dir).unwrap();

    write_config(&cfg_path, &base_config(nntp_port, true, &wrong_dir, free_loopback_port()));
    let mut wrong_indexer = spawn_atlas(home.path(), &["--bg-indexer"], "refuse-wrong-dir.log");
    wait_until(Duration::from_secs(10), "mismatched store refusal", || wrong_indexer.0.try_wait().unwrap().is_some());
    assert!(!wrong_indexer.0.wait().unwrap().success(), "bg-indexer must refuse mismatched article-store dir");

    write_config(&cfg_path, &base_config(nntp_port, false, &article_dir, free_loopback_port()));
    let mut off_indexer = spawn_atlas(home.path(), &["--bg-indexer"], "refuse-disabled.log");
    wait_until(Duration::from_secs(10), "disabled article_store refusal", || {
        off_indexer.0.try_wait().unwrap().is_some()
    });
    assert!(!off_indexer.0.wait().unwrap().success(), "bg-indexer must refuse disabled article_store");

    let web_port = free_loopback_port();
    write_config(&cfg_path, &base_config(nntp_port, true, &wrong_dir, web_port));
    let _wrong_web = spawn_atlas(home.path(), &[], "refuse-web.log");
    wait_until(Duration::from_secs(10), "web listener ready", || TcpStream::connect(("127.0.0.1", web_port)).is_ok());
    let (status, _) = http_get(web_port, &format!("/api?t=get&id={rel_id}&apikey=rolling-retention-test-key"));
    assert_eq!(status, 503, "web reader must refuse mismatched article-store with 503");
}

#[test]
fn pg_cross_process_web_reader_and_indexer_writer_live_and_reaper_reclaim() {
    let Some(mut schema) = PgSchema::try_open("t_rr_e2e") else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let article_dir = home.path().join("article-store");
    let header_dir = home.path().join("header-store");
    let web_port = free_loopback_port();

    let mut initial_posts: Vec<Post> =
        (1..=3).map(|n| post(n, &format!(r#""CrossProc.Complete.Release.rar" yEnc ({n}/3)"#), 2048, vec![])).collect();
    // Incomplete release (part 1/2 only) so reaper prunes it via dead_incomplete_hours.
    initial_posts.push(post(4, r#""CrossProc.Incomplete.PruneMe.rar" yEnc (1/2)"#, 1024, vec![]));
    // Obfuscated post so header-store also writes a sub-day segment.
    initial_posts.push(Post {
        number: 5,
        subject: "a1b2c3d4e5f60718293a4b5c6d7e8f90".into(),
        message_id: "<obf-5@example.invalid>".into(),
        bytes: 4096,
        body: vec![],
        date: "Fri, 25 Dec 2026 14:00:00 +0000".into(),
        author: "obf@example.invalid".into(),
    });

    let server = Server::new(initial_posts);
    let nntp_port = spawn_server(server.clone());

    write_config(
        &home.path().join("config.toml"),
        &serde_json::json!({
            "usenet_servers": [{
                "host": "127.0.0.1", "port": nntp_port, "username": "fixture", "password": "secret",
                "ssl": false, "connections": 1, "priority": 1
            }],
            "group": GROUP,
            "groups": [GROUP],
            "index_mode": "dynamic",
            "batch_size": 50,
            "request_size": 20,
            "parallel_groups": 1,
            "auto_run_compact": false,
            "inferred_parts": false,
            "api_host": "127.0.0.1",
            "api_port": web_port,
            "api_key": "rolling-retention-e2e-key",
            "postprocess": {"enabled": false, "settle_secs": 10},
            "predb": {"enabled": false},
            "spots": {"enabled": false},
            "archive": {"enabled": false},
            "metrics": {"enabled": false},
            "media": {"tvmaze": {"enabled": false}, "allocine": {"enabled": false}, "details_per_minute": 0},
            "header_store": {"enabled": true, "dir": header_dir, "retention_hours": 8.0, "segment_hours": 1.0},
            "article_store": {
                "enabled": true, "dir": article_dir,
                "retention_hours": 8.0, "segment_hours": 1.0, "sweep_interval_secs": 10
            },
            "retention": {
                "dead_incomplete_hours": 0.0002,
                "interval_secs": 10,
                "batch_size": 100
            },
            "storage": {
                "backend": "postgres", "url": schema.url, "schema": schema.name,
                "max_connections": 6, "allow_plaintext": true
            }
        }),
    );

    // Process 1: bg-indexer writer.
    let mut indexer = spawn_atlas(home.path(), &["--bg-indexer"], "e2e-indexer.log");
    wait_until(Duration::from_secs(20), "initial releases indexed", || {
        schema.client.query_one("select count(*) from releases", &[]).map(|r| r.get::<_, i64>(0) >= 2).unwrap_or(false)
    });

    // Process 2: separate web reader process started concurrently with indexer.
    let _web = spawn_atlas(home.path(), &[], "e2e-web.log");
    wait_until(Duration::from_secs(10), "web HTTP listener ready", || {
        TcpStream::connect(("127.0.0.1", web_port)).is_ok()
    });

    let complete_id: i64 = schema
        .client
        .query_one("select id from releases where name like 'CrossProc.Complete.Release%'", &[])
        .unwrap()
        .get(0);
    let incomplete_id: i64 = schema
        .client
        .query_one("select id from releases where name like 'CrossProc.Incomplete.PruneMe%'", &[])
        .unwrap()
        .get(0);

    // Web reader sees both initial releases and serves full NZB from local .nxv article-store.
    let (nzb_status, nzb_bytes) =
        http_get(web_port, &format!("/api?t=get&id={complete_id}&apikey=rolling-retention-e2e-key"));
    assert_eq!(nzb_status, 200);
    let nzb_xml = String::from_utf8_lossy(&nzb_bytes);
    assert!(nzb_xml.contains("<nzb") && nzb_xml.matches("<segment ").count() == 3, "expected 3 segments: {nzb_xml}");

    // Wait for Tantivy word keeper to index both releases so web search finds them.
    wait_until(Duration::from_secs(15), "web search indexes CrossProc releases", || {
        let (st, body) = http_get(web_port, "/api?t=search&q=CrossProc&incomplete=1&apikey=rolling-retention-e2e-key");
        let text = String::from_utf8_lossy(&body);
        st == 200 && text.contains("CrossProc.Complete.Release") && text.contains("CrossProc.Incomplete.PruneMe")
    });

    // Append a new release into the live NNTP server while both processes stay running.
    {
        let mut posts = server.posts.lock().unwrap();
        posts.push(post(6, r#""CrossProc.SecondBatch.Live.rar" yEnc (1/1)"#, 4096, vec![]));
    }
    wait_until(Duration::from_secs(25), "web reader sees newly committed block without restart", || {
        let (st, body) = http_get(web_port, "/api?t=search&q=SecondBatch&apikey=rolling-retention-e2e-key");
        st == 200 && String::from_utf8_lossy(&body).contains("CrossProc.SecondBatch.Live")
    });
    let second_id: i64 = schema
        .client
        .query_one("select id from releases where name like 'CrossProc.SecondBatch.Live%'", &[])
        .unwrap()
        .get(0);
    let (st2, nzb2) = http_get(web_port, &format!("/api?t=get&id={second_id}&apikey=rolling-retention-e2e-key"));
    assert_eq!(st2, 200);
    assert_eq!(String::from_utf8_lossy(&nzb2).matches("<segment ").count(), 1);

    // Wait for reaper sweep (10s interval) to delete incomplete release, retract in visibility.bin,
    // and drain word_queue -> Tantivy delete.
    wait_until(Duration::from_secs(30), "reaper retracts incomplete release and updates web reader", || {
        let (get_st, _) =
            http_get(web_port, &format!("/api?t=get&id={incomplete_id}&apikey=rolling-retention-e2e-key"));
        let (search_st, search_body) =
            http_get(web_port, "/api?t=search&q=PruneMe&incomplete=1&apikey=rolling-retention-e2e-key");
        get_st == 404 && search_st == 200 && !String::from_utf8_lossy(&search_body).contains("PruneMe")
    });

    // Complete releases remain readable.
    let (still_ok, _) = http_get(web_port, &format!("/api?t=get&id={complete_id}&apikey=rolling-retention-e2e-key"));
    assert_eq!(still_ok, 200);

    // Stop indexer cleanly so open header-store slabs seal and flush to disk, then verify sub-day segment naming.
    assert!(indexer.stop_sigterm().success(), "e2e indexer failed to exit cleanly");
    let header_root: String =
        schema.client.query_one("select header_root from native_catalog_identity", &[]).unwrap().get(0);
    let header_group_dir = PathBuf::from(&header_root).join(GROUP);
    wait_until(Duration::from_secs(10), "header-store flushes sub-day segment", || {
        std::fs::read_dir(&header_group_dir).is_ok_and(|mut rd| {
            rd.any(|e| {
                e.ok()
                    .and_then(|e| e.file_name().to_str().and_then(|s| s.strip_suffix(".nxv")).map(str::to_owned))
                    .and_then(|stem| parse_segment_name(&stem))
                    .is_some_and(|(_, span)| span == 3600)
            })
        })
    });
    assert_no_sqlite_anywhere(home.path());
}

use atlas::nxv_store::{Clamp, KeepSet, Store, StoreConfig};
use std::{path::Path, process::Command};

fn fixture(root: &Path) {
    let (store, _) =
        Store::open(StoreConfig::new(root), KeepSet { live_from: i64::MIN / 2, ..Default::default() }).unwrap();
    let line = |id, subject| {
        format!("{id}\t{subject}\tPoster\tSat, 07 Nov 2026 10:00:00 +0000\t<{id}@example.test>\t\t1024\t8").into_bytes()
    };
    let rows = [
        line(1, r#""Example.mkv" yEnc (1/2)"#),
        line(2, r#""Example.mkv" yEnc (2/2)"#),
        line(3, "opaqueFixtureToken42"),
    ];
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (_, _ticket) = rt
        .block_on(store.record_live(
            "test",
            "alt.binaries.test",
            rows.to_vec(),
            Clamp::Live { now: 1_794_150_000 },
            None,
        ))
        .unwrap();
    store.close().unwrap();
}

#[test]
fn copied_headers_distinguish_named_parts_from_linker_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("headers");
    fixture(&store);
    let read = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_atlas"))
            .env("ATLAS_HOME", tmp.path().join("home"))
            .arg("--header-store")
            .args(args)
            .arg("--store")
            .arg(&store)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(read(&["stats"]).contains("rows 3;"));
    let span = read(&["link", "--from", "1794009600", "--to", "1794095999"]);
    assert!(span.contains("3 rows read") && span.contains("1 obfuscated articles kept"), "{span}");
    let day = read(&["link-day", "--day", "2026-11-07"]);
    assert!(day.contains("8 blocks, 24 rows,") && day.contains("3 obfuscated articles kept"), "{day}");
    assert!(read(&["stats"]).contains("rows 3;"));
}

#[test]
fn replay_persists_named_parts_and_archives_the_whole_block() {
    let Ok(url) = std::env::var("ATLAS_PG_TEST_URL") else { return };
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let db: String = client.query_one("select current_database()", &[]).unwrap().get(0);
    let schema = format!("atlas_replay_fixture_{}", getrandom::u64().unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("headers");
    fixture(&store);
    let replay = |dir: &str| {
        Command::new(env!("CARGO_BIN_EXE_atlas"))
            .env("ATLAS_HOME", tmp.path().join("home"))
            .env("ATLAS_REPLAY_PG_URL", &url)
            .args([
                "--save-replay",
                "--pg-database",
                &db,
                "--pg-schema",
                &schema,
                "--pg-header-source",
                "fixture",
                "--rows",
                "2",
                "--tasks",
                "1",
                "--parsers",
                "1",
                "--store",
            ])
            .arg(&store)
            .arg("--db")
            .arg(tmp.path().join(dir))
            .output()
            .unwrap()
    };
    let out = replay("first");
    assert!(out.status.success(), "{out:?}");
    let again = replay("second");
    client.batch_execute(&format!("drop schema {schema} cascade")).unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("persisted 1 releases, 1 files, 2 parts"), "{text}");
    assert!(text.contains("archived 3 headers in complete NXV blocks"), "{text}");
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stdout).contains("creating a fresh replay schema"));
}

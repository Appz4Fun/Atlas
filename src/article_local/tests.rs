use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::Duration;

use super::*;

fn row<'a>(release: i64, file: i64, id: &'a [u8], part: Option<i64>) -> NewRow<'a> {
    NewRow { release_id: release, file_id: file, message_id: id, part, bytes: 10, envelope: None }
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_writer(dir.path(), "test").unwrap();
    (dir, store)
}

#[test]
fn a_save_reports_only_the_parts_a_file_did_not_have() {
    let (_dir, store) = store();
    let first = store
        .add(
            "1",
            &[
                row(1, 7, b"<a>", Some(1)),
                row(1, 7, b"<b>", Some(1)),
                row(1, 7, b"<c>", Some(3)),
                row(1, 8, b"<d>", None),
            ],
            100,
        )
        .unwrap();
    assert_eq!(first, vec![NewParts { file_id: 7, count: 2, first: 1, last: 3 }]);
    let second = store
        .add("2", &[row(1, 7, b"<e>", Some(3)), row(1, 7, b"<f>", Some(2)), row(1, 7, b"<g>", Some(101))], 100)
        .unwrap();
    assert_eq!(second, vec![NewParts { file_id: 7, count: 1, first: 2, last: 2 }]);
    assert_eq!(store.has(&[(1, b"<a>"), (2, b"<a>"), (1, b"<zz>")]).unwrap(), vec![true, false, false]);
    assert!(
        store.add("3", &[row(1, 9, b"<a>", Some(9))], 100).is_err(),
        "an article a release has cannot be added twice"
    );
    assert_eq!(store.has(&[(1, b"<a>")]).unwrap(), vec![true]);
}

#[test]
fn a_rolled_back_save_is_taken_out_and_a_committed_one_stays() {
    let (_dir, store) = store();
    let envelope = Envelope { subject: b"s".to_vec(), nzb_timestamp: 5, ..Default::default() };
    store.add("10", &[row(1, 7, b"<kept>", Some(1))], 100).unwrap();
    store
        .add(
            "11",
            &[NewRow { envelope: Some(envelope), ..row(1, 7, b"<gone>", Some(2)) }, row(2, 9, b"<gone2>", Some(1))],
            100,
        )
        .unwrap();
    store.add("12", &[row(3, 11, b"<running>", Some(1))], 100).unwrap();
    assert!(store.has_unsettled().unwrap());
    store
        .settle(|xid| {
            Ok(match xid {
                "10" => Ended::Committed,
                "11" => Ended::RolledBack,
                _ => Ended::Running,
            })
        })
        .unwrap();
    assert_eq!(
        store.has(&[(1, b"<kept>"), (1, b"<gone>"), (2, b"<gone2>"), (3, b"<running>")]).unwrap(),
        vec![true, false, false, true]
    );
    assert!(store.envelope(1, b"<gone>").unwrap().is_none());
    assert!(store.has_unsettled().unwrap(), "a running transaction keeps waiting");
    // The part a rolled-back save claimed is new again for the save that replays it.
    assert_eq!(
        store.add("13", &[row(1, 7, b"<gone>", Some(2))], 100).unwrap(),
        vec![NewParts { file_id: 7, count: 1, first: 2, last: 2 }]
    );
    store.settle(|_| Ok(Ended::Committed)).unwrap();
    assert!(!store.has_unsettled().unwrap());
}

#[test]
fn a_store_is_bound_to_its_catalogue_and_readers_see_the_writer() {
    let (dir, store) = store();
    store.add("1", &[row(1, 7, b"<a>", Some(1)), row(1, 7, b"<b>", Some(2))], 100).unwrap();
    let reader = Store::open_reader(dir.path()).unwrap();
    assert_eq!(reader.has(&[(1, b"<a>")]).unwrap(), vec![true]);
    store.add("2", &[row(1, 7, b"<c>", Some(3))], 100).unwrap();
    assert_eq!(reader.has(&[(1, b"<c>")]).unwrap(), vec![true], "a reader sees a later commit");
    assert!(reader.add("3", &[row(1, 7, b"<d>", Some(4))], 100).is_err());
    // A second concurrent writer on the same directory is refused by writer.lock.
    assert!(Store::open_writer(dir.path(), "test").is_err());
    drop(store);
    assert!(Store::open_writer(dir.path(), "another").is_err());
    assert!(Store::open_writer(dir.path(), "test").is_ok());
}

#[test]
fn a_save_still_running_here_is_not_asked_about_unless_it_held_the_group() {
    let (_dir, store) = store();
    store.add("5", &[row(1, 7, b"<a>", Some(1))], 100).unwrap();
    store.begin("5", &[]);
    store.locked("5", "alt.binaries.held");
    assert!(!store.has_unsettled().unwrap());
    assert!(!store.has_unsettled_besides(None, Some("alt.binaries.other")).unwrap());
    let mut asked = Vec::new();
    store
        .settle_under(Some("alt.binaries.other"), |xid| {
            asked.push(xid.to_owned());
            Ok(Ended::RolledBack)
        })
        .unwrap();
    assert!(asked.is_empty());
    assert_eq!(store.has(&[(1, b"<a>")]).unwrap(), vec![true]);
    assert!(store.has_unsettled_besides(None, Some("alt.binaries.held")).unwrap());
    store
        .settle_under(Some("alt.binaries.held"), |xid| {
            asked.push(xid.to_owned());
            Ok(Ended::RolledBack)
        })
        .unwrap();
    assert_eq!(asked, vec!["5".to_string()]);
    assert_eq!(store.has(&[(1, b"<a>")]).unwrap(), vec![false]);
    store.add("6", &[row(2, 8, b"<b>", Some(1))], 100).unwrap();
    store.begin("6", &[]);
    assert!(!store.has_unsettled().unwrap());
    store.end("6");
    assert!(store.has_unsettled().unwrap());
}

#[test]
fn a_commit_confirmed_later_is_not_asked_about_and_is_marked_by_the_next_add() {
    let (_dir, store) = store();
    store.add("7", &[row(1, 7, b"<a>", Some(1))], 100).unwrap();
    store.confirm_later("7");
    assert!(!store.has_unsettled().unwrap(), "a commit seen here is not asked about");
    store.add("8", &[row(2, 8, b"<b>", Some(1))], 100).unwrap();
    let mut asked = Vec::new();
    store
        .settle(|xid| {
            asked.push(xid.to_owned());
            Ok(Ended::Committed)
        })
        .unwrap();
    assert_eq!(asked, vec!["8".to_string()]);
    assert_eq!(store.has(&[(1, b"<a>"), (2, b"<b>")]).unwrap(), vec![true, true]);
}

#[test]
fn saves_write_side_by_side_and_each_sees_its_rows_committed() {
    let (_dir, store) = store();
    std::thread::scope(|scope| {
        for writer in 0..16i64 {
            let store = &store;
            scope.spawn(move || {
                let ids: Vec<Vec<u8>> = (0..200).map(|n| format!("<w{writer}-{n}>").into_bytes()).collect();
                for round in 0..5i64 {
                    let release = 100 + writer * 10 + round;
                    let rows: Vec<NewRow<'_>> = ids[round as usize * 40..][..40]
                        .iter()
                        .enumerate()
                        .map(|(n, id)| row(release, release * 100, id, Some(n as i64)))
                        .collect();
                    let gained = store.add(&format!("x{writer}-{round}"), &rows, 100).unwrap();
                    assert_eq!(gained, vec![NewParts { file_id: release * 100, count: 40, first: 0, last: 39 }]);
                }
            });
        }
    });
    assert_eq!(store.segment_count().unwrap(), 16 * 5 * 40);
    let keys: Vec<(i64, &[u8])> = vec![(100, b"<w0-0>"), (254, b"<w15-199>"), (254, b"<w15-0>")];
    assert_eq!(store.has(&keys).unwrap(), vec![true, true, false]);
}

#[test]
fn a_save_over_several_releases_is_settled_cleanly() {
    let (_dir, store) = store();
    let releases = [1i64, 2, 3, 4];
    store.add("10", &releases.map(|r| row(r, r * 10, b"<kept>", Some(1))), 100).unwrap();
    let envelope = Envelope { subject: b"s".to_vec(), ..Default::default() };
    let gone: Vec<NewRow<'_>> = releases
        .iter()
        .map(|&r| NewRow { envelope: Some(envelope.clone()), ..row(r, r * 10, b"<gone>", Some(2)) })
        .collect();
    assert_eq!(
        store.add("11", &gone, 100).unwrap(),
        releases.iter().map(|&r| NewParts { file_id: r * 10, count: 1, first: 2, last: 2 }).collect::<Vec<_>>()
    );
    let mut asked = Vec::new();
    store
        .settle(|xid| {
            asked.push(xid.to_owned());
            Ok(if xid == "11" { Ended::RolledBack } else { Ended::Committed })
        })
        .unwrap();
    asked.sort();
    assert_eq!(asked, vec!["10".to_string(), "11".to_string()]);
    for r in releases {
        assert_eq!(store.has(&[(r, b"<kept>"), (r, b"<gone>")]).unwrap(), vec![true, false]);
        assert!(store.envelope(r, b"<gone>").unwrap().is_none());
    }
    assert!(!store.has_unsettled().unwrap());

    store.add("20", &[row(1, 10, b"<c1>", Some(3)), row(2, 20, b"<c2>", Some(3))], 100).unwrap();
    store.confirm_later("20");
    assert!(!store.has_unsettled().unwrap());
    store.add("21", &[row(1, 10, b"<c3>", Some(4))], 100).unwrap();
    let mut asked = Vec::new();
    store
        .settle(|xid| {
            asked.push(xid.to_owned());
            Ok(Ended::Committed)
        })
        .unwrap();
    assert_eq!(asked, vec!["21".to_string()]);

    store.add("30", &[row(3, 30, b"<r1>", Some(5)), row(4, 40, b"<r2>", Some(5))], 100).unwrap();
    store.begin("30", &["g".to_string()]);
    assert!(!store.has_unsettled().unwrap());
    store.settle_under(Some("g"), |_| Ok(Ended::RolledBack)).unwrap();
    store.end("30");
    assert_eq!(store.has(&[(3, b"<r1>"), (4, b"<r2>"), (3, b"<kept>")]).unwrap(), vec![false, false, true]);
}

#[test]
fn a_retraction_drops_each_release_once_committed() {
    let (_dir, store) = store();
    store
        .add(
            "1",
            &[
                row(1, 10, b"<old>", Some(1)),
                row(2, 20, b"<a>", Some(1)),
                row(3, 30, b"<b>", Some(1)),
                row(4, 40, b"<c>", Some(1)),
            ],
            100,
        )
        .unwrap();
    store.confirm("1").unwrap();
    // Rolled back: kept.
    store.retract("2", &[1, 2, 3]).unwrap();
    store.settle(|_| Ok(Ended::RolledBack)).unwrap();
    assert_eq!(store.has(&[(1, b"<old>"), (2, b"<a>"), (3, b"<b>")]).unwrap(), vec![true, true, true]);
    // Committed: gone, release 4 untouched.
    store.retract("3", &[1, 2, 3]).unwrap();
    store.settle(|_| Ok(Ended::Committed)).unwrap();
    assert_eq!(
        store.has(&[(1, b"<old>"), (2, b"<a>"), (3, b"<b>"), (4, b"<c>")]).unwrap(),
        vec![false, false, false, true]
    );
    assert!(!store.nzb_release_has_articles(2).unwrap());
    assert_eq!(store.file_part_bounds(10, 100).unwrap(), (None, None));
    assert_eq!(store.segment_count().unwrap(), 1);
    // Confirmed later: retraction takes effect immediately and later adds to the same release id stay visible.
    store.add("4", &[row(5, 50, b"<d>", Some(1)), row(6, 60, b"<e>", Some(1))], 100).unwrap();
    store.confirm("4").unwrap();
    store.retract("5", &[5, 6]).unwrap();
    store.confirm_later("5");
    store.add("6", &[row(5, 51, b"<f>", Some(1)), row(6, 61, b"<g>", Some(1))], 100).unwrap();
    store.confirm("6").unwrap();
    assert_eq!(store.has(&[(5, b"<d>"), (6, b"<e>"), (5, b"<f>")]).unwrap(), vec![false, false, true]);
}

#[test]
fn saves_of_one_release_one_after_another_each_see_the_last() {
    let (_dir, store) = store();
    let store = &store;
    std::thread::scope(|scope| {
        for t in 0..16i64 {
            scope.spawn(move || {
                for n in 0..30 {
                    let id = format!("<o{t}-{n}>").into_bytes();
                    store.add(&format!("o{t}-{n}"), &[row(17 + 8 * 8 * (t + 1), 5, &id, Some(n))], 100).unwrap();
                }
            });
        }
        for n in 0..60i64 {
            let id = format!("<mine-{n}>").into_bytes();
            let part = n / 2;
            let gained = store.add(&format!("m{n}"), &[row(17, 170, &id, Some(part))], 100).unwrap();
            let want = if n % 2 == 0 {
                vec![NewParts { file_id: 170, count: 1, first: part, last: part }]
            } else {
                Vec::new()
            };
            assert_eq!(gained, want, "save {n}");
        }
    });
}

#[test]
fn many_saves_at_once_each_see_their_rows_committed() {
    let (_dir, store) = store();
    let store = &store;
    let (threads, per, rows_each) = (48i64, 40i64, 20i64);
    std::thread::scope(|scope| {
        for t in 0..threads {
            scope.spawn(move || {
                for n in 0..per {
                    let release = 9 + (t * 3 + n % 3) * 8 % 64 + (t * 3 + n % 3) * 64;
                    let ids: Vec<Vec<u8>> = (0..rows_each).map(|k| format!("<{t}-{n}-{k}>").into_bytes()).collect();
                    let rows: Vec<NewRow<'_>> = ids
                        .iter()
                        .enumerate()
                        .map(|(k, id)| row(release, release * 100 + n, id, Some(k as i64)))
                        .collect();
                    let parts = store.add(&format!("x{t}-{n}"), &rows, 1000).unwrap();
                    assert_eq!(
                        parts,
                        vec![NewParts { file_id: release * 100 + n, count: rows_each, first: 0, last: rows_each - 1 }]
                    );
                    let keys: Vec<(i64, &[u8])> = ids.iter().map(|id| (release, id.as_slice())).collect();
                    assert!(store.has(&keys).unwrap().into_iter().all(|known| known));
                }
            });
        }
    });
    assert_eq!(store.segment_count().unwrap(), threads * per * rows_each);
    let mut asked = 0;
    store
        .settle(|_| {
            asked += 1;
            Ok(Ended::Running)
        })
        .unwrap();
    assert_eq!(asked, 48 * 40);
}

#[test]
fn at1_clean_cutover_ignores_legacy_sqlite_files_and_leaves_them_unopened() {
    let dir = tempfile::tempdir().unwrap();
    let sentinel = b"SQLITE-DUMMY-SENTINEL-DO-NOT-OPEN";
    for name in ["articles.db", "articles.db-wal", "articles.db-shm", "articles.s0.db", "articles.s1.db"] {
        std::fs::write(dir.path().join(name), sentinel).unwrap();
    }

    let store = Store::open_writer(dir.path(), "nonce:abc").unwrap();
    assert!(store.holds_nothing().unwrap());
    assert_eq!(store.segment_count().unwrap(), 0);
    let id = store.meta("id").unwrap().unwrap();
    assert!(id.starts_with("nxv:"), "expected nxv: id, got {id}");
    assert_eq!(store.meta("format").unwrap().as_deref(), Some("nxv-article-v1"));
    assert_eq!(store.meta("imported").unwrap().as_deref(), Some("0"));
    assert!(dir.path().join("store.meta").exists());

    // Legacy SQLite files are left completely untouched.
    for name in ["articles.db", "articles.db-wal", "articles.db-shm", "articles.s0.db", "articles.s1.db"] {
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), sentinel);
    }

    // If isolated PG is configured, verify full runtime cutover from legacy hex id -> nxv:...
    if let Some(schema) = crate::pg::testing::Schema::native_writer() {
        if crate::article_local::of_schema(&schema.name).is_some() {
            crate::article_local::unregister(&schema.name);
        }
        let mut owner = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        owner.batch_execute(&format!("set search_path to \"{}\"", schema.name)).unwrap();
        owner
            .execute(
                "insert into meta (key, text_value) values ('article_store', 'deadbeef0123456789abcdef01234567')
                 on conflict (key) do update set text_value = excluded.text_value",
                &[],
            )
            .unwrap();

        let cutover_dir = tempfile::tempdir().unwrap();
        std::fs::write(cutover_dir.path().join("articles.db"), sentinel).unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let cut_store =
            super::runtime::ensure_writer_with_root(&mut owner, &schema.name, &stop, Some(cutover_dir.path()))
                .unwrap()
                .unwrap();
        let pg_id = super::runtime::named(&mut owner).unwrap().unwrap();
        assert!(pg_id.starts_with("nxv:"));
        assert_eq!(pg_id, cut_store.meta("id").unwrap().unwrap());
        assert_eq!(std::fs::read(cutover_dir.path().join("articles.db")).unwrap(), sentinel);
        assert!(Store::articles_for_test(&mut owner).is_empty());
        crate::article_local::unregister(&schema.name);
    }
}

#[test]
fn at2_store_registration_refuses_mismatched_store_or_catalogue() {
    let dir = tempfile::tempdir().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let writer = Store::open_writer(dir.path(), "cat-a").unwrap();
    let id = writer.meta("id").unwrap().unwrap();
    drop(writer);

    // Wrong catalogue is refused.
    assert!(Store::open_writer(dir.path(), "cat-b").is_err());

    // Swapping in a different store directory is refused by PG registration if PG is available.
    if let Some(schema) = crate::pg::testing::Schema::native_writer() {
        if crate::article_local::of_schema(&schema.name).is_some() {
            crate::article_local::unregister(&schema.name);
        }
        let mut owner = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        owner.batch_execute(&format!("set search_path to \"{}\"", schema.name)).unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);

        let pg_dir = tempfile::tempdir().unwrap();
        let w = super::runtime::ensure_writer_with_root(&mut owner, &schema.name, &stop, Some(pg_dir.path())).unwrap();
        let registered_id = w.unwrap().meta("id").unwrap().unwrap();
        crate::article_local::unregister(&schema.name);

        // Turning article_store off refuses writer startup once registered.
        assert!(super::runtime::ensure_writer_with_root(&mut owner, &schema.name, &stop, None).is_err());

        // Swapping in another directory refuses both writer and reader without leaving it registered.
        let _ = Store::open_writer(other_dir.path(), "other").unwrap();
        assert!(
            super::runtime::ensure_writer_with_root(&mut owner, &schema.name, &stop, Some(other_dir.path())).is_err()
        );
        assert!(crate::article_local::of_schema_raw(&schema.name).is_none());
        assert!(super::runtime::ensure_reader_with_root(&mut owner, &schema.name, Some(other_dir.path())).is_err());

        // Valid nxv: reader registration succeeds against matching pg_dir.
        assert!(super::runtime::ensure_reader_with_root(&mut owner, &schema.name, Some(pg_dir.path())).is_ok());
        assert_eq!(
            crate::article_local::of_schema_raw(&schema.name).unwrap().meta("id").unwrap().as_deref(),
            Some(registered_id.as_str())
        );
        crate::article_local::unregister(&schema.name);

        // Legacy non-nxv id in PG leaves ensure_reader as a safe no-op (never opens SQLite).
        owner.execute("update meta set text_value = 'legacyhexid' where key = 'article_store'", &[]).unwrap();
        assert!(super::runtime::ensure_reader_with_root(&mut owner, &schema.name, Some(other_dir.path())).is_ok());

        let _ = id;
    }
}

#[test]
fn at3_reader_sees_subsecond_updates_and_pinned_snapshot_survives_segment_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let opts =
        StoreOptions { retention: Some(Duration::from_secs(8 * 3600)), bucket_secs: 3600, sweep_interval_secs: 0 };
    let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    let t10 = 1_766_656_800i64; // 2025-12-25T10:00:00Z
    writer.set_test_now(t10);

    writer
        .add_fresh(
            "tx1",
            &[row(1, 10, b"<m1>", Some(1)), row(1, 10, b"<m2>", Some(2)), row(2, 20, b"<m3>", Some(1))],
            100,
            &HashSet::new(),
        )
        .unwrap();
    writer.confirm("tx1").unwrap();

    let reader = Store::open_reader(dir.path()).unwrap();
    assert_eq!(reader.has(&[(1, b"<m1>"), (2, b"<m3>")]).unwrap(), vec![true, true]);

    // Rapid sub-second visibility updates (abort + retract within same mtime tick).
    writer.add("tx_abort", &[row(1, 10, b"<aborted>", Some(3))], 100).unwrap();
    assert_eq!(reader.has(&[(1, b"<aborted>")]).unwrap(), vec![true]);
    writer.settle(|xid| Ok(if xid == "tx_abort" { Ended::RolledBack } else { Ended::Committed })).unwrap();
    assert_eq!(reader.has(&[(1, b"<aborted>")]).unwrap(), vec![false]);

    writer.retract("tx_retract", &[2]).unwrap();
    writer.confirm("tx_retract").unwrap();
    assert_eq!(reader.has(&[(2, b"<m3>"), (1, b"<m1>")]).unwrap(), vec![false, true]);

    // Pin a request-scoped snapshot before writer adds a new block and expires the 10:00 segment.
    let snap = reader.snapshot().unwrap();
    let count_before = snap.nzb_file_articles(1, 10).unwrap();
    assert_eq!(count_before, 2);
    let edge_len = snap.file_edge_len(1, 10, true).unwrap().unwrap();

    // Writer adds a newer segment (15:00) and a new part to release 1, then expires 10:00 and unlinks it from disk!
    let t15 = t10 + 5 * 3600;
    writer.set_test_now(t15);
    writer.add("tx2", &[row(1, 10, b"<m4-much-longer-id>", Some(3))], 100).unwrap();
    writer.confirm("tx2").unwrap();
    let report = writer.retention_sweep(t10 + 9 * 3600 + 60);
    assert_eq!(report.expired_segments, 1);

    // Pinned snapshot MUST complete mid-request reads using pinned FDs without SIGBUS or count mismatch!
    let page = snap.nzb_page(1, 10, None, 100, usize::MAX).unwrap();
    assert_eq!(page.len() as i64, count_before);
    let edge = snap.file_edge(1, 10, true).unwrap().unwrap();
    assert_eq!(edge.message_id.len() as i64, edge_len);
    drop(snap);

    // Unpinned reader refreshes cleanly and sees only the surviving 15:00 segment.
    assert_eq!(reader.has(&[(1, b"<m1>"), (1, b"<m4-much-longer-id>")]).unwrap(), vec![false, true]);
}

#[test]
fn at4_crash_settlement_heals_torn_tails_and_settles_ops_and_retracts() {
    let dir = tempfile::tempdir().unwrap();
    let t10 = 1_766_656_800i64;
    let opts = StoreOptions { retention: None, bucket_secs: 3600, sweep_interval_secs: 0 };

    {
        let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
        store.set_test_now(t10);
        store.add("xid_commit", &[row(1, 10, b"<c1>", Some(1))], 100).unwrap();
        store.add("xid_abort", &[row(1, 10, b"<a1>", Some(2)), row(2, 20, b"<a2>", Some(1))], 100).unwrap();
        store.add("xid_run", &[row(3, 30, b"<r1>", Some(1))], 100).unwrap();
        store.add("xid_target", &[row(4, 40, b"<t1>", Some(1))], 100).unwrap();
        store.confirm("xid_target").unwrap();
        store.retract("xid_retract", &[4]).unwrap();
        // Simulate crash before settle/confirm.
    }

    // Append torn garbage tails to .nxv, .nxvi, and tx/wal.log.
    let seg_name = format::segment_name(format::bucket_key(t10, 3600));
    let nxv_path = dir.path().join("segments").join(format!("{seg_name}.nxv"));
    let nxvi_path = dir.path().join("segments").join(format!("{seg_name}.nxvi"));
    let wal_path = dir.path().join("tx").join("wal.log");
    OpenOptions::new().append(true).open(&nxv_path).unwrap().write_all(b"TORN_NXV_TAIL").unwrap();
    OpenOptions::new().append(true).open(&nxvi_path).unwrap().write_all(b"TORN_NXVI").unwrap();
    OpenOptions::new().append(true).open(&wal_path).unwrap().write_all(&[3, 99, 0, 0, 0, 1, 2]).unwrap();

    // Reopen recovers intact blocks, heals torn tails, and settles every pending op and retraction.
    let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    assert!(store.has_unsettled().unwrap());
    store
        .settle(|xid| {
            Ok(match xid {
                "xid_commit" | "xid_retract" => Ended::Committed,
                "xid_abort" => Ended::RolledBack,
                "xid_run" => Ended::Running,
                other => panic!("unexpected unsettled xid: {other}"),
            })
        })
        .unwrap();

    assert_eq!(
        store.has(&[(1, b"<c1>"), (1, b"<a1>"), (2, b"<a2>"), (3, b"<r1>"), (4, b"<t1>")]).unwrap(),
        vec![true, false, false, true, false]
    );
    assert!(store.get(1, b"<a1>").unwrap().is_none());
    assert_eq!(store.file_counts(&[(1, 10, 100), (2, 20, 100), (4, 40, 100)]).unwrap(), vec![1, 0, 0]);
    assert_eq!(store.file_numbers(20).unwrap(), None);
    assert_eq!(store.segment_count().unwrap(), 2);
    assert!(store.has_unsettled().unwrap(), "xid_run still waiting");

    // Verify rolled-back PendingRetract preserves the release across crash recovery.
    drop(store);
    {
        let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
        store.set_test_now(t10);
        store.retract("xid_retract_abort", &[1]).unwrap();
    }
    let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    store
        .settle(|xid| {
            Ok(match xid {
                "xid_retract_abort" => Ended::RolledBack,
                "xid_run" => Ended::Committed,
                _ => Ended::Running,
            })
        })
        .unwrap();
    assert_eq!(store.has(&[(1, b"<c1>"), (3, b"<r1>")]).unwrap(), vec![true, true]);
    assert!(!store.has_unsettled().unwrap());

    // Verify intact .nxv block roll-forward when .nxvi was truncated/lost before crash.
    drop(store);
    {
        let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
        store.set_test_now(t10);
        store.add("xid_roll", &[row(5, 50, b"<rolled-fwd>", Some(1))], 100).unwrap();
        store.confirm("xid_roll").unwrap();
    }
    let old_nxvi_len = std::fs::metadata(&nxvi_path).unwrap().len();
    assert!(old_nxvi_len >= 64);
    OpenOptions::new().write(true).open(&nxvi_path).unwrap().set_len(old_nxvi_len - 64).unwrap();
    let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    assert_eq!(store.has(&[(5, b"<rolled-fwd>")]).unwrap(), vec![true]);
    assert_eq!(std::fs::metadata(&nxvi_path).unwrap().len(), old_nxvi_len);
}

#[test]
fn at5_query_parity_across_multiple_blocks_and_segments() {
    let (_dir, store) = store();
    let t10 = 1_766_656_800i64;
    let t11 = t10 + 3600;
    let env = Envelope {
        subject: b"hello world".to_vec(),
        poster: b"poster@example.invalid".to_vec(),
        posted_date: b"2026-12-25".to_vec(),
        nzb_timestamp: 42,
        expected: Some(5),
        subject_file_index: Some(1),
        subject_file_total: Some(2),
    };

    // Block 1 (at 10:00): negative part, None part, part 5, and an envelope.
    store.set_test_now(t10);
    store
        .add(
            "b1",
            &[
                NewRow { release_id: 1, file_id: 10, message_id: b"<neg>", part: Some(-2), bytes: 100, envelope: None },
                NewRow {
                    release_id: 1,
                    file_id: 10,
                    message_id: b"<n-b>",
                    part: None,
                    bytes: 200,
                    envelope: Some(env),
                },
                NewRow { release_id: 1, file_id: 10, message_id: b"<p5-a>", part: Some(5), bytes: 300, envelope: None },
            ],
            100,
        )
        .unwrap();
    store.confirm("b1").unwrap();

    // Block 2 (at 11:00, different segment): part 0 (interleaves with None under coalesce(part, 0)),
    // duplicate part 5 across blocks, and bytes=200 tie-breaker.
    store.set_test_now(t11);
    store
        .add(
            "b2",
            &[
                NewRow { release_id: 1, file_id: 10, message_id: b"<z-a>", part: Some(0), bytes: 200, envelope: None },
                NewRow { release_id: 1, file_id: 10, message_id: b"<p5-b>", part: Some(5), bytes: 300, envelope: None },
                NewRow { release_id: 1, file_id: 10, message_id: b"<p8>", part: Some(8), bytes: 400, envelope: None },
            ],
            100,
        )
        .unwrap();
    store.confirm("b2").unwrap();

    // `file_edge` uses `coalesce(part, 0), message_id`.
    // First: Some(-2) < None/0.
    assert_eq!(store.file_edge(1, 10, false).unwrap().unwrap().message_id, b"<neg>");
    assert_eq!(store.file_edge_len(1, 10, false).unwrap(), Some(5));
    // Last: Some(8) is largest.
    assert_eq!(store.file_edge(1, 10, true).unwrap().unwrap().message_id, b"<p8>");

    // Also test a file with ONLY None and Some(0) across two blocks: `<n-b>` (None->0) vs `<z-a>` (0->0).
    store
        .add(
            "b3",
            &[NewRow { release_id: 2, file_id: 20, message_id: b"<m-b>", part: None, bytes: 10, envelope: None }],
            100,
        )
        .unwrap();
    store
        .add(
            "b4",
            &[NewRow { release_id: 2, file_id: 20, message_id: b"<m-a>", part: Some(0), bytes: 10, envelope: None }],
            100,
        )
        .unwrap();
    store.confirm("b3").unwrap();
    store.confirm("b4").unwrap();
    assert_eq!(store.file_edge(2, 20, false).unwrap().unwrap().message_id, b"<m-a>");
    assert_eq!(store.file_edge(2, 20, true).unwrap().unwrap().message_id, b"<m-b>");

    // `common_bytes` with `except = Some(8)`: 200 (count 2) ties with 300 (count 2), prefers larger 300.
    // Note `part = None` (`<n-b>`, bytes 200) IS included when `except = Some(8)`.
    assert_eq!(store.common_bytes(10, Some(8)).unwrap(), Some(300));
    assert_eq!(store.common_bytes(10, Some(5)).unwrap(), Some(200));

    // `file_numbers` across blocks: min=100, max=400, dup_parts=2 ({None, 0} coalesce to 0 with count=2, and part=5 with count=2).
    assert_eq!(store.file_numbers(10).unwrap(), Some((Some(100), Some(400), 2)));

    // `file_range_counts` unions distinct parts across blocks (excludes None and negative if range is 0..=10).
    assert_eq!(store.file_range_counts(10, &[(0, 5), (5, 8), (0, 10)]).unwrap(), vec![2, 2, 3]);

    // `nzb_envelope_range` returns Some(vec![]) past end, and None when absent.
    assert_eq!(store.nzb_envelope_range(1, b"<n-b>", true, 6, 10).unwrap(), Some(b"world".to_vec()));
    assert_eq!(store.nzb_envelope_range(1, b"<n-b>", true, 100, 10).unwrap(), Some(Vec::new()));
    assert_eq!(store.nzb_envelope_range(1, b"<missing>", true, 0, 10).unwrap(), None);

    // Multi-block ordered pagination (`nzb_page`, `proof_page`, `release_ids`, `file_part_ids`, `file_ends`).
    let mut nzb_mids = Vec::new();
    let mut after: Option<(Option<i64>, Vec<u8>)> = None;
    loop {
        let p = store.nzb_page(1, 10, after.as_ref().map(|(pa, id)| (*pa, id.as_slice())), 2, usize::MAX).unwrap();
        let Some(last) = p.last() else { break };
        after = Some((last.part, last.message_id.clone()));
        nzb_mids.extend(p.into_iter().map(|s| s.message_id));
    }
    assert_eq!(
        nzb_mids,
        vec![
            b"<n-b>".to_vec(),
            b"<neg>".to_vec(),
            b"<z-a>".to_vec(),
            b"<p5-a>".to_vec(),
            b"<p5-b>".to_vec(),
            b"<p8>".to_vec(),
        ]
    );

    let ends_asc = store.file_ends(10, false, 3, 1000).unwrap().unwrap();
    assert_eq!(
        ends_asc.iter().map(|s| s.message_id.as_slice()).collect::<Vec<_>>(),
        vec![&b"<n-b>"[..], b"<neg>", b"<z-a>"]
    );
    let ends_desc = store.file_ends(10, true, 2, 1000).unwrap().unwrap();
    assert_eq!(ends_desc.iter().map(|s| s.message_id.as_slice()).collect::<Vec<_>>(), vec![&b"<p5-b>"[..], b"<p8>"]);

    assert_eq!(
        store.file_part_ids(1, 10, 0, 10, Some((0, None)), 10).unwrap(),
        vec![(5, b"<p5-a>".to_vec()), (5, b"<p5-b>".to_vec()), (8, b"<p8>".to_vec())]
    );
    assert_eq!(
        store.file_part_copies_capped(10, 0, 10, 1).unwrap(),
        vec![(0, b"<z-a>".to_vec()), (5, b"<p5-a>".to_vec()), (8, b"<p8>".to_vec())]
    );
    assert_eq!(store.files_bytes(&[10, 20, 999]).unwrap(), vec![1500, 20, 0]);
    assert_eq!(store.first_message_id(10, 1, 100).unwrap(), Some((5, Some(b"<n-b>".to_vec()))));
    assert_eq!(store.file_parts_page(10, None, 100, 10).unwrap(), vec![0, 5, 8]);
    assert_eq!(
        store.release_ids(1, Some(b"<p5-a>"), 2, usize::MAX).unwrap(),
        vec![b"<p5-b>".to_vec(), b"<p8>".to_vec()]
    );
}

#[test]
fn at6_rolling_subday_expiry_drops_old_segments_before_utc_midnight() {
    let dir = tempfile::tempdir().unwrap();
    let opts =
        StoreOptions { retention: Some(Duration::from_secs(8 * 3600)), bucket_secs: 3600, sweep_interval_secs: 0 };
    let store = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();

    // 2026-12-25T10:00:00Z and 2026-12-25T15:00:00Z (same UTC day).
    let t10 = chrono::DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z").unwrap().timestamp();
    let t15 = chrono::DateTime::parse_from_rfc3339("2026-12-25T15:00:00Z").unwrap().timestamp();
    let t19_01 = chrono::DateTime::parse_from_rfc3339("2026-12-25T19:01:00Z").unwrap().timestamp();

    store.set_test_now(t10);
    store.add("s10", &[row(101, 1010, b"<ten>", Some(1))], 100).unwrap();
    store.confirm("s10").unwrap();

    store.set_test_now(t15);
    store.add("s15", &[row(102, 1020, b"<fifteen>", Some(1))], 100).unwrap();
    store.confirm("s15").unwrap();

    let seg10_nxv = dir.path().join("segments").join("2026-12-25T1000p60m.nxv");
    let seg10_nxvi = dir.path().join("segments").join("2026-12-25T1000p60m.nxvi");
    let seg15_nxv = dir.path().join("segments").join("2026-12-25T1500p60m.nxv");
    assert!(seg10_nxv.exists() && seg10_nxvi.exists() && seg15_nxv.exists());

    // Sweep at 19:01 UTC (still before 00:00 UTC next day!): 10:00 bucket ended at 11:00 -> +8h = 19:00 <= 19:01.
    let report = store.retention_sweep(t19_01);
    assert_eq!(report.expired_segments, 1);
    assert!(!seg10_nxv.exists() && !seg10_nxvi.exists());
    assert!(seg15_nxv.exists());

    assert_eq!(store.has(&[(101, b"<ten>"), (102, b"<fifteen>")]).unwrap(), vec![false, true]);
    assert_eq!(store.segment_count().unwrap(), 1);
    assert_eq!(store.segment_keys(), vec![format::bucket_key(t15, 3600)]);
}

#[test]
fn probe1_retracted_release_resurrection_after_retention_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let opts =
        StoreOptions { retention: Some(Duration::from_secs(8 * 3600)), bucket_secs: 3600, sweep_interval_secs: 0 };
    let t10 = (chrono::Utc::now().timestamp().div_euclid(3600) + 24) * 3600;
    let t15 = t10 + 5 * 3600;
    let t19_01 = t10 + 9 * 3600 + 60;

    let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    writer.set_test_now(t10);
    writer.add("tx_100", &[row(100, 1000, b"<old>", Some(1))], 100).unwrap();
    writer.confirm("tx_100").unwrap();

    writer.set_test_now(t15);
    writer.add("tx_200", &[row(200, 2000, b"<retracted>", Some(1))], 100).unwrap();
    writer.confirm("tx_200").unwrap();

    writer.retract("tx_del", &[200]).unwrap();
    writer.confirm("tx_del").unwrap();
    assert_eq!(writer.has(&[(200, b"<retracted>")]).unwrap(), vec![false]);

    // Expiring 10:00 leaves 15:00 on disk; retraction of 200 must stay published.
    let report = writer.retention_sweep(t19_01);
    assert_eq!(report.expired_segments, 1);

    let reader = Store::open_reader(dir.path()).unwrap();
    assert_eq!(reader.has(&[(200, b"<retracted>")]).unwrap(), vec![false]);
    drop(reader);
    drop(writer);

    // Reopening writer must also preserve the retraction for surviving segment 15:00.
    let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    assert_eq!(writer.has(&[(200, b"<retracted>")]).unwrap(), vec![false]);

    // Once 15:00 itself expires, a new save for 200 (if ever reused) is active.
    let report2 = writer.retention_sweep(t15 + 9 * 3600 + 60);
    assert_eq!(report2.expired_segments, 1);
    writer.set_test_now(t15 + 10 * 3600);
    writer.add("tx_reuse", &[row(200, 2001, b"<fresh-200>", Some(1))], 100).unwrap();
    writer.confirm("tx_reuse").unwrap();
    assert_eq!(writer.has(&[(200, b"<fresh-200>")]).unwrap(), vec![true]);
}

#[test]
fn probe2_next_op_id_reset_after_expiry_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let opts =
        StoreOptions { retention: Some(Duration::from_secs(8 * 3600)), bucket_secs: 3600, sweep_interval_secs: 0 };
    let t10 = chrono::DateTime::parse_from_rfc3339("2026-12-25T10:00:00Z").unwrap().timestamp();
    let t19_01 = t10 + 9 * 3600 + 60;

    {
        let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
        writer.set_test_now(t10);
        writer.add("tx1", &[row(10, 100, b"<old>", Some(1))], 100).unwrap();
        writer.confirm("tx1").unwrap();
        writer.retract("tx_ret", &[10]).unwrap();
        let report = writer.retention_sweep(t19_01);
        assert_eq!(report.expired_segments, 1);
    }

    let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    writer.set_test_now(t19_01 + 60);
    writer.add("tx_new", &[row(10, 101, b"<new-after-restart>", Some(1))], 100).unwrap();
    writer.confirm("tx_new").unwrap();
    writer
        .settle(|xid| {
            assert_eq!(xid, "tx_ret");
            Ok(Ended::Committed)
        })
        .unwrap();
    assert_eq!(writer.has(&[(10, b"<new-after-restart>")]).unwrap(), vec![true]);
}

#[test]
fn probe3_concurrent_reader_vs_retention_sweep_enoent_race() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions { retention: Some(Duration::from_secs(600)), bucket_secs: 300, sweep_interval_secs: 0 };
    let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    let base = 1_766_656_800i64;
    writer.set_test_now(base);
    writer.add("init", &[row(1, 10, b"<init>", Some(1))], 100).unwrap();
    writer.confirm("init").unwrap();

    let reader = Store::open_reader(dir.path()).unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    let errors = std::sync::Mutex::new(Vec::<String>::new());

    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 1..=200i64 {
                let ts = base + i * 300;
                writer.set_test_now(ts);
                let xid = format!("w{i}");
                let mid = format!("<m{i}>").into_bytes();
                writer.add(&xid, &[row(100 + i, 1000 + i, &mid, Some(1))], 100).unwrap();
                writer.confirm(&xid).unwrap();
                let _ = writer.retention_sweep(ts + 3600);
            }
            done.store(true, std::sync::atomic::Ordering::Release);
        });

        scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                if let Err(e) = reader.has(&[(1, b"<init>"), (200, b"<m100>")]) {
                    errors.lock().unwrap().push(format!("has error: {e:#}"));
                    break;
                }
                match reader.snapshot() {
                    Ok(snap) => {
                        let _ = snap.segment_count();
                    }
                    Err(e) => {
                        errors.lock().unwrap().push(format!("snapshot error: {e:#}"));
                        break;
                    }
                }
            }
        });
    });

    let errs = errors.into_inner().unwrap();
    assert!(errs.is_empty(), "Concurrent reader failed: {errs:?}");
}

#[test]
fn reader_incremental_refresh_and_visibility_update_share_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let opts =
        StoreOptions { retention: Some(Duration::from_secs(8 * 3600)), bucket_secs: 3600, sweep_interval_secs: 0 };
    let writer = Store::open_writer_with_options(dir.path(), "test", opts).unwrap();
    let t10 = 1_766_656_800i64;
    let t11 = t10 + 3600;
    let k10 = format::bucket_key(t10, 3600);
    let k11 = format::bucket_key(t11, 3600);

    writer.set_test_now(t10);
    writer.add("s10", &[row(1, 10, b"<t10-a>", Some(1)), row(1, 10, b"<t10-b>", Some(2))], 100).unwrap();
    writer.confirm("s10").unwrap();

    // Seed 10 blocks in t11 so appending 1 block does not trigger a merge with the base chunk.
    writer.set_test_now(t11);
    for i in 0..10i64 {
        let mid = format!("<t11-base-{i}>").into_bytes();
        writer.add(&format!("b{i}"), &[row(2, 20, &mid, Some(i + 1))], 100).unwrap();
        writer.confirm(&format!("b{i}")).unwrap();
    }

    let reader = Store::open_reader(dir.path()).unwrap();
    assert_eq!(reader.segment_count().unwrap(), 12);
    let (t10_seg_before, t10_chunk0_before) = reader.reader_segment_ptrs(k10).unwrap();
    let (t11_seg_before, t11_chunk0_before) = reader.reader_segment_ptrs(k11).unwrap();
    assert!(t10_chunk0_before.is_some() && t11_chunk0_before.is_some());

    // Append 1 small block to t11: t10 segment Arc and t11's base chunk Arc remain shared.
    writer.add("tail1", &[row(2, 20, b"<t11-tail-1>", Some(11))], 100).unwrap();
    writer.confirm("tail1").unwrap();
    assert_eq!(reader.has(&[(2, b"<t11-tail-1>"), (1, b"<t10-a>")]).unwrap(), vec![true, true]);

    let (t10_seg_after_tail, t10_chunk0_after_tail) = reader.reader_segment_ptrs(k10).unwrap();
    let (t11_seg_after_tail, t11_chunk0_after_tail) = reader.reader_segment_ptrs(k11).unwrap();
    assert_eq!(t10_seg_before, t10_seg_after_tail, "unchanged segment should share Arc<ReaderSegment>");
    assert_eq!(t10_chunk0_before, t10_chunk0_after_tail);
    assert_ne!(t11_seg_before, t11_seg_after_tail, "appended segment produces new ReaderSegment");
    assert_eq!(t11_chunk0_before, t11_chunk0_after_tail, "appended segment must share base Arc<IndexChunk>");

    // Append an unsettled block to t11 and observe it in the reader before pure visibility updates.
    writer.add("ab1", &[row(3, 30, b"<aborted>", Some(1))], 100).unwrap();
    assert_eq!(reader.has(&[(3, b"<aborted>")]).unwrap(), vec![true]);
    let (t10_seg_mid, t10_chunk0_mid) = reader.reader_segment_ptrs(k10).unwrap();
    let (t11_seg_mid, t11_chunk0_mid) = reader.reader_segment_ptrs(k11).unwrap();
    assert_eq!(t10_seg_after_tail, t10_seg_mid);
    assert_eq!(t11_chunk0_before, t11_chunk0_mid);

    // Settle as rolled back and retract release 1 (pure tx/visibility.bin updates, no segment file writes).
    writer.settle(|xid| Ok(if xid == "ab1" { Ended::RolledBack } else { Ended::Committed })).unwrap();
    writer.retract("ret1", &[1]).unwrap();
    writer.confirm("ret1").unwrap();

    assert_eq!(
        reader.has(&[(1, b"<t10-a>"), (2, b"<t11-tail-1>"), (3, b"<aborted>")]).unwrap(),
        vec![false, true, false]
    );
    assert!(reader.get(1, b"<t10-b>").unwrap().is_none());
    assert_eq!(reader.nzb_file_articles(1, 10).unwrap(), 0);
    assert_eq!(reader.segment_count().unwrap(), 11);
    assert!(!reader.holds_nothing().unwrap());

    let (t10_seg_after_vis, t10_chunk0_after_vis) = reader.reader_segment_ptrs(k10).unwrap();
    let (t11_seg_after_vis, t11_chunk0_after_vis) = reader.reader_segment_ptrs(k11).unwrap();
    assert_eq!(t10_seg_mid, t10_seg_after_vis, "visibility change must reuse t10 Arc<ReaderSegment>");
    assert_eq!(t10_chunk0_mid, t10_chunk0_after_vis);
    assert_eq!(t11_seg_mid, t11_seg_after_vis, "visibility change must reuse t11 Arc<ReaderSegment>");
    assert_eq!(t11_chunk0_mid, t11_chunk0_after_vis);

    writer.retract("ret2", &[2]).unwrap();
    writer.confirm("ret2").unwrap();
    assert!(reader.holds_nothing().unwrap());
    assert_eq!(reader.segment_count().unwrap(), 0);
}

#[test]
fn segment_index_geometric_compaction_bounds_chunks_and_preserves_queries() {
    let dir = tempfile::tempdir().unwrap();
    let writer = Store::open_writer(dir.path(), "test").unwrap();
    let t10 = 1_766_656_800i64;
    let k10 = format::bucket_key(t10, 3600);
    writer.set_test_now(t10);

    for i in 0..250i64 {
        let rel = 1 + (i % 25);
        let file = 100 + (i % 10);
        let mid = format!("<geo-{i}>").into_bytes();
        writer.add(&format!("g{i}"), &[row(rel, file, &mid, Some(i))], 1000).unwrap();
        writer.confirm(&format!("g{i}")).unwrap();
    }

    let reader = Store::open_reader(dir.path()).unwrap();
    for (label, store) in [("writer", &writer), ("reader", &reader)] {
        let counts = store.segment_chunk_counts();
        assert_eq!(counts.len(), 1, "{label} should have 1 segment");
        assert!(counts[0].1 >= 1 && counts[0].1 <= 14, "{label} chunk count {} out of bounds", counts[0].1);
        assert_eq!(store.segment_count().unwrap(), 250, "{label} segment_count");
        assert_eq!(
            store.has(&[(1, b"<geo-0>"), (25, b"<geo-249>"), (1, b"<geo-1>")]).unwrap(),
            vec![true, true, false]
        );
        assert_eq!(store.file_counts(&[(1, 100, 100), (2, 101, 100)]).unwrap(), vec![25, 25]);
        let page = store.nzb_page(1, 100, None, 100, usize::MAX).unwrap();
        assert_eq!(page.len(), 5);
        assert_eq!(
            page.iter().map(|s| s.part).collect::<Vec<_>>(),
            vec![Some(0), Some(50), Some(100), Some(150), Some(200)]
        );

        let (rel_targets, _, _) = store.snapshot_release_targets(&HashSet::from([1])).unwrap();
        let seqs: Vec<(format::SegmentKey, u32)> = rel_targets[&1].iter().map(|t| (t.file.key, t.entry.seq)).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{label} release targets not sorted: {seqs:?}");
        assert_eq!(seqs.len(), 10);

        let (file_targets, _, _) = store.snapshot_file_targets(&[100]).unwrap();
        let fseqs: Vec<(format::SegmentKey, u32)> =
            file_targets[&100].iter().map(|t| (t.file.key, t.entry.seq)).collect();
        assert!(fseqs.windows(2).all(|w| w[0] < w[1]), "{label} file targets not sorted: {fseqs:?}");
        assert_eq!(fseqs.len(), 25);
    }

    // Also append incrementally to the open reader so geometric compaction runs on reader side too.
    for i in 250..275i64 {
        let rel = 1 + (i % 25);
        let file = 100 + (i % 10);
        let mid = format!("<geo-{i}>").into_bytes();
        writer.add(&format!("g{i}"), &[row(rel, file, &mid, Some(i))], 1000).unwrap();
        writer.confirm(&format!("g{i}")).unwrap();
        assert_eq!(reader.has(&[(rel, mid.as_slice())]).unwrap(), vec![true]);
    }
    let reader_counts = reader.segment_chunk_counts();
    assert_eq!(reader_counts[0].0, k10);
    assert!(reader_counts[0].1 <= 14, "reader chunk count {} exceeded 14", reader_counts[0].1);
    assert_eq!(reader.segment_count().unwrap(), 275);
}

#[test]
fn imported_messages_are_unique_per_release_even_after_reopening() {
    let (dir, writer) = store();
    let rows = [row(1, 7, b"<a>", Some(1)), row(1, 7, b"<a>", Some(1)), row(2, 8, b"<a>", Some(1))];
    assert_eq!(writer.import(&[]).unwrap(), 0);
    assert_eq!(writer.import(&rows).unwrap(), 2);
    drop(writer);
    let writer = Store::open_writer(dir.path(), "test").unwrap();
    assert_eq!(writer.import(&rows).unwrap(), 0);
    let reader = Store::open_reader(dir.path()).unwrap();
    assert!(reader.import(&rows).is_err());
    assert_eq!(reader.has(&[(1, b"<a>"), (2, b"<a>"), (3, b"<a>")]).unwrap(), [true, true, false]);
}

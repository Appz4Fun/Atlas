//! Native linker phase driver. Every database operation uses the background
//! owner's existing session; no auxiliary pool or unfenced writer is created.
use super::linker_stage::Budget;
use crate::indexer::{Db, on_native_db, on_native_db_sync};
use crate::nxv_store::{Store, store::LinkerRetentionPin};
use anyhow::{Context, Result, bail};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

static ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}
struct Guard(Arc<Store>);
impl Drop for Guard {
    fn drop(&mut self) {
        // Clear the closure too: it owns a Db clone and must not retain the
        // advisory-lock session after the background owner stops.
        // Replace atomically, with no age-retention fallback window during a
        // database outage. This callback holds no Db or ownership session.
        self.0.set_linker_coverage(Some(Arc::new(|_, _, _, _, _| Ok(false))));
        ACTIVE.store(false, Ordering::Release);
    }
}

#[cfg(test)]
async fn step(
    db: &Db,
    store: &Arc<Store>,
    epoch: i64,
    budget: Budget,
    cache: &mut super::linker_source::Cache,
) -> Result<bool> {
    advance(db, store, epoch, budget, budget, cache).await
}

/// One bounded reducer step. Input rows, merge heads and metadata effects
/// advance durable indexed cursors; no transaction owns a whole epoch/upload.
async fn advance(
    db: &Db,
    store: &Arc<Store>,
    epoch: i64,
    budget: Budget,
    scan: Budget,
    cache: &mut super::linker_source::Cache,
) -> Result<bool> {
    let phase = on_native_db(db, move |c| {
        Ok(c.query_one("select phase from linker_epochs where id=$1", &[&epoch])?.get::<_, String>(0))
    })
    .await?;
    match phase.as_str() {
        "stage" => {
            if super::linker_source::step(db, store, epoch, budget, scan, cache).await.context("native linker stage")? {
                on_native_db(db, move |c| super::linker_epoch::scope_step(c, epoch, budget.rows)).await?;
            }
        }
        "select" => {
            on_native_db(db, move |c| super::linker_select::select_step(c, epoch, budget.rows).map(|_| ())).await?
        }
        "files" => {
            on_native_db(db, move |c| {
                if !super::linker_plan::prepare_step(c, epoch, budget.rows)? {
                    return Ok(());
                }
                super::linker_files::infer_step(c, epoch, budget.rows).map(|_| ())
            })
            .await?
        }
        "chain" => {
            on_native_db(db, move |c| super::linker::plan_files(c, epoch, budget.rows)).await?;
        }
        "plan" => {
            on_native_db(db, move |c| super::linker_output::step(c, epoch, budget.rows)).await?;
        }
        "emit" => {
            super::linker_emit::emit_page(db, epoch, budget).await?;
        }
        "ack" => on_native_db(db, move |c| super::linker_plan::ack_step(c, epoch, budget.rows).map(|_| ())).await?,
        "done" => return Ok(true),
        _ => bail!("unknown native linker phase"),
    }
    Ok(false)
}

async fn pause(stopping: &impl Fn() -> bool) {
    for _ in 0..60 {
        if stopping() {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn record_failure(db: &Db, error: &anyhow::Error) {
    if !super::outage::is_attempt_ended(error) {
        db.fail_native(super::outage::classify(error));
    }
}

/// Never render arbitrary causes: driver messages/paths can contain private
/// values. Keep typed metadata, closed labels, or an opaque SHA-256 fingerprint.
pub(crate) fn failure_diagnostic(error: &anyhow::Error) -> String {
    let mut labels = Vec::new();
    for cause in error.chain().take(9) {
        if labels.len() == 8 {
            labels.push("truncated".into());
            break;
        }
        let label = if let Some(pg) = cause.downcast_ref::<postgres::Error>() {
            let message = pg.to_string();
            if let Some(code) = pg.code() {
                format!("postgres:{}", code.code())
            } else if let Some(index) =
                message.strip_prefix("error serializing parameter ").and_then(|value| value.parse::<usize>().ok())
            {
                format!("postgres_parameter:{index}")
            } else if let Some(index) =
                message.strip_prefix("error deserializing column ").and_then(|value| value.parse::<usize>().ok())
            {
                format!("postgres_column:{index}")
            } else if pg.is_closed() {
                "postgres_closed".into()
            } else {
                "postgres".into()
            }
        } else if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            format!("io:{:?}", io.kind())
        } else if cause.is::<super::outage::AttemptEnded>() {
            "attempt_ended".into()
        } else if cause.is::<super::outage::SessionUnavailable>() {
            "session_unavailable".into()
        } else if cause.is::<super::outage::ReadExpired>() {
            "read_expired".into()
        } else {
            let message = cause.to_string();
            let known = match message.as_str() {
                "native startup assets" => "startup_assets",
                "native startup runner" => "startup_runner",
                "native startup overview repair" => "startup_overview",
                "native startup inferred repair" => "startup_inferred",
                "native startup spotnet" => "startup_spotnet",
                "native startup predb" => "startup_predb",
                "native startup details" => "startup_details",
                "native startup media counts" => "startup_media_counts",
                "native media counts tick" => "media_counts_tick",
                "native catalog header root changed" => "catalog_header_root_changed",
                "worker assets require a standard thread"
                | "native workers must start on a standard thread"
                | "native media count requires a standard lane" => "standard_lane_required",
                "retained manifest file digest mismatch" => "asset_manifest_digest",
                "retained asset root identity changed" => "asset_root_identity",
                "native worker panicked" | "native Stage coordinator panicked" => "stage_panicked",
                "native linker stage" => "stage",
                "native source disappeared before durable staging completed" => "source_missing",
                "native source generation changed before staging completed" => "source_generation_changed",
                "native source prefix shrank before staging completed" => "source_prefix_shrank",
                "native source manifest entry missing" => "manifest_entry_missing",
                "native source manifest sequence changed" => "manifest_sequence_changed",
                "reading native linker source block" | "reading verified native source block" => "block_decode",
                "native linker source block checksum failed" => "block_checksum",
                "opening native linker source cursor at durable offset" => "source_cursor_open",
                "native linker source row count changed" => "source_row_count_changed",
                "native linker source exceeds manifest row count" | "native source cursor exceeds manifest rows" => {
                    "source_rows_exceeded"
                }
                "native linker source ended before manifest row count" => "source_ended_early",
                "native completed source cursor differs from manifest rows" => "source_complete_count",
                "block outside snapshot" | "block is outside native linker snapshot" => "snapshot_block_outside",
                "snapshot manifest mismatch" => "snapshot_manifest_mismatch",
                "snapshot arena identity changed" | "segment was recreated before snapshot capture" => {
                    "snapshot_identity_changed"
                }
                "snapshot block truncated" => "snapshot_block_truncated",
                "native mutation requires READ COMMITTED isolation" => "mutation_isolation",
                _ => "",
            };
            if known.is_empty() {
                use sha2::Digest;
                format!("unknown_sha256:{:x}", sha2::Sha256::digest(message.as_bytes()))
            } else {
                known.into()
            }
        };
        labels.push(label);
    }
    labels.join(" <- ")
}

pub(crate) async fn run(db: Db, store: Arc<Store>, stopping: impl Fn() -> bool) {
    let mut pin: Option<LinkerRetentionPin> = Some(store.pin_linker_retention());
    ACTIVE.store(true, Ordering::Release);
    let _guard = Guard(Arc::clone(&store));
    let coverage_db = db.clone();
    store.set_linker_coverage(Some(Arc::new(move |group, start_ts, span_secs, generation, count| {
        on_native_db_sync(&coverage_db, |c| {
            super::linker_stage::covered_span(c, group, start_ts, span_secs, generation, count)
        })
    })));
    let session_now = chrono::Utc::now().timestamp();
    let mut metadata_expired = false;
    let mut imported = false;
    let mut current = None;
    let mut source_cache = super::linker_source::Cache::default();
    while !stopping() {
        let result: Result<bool> = async {
            if !imported {
                let dir = store.root().join("_state");
                imported = on_native_db(&db, move |c| {
                    super::linker_bootstrap::step(c, &dir, chrono::Utc::now().timestamp(), Budget::default())
                })
                .await?;
                if !imported {
                    return Ok(false);
                }
            }
            if current.is_none()
                && on_native_db(&db, |c| super::linker_gc::step(c, chrono::Utc::now().timestamp(), 256)).await?
            {
                return Ok(false);
            }
            if current.is_none() && !metadata_expired {
                match on_native_db(&db, move |c| super::linker_gc::expire_metadata(c, session_now, 256)).await? {
                    super::linker_gc::MetadataExpiry::Deferred => {}
                    super::linker_gc::MetadataExpiry::Progress => return Ok(false),
                    super::linker_gc::MetadataExpiry::Complete => metadata_expired = true,
                }
            }
            let epoch = match current {
                Some(epoch) => epoch,
                None => {
                    if pin.is_none() {
                        pin = Some(store.pin_linker_retention());
                    }
                    let epoch =
                        on_native_db(&db, move |c| super::linker_epoch::open(c, chrono::Utc::now().timestamp()))
                            .await?;
                    current = Some(epoch);
                    epoch
                }
            };
            let budget = Budget::default();
            let done = advance(&db, &store, epoch, budget, Budget::source_scan(), &mut source_cache).await?;
            let staged = on_native_db(&db, move |c| {
                Ok(c.query_one("select phase<>'stage' from linker_epochs where id=$1", &[&epoch])?.get::<_, bool>(0))
            })
            .await?;
            if staged {
                // Every captured block is durable, including future/delayed
                // rows. Expiry now consults that exact generation's coverage.
                pin.take();
                store.arm_expiry();
            }
            Ok(done)
        }
        .await;
        match result {
            Ok(true) => {
                source_cache = super::linker_source::Cache::default();
                let completed = current.take().expect("completed native epoch");
                let progressed=on_native_db(&db,move |c| Ok(c.query_one(
                    "select planned_rows>0 or exists(select 1 from linker_epoch_hours where epoch=$1) from linker_epochs where id=$1",
                    &[&completed])?.get::<_,bool>(0))).await;
                match progressed {
                    Ok(true) => tokio::task::yield_now().await,
                    Ok(false) => pause(&stopping).await,
                    Err(error) => {
                        record_failure(&db, &error);
                        eprintln!(
                            "native header linker: progress failed; durable phase retained; epoch={completed}; cause={}",
                            failure_diagnostic(&error)
                        );
                        return;
                    }
                }
            }
            Ok(false) => tokio::task::yield_now().await,
            Err(error) => {
                record_failure(&db, &error);
                eprintln!(
                    "native header linker: attempt failed; durable phase retained; epoch={current:?}; cause={}",
                    failure_diagnostic(&error)
                );
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nxv_store::store::{Clamp, KeepSet, StoreConfig};

    #[test]
    fn linker_failure_diagnostic_keeps_static_cause_and_redacts_private_values() {
        let error = anyhow::anyhow!("credential-sentinel group-sentinel /private/path-sentinel")
            .context("native source generation changed before staging completed");
        assert_eq!(
            failure_diagnostic(&error),
            "source_generation_changed <- unknown_sha256:ddc0ad173f84906bfa6b8e381de7e29e79615366b5b9e4dace3001900510e41f"
        );
        let error = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "credential-sentinel /private/path-sentinel",
        ))
        .context("group-sentinel");
        assert_eq!(
            failure_diagnostic(&error),
            "unknown_sha256:3e90a8d09c7202c6e63548c1f995d8b4762f63d2b6c165d6124ffb4ef7ed3ce9 <- io:PermissionDenied"
        );
    }

    #[test]
    fn linker_failure_diagnostic_preserves_cancellation_and_bounds_chain_output() {
        let ended = anyhow::Error::new(super::super::outage::AttemptEnded).context("private-sentinel");
        assert_eq!(
            failure_diagnostic(&ended),
            "unknown_sha256:a664c072846cedc98fc69acbfd231a00ea73810545e81f5c571e336b751ab440 <- attempt_ended"
        );
        let mut error = anyhow::anyhow!("private-sentinel");
        for _ in 0..12 {
            error = error.context("private-sentinel");
        }
        let diagnostic = failure_diagnostic(&error);
        assert_eq!(
            diagnostic,
            ["unknown_sha256:a664c072846cedc98fc69acbfd231a00ea73810545e81f5c571e336b751ab440"; 8].join(" <- ")
                + " <- truncated"
        );
        assert!(!diagnostic.contains("sentinel"));
    }

    #[test]
    fn native_failure_diagnostic_identifies_startup_lane_without_private_values() {
        for (context, label) in [
            ("native startup assets", "startup_assets"),
            ("native startup runner", "startup_runner"),
            ("native startup overview repair", "startup_overview"),
            ("native startup inferred repair", "startup_inferred"),
            ("native startup spotnet", "startup_spotnet"),
            ("native startup predb", "startup_predb"),
            ("native startup details", "startup_details"),
            ("native startup media counts", "startup_media_counts"),
        ] {
            let error = anyhow::anyhow!("private-password group-name /private/config").context(context);
            assert_eq!(
                failure_diagnostic(&error),
                format!("{label} <- unknown_sha256:7f38e817d592af1c877ebd73a446f7d33034939021dc07ab781742f2bd8251ac")
            );
            assert_eq!(super::super::outage::classify(&error), super::super::outage::Failure::Fatal);
        }
    }

    #[test]
    fn unknown_native_failure_has_exact_stable_fingerprint_without_raw_text() {
        let error = anyhow::anyhow!("native file lacks admitted original name");
        assert_eq!(
            failure_diagnostic(&error),
            "unknown_sha256:59c81009a0090ad0d83bc09807079d23ec8ed4e9c8f0e46ef73c5833011d7606"
        );
        assert!(!failure_diagnostic(&error).contains("original name"));
        assert_eq!(super::super::outage::classify(&error), super::super::outage::Failure::Fatal);
    }

    fn fatal_during_drain(inner: bool) {
        use super::super::{
            Backend, StorageConfig,
            indexer_runtime::Owner,
            outage::{AttemptOutcome, Failure},
        };
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut client = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        let database: String = client.query_one("select current_database()", &[]).unwrap().get(0);
        let db = crate::indexer::shared_postgres_db(
            &StorageConfig {
                backend: Backend::Postgres,
                url: schema.url.clone(),
                schema: schema.name.clone(),
                allow_plaintext: true,
                ..Default::default()
            },
            &database,
            Default::default(),
        )
        .unwrap();
        let owner = Arc::new(Owner::new(client));
        let db = crate::indexer::owned_postgres_db(db, owner.clone(), Default::default()).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let error = if inner {
            let active = owner.clone();
            runtime
                .block_on(on_native_db(&db, move |_| {
                    active.fail(Failure::Unavailable);
                    Ok(Err::<(), _>(anyhow::anyhow!("native source cursor exceeds manifest rows")))
                }))
                .unwrap()
                .unwrap_err()
        } else {
            owner.fail(Failure::Unavailable);
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
                .context("reading a durable NXV segment")
        };
        assert!(owner.stop.load(Ordering::Acquire));
        record_failure(&db, &error);
        assert_eq!(owner.failure(), Some(Failure::Fatal), "independent fatal error was lost during drain");
        assert!(
            matches!(AttemptOutcome::from_exit(1, owner.failure()), AttemptOutcome::Fatal),
            "fatal drain entered recovery"
        );
        drop(runtime);
        owner.close();
    }

    #[test]
    fn independent_nxv_error_during_drain_is_fatal() {
        fatal_during_drain(false);
    }

    #[test]
    fn inner_result_invariant_during_drain_is_fatal() {
        fatal_during_drain(true);
    }

    #[test]
    fn ended_callback_during_drain_preserves_transient_outcome() {
        use super::super::{
            Backend, StorageConfig,
            indexer_runtime::Owner,
            outage::{AttemptOutcome, Failure, classify, is_attempt_ended},
        };
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut client = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        let database: String = client.query_one("select current_database()", &[]).unwrap().get(0);
        let db = crate::indexer::shared_postgres_db(
            &StorageConfig {
                backend: Backend::Postgres,
                url: schema.url.clone(),
                schema: schema.name.clone(),
                allow_plaintext: true,
                ..Default::default()
            },
            &database,
            Default::default(),
        )
        .unwrap();
        let owner = Arc::new(Owner::new(client));
        let db = crate::indexer::owned_postgres_db(db, owner.clone(), Default::default()).unwrap();
        owner.fail(Failure::Unavailable);
        let error = owner
            .with::<()>(|_| panic!("canceled callback executed"))
            .unwrap_err()
            .context("queued native linker callback");
        assert!(is_attempt_ended(&error));
        assert_eq!(classify(&error), Failure::Unavailable);
        record_failure(&db, &error);
        assert_eq!(owner.failure(), Some(Failure::Unavailable));
        assert!(matches!(AttemptOutcome::from_exit(1, owner.failure()), AttemptOutcome::Unavailable));
        owner.close();
    }

    #[test]
    fn outage_coverage_replacement_retains_aged_input_without_a_healthy_pin() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(
            StoreConfig { sealers: 1, ..StoreConfig::new(dir.path()) },
            KeepSet { live_from: i64::MIN, ..Default::default() },
        )
        .unwrap();
        let row = b"1\tpart\tposter@example.invalid\tFri, 02 Jan 1970 03:30:00 +0000\t<part@example.invalid>\t\t100\t1"
            .to_vec();
        store.record("server.example", "group.example", &[row], Clamp::Unknown { now: 100000 }).unwrap();
        store.close().unwrap();
        let (entered, ready) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let proceed = std::sync::Mutex::new(proceed);
        let captured = Arc::new(());
        let token = captured.clone();
        store.set_linker_coverage(Some(Arc::new(move |_, _, _, _, _| {
            let _ = &token;
            entered.send(()).unwrap();
            proceed.lock().unwrap().recv().unwrap();
            Ok(false)
        })));
        store.set_keep(KeepSet { live_from: 100, ..Default::default() });
        store.arm_expiry();
        let housekeeping = store.clone();
        let worker = std::thread::spawn(move || housekeeping.housekeeping());
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(Guard(store.clone()));
        release.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(Arc::strong_count(&captured), 1, "old callback retained session references");
        for _ in 0..100 {
            store.housekeeping();
        }
        assert!(
            store.bucket_snapshot("group.example", 86_400 + 3 * 3600, 3600).unwrap().is_some(),
            "aged durable input expired during pause"
        );
        store.set_linker_coverage(Some(Arc::new(|_, _, _, _, _| Ok(true))));
        for _ in 0..3 {
            store.housekeeping();
        }
        assert!(
            store.bucket_snapshot("group.example", 86_400 + 3 * 3600, 3600).unwrap().is_none(),
            "healthy coverage was pinned indefinitely"
        );
    }

    #[test]
    fn multi_file_golden_matches_indexes_group_ties_lossy_ids_and_repeated_posters() {
        let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(
            StoreConfig { sealers: 1, ..StoreConfig::new(dir.path()) },
            KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() },
        )
        .unwrap();
        let mut groups = std::collections::BTreeMap::<String, Vec<Vec<u8>>>::new();
        let mut number = 0;
        let mut add = |group: &str, poster: &str, posted: i64, local: Vec<u8>| {
            number += 1;
            let date = chrono::DateTime::from_timestamp(posted, 0).unwrap().format("%a, %d %b %Y %H:%M:%S +0000");
            let mut row = format!("{number}\t").into_bytes();
            row.extend_from_slice(&local);
            row.extend_from_slice(format!("\t{poster}\t{date}\t<").as_bytes());
            row.extend_from_slice(&local);
            row.extend_from_slice(b"@ngPost>\t\t700000\t5000");
            groups.entry(group.to_owned()).or_default().push(row);
        };
        add("a.example", "00-index@example.invalid", 99000, b"index0".to_vec());
        add("b.example", "01-index@example.invalid", 99000, b"index1".to_vec());
        let mut full = 0;
        for file in 0..32 {
            let poster = if file == 0 {
                "MÃ¼ller@example.invalid".to_owned()
            } else if file == 2 {
                // Valid, incompressible author text must stay a payload, never a B-tree key.
                use sha2::{Digest, Sha256};
                format!(
                    "zz-{}",
                    (0..160)
                        .map(|n| format!("{:x}", Sha256::digest(format!("generic-poster-{n}"))))
                        .collect::<String>()
                )
            } else {
                format!("file{file:02}@example.invalid")
            };
            for part in 0..if file == 0 { 64 } else { 7 } {
                let mut local = format!("file{file}part{part}").into_bytes();
                if file == 0 && part == 0 {
                    local.push(0xff);
                }
                add(if full % 2 == 0 { "a.example" } else { "b.example" }, &poster, 99000, local);
                full += 1;
            }
        }
        for (run, posted) in [(0, 150000), (1, 170000)] {
            for part in 0..12 {
                add(
                    if part % 2 == 0 { "a.example" } else { "b.example" },
                    "repeated@example.invalid",
                    posted,
                    format!("repeat{run}part{part}").into_bytes(),
                );
            }
        }
        for (group, rows) in groups {
            let ticket = store.record("server.example", &group, &rows, Clamp::Unknown { now: 250000 }).unwrap();
            store.tick().unwrap();
            ticket.wait(Duration::from_secs(5)).unwrap();
        }
        store.close().unwrap();
        let place = crate::nxv_store::linker::PlaceRec {
            place: crate::xref::Place {
                release: "xref-upload-prior".into(),
                group: "a.example".into(),
                file: 1,
                files: 1,
                parts: 12,
                leads: "1".into(),
                oldest: 250000,
            },
            firsts: Default::default(),
            added: 250000,
        };
        let upload = crate::nxv_store::linker::UploadRec {
            group: "a.example".into(),
            seed: crate::xref::Seed { groups: Default::default(), first: 0, last: 0 },
            files: 1,
            generation: 4,
            probed: 0,
            added: 250000,
        };
        let records = format!(
            "{}{}",
            crate::nxv_store::linker::Links::place_line("repeated@example.invalid", &place),
            crate::nxv_store::linker::Links::upload_line("xref-upload-prior", &upload)
        );
        let state = dir.path().join("_state");
        std::fs::write(state.join("links.rec"), &records).unwrap();
        let legacy_dir = tempfile::tempdir().unwrap();
        std::fs::write(legacy_dir.path().join("links.rec"), &records).unwrap();
        let mut legacy = crate::nxv_store::linker::Linker::open_in(legacy_dir.path(), 250000).unwrap();
        legacy.state.linked.extend(-14..=100);
        let golden = legacy.pass(&store, 250000, &Default::default(), &|| false).unwrap().unwrap().releases;
        // Each singleton index takes one full file before an established
        // chain wins ties. The second index plus its seven-part file stays
        // below MIN_UPLOAD_ARTICLES, so that eight-row chain remains pending.
        assert_eq!(golden.iter().map(|r| r.articles.len()).sum::<usize>(), 299);
        assert!(!golden.iter().flat_map(|r| &r.articles).any(|a| a.message_id.starts_with("<file1part")));
        assert!(golden.iter().flat_map(|r| &r.articles).any(|a| a.message_id.contains('�')));
        drop(store);
        let (store, _) = Store::open(
            StoreConfig { bounded_maps: true, sealers: 1, ..StoreConfig::new(dir.path()) },
            KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() },
        )
        .unwrap();
        let mut c = schema.pool.get().unwrap();
        c.execute("insert into linker_linked_hours select generate_series(-14,100)", &[]).unwrap();
        c.batch_execute("create table mutation_audit(tx bigint primary key,phase text not null,mutations bigint not null);
            create function audit_linker_mutation() returns trigger language plpgsql as $$ declare p text; begin
              if current_setting('synchronous_commit')<>'on' then raise exception 'non-durable native mutation'; end if;
              select phase into p from linker_epochs where phase<>'done' order by id limit 1;
              insert into mutation_audit values(txid_current(),coalesce(p,'done'),1)
                on conflict(tx) do update set mutations=mutation_audit.mutations+1;
              return null; end $$;
            do $$ declare tab record; begin for tab in select tablename from pg_tables where schemaname=current_schema() and tablename like 'linker_%' loop
              execute format('create trigger audit_mutations after insert or update or delete on %I for each row execute function audit_linker_mutation()',tab.tablename);
            end loop;end $$").unwrap();
        c.batch_execute("set synchronous_commit=off").unwrap();
        super::super::linker_bootstrap::import(&mut c, &state, 250000).unwrap();
        let database: String = c.query_one("select current_database()", &[]).unwrap().get(0);
        drop(c);
        let db = crate::indexer::shared_postgres_db(
            &crate::pg::StorageConfig {
                backend: crate::pg::Backend::Postgres,
                url: schema.url.clone(),
                schema: schema.name.clone(),
                allow_plaintext: true,
                ..Default::default()
            },
            &database,
            crate::indexer::PgWriteLimits { max_pending_bytes: 65536, max_job_bytes: 32768, concurrent_saves: 1 },
        )
        .unwrap();
        let mut owner_client = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        owner_client
            .batch_execute(&format!("set search_path to \"{}\"; set synchronous_commit=off", schema.name))
            .unwrap();
        assert!(
            owner_client
                .query_one("select pg_try_advisory_lock(hashtext('atlas.indexer'),hashtext($1))", &[&schema.name])
                .unwrap()
                .get::<_, bool>(0)
        );
        // Reuse the phase probe on the pinned owner session. Kind 2 sorts
        // files before chaining and kind 0 sorts articles before output.
        let probe = owner_client
            .prepare(
                "select e.phase, e.emitted, s.complete from linker_epochs e
                 left join linker_sort_state s on s.epoch=e.id
                   and s.kind=case e.phase when 'chain' then 2 when 'plan' then 0 end
                 where e.id=$1",
            )
            .unwrap();
        let owner = Arc::new(crate::pg::indexer_runtime::Owner::new(owner_client));
        let db = crate::indexer::owned_postgres_db(
            db,
            owner,
            crate::indexer::PgWriteLimits { max_pending_bytes: 65536, max_job_bytes: 32768, concurrent_saves: 1 },
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut actual = Vec::new();
        rt.block_on(async {
            let epoch = on_native_db(&db, |c| super::super::linker_epoch::open(c, 250000)).await.unwrap();
            let _pin = store.pin_linker_retention();
            let mut cache = super::super::linker_source::Cache::default();
            let mut page_sizes = [false; 4];
            for turn in 0..3000 {
                assert!(turn < 2999, "golden fixture stopped making progress");
                let probe = probe.clone();
                let (budget, page) = on_native_db(&db, move |c| {
                    let state = c.query_one(&probe, &[&epoch])?;
                    let phase: &str = state.get(0);
                    let mut budget = Budget { rows: 3, bytes: 1024 };
                    match (phase, state.get::<_, Option<bool>>(2)) {
                        // Once file sorting finishes, each chain microstep still
                        // commits separately even when dispatched together.
                        ("chain", Some(true)) => budget.rows = Budget::default().rows,
                        // Resume the article merge with six moves per checkpoint
                        // within the 13-mutation cap (insert + delete per move).
                        ("plan", Some(false)) => budget.rows = 6,
                        // Hit the byte cutoff first, then fill three-row pages.
                        // Oversized posters still force short pages.
                        ("emit", _) if state.get::<_, i64>(1) > 0 => budget.bytes = 2048,
                        _ => {}
                    }
                    let page = if phase == "emit" {
                        super::super::linker_emit::test_page(c, epoch, budget)?
                    } else {
                        Vec::new()
                    };
                    Ok((budget, page))
                })
                .await
                .unwrap();
                assert!(page.len() <= 3);
                page_sizes[page.len()] = true;
                actual.extend(page);
                if step(&db, &store, epoch, budget, &mut cache).await.unwrap() {
                    break;
                }
            }
            assert!(
                page_sizes[1..].iter().all(|&seen| seen),
                "expected one-, two- and three-row pages: {page_sizes:?}"
            );
            assert_eq!(cache.verifications, 6);
        });
        let mut audit = schema.pool.get().unwrap();
        let phases =
            audit.query("select phase,max(mutations) from mutation_audit group by phase order by phase", &[]).unwrap();
        for phase in ["stage", "select", "files", "chain", "plan", "emit", "ack"] {
            let row = phases.iter().find(|r| r.get::<_, String>(0) == phase).expect("every phase was exercised");
            let limit = match phase {
                "stage" => 66,
                // File merge: one output insert + consumed-input delete per unit, plus checkpoint.
                "chain" => 2 * 3 + 1,
                "ack" => 4,
                "emit" => 10,
                _ => 13,
            };
            assert!(
                row.get::<_, i64>(1) <= limit,
                "{phase} exceeded mutation bound: {} > {limit}",
                row.get::<_, i64>(1)
            );
        }
        assert_eq!(
            audit
                .query_one("select count(*) from linker_places where octet_length(poster)>5000", &[])
                .unwrap()
                .get::<_, i64>(0),
            1,
            "long poster must reach acknowledged live metadata, not merely pending selection"
        );
        drop(audit);
        let flatten = |releases: Vec<crate::parser::Release>| {
            let mut rows: Vec<_> = releases
                .into_iter()
                .flat_map(|r| {
                    r.articles
                        .into_iter()
                        .map(move |a| ((r.name.clone(), r.group.clone(), r.poster.clone(), r.date.clone()), a))
                })
                .collect();
            rows.sort_by(|a, b| a.1.message_id.cmp(&b.1.message_id));
            rows
        };
        assert_eq!(flatten(actual), flatten(golden));
    }

    #[test]
    fn a_source_the_retention_sweep_deletes_mid_epoch_counts_as_consumed() {
        let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(
            StoreConfig { sealers: 1, retention: Some(Duration::from_secs(24 * 3600)), ..StoreConfig::new(dir.path()) },
            KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() },
        )
        .unwrap();
        let date = chrono::DateTime::from_timestamp(99000, 0).unwrap().format("%a, %d %b %Y %H:%M:%S +0000");
        for group in ["a.example", "b.example"] {
            let lines: Vec<_> = (1..=13)
                .map(|n| {
                    format!("{n}\tpart{n}\tposter@example.invalid\t{date}\t<{group}{n}@ngPost>\t\t700000\t5000")
                        .into_bytes()
                })
                .collect();
            let ticket = store.record("server.example", group, &lines, Clamp::Unknown { now: 200000 }).unwrap();
            store.tick().unwrap();
            ticket.wait(Duration::from_secs(5)).unwrap();
        }
        store.flush_days(&[1], Duration::from_secs(5)).unwrap();
        let state = dir.path().join("_state");
        std::fs::write(state.join("linker.rec"), "L\t-14\t100\nE\n").unwrap();
        let database: String = schema.pool.get().unwrap().query_one("select current_database()", &[]).unwrap().get(0);
        let db = crate::indexer::shared_postgres_db(
            &crate::pg::StorageConfig {
                backend: crate::pg::Backend::Postgres,
                url: schema.url.clone(),
                schema: schema.name.clone(),
                allow_plaintext: true,
                ..Default::default()
            },
            &database,
            crate::indexer::PgWriteLimits::default(),
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut cache = super::super::linker_source::Cache::default();
            let source_dir = state.clone();
            on_native_db(&db, move |c| super::super::linker_bootstrap::import(c, &source_dir, 120000)).await.unwrap();
            let epoch = on_native_db(&db, |c| super::super::linker_epoch::open(c, 120000)).await.unwrap();
            let _pin = store.pin_linker_retention();
            for turn in 0..200 {
                assert!(turn < 199, "inventory stopped making progress");
                let sealed = on_native_db(&db, move |c| {
                    Ok(c.query_one("select inventory_sealed from linker_epochs where id=$1", &[&epoch])?
                        .get::<_, bool>(0))
                })
                .await
                .unwrap();
                if sealed {
                    break;
                }
                step(&db, &store, epoch, Budget { rows: 2, bytes: 1024 }, &mut cache).await.unwrap();
            }
            // a day later, while the pin is held: retention goes ahead, the linker moves past what it took
            let r = store.retention_sweep(std::time::SystemTime::now() + Duration::from_secs(48 * 3600));
            assert_eq!(r.removed, 2);
            for turn in 0..400 {
                assert!(turn < 399, "staging stopped making progress");
                if step(&db, &store, epoch, Budget { rows: 2, bytes: 1024 }, &mut cache).await.unwrap() {
                    break;
                }
            }
            let left = on_native_db(&db, move |c| {
                Ok(c.query_one(
                    "select count(*) from linker_epoch_inventory where epoch=$1 and scanned_blocks<blocks",
                    &[&epoch],
                )?
                .get::<_, i64>(0))
            })
            .await
            .unwrap();
            assert_eq!(left, 0);
        });
        store.close().unwrap();
    }

    #[test]
    fn unknown_generation_same_and_larger_counts_reconcile_unpublished_ids_once() {
        for blocks in [1, 2] {
            let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
            let dir = tempfile::tempdir().unwrap();
            let (store, _) = Store::open(
                StoreConfig { sealers: 1, ..StoreConfig::new(dir.path()) },
                KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() },
            )
            .unwrap();
            let date = chrono::DateTime::from_timestamp(99000, 0).unwrap().format("%a, %d %b %Y %H:%M:%S +0000");
            let lines: Vec<_> = (1..=13)
                .map(|n| {
                    format!("{n}\tpart{n}\tposter@example.invalid\t{date}\t<part{n}@ngPost>\t\t700000\t5000")
                        .into_bytes()
                })
                .collect();
            let ticket = store.record("server.example", "a.example", &lines, Clamp::Unknown { now: 200000 }).unwrap();
            store.tick().unwrap();
            ticket.wait(Duration::from_secs(5)).unwrap();
            store.flush_days(&[1], Duration::from_secs(5)).unwrap();
            if blocks == 2 {
                let row =
                    format!("100\tordinary text\tother@example.invalid\t{date}\t<ordinary@example.invalid>\t\t100\t1")
                        .into_bytes();
                let ticket =
                    store.record("server.example", "a.example", &[row], Clamp::Unknown { now: 200000 }).unwrap();
                store.tick().unwrap();
                ticket.wait(Duration::from_secs(5)).unwrap();
            }
            let duplicate: Vec<_> = lines
                .iter()
                .map(|line| String::from_utf8(line.clone()).unwrap().replace("700000", "800000").into_bytes())
                .collect();
            let ticket =
                store.record("second.example", "b.example", &duplicate, Clamp::Unknown { now: 200000 }).unwrap();
            store.tick().unwrap();
            ticket.wait(Duration::from_secs(5)).unwrap();
            store.close().unwrap();
            assert_eq!(store.bucket_snapshot("a.example", 27 * 3600, 3600).unwrap().unwrap().count, blocks);
            let state = dir.path().join("_state");
            std::fs::create_dir_all(&state).unwrap();
            std::fs::write(state.join("linker.rec"), "L\t-14\t100\nC\t1\t1\ta.example\nE\n").unwrap();
            let hash = nntp_rs::xover::msgid_index::msgid_hash(b"<part1@ngPost>");
            std::fs::write(state.join("links.rec"), format!("I\t120000\t{hash:x}\n")).unwrap();
            let database: String =
                schema.pool.get().unwrap().query_one("select current_database()", &[]).unwrap().get(0);
            let db = crate::indexer::shared_postgres_db(
                &crate::pg::StorageConfig {
                    backend: crate::pg::Backend::Postgres,
                    url: schema.url.clone(),
                    schema: schema.name.clone(),
                    allow_plaintext: true,
                    ..Default::default()
                },
                &database,
                crate::indexer::PgWriteLimits::default(),
            )
            .unwrap();
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let mut source_cache = super::super::linker_source::Cache::default();
                let source_dir = state.clone();
                on_native_db(&db, move |c| super::super::linker_bootstrap::import(c, &source_dir, 120000))
                    .await
                    .unwrap();
                for _ in 0..2 {
                    let epoch = on_native_db(&db, |c| super::super::linker_epoch::open(c, 120000)).await.unwrap();
                    let _pin = store.pin_linker_retention();
                    for turn in 0..200 {
                        assert!(turn < 199, "reconciliation stopped making progress");
                        let resumed = on_native_db(&db, |c| super::super::linker_epoch::open(c, 130000)).await.unwrap();
                        assert_eq!(resumed, epoch);
                        step(&db, &store, epoch, Budget { rows: 2, bytes: 1024 }, &mut source_cache).await.unwrap();
                        let done = on_native_db(&db, move |c| {
                            Ok(c.query_one("select phase='done' from linker_epochs where id=$1", &[&epoch])?
                                .get::<_, bool>(0))
                        })
                        .await
                        .unwrap();
                        if done {
                            break;
                        }
                    }
                }
                assert_eq!(
                    source_cache.verifications,
                    blocks as u64 + 1,
                    "completed blocks were rehashed in the next epoch"
                );
            });
            let mut c = schema.pool.get().unwrap();
            assert_eq!(crate::pg::testing::articles(&mut *c), 12);
            assert_eq!(c.query_one("select count(*) from linker_staged_rows s join linker_source_blocks b on b.id=s.source where s.published and b.group_name='a.example'",&[]).unwrap().get::<_,i64>(0),12);
            assert_eq!(c.query_one("select count(*) from linker_linked_ids", &[]).unwrap().get::<_, i64>(0), 12);
            let generation = c.query_one("select min(generation),max(generation) from linker_uploads", &[]).unwrap();
            assert_eq!((generation.get::<_, i64>(0), generation.get::<_, i64>(1)), (0, 0));
        }
    }

    #[test]
    fn tiny_pages_resume_every_phase_and_publish_mixed_block_future_rows_later() {
        let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(
            StoreConfig { sealers: 1, ..StoreConfig::new(dir.path()) },
            KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() },
        )
        .unwrap();
        let mut lines = Vec::new();
        for n in 1..=24 {
            let (posted, poster) =
                if n <= 12 { (99000, "current@example.invalid") } else { (144000, "future@example.invalid") };
            let date = chrono::DateTime::from_timestamp(posted, 0).unwrap().format("%a, %d %b %Y %H:%M:%S +0000");
            lines.push(format!("{n}\tpart{n}\t{poster}\t{date}\t<part{n}@ngPost>\t\t740000\t5692").into_bytes());
        }
        let ticket = store.record("server.example", "group.example", &lines, Clamp::Unknown { now: 250000 }).unwrap();
        store.tick().unwrap();
        ticket.wait(Duration::from_secs(5)).unwrap();
        store.close().unwrap();
        let old_time = 120000 - 9 * crate::xref::KEEP_SECS;
        let old_place = crate::nxv_store::linker::PlaceRec {
            place: crate::xref::Place {
                release: "xref-upload-stale".into(),
                group: "group.example".into(),
                file: 1,
                files: 1,
                parts: 12,
                leads: "1".into(),
                oldest: old_time,
            },
            firsts: Default::default(),
            added: old_time,
        };
        let old_upload = crate::nxv_store::linker::UploadRec {
            group: "group.example".into(),
            seed: crate::xref::Seed { groups: Default::default(), first: 99000, last: 99000 },
            files: 1,
            generation: 3,
            probed: 1,
            added: old_time,
        };
        let legacy_records = format!(
            "{}{}",
            crate::nxv_store::linker::Links::place_line("current@example.invalid", &old_place),
            crate::nxv_store::linker::Links::upload_line("xref-upload-stale", &old_upload)
        );
        let state_dir = dir.path().join("_state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("links.rec"), &legacy_records).unwrap();
        let legacy_dir = tempfile::tempdir().unwrap();
        std::fs::write(legacy_dir.path().join("links.rec"), &legacy_records).unwrap();
        let mut legacy = crate::nxv_store::linker::Linker::open_in(legacy_dir.path(), 120000).unwrap();
        assert!(legacy.links.lock().unwrap().places.is_empty());
        legacy.state.linked.extend((-14..=100).filter(|h| ![27, 40].contains(h)));
        let mut golden = Vec::new();
        for now in [120000, 250000] {
            let found = legacy.pass(&store, now, &Default::default(), &|| false).unwrap().unwrap();
            golden.extend(found.releases.iter().cloned());
            legacy.ack(found).unwrap();
        }
        let mut actual = Vec::new();
        let database: String = schema.pool.get().unwrap().query_one("select current_database()", &[]).unwrap().get(0);
        let db = crate::indexer::shared_postgres_db(
            &crate::pg::StorageConfig {
                backend: crate::pg::Backend::Postgres,
                url: schema.url.clone(),
                schema: schema.name.clone(),
                allow_plaintext: true,
                ..Default::default()
            },
            &database,
            crate::indexer::PgWriteLimits { max_pending_bytes: 4096, max_job_bytes: 4096, concurrent_saves: 1 },
        )
        .unwrap();
        let mut c = schema.pool.get().unwrap();
        super::super::linker_bootstrap::import(&mut c, &state_dir, old_time).unwrap();
        assert_eq!(c.query_one("select count(*) from linker_places", &[]).unwrap().get::<_, i64>(0), 1);
        c.execute(
            "insert into linker_linked_hours select h from generate_series(-14,100) h where h not in(27,40)",
            &[],
        )
        .unwrap();
        c.batch_execute("create function require_durable_linker_write() returns trigger language plpgsql as $$ begin
          if current_setting('synchronous_commit') <> 'on' then raise exception 'asynchronous native linker write'; end if;
          if TG_OP='DELETE' then return old; else return new; end if; end $$;
          do $$ declare tab record; begin for tab in select tablename from pg_tables where schemaname=current_schema() and tablename like 'linker_%' loop
          execute format('create trigger require_durable_linker before insert or update or delete on %I for each row execute function require_durable_linker_write()',tab.tablename);
          end loop; end $$").unwrap();
        drop(c);
        let mut owner_client = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        owner_client
            .batch_execute(&format!("set search_path to \"{}\"; set synchronous_commit=off", schema.name))
            .unwrap();
        assert!(
            owner_client
                .query_one("select pg_try_advisory_lock(hashtext('atlas.indexer'),hashtext($1))", &[&schema.name])
                .unwrap()
                .get::<_, bool>(0)
        );
        let db = crate::indexer::owned_postgres_db(
            db,
            Arc::new(crate::pg::indexer_runtime::Owner::new(owner_client)),
            crate::indexer::PgWriteLimits { max_pending_bytes: 4096, max_job_bytes: 4096, concurrent_saves: 1 },
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut source_cache = super::super::linker_source::Cache::default();
            let restart_dir = state_dir.clone();
            on_native_db(&db, move |c| super::super::linker_bootstrap::import(c, &restart_dir, 120000)).await.unwrap();
            assert_eq!(
                on_native_db(&db, |c| Ok(c.query_one("select count(*) from linker_places", &[])?.get::<_, i64>(0)))
                    .await
                    .unwrap(),
                1
            );
            for turn in 0..100 {
                assert!(turn < 99);
                if matches!(
                    on_native_db(&db, |c| super::super::linker_gc::expire_metadata(c, 120000, 2)).await.unwrap(),
                    super::super::linker_gc::MetadataExpiry::Complete
                ) {
                    break;
                }
            }
            for (now, expected) in [(120000i64, 12i64), (250000, 24)] {
                let epoch = on_native_db(&db, move |c| super::super::linker_epoch::open(c, now)).await.unwrap();
                let pin = store.pin_linker_retention();
                let mut done = false;
                for _ in 0..200 {
                    // Recovery reopens the epoch with a different wall clock:
                    // source identities, phase and logical time remain frozen.
                    let resumed =
                        on_native_db(&db, move |c| super::super::linker_epoch::open(c, now + 1000)).await.unwrap();
                    assert_eq!(resumed, epoch);
                    let emitted = on_native_db(&db, move |c| {
                        let phase: String =
                            c.query_one("select phase from linker_epochs where id=$1", &[&epoch])?.get(0);
                        if phase == "emit" {
                            super::super::linker_emit::test_page(c, epoch, Budget { rows: 2, bytes: 1024 })
                        } else {
                            Ok(Vec::new())
                        }
                    })
                    .await
                    .unwrap();
                    actual.extend(emitted);
                    if step(&db, &store, epoch, Budget { rows: 2, bytes: 1024 }, &mut source_cache).await.unwrap() {
                        done = true;
                        break;
                    }
                    let phase = on_native_db(&db, move |c| {
                        Ok(c.query_one("select phase from linker_epochs where id=$1", &[&epoch])?.get::<_, String>(0))
                    })
                    .await
                    .unwrap();
                    if phase == "done" {
                        done = true;
                        break;
                    }
                }
                assert!(done, "bounded phase driver failed to progress");
                drop(pin);
                let count = on_native_db(&db, |c| Ok(crate::pg::testing::articles(c))).await.unwrap();
                assert_eq!(count, expected);
                if expected == 12 {
                    assert_eq!(source_cache.verifications, 2, "normal row pages rehashed the same raw block");
                    let callback_db = db.clone();
                    store.set_linker_coverage(Some(Arc::new(move |group, start_ts, span_secs, generation, count| {
                        on_native_db_sync(&callback_db, |c| {
                            super::super::linker_stage::covered_span(c, group, start_ts, span_secs, generation, count)
                        })
                    })));
                    store.set_keep(KeepSet { live_from: 100, ..KeepSet::default() });
                    store.arm_expiry();
                    for _ in 0..3 {
                        store.housekeeping();
                    }
                    assert!(store.bucket_snapshot("group.example", 27 * 3600, 3600).unwrap().is_none());
                    assert!(store.bucket_snapshot("group.example", 40 * 3600, 3600).unwrap().is_none());
                    store.set_linker_coverage(None);
                    for turn in 0..2000 {
                        assert!(turn < 1999, "completed epoch cleanup did not progress");
                        if !on_native_db(&db, move |c| super::super::linker_gc::step(c, now, 2)).await.unwrap() {
                            break;
                        }
                    }
                }
            }
        });
        let flatten = |releases: Vec<crate::parser::Release>| {
            let mut rows: Vec<_> = releases
                .into_iter()
                .flat_map(|r| {
                    r.articles
                        .into_iter()
                        .map(move |a| ((r.name.clone(), r.group.clone(), r.poster.clone(), r.date.clone()), a))
                })
                .collect();
            rows.sort_by(|a, b| a.1.message_id.cmp(&b.1.message_id));
            rows
        };
        assert_eq!(flatten(actual), flatten(golden));
        let mut c = schema.pool.get().unwrap();
        assert_eq!(c.query_one("select count(*) from linker_linked_ids", &[]).unwrap().get::<_, i64>(0), 24);
        assert_eq!(
            c.query_one("select count(*) from linker_staged_rows where published", &[]).unwrap().get::<_, i64>(0),
            12
        );
        assert_eq!(std::fs::read_to_string(state_dir.join("links.rec")).unwrap(), legacy_records);
    }
}

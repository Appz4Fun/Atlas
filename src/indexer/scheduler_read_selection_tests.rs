//! Exercise real scheduler callers against the original native Owner admission.
use super::*;
use std::{
    net::TcpListener,
    sync::{atomic::Ordering, mpsc},
    thread,
};

const CACHED: &str = "example.scheduler.cached";
const SPLIT: &str = "example.scheduler.split";
const EMPTY: &str = "example.scheduler.empty";
const MUTATION: &str = "example.scheduler.mutation";

struct HeldOwner {
    release: Option<mpsc::Sender<()>>,
    job: Option<thread::JoinHandle<Result<()>>>,
}
impl HeldOwner {
    fn new(owner: &Arc<crate::pg::indexer_runtime::Owner>) -> Self {
        // A selection turn makes the next ordinary turn a service turn. The
        // active ingestion turn then lets every caller queue deterministically.
        owner.with_selection(|_| Ok(())).unwrap();
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let owner = owner.clone();
        let job = thread::spawn(move || {
            owner.with_ingest(|_| {
                started.send(())?;
                wait.recv_timeout(Duration::from_secs(10))?;
                Ok(())
            })
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        Self { release: Some(release), job: Some(job) }
    }
    fn finish(mut self) {
        self.release.take().unwrap().send(()).unwrap();
        self.job.take().unwrap().join().unwrap().unwrap();
    }
}
impl Drop for HeldOwner {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}

fn queued(owner: &crate::pg::indexer_runtime::Owner, total: usize) -> [usize; 3] {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let sizes = owner.admission_waiters_for_test();
        if sizes.iter().sum::<usize>() == total {
            return sizes;
        }
        assert!(Instant::now() < until, "actual scheduler queues {sizes:?}; expected {total} callbacks");
        thread::yield_now();
    }
}

struct Fixture {
    runtime: crate::pg::indexer_runtime::Runtime,
    _schema: crate::pg::testing::Schema,
    ctx: PassContext,
    unused_provider: TcpListener,
}
impl Fixture {
    fn new() -> Self {
        Self::with_timeout(Duration::from_millis(200))
    }
    fn with_timeout(timeout: Duration) -> Self {
        let schema = crate::pg::testing::Schema::new().expect("explicit isolated PostgreSQL required");
        let runtime = crate::pg::stage_queue_tests::runtime(&schema);
        assert!(runtime.owner.epoch().is_some());
        // Selection tests forbid even loopback I/O. Execution tests serve a fixed GROUP reply.
        let unused_provider = TcpListener::bind("127.0.0.1:0").unwrap();
        unused_provider.set_nonblocking(true).unwrap();
        let mut server = crate::config::UsenetServer::new(
            "127.0.0.1",
            "fixture",
            "fixture",
            unused_provider.local_addr().unwrap().port(),
        );
        server.connections = Some(1);
        server.ssl = Some(false);
        server.compress = Some(false);
        let pool = Arc::new(Pool::new(&[server]).with_timeout(timeout));
        let host = pool.host(0);
        runtime
            .owner
            .with(|client| {
                let sql = &crate::pg::sql::Pg::new(&mut *client);
                assert_eq!(crate::chunks::add(sql, SPLIT, 20_000, 20_000)?, 1);
                crate::chunks::set_deepest(sql, CACHED, &host, 10)?;
                crate::chunks::set_runner_up(sql, CACHED, 100)?;
                crate::chunks::set_deepest(sql, MUTATION, &host, 10)?;
                Ok(())
            })
            .unwrap();
        let ctx = PassContext { pool, states: RunStates::default(), stop: runtime.owner.stop.clone(), verbose: false };
        ctx.states.with(SPLIT, |state| state.reach_back_after = Some(Instant::now() + SPLIT_RECHECK));
        Self { _schema: schema, runtime, ctx, unused_provider }
    }
    fn readers(&self) -> Vec<thread::JoinHandle<Result<()>>> {
        let mut jobs = Vec::new();
        for case in 0..4 {
            let ctx = self.ctx.clone();
            let db = self.runtime.db.clone();
            jobs.push(thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
                    match case {
                        0 => assert_eq!(
                            goes_back_furthest(&ctx, &db, CACHED, 0, (10, true)).await?,
                            (true, Some(100), false)
                        ),
                        1 => reach_back(&ctx, &db, EMPTY, 0, (1, 10)).await?,
                        2 => assert!(maybe_split(&ctx, &PassSettings::default(), &db, SPLIT, 0, (1, 10), 5).await?),
                        3 => assert!(!sweep_due(&ctx, &db, SPLIT, &ctx.pool.host(0)).await?),
                        _ => unreachable!(),
                    }
                    Ok(())
                })
            }));
            queued(&self.runtime.owner, case + 1);
        }
        jobs
    }
    fn no_provider_io(&self) {
        assert!(
            matches!(self.unused_provider.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "scheduler read-only fixture contacted its owned provider listener"
        );
    }
}

#[test]
#[ignore = "explicit isolated PostgreSQL; actual scheduler callers, native observation, and original-owner mutation"]
fn scheduler_reads_leave_service_fifo_for_observation_and_mutation() {
    let fixture = Fixture::new();
    let held = HeldOwner::new(&fixture.runtime.owner);
    let readers = fixture.readers();
    let owner = fixture.runtime.owner.clone();
    let observation = thread::spawn(move || crate::pg::stage_telemetry::capture(&owner, None));
    queued(&fixture.runtime.owner, 5);
    let db = fixture.runtime.db.clone();
    let mutation = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(
            // This is the same on_db/chunks mutation path as the scheduler's
            // retained write callbacks, not direct admission into a chosen class.
            on_db(&db, |sql| {
                assert!(sql.exists("select 1 from native_runtime_observation_current where singleton", &[])?);
                crate::chunks::set_runner_up(sql, MUTATION, 177)?;
                Ok(())
            }),
        )
    });
    let observed = queued(&fixture.runtime.owner, 6);
    // Always release and join before the intended RED assertion.
    held.finish();
    for reader in readers {
        reader.join().unwrap().unwrap();
    }
    assert!(matches!(observation.join().unwrap().unwrap(), crate::pg::stage_telemetry::Capture::Complete));
    mutation.join().unwrap().unwrap();
    assert_eq!(fixture.runtime.owner.admission_waiters_for_test(), [0; 3]);
    fixture.runtime.owner.with(|client| {
        let sql = &crate::pg::sql::Pg::new(&mut *client);
        assert_eq!(crate::chunks::runner_up(sql, MUTATION)?, Some(177));
        assert_eq!(crate::chunks::runner_up(sql, CACHED)?, Some(100));
        assert_eq!(crate::chunks::newest_day(sql, SPLIT)?, Some(20_000));
        assert_eq!(crate::chunks::newest_day(sql, EMPTY)?, None);
        let row = client.query_one("select o.epoch from native_runtime_observation_current c join native_runtime_observations o using(observation_id) where c.singleton", &[])?;
        assert_eq!(row.get::<_, Vec<u8>>(0).as_slice(), fixture.runtime.owner.epoch().unwrap().id().as_slice());
        Ok(())
    }).unwrap();
    fixture.no_provider_io();
    assert_eq!(fixture.runtime.owner.failure(), None);
    fixture.runtime.owner.close();
    assert_eq!(
        observed,
        [0, 2, 4],
        "four actual scheduler read callbacks belong to selection; observation and actual on_db mutation retain the service FIFO"
    );
}

#[test]
#[ignore = "explicit isolated PostgreSQL; operator stop cancels real queued scheduler callers"]
fn queued_scheduler_reads_stop_without_running_or_poisoning_original_owner() {
    let fixture = Fixture::new();
    let held = HeldOwner::new(&fixture.runtime.owner);
    let readers = fixture.readers();
    fixture.runtime.owner.stop.store(true, Ordering::Release);
    for reader in readers {
        assert!(crate::pg::outage::is_attempt_ended(&reader.join().unwrap().unwrap_err()));
    }
    assert_eq!(fixture.runtime.owner.admission_waiters_for_test(), [0; 3]);
    held.finish();
    fixture.no_provider_io();
    assert_eq!(fixture.runtime.owner.failure(), None);
    fixture.runtime.owner.close();
}

#[test]
#[ignore = "requires isolated PostgreSQL for scheduler retention state"]
fn replacing_a_retired_provider_discards_its_runner_up_without_network_io() {
    let fixture = Fixture::new();
    let db = &fixture.runtime.db;
    let ctx = &fixture.ctx;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        on_db(db, |sql| {
            crate::chunks::set_deepest(sql, CACHED, "retired.invalid", 10)?;
            crate::chunks::set_runner_up(sql, CACHED, 100)?;
            Ok(())
        })
        .await
        .unwrap();
        let result = goes_back_furthest(ctx, db, CACHED, 0, (200, true)).await.unwrap();
        assert_eq!(result, (true, None, false));
        let saved = scheduler_reads::deepest_and_runner_up(db, CACHED.into()).await.unwrap();
        assert_eq!(saved, (Some(ctx.pool.host(0)), None));
    });
    fixture.no_provider_io();
    assert_eq!(fixture.runtime.owner.failure(), None);
    fixture.runtime.owner.close();
}

#[test]
#[ignore = "requires isolated PostgreSQL for chunk execution"]
fn only_the_current_claim_can_prune_older_days_on_an_empty_result() {
    let fixture = Fixture::new();
    let db = &fixture.runtime.db;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (old, current) = on_db(db, |sql| {
            let groups = [(EMPTY.to_owned(), i64::MIN)];
            let now = chrono::Utc::now().timestamp();
            assert_eq!(crate::chunks::add(sql, EMPTY, 20_000, 19_998)?, 3);
            let old = crate::chunks::claim(sql, &groups, "first.invalid", now)?.unwrap();
            assert!(crate::chunks::release(sql, &old)?);
            let current = crate::chunks::claim(sql, &groups, "second.invalid", now + 1)?.unwrap();
            assert_eq!(current.day, old.day);
            Ok((old, current))
        })
        .await
        .unwrap();
        let pending = || {
            on_db(db, |sql| {
                Ok(sql.exists(
                    "select 1 from backfill_chunks where grp = $1 and day < 20000 and state = 0",
                    vals![EMPTY],
                )?)
            })
        };
        finish_chunk(db, &old, (true, None, None), 0).await.unwrap();
        assert!(pending().await.unwrap());
        finish_chunk(db, &current, (true, None, None), 0).await.unwrap();
        assert!(!pending().await.unwrap());
    });
    fixture.no_provider_io();
    fixture.runtime.owner.close();
}

async fn serve_group(listener: tokio::net::TcpListener, response: &'static [u8]) {
    group_socket(listener, response).await;
}

async fn group_socket(
    listener: tokio::net::TcpListener,
    response: &[u8],
) -> tokio::io::BufReader<tokio::net::TcpStream> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = BufReader::new(socket);
    socket.get_mut().write_all(b"200 fixture\r\n").await.unwrap();
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("AUTHINFO USER "));
    socket.get_mut().write_all(b"281 authenticated\r\n").await.unwrap();
    line.clear();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(line.trim_end(), format!("GROUP {CACHED}"));
    socket.get_mut().write_all(response).await.unwrap();
    socket
}

#[test]
#[ignore = "requires isolated PostgreSQL for day claims"]
fn missing_group_releases_the_day_without_retry_delay_and_forgets_the_deepest_provider() {
    check_group_failure(true);
}

#[test]
#[ignore = "requires isolated PostgreSQL for day claims"]
fn transient_group_failure_rests_the_day_and_keeps_the_deepest_provider() {
    check_group_failure(false);
}

fn check_group_failure(missing: bool) {
    let fixture = Fixture::with_timeout(Duration::from_secs(5));
    let db = &fixture.runtime.db;
    let ctx = &fixture.ctx;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let now = chrono::Utc::now().timestamp();
        let host = ctx.pool.host(0);
        let claim = on_db(db, move |sql| {
            assert_eq!(crate::chunks::deepest(sql, CACHED)?, Some(host.clone()));
            assert_eq!(crate::chunks::add(sql, CACHED, 20_000, 20_000)?, 1);
            Ok(crate::chunks::claim(sql, &[(CACHED.to_owned(), i64::MIN)], &host, now)?.unwrap())
        })
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::from_std(fixture.unused_provider).unwrap();
        let reply: &[u8] = if missing { b"411 no such group\r\n" } else { b"403 temporary failure\r\n" };
        let server = tokio::spawn(serve_group(listener, reply));
        let result = run_chunk(ctx, &PassSettings::default(), db, &claim, 0, &mut |_| {}).await;
        let Err(error) = result else { panic!("failed GROUP must not finish the day") };
        assert_eq!(error.is::<NotCarried>(), missing);
        server.await.unwrap();
        let host = ctx.pool.host(0);
        let retry = on_db(db, move |sql| {
            let groups = [(CACHED.to_owned(), i64::MIN)];
            let after = chrono::Utc::now().timestamp();
            if missing {
                assert_eq!(crate::chunks::deepest(sql, CACHED)?, None);
                return Ok(crate::chunks::claim(sql, &groups, "alternate.invalid", now + 1)?.unwrap());
            }
            assert_eq!(crate::chunks::deepest(sql, CACHED)?, Some(host.clone()));
            let early = now + crate::chunks::FAIL_REST - 1;
            assert!(crate::chunks::claim(sql, &groups, &host, early)?.is_none());
            Ok(crate::chunks::claim(sql, &groups, &host, after + crate::chunks::FAIL_REST)?.unwrap())
        })
        .await
        .unwrap();
        assert_eq!(retry.day, claim.day);
    });
    fixture.runtime.owner.close();
}

#[test]
#[ignore = "requires isolated PostgreSQL for sweep execution"]
fn empty_group_initializes_the_cursor_and_finishes_only_this_providers_sweep() {
    let fixture = Fixture::with_timeout(Duration::from_secs(5));
    let db = &fixture.runtime.db;
    let ctx = &fixture.ctx;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let listener = tokio::net::TcpListener::from_std(fixture.unused_provider).unwrap();
        let server = tokio::spawn(serve_group(listener, b"211 0 101 100 example.scheduler.cached\r\n"));
        run_sweep(ctx, &PassSettings::default(), db, CACHED, 0, &mut |_| panic!("unexpected range")).await.unwrap();
        server.await.unwrap();
        let key = cursor_key(&ctx.pool, 0, CACHED);
        let saved = load_cursors(ctx, db, &key, CACHED, 0).await.unwrap().unwrap();
        assert_eq!(saved.backfill_cursor, 100);
        let host = ctx.pool.host(0);
        on_db(db, move |sql| {
            assert!(crate::chunks::swept(sql, CACHED, &host)?);
            assert!(!crate::chunks::swept(sql, CACHED, "alternate.invalid")?);
            Ok(())
        })
        .await
        .unwrap();
    });
    fixture.runtime.owner.close();
}

#[test]
#[ignore = "requires isolated PostgreSQL for sweep execution"]
fn only_a_missing_group_completes_the_sweep_without_a_cursor() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for (reply, missing) in [(b"411 no such group\r\n".as_slice(), true), (b"403 temporary failure\r\n", false)] {
        let fixture = Fixture::with_timeout(Duration::from_secs(5));
        let db = &fixture.runtime.db;
        let ctx = &fixture.ctx;
        rt.block_on(async {
            let listener = tokio::net::TcpListener::from_std(fixture.unused_provider).unwrap();
            let server = tokio::spawn(serve_group(listener, reply));
            let result =
                run_sweep(ctx, &PassSettings::default(), db, CACHED, 0, &mut |_| panic!("unexpected range")).await;
            server.await.unwrap();
            assert!(result.is_err_and(|err| err.is::<NotCarried>() == missing));
            let key = cursor_key(&ctx.pool, 0, CACHED);
            assert!(load_cursors(ctx, db, &key, CACHED, 0).await.unwrap().is_none());
            let host = ctx.pool.host(0);
            on_db(db, move |sql| {
                assert_eq!(crate::chunks::swept(sql, CACHED, &host)?, missing);
                assert!(!crate::chunks::swept(sql, CACHED, "alternate.invalid")?);
                Ok(())
            })
            .await
            .unwrap();
        });
        fixture.runtime.owner.close();
    }
}

#[test]
#[ignore = "requires isolated PostgreSQL for sweep execution"]
fn sweep_skips_a_confirmed_overview_hole_without_skipping_older_articles() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let fixture = Fixture::with_timeout(Duration::from_secs(5));
    let db = &fixture.runtime.db;
    let ctx = &fixture.ctx;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let listener = tokio::net::TcpListener::from_std(fixture.unused_provider).unwrap();
        let server = tokio::spawn(async move {
            let mut socket = group_socket(listener, b"211 10 101 110 example.scheduler.cached\r\n").await;
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert_eq!(line, "XOVER 108-110\r\n");
            socket.get_mut().write_all(b"224 overview follows\r\n.\r\n").await.unwrap();
        });
        let settings = PassSettings { batch_size: 3, ..Default::default() };
        let progress = run_sweep(ctx, &settings, db, CACHED, 0, &mut |_| {}).await.unwrap();
        server.await.unwrap();
        assert_eq!(progress.articles, 0);
        assert_eq!(progress.releases, 0);
        let key = cursor_key(&ctx.pool, 0, CACHED);
        let saved = load_cursors(ctx, db, &key, CACHED, 0).await.unwrap().unwrap();
        assert_eq!(saved.backfill_cursor, 107);
        let host = ctx.pool.host(0);
        on_db(db, move |sql| {
            assert!(!crate::chunks::swept(sql, CACHED, &host)?);
            Ok(())
        })
        .await
        .unwrap();
    });
    fixture.runtime.owner.close();
}

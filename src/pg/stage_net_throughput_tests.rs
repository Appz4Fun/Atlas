//! Opt-in end-to-end lease + mock BODY + settlement comparison under XOVER load.
use crate as atlas_api;
use crate::nntp::{BackgroundRead, Pool};
use crate::pg::stage_queue::{NetBegin, Queue, Settlement, Visit};
use crate::postprocess::{
    apply::{Applied, Lane},
    bodies::BodyFetcher,
    step::{BodyRequest, Got, ReleaseInfo},
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[path = "../../tests/common/nntp.rs"]
mod mock;

const CONNECTIONS: u32 = 8;
const WINDOW: Duration = Duration::from_secs(20);

fn run_worker(queue: &Queue, fetcher: &BodyFetcher, turn: &AtomicI64, start: Instant) -> Vec<f64> {
    let mut times = Vec::new();
    let now = || 1_800_000_000 + start.elapsed().as_secs() as i64;
    while start.elapsed() < WINDOW {
        let claim = queue.claim_net(now(), 1, 120, turn.fetch_add(1, Ordering::Relaxed)).unwrap().pop().unwrap();
        assert_eq!(queue.begin_net(&claim, now(), 900).unwrap(), NetBegin::Started { attempts: 0 });
        let id = claim.release_id();
        let release = ReleaseInfo { id, group: mock::GROUP.into(), size: 1 << 24, ..Default::default() };
        let request = BodyRequest { message_id: "<msg1@mock>".into(), file: "a.bin".into(), max_bytes: None };
        let before = Instant::now();
        let got = fetcher.fetch(&release, &request, &mut 0, before + Duration::from_secs(90), BackgroundRead::Capped);
        assert_eq!(got.unwrap(), Got::Body(vec![1; 8192]));
        times.push(before.elapsed().as_secs_f64());
        let applied = Applied {
            release_id: id,
            lane: Lane::Net,
            set_done: 8,
            net_steps: 8,
            net_attempts: Some(0),
            ..Default::default()
        };
        let visit = Visit::prepare(&claim, applied, [1; 32]).unwrap();
        assert_eq!(queue.settle(&claim, visit, now()).unwrap(), Settlement::Applied);
    }
    times
}

fn setting(name: &str, default: usize, max: usize) -> usize {
    let value = std::env::var(name).map_or(default, |raw| raw.parse().expect("expected a positive integer"));
    assert!((1..=max).contains(&value), "{name} must be in 1..={max}");
    value
}

#[test]
#[ignore = "large disposable PostgreSQL 18 + loopback provider throughput comparison"]
fn contended_net_throughput() {
    let arrivals = setting("ATLAS_BENCH_NET_ARRIVALS", 1, 100);
    let budget = setting("ATLAS_BENCH_NET_BUDGET", 120, 600);
    let workers = setting("ATLAS_BENCH_NET_WORKERS", 2, 16);
    let schema = crate::pg::testing::Schema::new().expect("ATLAS_PG_TEST_URL required");
    let runtime = super::runtime(&schema);
    let mut db = schema.pool.get().unwrap();
    db.batch_execute(include_str!("../../tests/fixtures/large_postprocess_queues.sql")).unwrap();
    let queue = Queue::for_owner(&runtime.owner).unwrap();
    let size = |db: &mut postgres::Client| -> i64 {
        db.query_one("select count(*) from pp_state where net_wanted", &[]).unwrap().get(0)
    };
    assert_eq!(size(&mut db), 217_000);
    let mut next = 5_397_001_i64;
    for trial in 1..=3 {
        let mut server = mock::Server::new(vec![mock::post(
            1,
            r#""a.bin" yEnc (1/1)"#,
            8192,
            mock::yenc_lined("a.bin", &[1; 8192]),
        )]);
        let settings = Arc::get_mut(&mut server).unwrap();
        settings.body_delay = Duration::from_millis(100);
        settings.xover_delay = Duration::from_millis(30);
        let mut provider = mock::mock(mock::spawn_server(server.clone()), "secret", CONNECTIONS, 1);
        provider.compress = Some(false);
        let pool = Arc::new(Pool::new(&[provider]));
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let fetcher = BodyFetcher::new(
            pool.clone(),
            rt.handle().clone(),
            Default::default(),
            crate::config::PostprocessConfig {
                body_connections: workers,
                body_fetches_per_minute: budget as i64,
                ..Default::default()
            },
            Default::default(),
        );
        let completed = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let foreground: Vec<_> = (0..CONNECTIONS * 2)
            .map(|_| {
                let pool = pool.clone();
                let completed = completed.clone();
                let stop = stop.clone();
                rt.spawn(async move {
                    while !stop.load(Ordering::Relaxed) {
                        assert_eq!(pool.fetch_headers(mock::GROUP, 1, 1).await.unwrap().len(), 1);
                        completed.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let ready = Instant::now();
        while pool.server_stats()[0].waiting < 2 || completed.load(Ordering::Relaxed) < 10 {
            assert!(ready.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }

        let initial = size(&mut db);
        let turn = AtomicI64::new(0);
        let before = completed.load(Ordering::Relaxed);
        let start = Instant::now();
        let mut times = std::thread::scope(|s| {
            let workers: Vec<_> =
                (0..workers).map(|_| s.spawn(|| run_worker(&queue, &fetcher, &turn, start))).collect();
            // Space arrivals throughout the claim window.
            for tick in 0..WINDOW.as_secs() * arrivals as u64 {
                let due = Duration::from_secs_f64(tick as f64 / arrivals as f64);
                std::thread::sleep(due.saturating_sub(start.elapsed()));
                assert_eq!(db.execute("update pp_state set net_wanted=true where release_id=$1", &[&next]).unwrap(), 1);
                next += 1;
            }
            workers.into_iter().flat_map(|w| w.join().unwrap()).collect::<Vec<_>>()
        });
        let seconds = start.elapsed().as_secs_f64();
        let overviews = completed.load(Ordering::Relaxed) - before;
        stop.store(true, Ordering::Relaxed);
        for task in foreground {
            rt.block_on(task).unwrap();
        }
        assert!(overviews > 0);
        let peak = server.peak.load(Ordering::Relaxed);
        assert!(peak <= CONNECTIONS as usize, "peak connections {peak}");
        assert_eq!(server.bodies_sent.load(Ordering::Relaxed), times.len());
        let pending = size(&mut db);
        assert_eq!(pending, initial + WINDOW.as_secs() as i64 * arrivals as i64 - times.len() as i64);
        times.sort_by(f64::total_cmp);
        // Process-wide cumulative histogram sums, read outside the timed work.
        for line in crate::metrics::render().lines() {
            if line.starts_with("atlas_function_duration_seconds_sum{")
                && (line.contains("nntp.background_")
                    || line.contains("stage.body_")
                    || line.contains("stage.fetch_body"))
            {
                println!("contended_timing trial={trial} {line}");
            }
        }
        println!(
            "contended_net {}",
            serde_json::json!({
                "arrivals_per_s": arrivals, "budget_per_minute": budget, "workers": workers,
                "trial": trial, "seconds_including_drain": seconds, "settled": times.len(),
                "initial": initial, "pending": pending, "net_per_s": times.len() as f64 / seconds,
                "xovers_per_s": overviews as f64 / seconds, "fetch_p50_s": times[times.len()/2],
                "fetch_p95_s": times[times.len()*95/100],
            })
        );
    }
    runtime.owner.close();
}

#[test]
fn recent_bodies_reuse_only_complete_reads_of_the_same_release() {
    let server =
        mock::Server::new(vec![mock::post(1, r#""a.bin" yEnc (1/1)"#, 8192, mock::yenc_lined("a.bin", &[1; 8192]))]);
    let mut provider = mock::mock(mock::spawn_server(server.clone()), "secret", CONNECTIONS, 1);
    provider.compress = Some(false);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let fetcher = BodyFetcher::new(
        Arc::new(Pool::new(&[provider])),
        rt.handle().clone(),
        Default::default(),
        crate::config::PostprocessConfig { body_fetches_per_minute: 6000, ..Default::default() },
        Default::default(),
    );
    let request = BodyRequest { message_id: "<msg1@mock>".into(), file: "a.bin".into(), max_bytes: None };
    for (id, expected) in [(1, 1), (1, 1), (2, 2)] {
        let release = ReleaseInfo { id, group: mock::GROUP.into(), size: 1 << 24, ..Default::default() };
        let got =
            fetcher.fetch(&release, &request, &mut 0, Instant::now() + Duration::from_secs(10), BackgroundRead::Capped);
        assert_eq!(got.unwrap(), Got::Body(vec![1; 8192]));
        assert_eq!(server.bodies_sent.load(Ordering::Relaxed), expected);
    }
}

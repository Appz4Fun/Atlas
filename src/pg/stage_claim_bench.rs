//! Paired admission and settlement benchmark. The stage outcomes are synthetic.
use super::{NOW, plans};
use crate::pg::{
    stage_queue::{NetBegin, Queue, Settlement, Visit},
    stage_queue_tests::runtime,
    testing::Schema,
};
use crate::postprocess::apply::{Applied, Lane};
use std::{
    sync::atomic::{AtomicI64, Ordering},
    thread,
    time::{Duration, Instant},
};

const BATCHES: i64 = 100;
const FIRST_ARRIVAL: i64 = 5_400_001;
const WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Work {
    ids: Vec<i64>,
    claims_us: Vec<u128>,
}

impl Work {
    fn report(&mut self, seconds: f64) -> serde_json::Value {
        self.ids.sort_unstable();
        assert!(self.ids.windows(2).all(|pair| pair[0] != pair[1]));
        self.claims_us.sort_unstable();
        let n = self.claims_us.len();
        serde_json::json!({
            "settled": self.ids.len(),
            "per_second": self.ids.len() as f64 / seconds,
            "claims": n,
            "claim_p50_us": self.claims_us[n / 2],
            "claim_p95_us": self.claims_us[95 * n / 100],
        })
    }
}

fn worker(queue: &Queue, lane: Lane, turn: &AtomicI64, start: Instant) -> Work {
    let mut work = Work::default();
    while start.elapsed() < WINDOW {
        let begin = Instant::now();
        let claims = match lane {
            Lane::Db => queue.claim_batch(NOW, 8, 3600, turn.fetch_add(8, Ordering::Relaxed), false),
            Lane::Net => queue.claim_net(NOW, 1, 3600, turn.fetch_add(1, Ordering::Relaxed)),
        }
        .unwrap();
        work.claims_us.push(begin.elapsed().as_micros());
        assert!(!claims.is_empty());
        for claim in claims {
            let id = claim.release_id();
            let mut outcome = Applied { release_id: id, lane, net_steps: 8, ..Default::default() };
            match lane {
                Lane::Db => {
                    outcome.set_done = 4;
                    // Keep existing network work and admit one in twenty other rows.
                    if (5_180_001..=5_200_000).contains(&id) || id % 20 == 0 {
                        outcome.net_mask = 8;
                    }
                }
                Lane::Net => {
                    assert_eq!(queue.begin_net(&claim, NOW, 900).unwrap(), NetBegin::Started { attempts: 0 });
                    outcome.set_done = 8;
                    outcome.net_attempts = Some(0);
                }
            }
            let visit = Visit::prepare(&claim, outcome, [0; 32]).unwrap();
            assert_eq!(queue.settle(&claim, visit, NOW).unwrap(), Settlement::Applied);
            work.ids.push(id);
        }
    }
    work
}

fn trial(queue: &Queue, client: &mut postgres::Client) {
    let mut db = Work::default();
    let mut net = Work::default();
    let db_turn = AtomicI64::new(0);
    let net_turn = AtomicI64::new(0);
    let start = Instant::now();
    let mut admission = Duration::ZERO;
    thread::scope(|scope| {
        let workers = [Lane::Db, Lane::Db, Lane::Db, Lane::Db, Lane::Net, Lane::Net].map(|lane| {
            let turn = if lane == Lane::Db { &db_turn } else { &net_turn };
            scope.spawn(move || (lane, worker(queue, lane, turn, start)))
        });
        // Re-admit existing, inactive releases to isolate queue insert speed.
        for n in 0..BATCHES {
            thread::sleep((Duration::from_millis(100 * n as u64)).saturating_sub(start.elapsed()));
            let begin = Instant::now();
            let count = client
                .execute(
                    "insert into pp_queue(release_id,due_at)
                     select i,$2 from generate_series($1::bigint,$1::bigint+7) i",
                    &[&(FIRST_ARRIVAL + n * 8), &NOW],
                )
                .unwrap();
            assert_eq!(count, 8);
            admission += begin.elapsed();
        }
        for worker in workers {
            let (lane, work) = worker.join().unwrap();
            let lane = if lane == Lane::Db { &mut db } else { &mut net };
            lane.ids.extend(work.ids);
            lane.claims_us.extend(work.claims_us);
        }
    });
    let seconds = start.elapsed().as_secs_f64();
    let row = client
        .query_one(
            "select (select count(*) from pp_queue), (select count(*) from pp_state where net_wanted),
         (select count(*) from native_operations)",
            &[],
        )
        .unwrap();
    let db_delta = row.get::<_, i64>(0) - 5_200_000;
    let net_delta = row.get::<_, i64>(1) - 217_000;
    assert_eq!(db_delta, BATCHES * 8 - db.ids.len() as i64);
    assert_eq!(row.get::<_, i64>(2), (db.ids.len() + net.ids.len()) as i64);
    let admissions = db.ids.iter().filter(|&&id| !(5_180_001..=5_200_000).contains(&id) && id % 20 == 0).count();
    assert_eq!(net_delta, admissions as i64 - net.ids.len() as i64);
    let report = serde_json::json!({
        "original": queue.compare_original, "seconds": seconds,
        "db": db.report(seconds), "net": net.report(seconds),
        "db_arrivals": BATCHES * 8, "net_arrivals": admissions,
        "admission_ms": admission.as_millis(), "db_delta": db_delta, "net_delta": net_delta,
    });
    println!("native_large_claim_throughput {report}");

    // Restore every touched row to the seed distribution between paired trials.
    let mut ids = db.ids;
    ids.extend(net.ids);
    ids.extend(FIRST_ARRIVAL..FIRST_ARRIVAL + BATCHES * 8);
    ids.sort_unstable();
    ids.dedup();
    let mut tx = client.transaction().unwrap();
    for sql in [
        "delete from pp_queue where release_id=any($1)",
        "insert into pp_queue(release_id,due_at,recovery_candidate)
         select i,1+i/50,i%100=0 from unnest($1::bigint[]) i where i<=5200000",
        "delete from pp_state where release_id=any($1)",
        "insert into pp_state(release_id,net_wanted,net_rank,net_left)
         select i,i<=5397000,(i%100=0)::int,8 from unnest($1::bigint[]) i where i>5180000",
        "update releases set native_work_revision=1 where id=any($1)",
    ] {
        tx.execute(sql, &[&ids]).unwrap();
    }
    tx.execute("delete from native_operations", &[]).unwrap();
    tx.commit().unwrap();
}

#[test]
#[ignore = "Requires an isolated PostgreSQL 18 database with space for several million releases"]
fn native_large_claim_throughput() {
    let schema = Schema::new().expect("set ATLAS_PG_TEST_URL to a disposable database");
    let runtime = runtime(&schema);
    let mut client = schema.pool.get().unwrap();
    client.batch_execute(include_str!("../../tests/fixtures/large_postprocess_queues.sql")).unwrap();
    let mut queue = Queue::for_owner(&runtime.owner).unwrap();
    for original in [true, false] {
        queue.compare_original = original;
        for (name, plan) in plans(&queue, &mut client) {
            println!("original={original} {name}\n{plan}");
        }
    }
    for original in [true, false, false, true, true, false] {
        queue.compare_original = original;
        trial(&queue, &mut client);
    }
    runtime.owner.close();
}

//! Manual, paired benchmark. No NET consumers, external services or simulated acknowledgements.
use super::{Fixture, now};
use crate::parser::{Article, Release};
use crate::postprocess::native::workers::{Dispatch, LaneCounters, Runner, WalkProgress, Workers, spawn};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

const WORKERS: usize = 4;
const WARMUP: i64 = 100;
const BACKLOG: i64 = 500;
const STREAM: i64 = 1000;
const BATCH: i64 = 10;

fn release(id: i64) -> Release {
    let kind = id % 5;
    let opaque = matches!(kind, 1 | 3);
    let name = if opaque { format!("a04f79e73bf8d2c7{id:016x}") } else { format!("Example.{id}.S01E02.1080p.WEB-DL") };
    let file = if opaque { format!("{name}.bin") } else { format!("{name}.mkv") };
    let total = if kind == 1 { 1 } else { 3 };
    let present = if kind == 2 { 2 } else { total };
    let articles = (1..=present)
        .map(|part| Article {
            message_id: format!("<{id}.{part}@fixture.invalid>"),
            filename: Some(file.clone()),
            subject: format!("\"{file}\" yEnc ({part}/{total})"),
            part: Some(part),
            total_parts: Some(total),
            bytes: if kind == 3 { 1_500_000_000 } else { 750_000 },
            ..Default::default()
        })
        .collect();
    Release {
        name,
        group: "alt.binaries.teevee".into(),
        is_obfuscated: opaque,
        complete: present == total,
        articles,
        ..Default::default()
    }
}

fn save(f: &Fixture, start: i64, count: i64, timestamp: i64) {
    let rows = (start..start + count).map(release).collect::<Vec<_>>();
    f.runtime()
        .owner
        .with(|client| {
            crate::pg::release_writer::save(client, &rows, timestamp)?;
            Ok(())
        })
        .expect("admit fixture releases");
}

fn start(f: &Fixture) -> Workers {
    let owner = &f.runtime().owner;
    let runner = Arc::new(
        Runner::new(owner, &f.config, Arc::new(crate::nntp::Pool::new(&[])), f.handle.handle().clone()).unwrap(),
    );
    let steps = &runner.steps;
    assert_ne!(steps.database & steps.enabled, 0);
    assert_ne!(steps.network & steps.enabled, 0);
    f.queue().seed(steps.enabled, &steps.stamps, now()).unwrap();
    assert_eq!(f.queue().walk_tick(now()).unwrap(), WalkProgress::Finished);
    let lanes = Arc::new(LaneCounters::new(steps.enabled as u64).unwrap());
    let dispatch = Arc::new(Dispatch {
        runner,
        lanes: lanes.clone(),
        walk: Mutex::new(crate::postprocess::bodies::TokenBucket::new()),
        database_turn: Default::default(),
        network_turn: AtomicI64::new(0),
        par2_ready: AtomicBool::new(false),
        par2_maintenance_reported: AtomicBool::new(false),
    });
    let mut workers = Workers { owner: owner.clone(), handles: Some(Vec::new()), lanes };
    for id in 0..WORKERS {
        let dispatch = dispatch.clone();
        workers
            .handles
            .as_mut()
            .unwrap()
            .push(spawn(owner, format!("atlas-native-db-{id}"), move || dispatch.database()).unwrap());
    }
    workers
}

fn drain(f: &Fixture) {
    let deadline = Instant::now() + Duration::from_secs(450);
    let mut observer = f.observer.get().unwrap();
    loop {
        assert!(!f.runtime().owner.stop.load(Ordering::Acquire), "worker stopped during benchmark");
        assert!(Instant::now() < deadline, "queue failed to drain");
        if !observer.query_one("select exists(select 1 from pp_queue)", &[]).unwrap().get::<_, bool>(0) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn measure(paced: bool) {
    let f = Fixture::open_with_workers(300, Some(WORKERS));
    let mut observer = f.observer.get().unwrap();
    // Production prepares the matcher before DB work. An unbuilt index
    // makes every lookup transient, deferring the entire sample for 5 min.
    f.runtime()
        .owner
        .with(|client| {
            let mut tx = client.transaction()?;
            assert!(matches!(
                crate::pg::predb_cache::advance_in(&mut tx, 10)?,
                crate::pg::predb_cache::BuildStatus::Ready(_)
            ));
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    let workers = start(&f);
    let stamp = now() - 86400;
    save(&f, 0, WARMUP, stamp);
    drain(&f);
    let warm_claims = workers.lanes.queue_taken.load(Ordering::Relaxed);
    let warm_receipts: i64 = observer.query_one("select count(*) from native_operations", &[]).unwrap().get(0);

    // Test-only clocks in the disposable schema. Both events are transactional.
    // A repeated queue insertion for one release retains its original entry time.
    observer.batch_execute(
        "create unlogged table timing(id bigint primary key, entered timestamptz, finished timestamptz, operation_id bytea, recovery boolean);
         create function trace_queue() returns trigger language plpgsql as $$
         begin
             if tg_op = 'INSERT' then
                 insert into timing values(new.release_id,clock_timestamp(),null,null,new.recovery_candidate)
                 on conflict(id) do update set finished=null;
             else
                 update timing set finished=clock_timestamp(),operation_id=old.logical_operation_id where id=old.release_id;
             end if;
             return null;
         end $$;
         create trigger trace_queue after insert or delete on pp_queue for each row execute function trace_queue()",
    ).unwrap();

    // Grow one in five before releasing the tied backlog. Use a single transaction
    // across both saves to avoid racing a claim on the partially written file.
    let mut backlog = (WARMUP..WARMUP + BACKLOG).map(release).collect::<Vec<_>>();
    let growth = backlog
        .iter_mut()
        .skip(4)
        .step_by(5)
        .map(|row| {
            let mut tail = row.clone();
            tail.articles = row.articles.split_off(2);
            row.complete = false;
            tail
        })
        .collect::<Vec<_>>();
    f.runtime()
        .owner
        .with(|client| {
            let mut tx = client.transaction()?;
            crate::pg::release_writer::save_in(&mut tx, &backlog, stamp)?;
            crate::pg::release_writer::save_in(&mut tx, &growth, stamp)?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
    let start = Instant::now();
    let mut save_time = Duration::ZERO;
    for offset in (0..STREAM).step_by(BATCH as usize) {
        if paced {
            std::thread::sleep(Duration::from_millis(offset as u64 * 20).saturating_sub(start.elapsed()));
        }
        let before = Instant::now();
        save(&f, WARMUP + BACKLOG + offset, BATCH, stamp + offset / 50);
        save_time += before.elapsed();
    }
    if paced {
        std::thread::sleep(Duration::from_millis(STREAM as u64 * 20).saturating_sub(start.elapsed()));
    }
    let admitted = start.elapsed().as_secs_f64();
    let snapshot = observer
        .query_one(
            &format!(
                "select count(*),coalesce(max(extract(epoch from clock_timestamp()-entered)),0)::float8,
                coalesce(max(extract(epoch from clock_timestamp()-entered)) filter(where {}),0)::float8
         from timing t join pp_queue q on q.release_id=t.id where finished is null",
                crate::pg::stage_stats::DB_READY
            ),
            &[&now()],
        )
        .unwrap();
    let pending: i64 = snapshot.get(0);
    let oldest: f64 = snapshot.get(1);
    drain(&f);
    let elapsed = start.elapsed().as_secs_f64();
    let claims = workers.lanes.queue_taken.load(Ordering::Relaxed) - warm_claims;
    workers.finish().unwrap();

    let times = observer
        .query_one(
            "select count(*), percentile_cont(0.5) within group(order by extract(epoch from finished-entered)::float8),
                percentile_cont(0.95) within group(order by extract(epoch from finished-entered)::float8)
         , count(distinct op.operation_id),count(*) filter(where recovery)
         from timing left join native_operations op using(operation_id) where finished is not null",
            &[],
        )
        .unwrap();
    let settled: i64 = times.get(0);
    assert_eq!(settled, BACKLOG + STREAM);
    assert_eq!(times.get::<_, i64>(3), settled, "missing or repeated receipt");
    assert_eq!(times.get::<_, i64>(4), settled / 5, "missing recovery workload");
    let ready: i64 = observer
        .query_one(
            &format!(
                "select count(*) from timing t join pp_state s on s.release_id=t.id where {}",
                crate::pg::stage_stats::NET_READY
            ),
            &[&now()],
        )
        .unwrap()
        .get(0);
    assert!(ready > 0, "no NET-ready work");
    let receipts =
        observer.query_one("select count(*) from native_operations", &[]).unwrap().get::<_, i64>(0) - warm_receipts;
    assert!(receipts >= settled);
    let state = observer
        .query_one(
            "select count(r.id),count(*) filter(where s.done<>0),count(*) filter(where s.failed<>0),
                count(*) filter(where s.net_wanted),count(*) filter(where not r.complete),
                md5(string_agg(json_build_array(r.name,r.display_name,r.parts,r.complete,c.category,
                    s.done,s.failed,s.net_left,s.net_wanted)::text,',' order by r.name))
         from timing t left join releases r on r.id=t.id left join pp_state s on s.release_id=t.id
         left join release_category c on c.release_id=t.id",
            &[],
        )
        .unwrap();
    assert_eq!(state.get::<_, i64>(0), settled);
    assert!(state.get::<_, i64>(1) > 0 && state.get::<_, i64>(3) > 0);
    assert_eq!(state.get::<_, i64>(4), settled / 5);
    let report = serde_json::json!({
        "workers": WORKERS, "backlog": BACKLOG, "stream": STREAM,
        "ingest_seconds": admitted, "admitted_per_s": STREAM as f64 / admitted,
        "save_seconds": save_time.as_secs_f64(), "pending_after_ingest": pending,
        "queue_slope_per_s": (pending - BACKLOG) as f64 / admitted, "oldest_pending_s": oldest,
        "oldest_ready_s": snapshot.get::<_,f64>(2), "net_ready": ready, "recovery": times.get::<_,i64>(4),
        "elapsed_s": elapsed, "durable_per_s": settled as f64 / elapsed,
        "settled": settled, "receipts": receipts, "claims": claims,
        "requeues": receipts - settled, "p50_s": times.get::<_,f64>(1), "p95_s": times.get::<_,f64>(2),
        "with_step_done": state.get::<_,i64>(1), "with_step_failed": state.get::<_,i64>(2),
        "net_wanted": state.get::<_,i64>(3), "incomplete": state.get::<_,i64>(4),
        "state": state.get::<_,String>(5)
    });
    let home = std::path::PathBuf::from(std::env::var_os("ATLAS_HOME").unwrap());
    std::fs::write(home.join("throughput.json"), report.to_string()).unwrap();
}

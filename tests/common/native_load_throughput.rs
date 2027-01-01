//! Opt-in paired native DB + NET benchmark. Only the untouched middle of the
//! queues is padding. Every executed release has real article and file rows.
use super::{Fixture, now};
use crate as atlas_api;
use crate::nntp::Pool;
use crate::parser::{Article, Release};
use crate::postprocess::native::workers::{Dispatch, LaneCounters, Runner, WalkProgress, Workers, spawn};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

#[path = "nntp.rs"]
mod mock;

const DB_WORKERS: usize = 4;
const CONNECTIONS: [u32; 2] = [6, 4];
const BATCH: i64 = 100;

fn packet(id: i64) -> Vec<u8> {
    use md5::{Digest, Md5};
    let mut desc = crate::par2::file_desc_packet(&format!("Example.{id}.S01E02.1080p.WEB-DL.mkv"), 4_500_000_000);
    let mut body = 262_144u64.to_le_bytes().to_vec();
    body.extend(1u32.to_le_bytes());
    body.extend(&desc[64..80]);
    let set = Md5::digest(&body);
    desc[32..48].copy_from_slice(&set);
    let mut main = b"PAR2\0PKT".to_vec();
    main.extend(((64 + body.len()) as u64).to_le_bytes());
    main.extend([0; 16]);
    main.extend(set);
    main.extend(b"PAR 2.0\0Main\0\0\0\0");
    main.extend(body);
    for packet in [&mut main, &mut desc] {
        let hash = Md5::digest(&packet[32..]);
        packet[16..32].copy_from_slice(&hash);
    }
    main.extend(desc);
    main
}

fn release(id: i64, seed_count: i64) -> Release {
    let opaque = id <= seed_count || id % 50 == 0;
    let name = if opaque { format!("b04f79e73bf8d2c7{id:016x}") } else { format!("Example.{id}.S01E02.1080p.WEB-DL") };
    let file = if opaque { format!("{name}.bin") } else { format!("{name}.mkv") };
    let mut articles = (1..=3)
        .map(|part| Article {
            message_id: format!("<{id}.{part}@fixture.invalid>"),
            filename: Some(file.clone()),
            subject: format!("\"{file}\" yEnc ({part}/3)"),
            part: Some(part),
            total_parts: Some(3),
            bytes: if opaque { 1_500_000_000 } else { 750_000 },
            ..Default::default()
        })
        .collect::<Vec<_>>();
    if opaque {
        articles.push(Article {
            message_id: format!("<msg{id}@mock>"),
            filename: Some(format!("{name}.par2")),
            subject: format!("\"{name}.par2\" yEnc (1/1)"),
            part: Some(1),
            total_parts: Some(1),
            bytes: packet(id).len() as i64,
            ..Default::default()
        });
    }
    Release {
        name,
        group: "alt.binaries.teevee".into(),
        is_obfuscated: opaque,
        complete: true,
        articles,
        ..Default::default()
    }
}

fn save(f: &Fixture, start: i64, count: i64, stamp: i64, seed_count: i64) -> Duration {
    let rows = (start..start + count).map(|id| release(id, seed_count)).collect::<Vec<_>>();
    let before = Instant::now();
    f.runtime()
        .owner
        .with_ingest(|client| {
            let wait = before.elapsed();
            let stats = crate::pg::release_writer::save(client, &rows, stamp)?;
            assert_eq!(stats.releases, count as u64);
            assert_eq!(stats.parts, rows.iter().map(|row| row.articles.len() as u64).sum::<u64>());
            Ok(wait)
        })
        .expect("admit native release batch")
}

fn seed(f: &Fixture, runner: &Runner, small: bool, seed_count: i64, width: i64) -> i64 {
    let owner = &f.runtime().owner;
    let steps = &runner.steps;
    f.queue().seed(steps.enabled, &steps.stamps, now()).unwrap();
    assert_eq!(f.queue().walk_tick(now()).unwrap(), WalkProgress::Finished);
    owner
        .with(|c| {
            c.batch_execute(
                "create table explorer_predb_titles(id bigint primary key, title text, category text,
            size_bytes bigint, pre_at bigint, nuked bigint);
            create table explorer_predb_title_keys(key bigint,title_id bigint,primary key(key,title_id))",
            )?;
            Ok(())
        })
        .unwrap();

    let stamp = now() - 86400;
    // Put real work at both ends of the release-id index before filling the
    // middle. Generate NET work through the real DB runner and settlement.
    for i in (0..seed_count / 2).step_by(128) {
        save(f, 1 + i, 128.min(seed_count / 2 - i), stamp, seed_count);
    }
    owner
        .with(|c| {
            c.batch_execute("select setval(pg_get_serial_sequence('releases','id'),8000000)")?;
            Ok(())
        })
        .unwrap();
    for i in (0..seed_count / 2).step_by(128) {
        save(f, seed_count / 2 + 1 + i, 128.min(seed_count / 2 - i), stamp, seed_count);
    }
    for _ in 0..seed_count {
        assert!(f.visit(runner));
    }
    let mut db = f.observer.get().unwrap();
    assert_eq!(count(&mut db, "select count(*) from pp_state where net_wanted"), seed_count);

    for i in (0..width).step_by(100) {
        let age = if i < width / 2 { 3600 } else { -3600 };
        save(f, seed_count + 1 + i, 100, stamp - age + if width > 6000 { i / 100 } else { 0 }, seed_count);
    }
    // No production schema or shared session. All rows are private to the child.
    let (db_rows, net_rows) = if small { (20000, 2000) } else { (6700000, 270000) };
    let mid = 100000 + db_rows;
    let end = mid + net_rows;
    db.batch_execute(&format!(
        "
        select set_config('atlas.helper_epoch',encode(epoch,'hex'),false) from native_runtime_current where singleton;
        alter table releases disable trigger user;
        insert into releases(id,group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated)
        select i,'bench.example',false,int8send(i),'Benchmark.'||i,'poster','',true
        from generate_series(100000::bigint,{end}-1) i;
        alter table releases enable trigger user;
        insert into pp_queue(release_id,due_at,recovery_candidate)
        select i,{stamp}+(i%100),false from generate_series(100000::bigint,{mid}-1) i;
        insert into pp_state(release_id,net_wanted,net_rank,net_left)
        select i,true,(i%100=0)::int,8 from generate_series({mid}::bigint,{end}-1) i;
        update pp_queue set lease_token=nextval('pp_queue_lease_token_seq'),lease_until={stamp}+172800
        where release_id between 100000 and 100003;
        update pp_state set native_net_token=nextval('pp_queue_lease_token_seq'),native_net_until={stamp}+172800
        where release_id in ({mid},{mid}+1);
        analyze releases;
        analyze pp_queue;
        analyze pp_state;
        create unlogged table settled_net(id bigint, operation_id bytea);
        create function trace_net() returns trigger language plpgsql as $$
        begin
            insert into settled_net values(old.release_id,old.native_net_operation_id);
            return null;
        end $$;
        create trigger trace_net after update on pp_state for each row
            when (old.native_net_operation_id is not null and new.native_net_operation_id is null)
            execute function trace_net();
        create unlogged table discharged(id bigint, recovery boolean, operation_id bytea);
        create function trace_discharge() returns trigger language plpgsql as $$
        begin
            insert into discharged values(old.release_id,old.recovery_candidate,old.logical_operation_id);
            return null;
        end $$;
        create trigger trace_discharge after delete on pp_queue for each row execute function trace_discharge();
    "
    ))
    .unwrap();
    seed_count + width + 1
}

fn count(db: &mut postgres::Client, sql: &str) -> i64 {
    db.query_one(sql, &[]).unwrap().get(0)
}

fn providers(seed_count: i64, ceiling: i64) -> (Arc<Pool>, Vec<Arc<mock::Server>>) {
    let mut servers = Vec::new();
    let mut config = Vec::new();
    for (i, connections) in CONNECTIONS.into_iter().enumerate() {
        let posts = (1..=ceiling)
            .filter(|&id| id <= seed_count || id % 50 == 0)
            .filter(|&id| id % 17 != 0)
            .map(|id| {
                let file = format!("b04f79e73bf8d2c7{id:016x}.par2");
                let packet = packet(id);
                mock::post(
                    id as u64,
                    &format!("\"{file}\" yEnc (1/1)"),
                    packet.len() as u64,
                    mock::yenc_lined(&file, &packet),
                )
            })
            .collect();
        let mut server = mock::Server::new(posts);
        let settings = Arc::get_mut(&mut server).unwrap();
        settings.max_conns = connections as usize;
        settings.body_delay = Duration::from_millis(150);
        settings.xover_delay = Duration::from_millis([150, 30][i]);
        settings.any_group = true;
        let mut provider = mock::mock(mock::spawn_server(server.clone()), "secret", connections, 1);
        provider.compress = Some(false);
        config.push(provider);
        servers.push(server);
    }
    (Arc::new(Pool::new(&config)), servers)
}

fn start(runner: Arc<Runner>) -> Workers {
    let owner = runner.owner.clone();
    let lanes = Arc::new(LaneCounters::new(runner.steps.enabled as u64).unwrap());
    let dispatch = Arc::new(Dispatch {
        runner,
        lanes: lanes.clone(),
        walk: Mutex::new(crate::postprocess::bodies::TokenBucket::new()),
        database_turn: Default::default(),
        network_turn: AtomicI64::new(0),
        par2_ready: AtomicBool::new(false),
        par2_maintenance_reported: AtomicBool::new(false),
    });
    let mut handles = Vec::new();
    for i in 0..DB_WORKERS {
        let dispatch = dispatch.clone();
        handles.push(spawn(&owner, format!("atlas-native-db-{i}"), move || dispatch.database()).unwrap());
    }
    for i in 0..dispatch.runner.config.postprocess.body_connections {
        let dispatch = dispatch.clone();
        handles.push(spawn(&owner, format!("atlas-native-net-{i}"), move || dispatch.network()).unwrap());
    }
    Workers { owner, handles: Some(handles), lanes }
}

struct StopLinker<'a>(&'a AtomicBool);

impl Drop for StopLinker<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

pub fn measure(case: &str) {
    let small = case.contains("small");
    let long = case.contains("long");
    let minutes = std::env::var("ATLAS_BENCH_MINUTES").map_or(30, |v| v.parse::<i64>().unwrap());
    assert!((5..=30).contains(&minutes));
    let seed_count = if long { minutes * 400 } else { 256 };
    let width = if long {
        minutes * 15_000
    } else if small {
        2000
    } else {
        6000
    };
    let window = Duration::from_secs(if long {
        minutes as u64 * 60
    } else if small {
        10
    } else {
        30
    });
    let workers = std::env::var("ATLAS_BENCH_NET_WORKERS").map_or(2, |v| v.parse::<usize>().unwrap());
    let rpm = std::env::var("ATLAS_BENCH_NET_BUDGET")
        .map_or(if workers == 2 { 120 } else { 300 }, |v| v.parse::<i64>().unwrap());
    assert!((1..=64).contains(&workers) && rpm > 0);
    let mut f = Fixture::open_with_workers(300, Some(DB_WORKERS));
    f.config.remux_tiers_only = true;
    f.config.postprocess.body_connections = workers;
    f.config.postprocess.body_fetches_per_minute = rpm;
    f.config.postprocess.body_min_size_bytes = 1 << 30;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    let (pool, servers) =
        providers(seed_count, if long { seed_count + width + (window.as_secs() / 2) as i64 * BATCH } else { 10000 });
    let owner = f.runtime().owner.clone();
    let runner = Arc::new(Runner::new(&owner, &f.config, pool.clone(), rt.handle().clone()).unwrap());
    let first = seed(&f, &runner, small, seed_count, width);
    let mut db = f.observer.get().unwrap();
    if !small {
        // Give random digest insertions a pre-existing B-tree rather than a fresh root.
        db.batch_execute(
            "with prior as (
                insert into linker_source_blocks(group_name,day,generation,seq,digest,rows,scanned,complete)
                values('aged.example',1,sha256('old'),0,sha256('old'),1000000,1000000,true) returning id
            )
            insert into linker_staged_rows(source,ordinal,message_key,legacy_hash,message_id,poster,posted,
                group_id,article_number,bytes,lines)
            select prior.id,i,sha256(int8send(i)),i,int8send(i),'poster',i,1,i,1024,4
            from prior cross join generate_series(1::bigint,1000000) i;
            analyze linker_staged_rows",
        )
        .unwrap();
    }
    let db_count = "select count(*) from pp_queue";
    let net_count = "select count(*) from pp_state where net_wanted";
    let initial_db = count(&mut db, db_count);
    let initial_net = count(&mut db, net_count);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_linker = AtomicBool::new(false);
    let completed = Arc::new(AtomicUsize::new(0));
    let errors = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for (i, connections) in CONNECTIONS.into_iter().enumerate() {
        for _ in 0..connections * 2 {
            let pool = pool.clone();
            let stop = stop.clone();
            let completed = completed.clone();
            let errors = errors.clone();
            tasks.push(rt.spawn(async move {
                while !stop.load(Relaxed) {
                    match pool.xover_on(i, mock::GROUP, 1, 16).await {
                        Ok(rows) => {
                            assert_eq!(rows.len(), 16);
                            completed.fetch_add(1, Relaxed);
                        }
                        Err(_) => {
                            errors.fetch_add(1, Relaxed);
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }));
        }
    }
    super::wait("both providers under XOVER load", || {
        pool.server_stats().iter().all(|s| s.waiting > 0) && servers.iter().all(|s| s.xovers.load(Relaxed) > 0)
    });
    let before = completed.load(Relaxed);
    let mut waits = Vec::new();
    let mut save_time = Duration::ZERO;
    let t = Instant::now();
    let ((staged, page_p95, page_total), lanes) = std::thread::scope(|scope| {
        let linker = scope.spawn(|| crate::pg::native_load_linker::run(owner.clone(), &stop_linker));
        let shutdown = StopLinker(&stop_linker);
        let lanes = start(runner.clone());
        let stamp = now() - 3600;
        for batch in 0..window.as_secs() / 2 {
            std::thread::sleep(Duration::from_secs(batch * 2).saturating_sub(t.elapsed()));
            if t.elapsed() >= window {
                break;
            }
            assert!(!owner.stop.load(Relaxed));
            let before = Instant::now();
            waits.push(
                save(
                    &f,
                    first + batch as i64 * BATCH,
                    BATCH,
                    stamp + if long { (batch * 2) as i64 } else { 0 },
                    seed_count,
                )
                .as_secs_f64(),
            );
            save_time += before.elapsed();
        }
        std::thread::sleep(window.saturating_sub(t.elapsed()));
        drop(shutdown);
        (linker.join().unwrap(), lanes)
    });
    let counters = lanes.lanes.clone();
    lanes.finish().unwrap();
    stop.store(true, Relaxed);
    let elapsed = t.elapsed().as_secs_f64();
    let overviews = completed.load(Relaxed) - before;
    for task in tasks {
        rt.block_on(task).unwrap();
    }
    let pending_db = count(&mut db, db_count);
    let pending_net = count(&mut db, net_count);
    let removed = count(&mut db, "select count(*) from discharged");
    let receipts = count(
        &mut db,
        "select count(distinct operation_id) from discharged join native_operations using(operation_id)",
    );
    let recovery = count(&mut db, "select count(*) from discharged where recovery");
    let categories = count(&mut db, "select count(*) from discharged d join release_category c on c.release_id=d.id");
    let par2 = crate::postprocess::step::mask(crate::archive::steps::PAR2_STEP);
    let inventories =
        count(&mut db, "select count(distinct release_id) from par2_files where complete<>0 and sealed<>0");
    let net_done = count(
        &mut db,
        &format!(
            "select count(*) from pp_state where release_id in (select id from settled_net join native_operations using(operation_id)) and (done & {par2})<>0"
        ),
    );
    let net_failed = count(
        &mut db,
        &format!(
            "select count(*) from pp_state where release_id in (select id from settled_net join native_operations using(operation_id)) and (failed & {par2})<>0"
        ),
    );
    let admitted = waits.len() as i64 * BATCH;
    let served = servers.iter().map(|s| s.bodies_sent.load(Relaxed)).sum::<usize>();
    let requested = servers.iter().map(|s| s.body_requests.load(Relaxed)).sum::<usize>();
    let heads = servers.iter().map(|s| s.head_requests.load(Relaxed)).sum::<usize>();
    let stats = servers.iter().map(|s| s.stat_requests.load(Relaxed)).sum::<usize>();
    let articles = servers.iter().map(|s| s.article_requests.load(Relaxed)).sum::<usize>();
    let refused = servers.iter().map(|s| s.refused.load(Relaxed)).sum::<usize>();
    let net_finished = counters.net_finished.load(Relaxed);
    waits.sort_by(f64::total_cmp);
    assert_eq!(removed, receipts);
    assert_eq!(count(&mut db, "select count(*) from discharged where id between 100000 and 8000000"), 0);
    assert_eq!(
        count(
            &mut db,
            "select count(*) from pp_state where release_id between 100000 and 8000000 and (native_net_operation_id is not null or native_net_serial<>1)"
        ),
        0
    );
    assert_eq!(
        count(
            &mut db,
            "select count(*) from pp_queue where release_id between 100000 and 8000000 and logical_operation_id is not null"
        ),
        0
    );
    assert!(admitted > 0 && staged > 0 && overviews > 0);
    assert!(removed > 0 && categories > 0 && recovery > 0);
    assert!(
        net_finished > 0 && served > 0 && net_done > 0 && inventories > 0,
        "finished {net_finished}, served {served}, PAR2 {net_done}, inventories {inventories}"
    );
    let timings = crate::metrics::render()
        .lines()
        .filter(|line| {
            (line.starts_with("atlas_function_duration_seconds_sum{")
                || line.starts_with("atlas_function_duration_seconds_count{"))
                && (line.contains("nntp.background_")
                    || line.contains("stage.body_")
                    || line.contains("stage.fetch_body")
                    || line.contains("owner.")
                    || line.contains("linker.stage_page"))
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // One release can settle multiple visits and return to DB work. Count
    // only distinct end-state successes, excluding retries and failures.
    let complete = db
        .query_one(
            "with touched as (
             select id,bool_or(net) as net from (
                 select id,false as net from discharged union all select id,true from settled_net
             ) as visits group by id)
         select count(*),count(*) filter(where t.net)
         from touched t join releases r using(id)
         join pp_state s on s.release_id=t.id join release_indexed i on i.release_id=t.id
         where s.done<>0 and s.failed=0 and r.complete and s.net_wanted is not true
         and s.net_left is null and not exists(select 1 from pp_queue q where q.release_id=t.id)",
            &[],
        )
        .unwrap();
    let net_states = db
        .query(
            "select done,failed,net_wanted,net_left,net_rank,net_attempts,net_next_at>0 as delayed,
                exists(select 1 from pp_queue q where q.release_id=s.release_id) as queued,count(*)
             from pp_state s join (select distinct id from settled_net) n on n.id=s.release_id
             group by 1,2,3,4,5,6,7,8 order by 9 desc",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "done": r.get::<_,i64>(0), "failed": r.get::<_,i64>(1), "wanted":r.get::<_,Option<bool>>(2),
                "left":r.get::<_,Option<i64>>(3), "rank":r.get::<_,Option<i64>>(4), "attempts":r.get::<_,i64>(5),
                "delayed":r.get::<_,Option<bool>>(6), "queued":r.get::<_,bool>(7), "releases":r.get::<_,i64>(8),
            })
        })
        .collect::<Vec<_>>();
    let report = serde_json::json!({
        "net_states": net_states, "page_p95_s": page_p95, "page_total_s": page_total,
        "fully_processed": complete.get::<_,i64>(0), "net_processed": complete.get::<_,i64>(1),
        "seconds_including_stop": elapsed, "workers": workers, "rpm": rpm,
        "db_initial": initial_db, "db_pending": pending_db, "db_claims": counters.queue_taken.load(Relaxed),
        "db_removed": removed, "db_removed_per_s": removed as f64 / elapsed,
        "db_recovery": recovery, "db_categories": categories,
        "net_initial": initial_net, "net_pending": pending_net, "net_visits": counters.net_visits.load(Relaxed),
        "net_finished": net_finished, "net_finished_per_s": net_finished as f64 / elapsed,
        "inventories": inventories, "par2_done": net_done, "par2_failed": net_failed,
        "head_requests": heads, "stat_requests": stats, "article_requests": articles,
        "body_requests": requested, "bodies": served, "refused": refused, "xover_errors": errors.load(Relaxed),
        "xovers_per_s": overviews as f64 / elapsed, "staged": staged,
        "admitted": admitted, "admitted_per_s": admitted as f64 / elapsed,
        "save_s": save_time.as_secs_f64(), "owner_wait_p95_s": waits[waits.len()*95/100],
        "timings": timings,
    });
    let home = std::path::PathBuf::from(std::env::var_os("ATLAS_HOME").unwrap());
    std::fs::write(home.join("throughput.json"), report.to_string()).unwrap();
}

//! Exercise the actual locking queries. Removing FOR UPDATE can change the plan.
use super::{Queue, db::Turn};
use crate::pg::{stage_queue_tests::runtime, testing::Schema};

const NOW: i64 = 1_000_000;

fn plans(queue: &Queue, client: &mut postgres::Client) -> Vec<(&'static str, String)> {
    let mut tx = client.transaction().unwrap();
    let mut plans = Vec::new();
    for (name, sql, limit) in [
        ("batch", queue.db_selection(&[Turn::Latest, Turn::Oldest, Turn::Recovery]), 8i64),
        ("ranked", queue.net_selection(0, ""), 1),
        ("newest", queue.net_selection(3, ""), 1),
        ("oldest", queue.net_selection(7, ""), 1),
    ] {
        let explain = format!("explain (analyze, buffers, costs off, timing off) {sql}");
        let plan = tx
            .query(&explain, &[&NOW, &limit])
            .unwrap()
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n");
        plans.push((name, plan));
    }
    tx.rollback().unwrap();
    plans
}

#[test]
fn locking_claims_avoid_scanning_the_opposing_queue() {
    let Some(schema) = Schema::new() else { return };
    let runtime = runtime(&schema);
    let queue = Queue::for_owner(&runtime.owner).unwrap();
    let mut client = schema.pool.get().unwrap();
    client.batch_execute("select set_config('atlas.helper_epoch',encode(epoch,'hex'),false) from native_runtime_current where singleton;").unwrap();
    client
        .batch_execute(
            "insert into releases (id,group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated)
             select i,'bench.example',false,int8send(i),'Benchmark.'||i,'poster','',true
             from generate_series(1::bigint,8192) i;
             insert into pp_queue(release_id,due_at,recovery_candidate)
             select id,id,id%10=0 from releases;
             insert into pp_state(release_id,net_wanted,net_rank,net_left)
             select id,true,0,8 from releases;
             analyze pp_queue;
             analyze pp_state;",
        )
        .unwrap();
    let mut scans = Vec::new();
    for (name, plan) in plans(&queue, &mut client) {
        let other = if name == "batch" { "pp_state" } else { "pp_queue" };
        if plan.contains(&format!("Seq Scan on {other} ")) {
            scans.push((name, plan));
        }
    }
    assert!(scans.is_empty(), "cross-lane scans: {scans:#?}");
    runtime.owner.close();
}

#[test]
fn locking_claims_skip_busy_rows_and_only_exclude_live_leases() {
    let Some(schema) = Schema::new() else { return };
    let runtime = runtime(&schema);
    let queue = Queue::for_owner(&runtime.owner).unwrap();
    let mut client = schema.pool.get().unwrap();
    client.batch_execute("select set_config('atlas.helper_epoch',encode(epoch,'hex'),false) from native_runtime_current where singleton;").unwrap();
    client
        .batch_execute(
            "insert into releases (id,group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated)
             select i,'bench.example',false,int8send(i),'Benchmark.'||i,'poster','',true
             from generate_series(1::bigint,9) i;
             insert into pp_queue(release_id,due_at) select id,id from releases where id<>9;
             insert into pp_state(release_id,net_wanted,net_rank,net_left)
             select id,true,0,8 from releases where id<>8;
             update pp_queue set lease_token=nextval('pp_queue_lease_token_seq'),lease_until=10 where release_id=1;
             update pp_queue set lease_token=nextval('pp_queue_lease_token_seq'),lease_until=11 where release_id=2;
             update pp_state set native_net_token=nextval('pp_queue_lease_token_seq'),native_net_until=11 where release_id=3;
             update pp_state set native_net_token=nextval('pp_queue_lease_token_seq'),native_net_until=10 where release_id=4;",
        )
        .unwrap();
    let mut blocker = client.transaction().unwrap();
    blocker
        .batch_execute(
            "select release_id from pp_queue where release_id in (1,5,6) for update;
                           select release_id from pp_state where release_id=6 for update",
        )
        .unwrap();
    // Both queues also include a row missing from the other lane.
    let db = queue.claim(10, 8, 60).unwrap();
    assert_eq!(db.iter().map(|c| c.release_id()).collect::<Vec<_>>(), [4, 7, 8]);
    let net = queue.claim_net(10, 8, 60, 7).unwrap();
    assert_eq!(net.iter().map(|c| c.release_id()).collect::<Vec<_>>(), [1, 5, 9]);
    blocker.rollback().unwrap();
    assert_eq!(queue.claim(10, 8, 60).unwrap()[0].release_id(), 6);
    assert!(queue.claim_net(10, 8, 60, 7).unwrap().is_empty());
    let expired = queue.claim_net(11, 8, 60, 7).unwrap();
    assert_eq!(expired.iter().map(|c| c.release_id()).collect::<Vec<_>>(), [2, 3]);
    runtime.owner.close();
}

#[path = "stage_claim_bench.rs"]
mod bench;

#[test]
fn newest_claim_bounds_lease_probes_and_preserves_order_across_ties() {
    let Some(schema) = Schema::new() else { return };
    let runtime = runtime(&schema);
    let queue = Queue::for_owner(&runtime.owner).unwrap();
    let mut client = schema.pool.get().unwrap();
    client.batch_execute(
        "select set_config('atlas.helper_epoch',encode(epoch,'hex'),false) from native_runtime_current where singleton;
         insert into releases (id,group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated)
         select i,'bench.example',false,int8send(i),'Benchmark.'||i,'poster','',true
         from generate_series(1::bigint,8193) i;
         insert into pp_queue(release_id,due_at)
         select id,case when id=8193 then 11 when id>4096 then 10 else 9 end from releases;
         insert into pp_state(release_id,native_net_token,native_net_until)
         values (4097,nextval('pp_queue_lease_token_seq'),11);
         analyze pp_queue;
         analyze pp_state;",
    ).unwrap();
    let mut blocker = client.transaction().unwrap();
    blocker.batch_execute("select release_id from pp_queue where release_id=4098 for update").unwrap();
    let mut observer = schema.pool.get().unwrap();
    let mut tx = observer.transaction().unwrap();
    tx.batch_execute("create temporary sequence lease_checks;").unwrap();
    // Count eligibility checks instead of asserting wall-clock times or planner node names.
    let sql = queue.db_selection(&[Turn::Latest]).replace(
        "not exists(select 1 from pp_state",
        "nextval('lease_checks')>0 and not exists(select 1 from pp_state",
    );
    let ids: Vec<i64> = tx.query_one(&sql, &[&10i64, &4i64]).unwrap().get(0);
    assert_eq!(ids, [4099, 4100, 4101, 4102]);
    let probes: i64 = tx.query_one("select last_value from lease_checks", &[]).unwrap().get(0);
    assert!((4..=32).contains(&probes), "unexpected eligibility checks for four rows: {probes}");
    tx.rollback().unwrap();
    blocker.rollback().unwrap();
    client.batch_execute("update pp_queue set due_at=11 where release_id between 4100 and 8192").unwrap();
    let claims = queue.claim_turn(10, 4, 60, 0).unwrap();
    assert_eq!(claims.iter().map(|c| c.release_id()).collect::<Vec<_>>(), [4098, 4099, 1, 2]);
    runtime.owner.close();
}

//! Bounded background reaper that deletes dead incomplete releases, postprocessed unnamed
//! obfuscated releases, and aged processed releases from PostgreSQL (`releases`) and retracts their
//! articles from the local article store (`article_local`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use postgres::{Client, IsolationLevel};

use crate::config::RetentionConfig;

const MAX_BATCHES_PER_SWEEP: usize = 20;
const PASS_A_MAX_BATCHES: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReaperStats {
    pub dead_incomplete: u64,
    pub unnamed: u64,
    pub processed_complete: u64,
}

impl ReaperStats {
    pub(crate) fn deleted(&self) -> u64 {
        self.dead_incomplete + self.unnamed + self.processed_complete
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PruneKind {
    DeadIncomplete,
    Unnamed,
    ProcessedComplete,
}

#[derive(Clone, Copy, Debug)]
struct Cutoffs {
    dead_incomplete: Option<i64>,
    unnamed: Option<i64>,
    processed_complete: Option<i64>,
    due_cutoff: Option<i64>,
}

impl Cutoffs {
    fn from_config(cfg: &RetentionConfig, settle_secs: i64, now: i64) -> Self {
        let cutoff = |hours: Option<f64>| hours.map(|h| now.saturating_sub((h * 3600.0).round() as i64));
        let dead_incomplete = cutoff(cfg.dead_incomplete_hours);
        Self {
            dead_incomplete,
            unnamed: cutoff(cfg.unnamed_after_hours),
            processed_complete: cutoff(cfg.processed_complete_hours),
            due_cutoff: dead_incomplete.map(|c| c.saturating_add(settle_secs.max(300))),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    id: i64,
    complete: bool,
    is_obfuscated: bool,
    has_display_name: bool,
    ts: i64,
    in_pp_queue: bool,
    db_leased: bool,
    pp_state_done: bool,
    net_leased: bool,
}

fn classify_candidate(c: &Candidate, cutoffs: Cutoffs) -> Option<PruneKind> {
    if c.db_leased || c.net_leased {
        return None;
    }
    if !c.complete {
        return cutoffs.dead_incomplete.filter(|&cut| c.ts <= cut).map(|_| PruneKind::DeadIncomplete);
    }
    if c.in_pp_queue || !c.pp_state_done {
        return None;
    }
    if c.is_obfuscated && !c.has_display_name && cutoffs.unnamed.is_some_and(|cut| c.ts <= cut) {
        return Some(PruneKind::Unnamed);
    }
    if cutoffs.processed_complete.is_some_and(|cut| c.ts <= cut) {
        return Some(PruneKind::ProcessedComplete);
    }
    None
}

fn pick_candidates(rows: &[Candidate], cutoffs: Cutoffs, limit: usize) -> (Vec<(i64, PruneKind)>, i64, bool) {
    let mut picked = Vec::new();
    let mut next_cursor = 0i64;
    let mut exhausted = true;
    for row in rows {
        next_cursor = row.id;
        if let Some(kind) = classify_candidate(row, cutoffs) {
            picked.push((row.id, kind));
            if picked.len() >= limit {
                exhausted = false;
                break;
            }
        }
    }
    (picked, next_cursor, exhausted)
}

fn is_transient_contention(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<postgres::Error>().and_then(postgres::Error::code).is_some_and(|code| {
            matches!(
                *code,
                postgres::error::SqlState::LOCK_NOT_AVAILABLE
                    | postgres::error::SqlState::T_R_DEADLOCK_DETECTED
                    | postgres::error::SqlState::QUERY_CANCELED
            )
        })
    })
}

/// Execute one lock-bounded delete transaction for `ids`, re-verifying eligibility under `FOR UPDATE OF r SKIP LOCKED`.
fn exec_delete_tx(client: &mut Client, ids: &[i64], cutoffs: Cutoffs, now: i64, stop: &AtomicBool) -> Result<Vec<i64>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = client.build_transaction().isolation_level(IsolationLevel::ReadCommitted).start()?;
    tx.batch_execute("set local lock_timeout = '500ms'; set local statement_timeout = '10s'")?;
    super::history_gate::native(&mut tx)?;
    let target_ids: Vec<i64> = tx
        .query(
            "select r.id
             from releases r
             left join release_indexed ri on ri.release_id = r.id
             where r.id = any($1)
               and not exists (
                   select 1 from pp_queue q
                   where q.release_id = r.id and q.lease_until is not null and q.lease_until > $2
               )
               and not exists (
                   select 1 from pp_state s
                   where s.release_id = r.id and s.native_net_until is not null and s.native_net_until > $2
               )
               and (
                   (not r.complete and $3::bigint is not null and coalesce(ri.at, r.posted_at) <= $3)
                   or (
                       r.complete
                       and not exists (select 1 from pp_queue q where q.release_id = r.id)
                       and exists (
                           select 1 from pp_state s
                           where s.release_id = r.id and s.net_wanted is not true and s.net_left is null
                       )
                       and (
                           (r.is_obfuscated and r.display_name is null and $4::bigint is not null and coalesce(ri.at, r.posted_at) <= $4)
                           or ($5::bigint is not null and coalesce(ri.at, r.posted_at) <= $5)
                       )
                   )
               )
             order by r.id asc
             for update of r skip locked",
            &[&ids, &now, &cutoffs.dead_incomplete, &cutoffs.unnamed, &cutoffs.processed_complete],
        )?
        .into_iter()
        .map(|r| r.get::<_, i64>(0))
        .collect();
    if target_ids.is_empty() {
        return Ok(Vec::new());
    }
    let deleted: Vec<i64> = tx
        .query("delete from releases where id = any($1) returning id", &[&target_ids])?
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    let retracted = crate::article_local::retract_in_returning(&mut tx, &deleted)?;
    if stop.load(Ordering::Acquire) {
        return Err(super::outage::AttemptEnded.into());
    }
    tx.commit()?;
    if let Some((store, xid)) = retracted
        && let Err(error) = store.confirm(&xid)
    {
        eprintln!("[REAPER] article_local confirm failed for xid={xid} (will settle on next save): {error}");
    }
    Ok(deleted)
}

fn pass_a_batch(
    client: &mut Client,
    due_cutoff: i64,
    dead_cutoff: i64,
    now: i64,
    batch_size: usize,
    stop: &AtomicBool,
) -> Result<usize> {
    let mut tx = client.build_transaction().isolation_level(IsolationLevel::ReadCommitted).start()?;
    tx.batch_execute("set local lock_timeout = '500ms'; set local statement_timeout = '10s'")?;
    super::history_gate::native(&mut tx)?;
    let limit = batch_size as i64;
    let mut ids: Vec<i64> = tx
        .query(
            "select r.id
             from pp_queue q
             join releases r on r.id = q.release_id
             left join release_indexed ri on ri.release_id = r.id
             where q.due_at <= $1
               and (q.lease_until is null or q.lease_until <= $2)
               and not r.complete
               and coalesce(ri.at, r.posted_at) <= $3
               and not exists (
                   select 1 from pp_state s
                   where s.release_id = r.id
                     and s.native_net_until is not null
                     and s.native_net_until > $2
               )
             order by q.due_at asc, q.release_id asc
             limit $4
             for update of r skip locked",
            &[&due_cutoff, &now, &dead_cutoff, &limit],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    ids.sort_unstable();
    let deleted: Vec<i64> = tx
        .query("delete from releases where id = any($1) returning id", &[&ids])?
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    let retracted = crate::article_local::retract_in_returning(&mut tx, &deleted)?;
    if stop.load(Ordering::Acquire) {
        return Err(super::outage::AttemptEnded.into());
    }
    tx.commit()?;
    if let Some((store, xid)) = retracted
        && let Err(error) = store.confirm(&xid)
    {
        eprintln!("[REAPER] article_local confirm failed for xid={xid} (will settle on next save): {error}");
    }
    Ok(deleted.len())
}

fn scan_pass_b(client: &mut Client, cursor: i64, now: i64, scan_limit: usize) -> Result<Vec<Candidate>> {
    let mut tx = client.build_transaction().isolation_level(IsolationLevel::ReadCommitted).start()?;
    tx.batch_execute("set local lock_timeout = '500ms'; set local statement_timeout = '10s'")?;
    super::history_gate::native(&mut tx)?;
    let limit = scan_limit as i64;
    let rows = tx.query(
        "select r.id,
                r.complete,
                r.is_obfuscated,
                r.display_name is not null,
                coalesce(ri.at, r.posted_at),
                (q.release_id is not null),
                coalesce(q.lease_until is not null and q.lease_until > $2, false),
                coalesce(s.release_id is not null and s.net_wanted is not true and s.net_left is null, false),
                coalesce(s.native_net_until is not null and s.native_net_until > $2, false)
         from releases r
         left join release_indexed ri on ri.release_id = r.id
         left join pp_queue q on q.release_id = r.id
         left join pp_state s on s.release_id = r.id
         where r.id > $1
         order by r.id asc
         limit $3",
        &[&cursor, &now, &limit],
    )?;
    Ok(rows
        .into_iter()
        .map(|r| Candidate {
            id: r.get(0),
            complete: r.get(1),
            is_obfuscated: r.get(2),
            has_display_name: r.get(3),
            ts: r.get(4),
            in_pp_queue: r.get(5),
            db_leased: r.get(6),
            pp_state_done: r.get(7),
            net_leased: r.get(8),
        })
        .collect())
}

pub(crate) fn sweep_once(
    client: &mut Client,
    cfg: &RetentionConfig,
    settle_secs: i64,
    now: i64,
    cursor: &mut i64,
    stop: &AtomicBool,
) -> Result<ReaperStats> {
    let mut stats = ReaperStats::default();
    if !cfg.enabled() {
        return Ok(stats);
    }
    let cutoffs = Cutoffs::from_config(cfg, settle_secs, now);
    let mut batches_used = 0usize;

    // Pass A: fast indexed drain of stale incomplete entries via pp_queue_due.
    if let (Some(dead_cutoff), Some(due_cutoff)) = (cutoffs.dead_incomplete, cutoffs.due_cutoff) {
        for _ in 0..PASS_A_MAX_BATCHES {
            if stop.load(Ordering::Acquire) {
                return Err(super::outage::AttemptEnded.into());
            }
            match pass_a_batch(client, due_cutoff, dead_cutoff, now, cfg.batch_size, stop) {
                Ok(n) => {
                    stats.dead_incomplete += n as u64;
                    if n > 0 {
                        batches_used += 1;
                    }
                    if n < cfg.batch_size {
                        break;
                    }
                }
                Err(error) if is_transient_contention(&error) => return Ok(stats),
                Err(error) => return Err(error),
            }
        }
    }

    // Pass B: rolling primary-key cursor sweep over releases across all enabled retention classes.
    let scan_limit = cfg.batch_size.saturating_mul(4).clamp(100, 8_000);
    let max_scans = MAX_BATCHES_PER_SWEEP.saturating_sub(batches_used).max(4);
    for _ in 0..max_scans {
        if stop.load(Ordering::Acquire) || batches_used >= MAX_BATCHES_PER_SWEEP {
            break;
        }
        let rows = match scan_pass_b(client, *cursor, now, scan_limit) {
            Ok(rows) => rows,
            Err(error) if is_transient_contention(&error) => break,
            Err(error) => return Err(error),
        };
        if rows.is_empty() {
            *cursor = 0;
            break;
        }
        let (picked, next_cursor, exhausted) = pick_candidates(&rows, cutoffs, cfg.batch_size);
        if !picked.is_empty() {
            let ids: Vec<i64> = picked.iter().map(|&(id, _)| id).collect();
            let kind_of: HashMap<i64, PruneKind> = picked.into_iter().collect();
            let deleted = match exec_delete_tx(client, &ids, cutoffs, now, stop) {
                Ok(deleted) => deleted,
                Err(error) if is_transient_contention(&error) => break,
                Err(error) => return Err(error),
            };
            batches_used += 1;
            for id in deleted {
                match kind_of.get(&id) {
                    Some(PruneKind::DeadIncomplete) => stats.dead_incomplete += 1,
                    Some(PruneKind::Unnamed) => stats.unnamed += 1,
                    Some(PruneKind::ProcessedComplete) => stats.processed_complete += 1,
                    None => {}
                }
            }
        }
        if exhausted && rows.len() < scan_limit {
            *cursor = 0;
            break;
        }
        *cursor = next_cursor;
    }

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires disposable PostgreSQL with a native owner"]
    fn sweep_rechecks_leases_drains_due_rows_and_wraps_the_cursor() {
        let schema = crate::pg::testing::Schema::new().expect("isolated PostgreSQL required");
        let _runtime = crate::pg::stage_queue_tests::runtime(&schema);
        let mut client = schema.pool.get().unwrap();
        client.batch_execute(
            "select set_config('atlas.helper_epoch',encode(epoch,'hex'),false) from native_runtime_current where singleton;
             insert into releases(id,group_name,is_collection,identity_key,name,poster,posted_date,is_obfuscated,complete,posted_at)
             select i,'alt.test',false,int8send(i),'Fixture.'||i,'poster','',i=3,i between 3 and 6,
                    case when i=7 then 6401 else 6400 end
             from generate_series(1::bigint,7) i;
             insert into pp_queue(release_id,due_at,lease_until,lease_token) values (1,6400,null,null),(2,6400,10001,1),(5,6400,null,null);
             insert into pp_state(release_id,net_wanted) values (3,false),(4,false),(5,false),(6,true);"
        ).unwrap();
        let cfg = RetentionConfig {
            dead_incomplete_hours: Some(1.0),
            unnamed_after_hours: Some(1.0),
            processed_complete_hours: Some(1.0),
            batch_size: 1,
            ..Default::default()
        };
        let stop = AtomicBool::new(true);
        let mut cursor = 0;
        assert!(sweep_once(&mut client, &cfg, 300, 10000, &mut cursor, &stop).is_err());
        stop.store(false, Ordering::Release);
        // A previously selected row now has a worker lease. Revalidate at deletion time.
        assert!(
            exec_delete_tx(&mut client, &[2], Cutoffs::from_config(&cfg, 300, 10000), 10000, &stop).unwrap().is_empty()
        );
        let stats = sweep_once(&mut client, &cfg, 300, 10000, &mut cursor, &stop).unwrap();
        assert_eq!((stats.dead_incomplete, stats.unnamed, stats.processed_complete), (1, 1, 1));
        assert_eq!(cursor, 0);
        let remaining = |client: &mut Client| {
            client
                .query("select id from releases order by id", &[])
                .unwrap()
                .iter()
                .map(|r| r.get::<_, i64>(0))
                .collect::<Vec<_>>()
        };
        assert_eq!(remaining(&mut client), [2, 5, 6, 7]);
        assert_eq!(sweep_once(&mut client, &cfg, 300, 10000, &mut cursor, &stop).unwrap().deleted(), 0);
        // Lease expiry and the age boundary each release one incomplete row.
        assert_eq!(sweep_once(&mut client, &cfg, 300, 10001, &mut cursor, &stop).unwrap().dead_incomplete, 2);
        assert_eq!(remaining(&mut client), [5, 6]);
    }

    fn cand(id: i64, complete: bool, is_obfuscated: bool, has_display_name: bool, ts: i64) -> Candidate {
        Candidate {
            id,
            complete,
            is_obfuscated,
            has_display_name,
            ts,
            in_pp_queue: false,
            db_leased: false,
            pp_state_done: true,
            net_leased: false,
        }
    }

    #[test]
    fn classification_enforces_leases_postprocess_state_and_age_cutoffs() {
        let now = 1_000_000;
        let cfg = RetentionConfig {
            dead_incomplete_hours: Some(6.0),
            unnamed_after_hours: Some(2.0),
            processed_complete_hours: Some(24.0),
            interval_secs: 60,
            batch_size: 1000,
        };
        let cutoffs = Cutoffs::from_config(&cfg, 300, now);
        assert_eq!(cutoffs.dead_incomplete, Some(now - 21_600));
        assert_eq!(cutoffs.unnamed, Some(now - 7_200));
        assert_eq!(cutoffs.processed_complete, Some(now - 86_400));

        // Leased releases are never reaped regardless of age.
        let mut leased = cand(1, false, true, false, now - 100_000);
        leased.db_leased = true;
        assert_eq!(classify_candidate(&leased, cutoffs), None);
        leased.db_leased = false;
        leased.net_leased = true;
        assert_eq!(classify_candidate(&leased, cutoffs), None);

        // Incomplete release: only reaped past dead_incomplete_hours.
        assert_eq!(classify_candidate(&cand(2, false, false, false, now - 21_599), cutoffs), None);
        assert_eq!(
            classify_candidate(&cand(3, false, false, false, now - 21_600), cutoffs),
            Some(PruneKind::DeadIncomplete)
        );

        // Complete releases still waiting in pp_queue or without pp_state completion are spared.
        let mut queued = cand(4, true, true, false, now - 200_000);
        queued.in_pp_queue = true;
        assert_eq!(classify_candidate(&queued, cutoffs), None);
        queued.in_pp_queue = false;
        queued.pp_state_done = false;
        assert_eq!(classify_candidate(&queued, cutoffs), None);

        // Complete unnamed obfuscated releases prune after unnamed_after_hours; named ones wait for processed_complete_hours.
        assert_eq!(classify_candidate(&cand(5, true, true, false, now - 7_199), cutoffs), None);
        assert_eq!(classify_candidate(&cand(6, true, true, false, now - 7_200), cutoffs), Some(PruneKind::Unnamed));
        assert_eq!(classify_candidate(&cand(7, true, true, true, now - 7_200), cutoffs), None);
        assert_eq!(
            classify_candidate(&cand(8, true, true, true, now - 86_400), cutoffs),
            Some(PruneKind::ProcessedComplete)
        );
        assert_eq!(
            classify_candidate(&cand(9, true, false, false, now - 86_400), cutoffs),
            Some(PruneKind::ProcessedComplete)
        );
    }

    #[test]
    fn pick_candidates_stops_at_batch_limit_without_skipping_later_rows() {
        let now = 1_000_000;
        let cutoffs =
            Cutoffs::from_config(&RetentionConfig { dead_incomplete_hours: Some(1.0), ..Default::default() }, 300, now);
        let rows: Vec<Candidate> = (1..=6).map(|id| cand(id, false, true, false, now - 10_000)).collect();
        let (picked, cursor, exhausted) = pick_candidates(&rows, cutoffs, 3);
        assert_eq!(picked.len(), 3);
        assert_eq!(picked[2].0, 3);
        assert_eq!(cursor, 3);
        assert!(!exhausted);

        let (picked2, cursor2, exhausted2) = pick_candidates(&rows[3..], cutoffs, 10);
        assert_eq!(picked2.len(), 3);
        assert_eq!(cursor2, 6);
        assert!(exhausted2);
    }
}

//! Bounded DB claims. Keep claim admission on the canonical owner because the
//! NET lane checks DB leases (and vice versa) without locking the other table.
use super::{Claim, Lane, Queue, request, walk};
use crate::pg::{history_gate, outage::AttemptEnded, stage_stats};
use anyhow::{Context, Result, ensure};
use std::{collections::HashSet, sync::atomic::Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Turn {
    Latest,
    Oldest,
    Recovery,
}

impl Turn {
    fn at(turn: i64, remux_only: bool) -> Self {
        if remux_only && turn % 4 == 0 {
            Self::Recovery
        } else if crate::postprocess::engine::queue_order(turn) == "due_at" {
            Self::Oldest
        } else {
            Self::Latest
        }
    }
}

// Each array needs at most the batch limit, even when all three lists
// overlap. A previously picked ID can consume at most one slot in each list.
// Row locks last only until the bulk lease update commits.
fn candidates(needed: bool, turn: Turn, ready: &str) -> String {
    if !needed {
        return "array[]::bigint[]".into();
    }
    let filter = if turn == Turn::Recovery { "q.recovery_candidate and" } else { "" };
    let direction = if turn == Turn::Oldest { "asc" } else { "desc" };
    let ordered = format!(
        "array(select q.release_id from pp_queue q where {filter} {ready}
         order by q.due_at {direction},q.release_id limit $2 for update skip locked)"
    );
    if turn != Turn::Latest {
        return ordered;
    }

    // The due index is ascending on both columns. Scanning backwards for
    // newest first reverses the ID order too, so an incremental sort probes
    // every lease in the newest timestamp before returning even one row.
    // Fix the timestamp first and walk forward by ID. If skips or a short
    // group leave room, fall back to the usual cross-timestamp ordering.
    // SKIP LOCKED never skips our own locks. OFFSET 0 evaluates the array
    // once, and CASE leaves the expensive fallback untouched for full groups.
    format!(
        "(select case when cardinality(ids)=$2 then ids else {ordered} end
          from (select array(select q.release_id from pp_queue q
                 where q.due_at=(select max(due_at) from pp_queue where due_at<=$1)
                   and {ready}
                 order by q.release_id limit $2 for update skip locked) as ids offset 0) newest)"
    )
}

impl Queue {
    pub(super) fn db_selection(&self, turns: &[Turn]) -> String {
        let ready = stage_stats::DB_CLAIM_READY;
        #[cfg(test)]
        let ready = if self.compare_original { stage_stats::DB_READY } else { ready };
        let latest = candidates(turns.iter().any(|t| *t != Turn::Oldest), Turn::Latest, ready);
        let oldest = candidates(turns.contains(&Turn::Oldest), Turn::Oldest, ready);
        let recovery = candidates(turns.contains(&Turn::Recovery), Turn::Recovery, ready);
        format!("select {latest},{oldest},{recovery}")
    }

    fn select_ids(&self, tx: &mut postgres::Transaction<'_>, now: i64, turns: &[Turn]) -> Result<Vec<i64>> {
        // Estimated fallback costs can trigger JIT even when the branch never
        // runs. Compilation while holding the owner dwarfs a bounded claim.
        tx.batch_execute("set local jit = off")?;
        let row = tx.query_one(&self.db_selection(turns), &[&now, &(turns.len() as i64)])?;
        let mut latest = row.try_get::<_, Vec<i64>>(0)?.into_iter();
        let mut oldest = row.try_get::<_, Vec<i64>>(1)?.into_iter();
        let mut recovery = row.try_get::<_, Vec<i64>>(2)?.into_iter();
        let mut seen = HashSet::with_capacity(turns.len());
        let mut ids = Vec::with_capacity(turns.len());
        for turn in turns {
            let mut fresh = |id: &i64| seen.insert(*id);
            let id = match turn {
                Turn::Latest => latest.find(fresh),
                Turn::Oldest => oldest.find(fresh),
                Turn::Recovery => recovery.find(&mut fresh).or_else(|| latest.find(fresh)),
            };
            let Some(id) = id else { break };
            ids.push(id);
        }
        Ok(ids)
    }

    #[cfg(test)]
    pub(crate) fn claim(&self, now: i64, limit: usize, lease_seconds: i64) -> Result<Vec<Claim>> {
        self.claim_turn(now, limit, lease_seconds, 3)
    }

    #[cfg(test)]
    pub(crate) fn claim_turn(&self, now: i64, limit: usize, lease_seconds: i64, batches: i64) -> Result<Vec<Claim>> {
        self.claim_scheduled(now, limit, lease_seconds, batches, false)
    }

    #[cfg(test)]
    pub(crate) fn claim_scheduled(
        &self,
        now: i64,
        limit: usize,
        lease_seconds: i64,
        batches: i64,
        remux_only: bool,
    ) -> Result<Vec<Claim>> {
        self.claim_ordered(now, limit, lease_seconds, |_| Turn::at(batches, remux_only))
    }

    /// Reserve a recovery slot and an oldest slot per four releases in remux
    /// mode. Missing recovery work falls back to newest immediately.
    pub(crate) fn claim_batch(
        &self,
        now: i64,
        limit: usize,
        lease_seconds: i64,
        first_turn: i64,
        remux_only: bool,
    ) -> Result<Vec<Claim>> {
        self.claim_ordered(now, limit, lease_seconds, |offset| {
            Turn::at(first_turn.wrapping_add(offset as i64).rem_euclid(4), remux_only)
        })
    }

    fn claim_ordered(
        &self,
        now: i64,
        limit: usize,
        lease_seconds: i64,
        turn: impl Fn(usize) -> Turn,
    ) -> Result<Vec<Claim>> {
        self.lane()?;
        ensure!((1..=256).contains(&limit) && (1..=3600).contains(&lease_seconds), "native claim admission exceeded");
        let until = now.checked_add(lease_seconds).context("native lease deadline overflow")?;
        let turns: Vec<_> = (0..limit).map(turn).collect();
        self.owner.with(|client| {
            let mut tx = client.transaction()?;
            history_gate::native(&mut tx)?;
            let ids = self.select_ids(&mut tx, now, &turns)?;
            if ids.is_empty() {
                tx.commit()?;
                return Ok(Vec::new());
            }
            let mut operations = vec![vec![0u8; 32]; ids.len()];
            for operation in &mut operations {
                getrandom::fill(operation).map_err(|_| anyhow::anyhow!("native operation identity unavailable"))?;
            }
            // UPDATE RETURNING has no ordering guarantee. Restore admission
            // order from ordinality before handing leases to the worker.
            let rows = tx.query(
                "with leased as (
                    update pp_queue q set lease_token=nextval('pp_queue_lease_token_seq'),
                      lease_until=$3, lease_epoch=$4, native_work_revision=r.native_work_revision,
                      logical_operation_id=case when q.native_work_revision=r.native_work_revision
                        then coalesce(q.logical_operation_id,b.operation) else b.operation end
                    from unnest($1::bigint[], $2::bytea[]) with ordinality as b(id,operation,ord)
                    join releases r on r.id=b.id
                    where q.release_id=b.id
                    returning q.release_id,q.generation,q.work_serial,q.logical_operation_id,
                      q.due_at,q.native_work_revision,q.lease_token,q.native_walk_id,
                      q.native_walk_before,q.native_walk_redo,b.ord
                )
                select l.*,coalesce((select rerun_gen from pp_state s where s.release_id=l.release_id),0)
                from leased l order by l.ord",
                &[&ids, &operations, &until, &&self.epoch[..]],
            )?;
            ensure!(rows.len() == ids.len(), "native claim lost a locked queue row");
            let mut claims = Vec::with_capacity(rows.len());
            for row in rows {
                if self.owner.stop.load(Ordering::Acquire) {
                    return Err(AttemptEnded.into());
                }
                let id = row.try_get(0)?;
                let generation = row.try_get(1)?;
                let serial = row.try_get(2)?;
                let operation = row
                    .try_get::<_, Vec<u8>>(3)?
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("native queued operation extent"))?;
                let revision = row.try_get(5)?;
                let walk = walk::target(&row, 7)?;
                let rerun = row.try_get(11)?;
                claims.push(Claim {
                    epoch: self.epoch,
                    catalog: self.catalog,
                    id,
                    generation,
                    serial,
                    token: row.try_get(6)?,
                    rerun,
                    due: row.try_get(4)?,
                    until,
                    revision,
                    lane: Lane::Db,
                    operation,
                    walk,
                    request: request(self.catalog, id, generation, serial, revision, rerun, Lane::Db, walk),
                });
            }
            tx.commit()?;
            Ok(claims)
        })
    }
}

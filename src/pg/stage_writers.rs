//! Dedicated settlement sessions. DB and NET claim selection still share the owner's admission turn.
use super::{AttemptEnded, Owner, classify};
use crate::pg::{Pool, StorageConfig, history_gate, outage};
use anyhow::{Context, Result};
use std::sync::{Condvar, Mutex, atomic::Ordering};
use std::time::{Duration, Instant};

const MAX_WRITERS: usize = 8;

pub(super) struct StageWriters {
    pool: Pool,
    active: Mutex<Vec<Instant>>,
    drained: Condvar,
}

impl StageWriters {
    pub(super) fn overdue(&self) -> bool {
        let active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        active.iter().any(|since| since.elapsed() >= Duration::from_secs(30))
    }

    pub(super) fn drain(&self) {
        let active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(self.drained.wait_while(active, |a| !a.is_empty()).unwrap_or_else(std::sync::PoisonError::into_inner));
    }
}

struct Turn<'a>(&'a StageWriters, Instant);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = active.iter().position(|t| *t == self.1) {
            active.swap_remove(index);
        }
        if active.is_empty() {
            self.0.drained.notify_all();
        }
    }
}

impl Owner {
    pub(in crate::pg) fn enable_stage_writers(&self, storage: &StorageConfig, workers: usize) -> Result<()> {
        let pool = Pool::new(&StorageConfig { max_connections: workers.clamp(1, MAX_WRITERS), ..storage.clone() })?;
        self.stage_writers
            .set(StageWriters { pool, active: Mutex::default(), drained: Condvar::new() })
            .map_err(|_| anyhow::anyhow!("native settlement pool already initialized"))
    }

    /// Run exactly once, including on a lost COMMIT reply. The caller explicitly commits its transaction.
    /// A single DB worker or a NET visit continues to use the original owner session.
    #[track_caller]
    pub(crate) fn with_stage<T>(
        &self,
        db: bool,
        work: impl FnOnce(postgres::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let Some(writers) = self.stage_writers.get().filter(|_| db) else {
            return self.with(|client| {
                let mut tx = client.transaction()?;
                history_gate::native(&mut tx)?;
                work(tx)
            });
        };
        let check = || -> Result<()> {
            if !self.accepting.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
                return Err(AttemptEnded.into());
            }
            Ok(())
        };
        let _turn = {
            let mut active = writers.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            check()?;
            let started = Instant::now();
            active.push(started);
            Turn(writers, started)
        };
        let result = (|| {
            let epoch = self.epoch().context("native settlement requires an owner epoch")?;
            let mut client = writers.pool.get()?;
            check()?;
            let mut tx = client.transaction()?;
            // Transaction-local only. Migration 0016 takes the shared helper lock until COMMIT or
            // rollback, excluding a successor. Also check the complete destination and catalog binding.
            let hex: String = epoch.id().iter().map(|byte| format!("{byte:02x}")).collect();
            tx.batch_execute(&format!("set local atlas.helper_epoch = '{hex}'"))?;
            history_gate::native(&mut tx)?;
            epoch.verify_reader(&mut tx)?;
            check()?;
            work(tx)
        })();
        if let Err(error) = &result
            && !(outage::is_attempt_ended(error) && self.stop.load(Ordering::Acquire))
            && !outage::is_over_admission(error)
            && !outage::is_step_timed_out(error)
        {
            eprintln!("native settlement failed; cause={}", crate::pg::linker_runtime::failure_diagnostic(error));
            self.fail(classify(error));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg::{stage_queue_tests::runtime, testing::Schema};
    use std::sync::{Arc, mpsc};

    fn enable(owner: &Owner) {
        owner.enable_stage_writers(&owner.cache_destination().unwrap().storage, 2).unwrap();
    }

    #[test]
    fn duplicate_concurrent_settlement_verifies_the_winning_receipt() {
        use crate::pg::stage_queue::{Queue, Settlement, Visit};
        use crate::postprocess::apply::Applied;
        let Some(schema) = Schema::new() else { return };
        let runtime = runtime(&schema);
        enable(&runtime.owner);
        crate::pg::stage_queue_tests::push(&runtime);
        let queue = Queue::for_owner(&runtime.owner).unwrap();
        let claims = queue.claim(10, 1, 60).unwrap();
        let claim = &claims[0];
        let ready = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let run = || {
                let applied = Applied { release_id: claim.release_id(), set_done: 4, ..Default::default() };
                let visit = Visit::prepare(claim, applied, [1; 32]).unwrap();
                ready.wait();
                queue.settle(claim, visit, 11).unwrap()
            };
            let worker = scope.spawn(run);
            [run(), worker.join().unwrap()]
        });
        assert!(results.contains(&Settlement::Applied));
        assert!(results.contains(&Settlement::Replayed));
        runtime.owner.close();
    }

    #[test]
    fn settlement_overlaps_on_distinct_sessions_and_close_drains_without_admitting_waiters() {
        let Some(schema) = Schema::new() else { return };
        let runtime = runtime(&schema);
        let owner = &runtime.owner;
        enable(owner);
        let pid: i32 = owner.with(|c| Ok(c.query_one("select pg_backend_pid()", &[])?.get(0))).unwrap();
        owner
            .with_stage(false, |mut tx| {
                assert_eq!(tx.query_one("select pg_backend_pid()", &[])?.get::<_, i32>(0), pid);
                Ok(())
            })
            .unwrap();
        let (entered, ready) = mpsc::channel();
        let mut release = Vec::new();
        let mut workers = Vec::new();
        let wait = Duration::from_secs(10);
        for _ in 0..2 {
            let (send, resume) = mpsc::channel();
            release.push(send);
            let entered = entered.clone();
            let owner = Arc::clone(owner);
            workers.push(std::thread::spawn(move || {
                owner.with_stage(true, |mut tx| {
                    entered.send(tx.query_one("select pg_backend_pid()", &[])?.get::<_, i32>(0))?;
                    resume.recv_timeout(wait)?;
                    tx.commit()?;
                    Ok(())
                })
            }));
        }
        let first = ready.recv_timeout(wait).unwrap();
        let second = ready.recv_timeout(wait).unwrap();
        assert_ne!(first, second);
        assert!(![first, second].contains(&pid));
        let queued = Arc::clone(owner);
        let waiting = std::thread::spawn(move || queued.with_stage::<()>(true, |_| panic!("stale callback")));
        let writers = owner.stage_writers.get().unwrap();
        let deadline = Instant::now() + wait;
        while writers.active.lock().unwrap().len() < 3 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let closing = Arc::clone(owner);
        let closed = std::thread::spawn(move || closing.close());
        while !owner.stop.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(!closed.is_finished());
        for send in release {
            send.send(()).unwrap();
        }
        closed.join().unwrap();
        for worker in workers {
            worker.join().unwrap().unwrap();
        }
        assert!(outage::is_attempt_ended(&waiting.join().unwrap().unwrap_err()));
        assert!(owner.failure().is_none());
    }

    #[test]
    fn settlement_checks_history_and_live_owner_before_callback() {
        for end in ["register", "unlock"] {
            let Some(schema) = Schema::new() else { return };
            let runtime = runtime(&schema);
            let owner = &runtime.owner;
            enable(owner);
            owner
                .with(|c| {
                    if end == "register" {
                        c.batch_execute(
                            "insert into history_imports(import_id,source_fingerprint,contract_version,state,
                            expected_database,expected_schema,expected_role,expected_owner,reserved_next_seq,checkpoint)
                            values(decode(repeat('01',32),'hex'),decode(repeat('01',32),'hex'),1,'loading',
                            'test','test','test','test',900,'')",
                        )?;
                    } else {
                        c.query_one(
                            "select pg_advisory_unlock(hashtext('atlas.indexer'),hashtext($1))",
                            &[&schema.name],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            assert!(owner.with_stage::<()>(true, |_| panic!("unfenced callback")).is_err());
            assert!(owner.failure().is_some());
            owner.close();
        }
    }

    #[test]
    fn settlement_does_not_replay_an_ambiguous_commit_or_accept_another_turn() {
        let Some(schema) = Schema::new() else { return };
        let runtime = runtime(&schema);
        let owner = &runtime.owner;
        enable(owner);
        let mut calls = 0;
        let result: Result<()> = owner.with_stage(true, |mut tx| {
            calls += 1;
            tx.execute("insert into meta(key,value) values('settlement_once',1)", &[])?;
            tx.commit()?;
            Err(outage::SessionUnavailable.into())
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        assert_eq!(owner.failure(), Some(outage::Failure::Unavailable));
        assert!(owner.with_stage::<()>(true, |_| panic!("second turn")).is_err());
        owner.close();
        let next = crate::pg::stage_queue_tests::runtime(&schema);
        next.owner
            .with(|c| {
                let row = c.query_one("select count(*) from meta where key='settlement_once'", &[])?;
                assert_eq!(row.get::<_, i64>(0), 1);
                Ok(())
            })
            .unwrap();
        next.owner.close();
    }
}

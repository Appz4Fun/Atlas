//! Native startup admission; ownership and destination fencing remain in Runtime.

use super::outage::{AttemptEnded, Failure, SessionUnavailable, classify};
use anyhow::{Context, Result, ensure};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

use crate::config::{Config, HeaderStoreConfig};
use crate::indexer::{Db, PgWriteLimits, shared_postgres_db};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Profile {
    opaque_yenc_groups: Vec<String>,
    named_yenc_groups: Vec<String>,
    remux_tiers_only: bool,
    storage: super::StorageConfig,
    headers: HeaderStoreConfig,
}

impl Profile {
    pub(crate) fn check(config: &Config, headers: &HeaderStoreConfig) -> Result<()> {
        ensure!(headers.enabled, "native ingestion requires the NXV header store");
        crate::postprocess::native::ConfigPin::validate(config)?;
        ensure!(!config.auto_run_compact, "native ingestion requires SQLite compaction to be disabled");
        ensure!(!config.shared_catalog.enabled, "native ingestion cannot publish the SQLite catalog mirror");
        ensure!(
            !config.overview_archive.enabled,
            "native ingestion does not run the retired raw overview archive; use the canonical NXV header store"
        );
        Ok(())
    }

    pub(crate) fn check_reload(&self, config: &Config) -> Result<()> {
        ensure!(
            crate::config::storage_config() == self.storage,
            "native ingestion storage destination changed; restart with the intended destination"
        );
        ensure!(
            config.opaque_yenc_groups == self.opaque_yenc_groups,
            "restart the indexer after changing opaque_yenc_groups"
        );
        ensure!(
            config.named_yenc_groups == self.named_yenc_groups,
            "restart the indexer after changing named_yenc_groups"
        );
        ensure!(
            config.remux_tiers_only == self.remux_tiers_only,
            "restart the indexer after changing remux_tiers_only"
        );
        let headers = crate::config::header_store_config();
        ensure!(headers == self.headers, "native ingestion header-store configuration changed");
        Self::check(config, &headers)
    }
}

pub(crate) struct Runtime {
    pub(crate) db: Db,
    pub(crate) profile: Profile,
    pub(crate) owner: Arc<Owner>,
    pub(crate) identity: DestinationIdentity,
    // Held outside Tokio for the full indexing run. Claims are reclaimed only
    // after this connection has acquired sole indexer ownership of the schema.
}

/// How long one proof that this session holds the epoch serves the turns after it. Each turn proved it again (three
/// round trips, one joining `pg_stat_activity` and `pg_locks`), and on prod that was a quarter of the session's time,
/// more than the saves it fenced. The session holds the exclusive advisory lock all along, soo no other indexer can
/// take the schema while it lives; what a fresh proof adds is noticing an operator's change to the epoch, schema or
/// catalog binding, now at most this late. A failed proof is never reused. Migrations take their own lock, not the
/// indexer's (`migrate::run`), soo a schema migrated under a live owner is noticed up to this much (and one turn)
/// later than before; writers that verify the epoch inside their own transaction are unaffected.
const EPOCH_PROOF_FOR: std::time::Duration = std::time::Duration::from_secs(1);

/// Read-only sessions beside the owner (`Owner::read_only`) unless `native_reader_sessions` says otherwise.
pub(crate) const READER_SESSIONS: usize = 3;
pub(crate) const READER_SESSIONS_MOST: usize = 8;
/// How long `Owner::read_only` waits for a free reader session before taking an owner turn instead.
const READER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Statement timeout of the reader's own epoch proofs.
const READER_PROOF_TIMEOUT: &str = "10s";

/// The original session owns the exclusive lock. Helper writes are fenced on its epoch.
/// A lost session cannot continue writing through a different pooled client.
pub(crate) struct Owner {
    client: Mutex<Option<postgres::Client>>,
    pub(crate) schedule: super::release_writer::Schedule,
    admission: Admission,
    pub(crate) stop: Arc<AtomicBool>,
    accepting: AtomicBool,
    failure: AtomicU8,
    busy_since: Mutex<Option<std::time::Instant>>,
    /// When this session last proved it still holds the epoch (see `EPOCH_PROOF_FOR`).
    verified_at: Mutex<Option<std::time::Instant>>,
    cache_destination: Option<CacheDestination>,
    epoch: Option<super::stage::OwnerEpoch>,
    /// Read-only sessions beside the owner for long read-only transactions (`read_only`); unset, they take an owner turn.
    readers: std::sync::OnceLock<Arc<super::Pool>>,
    /// Read-only transactions run on `readers` (`read_only`), counted for tests and diagnostics.
    reader_reads: std::sync::atomic::AtomicU64,
    stage_writers: std::sync::OnceLock<StageWriters>,
}

#[path = "stage_writers.rs"]
mod stage_writers;
use stage_writers::StageWriters;

/// Ingestion takes up to `INGEST_TURNS` turns, then a waiting ordinary one. Within each ordinary turn,
/// service/control and scheduler selection alternate, FIFO within each queue.
/// Neither publication nor ingestion waits behind every queued frontier probe;
/// each class still progresses. This bounds ordering, never running SQL time.
#[derive(Default)]
struct Admission {
    state: Mutex<AdmissionState>,
    changed: Condvar,
}
#[derive(Default)]
struct AdmissionState {
    waiting: [std::collections::VecDeque<Arc<()>>; 3],
    active: bool,
    /// ingestion turns admitted since the last ordinary one (see `INGEST_TURNS`)
    next: usize,
    selection_next: bool,
}

/// Ingestion turns (saves and their progress) admitted in a row before a waiting ordinary turn gets one. It was one,
/// soo saves never had more than half the owner session's turns while post-processing, the scheduler and the caches
/// had work queued, and on prod fetched headers waited on that. Ordinary work still gets every fourth turn.
const INGEST_TURNS: usize = 3;
struct OwnerTurn<'a> {
    admission: &'a Admission,
    id: Arc<()>,
    class: usize,
    active: bool,
}
impl Admission {
    fn enter(&self, class: usize, stop: &AtomicBool, accepting: &AtomicBool) -> Result<OwnerTurn<'_>> {
        let mut turn = OwnerTurn { admission: self, id: Arc::new(()), class, active: false };
        let mut state = self.state.lock().map_err(|_| anyhow::anyhow!("native owner admission is poisoned"))?;
        state.waiting[class].push_back(turn.id.clone());
        loop {
            if stop.load(Ordering::Acquire) || !accepting.load(Ordering::Acquire) {
                // Drop the state lock BEFORE the queued turn removes itself.
                drop(state);
                return Err(AttemptEnded.into());
            }
            // Up to INGEST_TURNS ingestion turns, then a waiting ordinary one. Only
            // an actual ordinary admission advances the service/selection subturn.
            let ordinary = if state.waiting[1].is_empty() {
                2
            } else if state.waiting[2].is_empty() || !state.selection_next {
                1
            } else {
                2
            };
            let chosen = if state.waiting[0].is_empty() {
                ordinary
            } else if state.waiting[ordinary].is_empty() || state.next < INGEST_TURNS {
                0
            } else {
                ordinary
            };
            if !state.active
                && chosen == class
                && state.waiting[class].front().is_some_and(|id| Arc::ptr_eq(id, &turn.id))
            {
                state.waiting[class].pop_front();
                state.active = true;
                state.next = if class == 0 { state.next.saturating_add(1) } else { 0 };
                if class != 0 {
                    state.selection_next = class == 1;
                }
                turn.active = true;
                drop(state);
                return Ok(turn);
            }
            // Existing operator-stop sites write the shared atomic directly.
            // Timed wake observes them even when the active PG call is stuck;
            // fail/close also notify immediately. This is not a SQL timeout.
            state = self
                .changed
                .wait_timeout(state, std::time::Duration::from_millis(25))
                .map_err(|_| anyhow::anyhow!("native owner admission is poisoned"))?
                .0;
        }
    }
}
impl Drop for OwnerTurn<'_> {
    fn drop(&mut self) {
        let mut state = self.admission.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.active {
            state.active = false;
        } else if let Some(at) = state.waiting[self.class].iter().position(|id| Arc::ptr_eq(id, &self.id)) {
            state.waiting[self.class].remove(at);
        }
        drop(state);
        self.admission.changed.notify_all();
    }
}

/// Only public source-relative components may appear in an operational log.
fn source_callsite(file: &str, line: u32) -> String {
    let normalized = file.replace('\\', "/");
    let source = normalized.strip_prefix("src/").or_else(|| normalized.rsplit_once("/src/").map(|(_, source)| source));
    let mut parts = vec!["src"];
    if let Some(source) = source {
        for part in source.split('/') {
            match part {
                "" | "." => {}
                ".." if parts.len() > 1 => {
                    parts.pop();
                }
                ".." => return format!("unknown:{line}"),
                _ if part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) => {
                    parts.push(part)
                }
                _ => return format!("unknown:{line}"),
            }
        }
        if parts.len() > 1 {
            return format!("{}:{line}", parts.join("/"));
        }
    }
    format!("unknown:{line}")
}

#[track_caller]
fn caller_diagnostic() -> String {
    let caller = std::panic::Location::caller();
    source_callsite(caller.file(), caller.line())
}

impl Owner {
    pub(crate) fn new(client: postgres::Client) -> Self {
        Self {
            client: Mutex::new(Some(client)),
            schedule: Default::default(),
            admission: Admission::default(),
            stop: Arc::new(AtomicBool::new(false)),
            accepting: AtomicBool::new(true),
            failure: AtomicU8::new(0),
            busy_since: Mutex::new(None),
            verified_at: Mutex::new(None),
            cache_destination: None,
            epoch: None,
            readers: std::sync::OnceLock::new(),
            reader_reads: std::sync::atomic::AtomicU64::new(0),
            stage_writers: std::sync::OnceLock::new(),
        }
    }

    fn with_cache_destination(
        client: postgres::Client,
        storage: super::StorageConfig,
        identity: DestinationIdentity,
        version: i32,
        epoch: super::stage::OwnerEpoch,
    ) -> Self {
        let mut owner = Self::new(client);
        owner.cache_destination = Some(CacheDestination { storage, identity, version });
        owner.epoch = Some(epoch);
        owner
    }

    pub(crate) fn cache_destination(&self) -> Option<&CacheDestination> {
        self.cache_destination.as_ref()
    }

    pub(crate) fn epoch(&self) -> Option<&super::stage::OwnerEpoch> {
        self.epoch.as_ref()
    }

    #[track_caller]
    pub(crate) fn with<T>(&self, work: impl FnOnce(&mut postgres::Client) -> Result<T>) -> Result<T> {
        self.with_class(1, work)
    }

    /// Only ingestion commits and their durable progress callbacks use this
    /// class. Authority/epoch checks remain identical to every other callback.
    #[track_caller]
    pub(crate) fn with_ingest<T>(&self, work: impl FnOnce(&mut postgres::Client) -> Result<T>) -> Result<T> {
        self.with_class(0, work)
    }

    /// Indexer claims and closed scheduler read selectors use this class.
    /// It remains ordinary work, alternating with service/control callbacks.
    #[track_caller]
    pub(crate) fn with_selection<T>(&self, work: impl FnOnce(&mut postgres::Client) -> Result<T>) -> Result<T> {
        self.with_class(2, work)
    }

    #[cfg(test)]
    pub(crate) fn admission_waiters_for_test(&self) -> [usize; 3] {
        let state = self.admission.state.lock().unwrap();
        std::array::from_fn(|n| state.waiting[n].len())
    }

    #[track_caller]
    fn with_class<T>(&self, class: usize, work: impl FnOnce(&mut postgres::Client) -> Result<T>) -> Result<T> {
        let wait = crate::metrics::span(match class {
            0 => "owner.ingest_wait",
            2 => "owner.selection_wait",
            _ => "owner.service_wait",
        });
        let _turn = self.admission.enter(class, &self.stop, &self.accepting).inspect_err(|error| {
            if !super::outage::is_attempt_ended(error) {
                self.fail(Failure::Fatal);
            }
        })?;
        drop(wait);
        // Declared after the turn: the original Client guard always drops
        // first, including unwinding. No next callback can bypass its drain.
        let mut held = self.client.lock().map_err(|_| {
            self.fail(Failure::Fatal);
            anyhow::anyhow!("native owner connection is poisoned")
        })?;
        if !self.accepting.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
            return Err(AttemptEnded.into());
        }
        *self.busy_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
        let result = match held.as_mut() {
            Some(client) if !client.is_closed() => {
                self.epoch.as_ref().map_or(Ok(()), |epoch| self.verify_epoch(epoch, client)).and_then(|()| {
                    if !self.accepting.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
                        Err(AttemptEnded.into())
                    } else {
                        work(client)
                    }
                })
            }
            _ => Err(SessionUnavailable.into()),
        };
        *self.busy_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if let Err(error) = &result {
            // A bounded read can observe the operator's stop between pages.
            // It did no new work; preserve any independently recorded failure.
            let canceled = super::outage::is_attempt_ended(error) && self.stop.load(Ordering::Acquire);
            // One release past an admission limit fails that release's step, not the session.
            if super::outage::is_over_admission(error) || super::outage::is_step_timed_out(error) {
                eprintln!("native owner callback failed one step; caller={}; cause={error:#}", caller_diagnostic());
            } else if !canceled || self.failure().is_some() {
                eprintln!(
                    "native owner callback failed; caller={}; prior_failure={:?}; cause={}",
                    caller_diagnostic(),
                    self.failure(),
                    super::linker_runtime::failure_diagnostic(error)
                );
                self.fail(classify(error));
            }
        }
        result
    }

    /// Read-only sessions for `read_only`; set once, when the runtime opens.
    pub(crate) fn set_readers(&self, pool: Arc<super::Pool>) {
        let _ = self.readers.set(pool);
    }

    /// Read-only transactions that ran on the reader sessions rather than the owner.
    pub(crate) fn reader_reads(&self) -> u64 {
        self.reader_reads.load(Ordering::Acquire)
    }

    /// `work` in one READ ONLY REPEATABLE READ transaction. With reader sessions (`set_readers`) and an epoch, on one
    /// of those, never taking an owner turn: on prod the repair candidate scan and the post-processing step reads held
    /// the owner session more than half its time, and backfill claims and saves queued behind them.
    ///
    /// The transaction's first statement is the reader's epoch proof (`OwnerEpoch::verify_reader`), which takes the
    /// snapshot: every row `work` reads was read while this epoch was the current active one and its owner backend
    /// held the exclusive lock. The closing proof, before the result is handed back, sees the epoch rows of that same
    /// snapshot again; what it adds is a fresh look at the live views (`pg_stat_activity`, `pg_locks`): the original
    /// owner backend is still alive and still holds the exclusive indexer lock, which no successor can take while it
    /// does. Each proof runs under its own statement timeout.
    ///
    /// No reader session free within `READER_WAIT` (or none can be opened): the read takes an owner turn, as it did
    /// without readers, and a stop is noticed meanwhile. Without readers it always runs on the owner session. Errors
    /// are classified as an owner callback's: a statement timeout or an admission limit fails one step, a stop ends
    /// the attempt, anything else fails the owner.
    #[track_caller]
    pub(crate) fn read_only<T>(&self, work: impl FnOnce(&mut postgres::Transaction<'_>) -> Result<T>) -> Result<T> {
        self.with_optional_reader(|reader| match reader {
            Some(tx) => work(tx),
            None => self.with(|client| {
                let mut tx = client
                    .build_transaction()
                    .isolation_level(postgres::IsolationLevel::RepeatableRead)
                    .read_only(true)
                    .start()?;
                let value = work(&mut tx)?;
                tx.commit()?;
                Ok(value)
            }),
        })
    }

    /// Cooperative cancellation only. This grants no authority to read or write.
    pub(super) fn check_accepting(&self) -> Result<()> {
        if !self.accepting.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
            return Err(AttemptEnded.into());
        }
        Ok(())
    }

    /// A database visit can share the two reader proofs across many Steps. Never
    /// run the whole visit under the owner mutex: Steps take their own owner turns.
    #[track_caller]
    pub(crate) fn with_optional_reader<T>(
        &self,
        work: impl FnOnce(Option<&mut postgres::Transaction<'_>>) -> Result<T>,
    ) -> Result<T> {
        let (Some(pool), Some(epoch)) = (self.readers.get(), self.epoch.as_ref()) else {
            return work(None);
        };
        self.check_accepting()?;
        let Ok(mut client) = pool.get_before(std::time::Instant::now() + READER_WAIT) else {
            return work(None);
        };
        let caller = caller_diagnostic();
        let result = (|| {
            self.check_accepting()?;
            let mut tx = client
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()?;
            // SET takes no snapshot; the proof below is the first statement that does
            tx.batch_execute(&format!("set local statement_timeout = '{READER_PROOF_TIMEOUT}'"))?;
            epoch.verify_reader(&mut tx)?;
            tx.batch_execute("set local statement_timeout = default")?;
            self.reader_reads.fetch_add(1, Ordering::AcqRel);
            let value = work(Some(&mut tx))?;
            // `work` may have left a nearly spent statement timeout (the repair reads bound each statement by their
            // remaining budget); the closing proof gets its own
            let closing = tx
                .batch_execute(&format!("set local statement_timeout = '{READER_PROOF_TIMEOUT}'"))
                .map_err(anyhow::Error::from)
                .and_then(|()| epoch.verify_reader(&mut tx));
            match closing {
                // `work` handled an error of its own and returned a value (the repair reads return a statement
                // their budget cut short as `Deferred`), which left the transaction aborted: nothing more runs in
                // it, so it is rolled back, as committing it on the owner would. Its reads all came before the
                // abort, on the snapshot the opening proof was taken on. On prod this ended the whole attempt.
                Err(error) if is_aborted_transaction(&error) => {
                    tx.rollback()?;
                    // Still require the live lock. Prove it on the same reader in a fresh
                    // transaction, without replaying work or acquiring another session.
                    let mut proof = client
                        .build_transaction()
                        .isolation_level(postgres::IsolationLevel::RepeatableRead)
                        .read_only(true)
                        .start()?;
                    proof.batch_execute(&format!("set local statement_timeout = '{READER_PROOF_TIMEOUT}'"))?;
                    epoch.verify_reader(&mut proof)?;
                    proof.commit()?;
                    Ok(value)
                }
                Err(error) => Err(error),
                Ok(()) => {
                    tx.commit()?;
                    Ok(value)
                }
            }
        })();
        if let Err(error) = &result {
            let canceled = super::outage::is_attempt_ended(error) && self.stop.load(Ordering::Acquire);
            if super::outage::is_over_admission(error) || super::outage::is_step_timed_out(error) {
                eprintln!("native reader failed one step; caller={caller}; cause={error:#}");
            } else if !canceled || self.failure().is_some() {
                eprintln!(
                    "native reader failed; caller={caller}; prior_failure={:?}; cause={}",
                    self.failure(),
                    super::linker_runtime::failure_diagnostic(error)
                );
                self.fail(classify(error));
            }
        }
        result
    }

    /// Every reader session held, for tests of a full reader pool.
    #[cfg(test)]
    pub(crate) fn hold_readers_for_test(&self) -> Vec<super::Conn<'_>> {
        let pool = self.readers.get().expect("reader sessions");
        let mut held = Vec::new();
        while let Ok(conn) = pool.get_before(std::time::Instant::now() + std::time::Duration::from_millis(200)) {
            held.push(conn);
        }
        held
    }

    /// `epoch.verify` on this session, unless it passed within `EPOCH_PROOF_FOR`. Called with the session held.
    fn verify_epoch(&self, epoch: &super::stage::OwnerEpoch, client: &mut postgres::Client) -> Result<()> {
        let mut at = self.verified_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if at.is_some_and(|t| t.elapsed() < EPOCH_PROOF_FOR) {
            return Ok(());
        }
        *at = None;
        epoch.verify(client)?;
        *at = Some(std::time::Instant::now());
        Ok(())
    }

    pub(crate) fn fail(&self, failure: Failure) {
        self.failure.fetch_max(if failure == Failure::Fatal { 2 } else { 1 }, Ordering::AcqRel);
        self.stop.store(true, Ordering::Release);
        self.admission.changed.notify_all();
    }

    pub(crate) fn failure(&self) -> Option<Failure> {
        match self.failure.load(Ordering::Acquire) {
            0 => None,
            1 => Some(Failure::Unavailable),
            _ => Some(Failure::Fatal),
        }
    }

    /// A silent local forward can ACK TCP while withholding PG replies. Mark
    /// quarantine independently of the client mutex; never abandon that work
    /// or acquire a replacement owner until it actually drains.
    pub(crate) fn overdue(&self) -> bool {
        self.stage_writers.get().is_some_and(StageWriters::overdue)
            || self
                .busy_since
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some_and(|since| since.elapsed() >= std::time::Duration::from_secs(30))
    }

    /// Run outside Tokio after worker drain. Queued blocking callbacks may
    /// retain this Owner, but can never access a replacement session.
    pub(crate) fn close(&self) {
        self.accepting.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        self.admission.changed.notify_all();
        if let Some(writers) = self.stage_writers.get() {
            writers.drain();
        }
        let mut held = self.client.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(held.take());
    }

    /// Closed intentional-stop accounting, after actual worker joins and before
    /// close. This is not a stop-tolerant callback API or replacement session.
    pub(crate) fn finalize_native_stop(
        &self,
        joined: &crate::postprocess::native::JoinedWorkers,
        now: i64,
    ) -> Result<Vec<super::stage_queue::StopDisposition>> {
        use super::stage_queue::StopAuthorityError;
        if !joined.for_owner(self)
            || !self.stop.load(Ordering::Acquire)
            || tokio::runtime::Handle::try_current().is_ok()
        {
            return Err(StopAuthorityError.into());
        }
        let recorded = || match self.failure() {
            None => Ok(()),
            Some(Failure::Unavailable) => Err(anyhow::Error::new(SessionUnavailable)),
            Some(Failure::Fatal) => Err(anyhow::anyhow!("native stop finalization has a recorded fatal failure")),
        };
        recorded()?;
        let mut held = self.client.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        recorded()?;
        let client = held.as_mut().ok_or_else(|| anyhow::Error::new(super::outage::AttemptEnded))?;
        let epoch = self.epoch.as_ref().ok_or_else(|| anyhow::Error::new(StopAuthorityError))?;
        *self.busy_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
        let result = (|| {
            epoch.verify(client)?;
            let mut tx = client.transaction()?;
            super::history_gate::native(&mut tx)?;
            epoch.verify(&mut tx)?;
            let mut report = Vec::new();
            for claim in joined.pending() {
                report.push(super::stage_queue::finalize_stop_in(&mut tx, epoch, claim, now)?);
            }
            // Every worker joined. Return unfinished DB batches immediately, retaining operation IDs
            // so a lost result can still be reconciled. Failed attempts are reclaimed by open_epoch.
            tx.execute(
                "update pp_queue set lease_token=null,lease_until=null,lease_epoch=null
                 where lease_token is not null and lease_epoch=$1",
                &[&&epoch.id()[..]],
            )?;
            epoch.verify(&mut tx)?;
            recorded()?;
            tx.commit()?;
            Ok(report)
        })();
        *self.busy_since.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if let Err(error) = &result {
            eprintln!(
                "native owner stop finalization failed; prior_failure={:?}; cause={}",
                self.failure(),
                super::linker_runtime::failure_diagnostic(error)
            );
            self.fail(classify(error));
        }
        result
    }
}

#[derive(Clone)]
pub(crate) struct CacheDestination {
    pub(crate) storage: super::StorageConfig,
    pub(crate) identity: DestinationIdentity,
    pub(crate) version: i32,
}

/// Catalog pins supplement the fixed configured destination without requiring
/// cluster-control privileges. They are not cryptographic cluster identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DestinationIdentity {
    database: String,
    role: String,
    session_role: String,
    ids: Vec<u32>,
}

pub(crate) fn destination_identity(client: &mut postgres::Client, schema: &str) -> Result<DestinationIdentity> {
    destination_identity_in(client, schema)
}

pub(crate) fn destination_identity_in(
    client: &mut impl postgres::GenericClient,
    schema: &str,
) -> Result<DestinationIdentity> {
    let row = client.query_one(
        "select current_database(),current_user,session_user,d.oid,r.oid,s.oid,n.oid,n.nspowner,c.oid
         from pg_database d join pg_roles r on r.rolname=current_user
         join pg_roles s on s.rolname=session_user join pg_namespace n on n.nspname=$1
         join pg_class c on c.relnamespace=n.oid and c.relname='schema_migrations'
         where d.datname=current_database()",
        &[&schema],
    )?;
    Ok(DestinationIdentity {
        database: row.get(0),
        role: row.get(1),
        session_role: row.get(2),
        ids: (3..9).map(|i| row.get(i)).collect(),
    })
}

impl Drop for Owner {
    fn drop(&mut self) {
        let client = self.client.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::spawn(move || drop(client));
        } else {
            drop(client);
        }
    }
}

impl Runtime {
    pub(crate) fn open(
        config: &Config,
        storage: super::StorageConfig,
        headers: HeaderStoreConfig,
        hosts: &[String],
        expected_identity: &mut Option<DestinationIdentity>,
    ) -> Result<Self> {
        storage.check().context("invalid native storage configuration")?;
        ensure!(storage.is_postgres(), "native ingestion requires PostgreSQL storage");
        Profile::check(config, &headers)?;
        let connection = owner_connection_config(&storage)?;
        let expected = connection.get_dbname().context("native storage requires an explicit database name")?;
        // Validate schema/version and transport policy before taking ownership or changing rows.
        let db = shared_postgres_db(&storage, expected, PgWriteLimits::default())
            .context("validating the native catalog destination")?;
        let mut owner = connection.connect(postgres::NoTls).context("opening the native owner session")?;
        let identity = destination_identity(&mut owner, &storage.schema)?;
        ensure!(
            expected_identity.as_ref().is_none_or(|expected| *expected == identity),
            "native PostgreSQL destination identity changed"
        );
        let version = super::migrate::version(&mut owner, &storage.schema)?;
        ensure!(
            version == super::migrate::MIGRATIONS.last().expect("storage migrations").0,
            "native PostgreSQL schema version changed"
        );
        // Pin even when an initialization COMMIT later loses its response.
        *expected_identity = Some(identity.clone());
        let locked: bool = owner
            .query_one("select pg_try_advisory_lock(hashtext('atlas.indexer'), hashtext($1))", &[&storage.schema])?
            .get(0);
        ensure!(locked, "another native indexer owns this PostgreSQL schema");
        owner.batch_execute(&format!("set search_path to \"{}\"", storage.schema))?;
        let epoch = super::stage::open_epoch(&mut owner, &storage, &headers, version)?;
        // Before any save: the local article store, when config.toml turns it on.
        // The sole-indexer lock above means every save of an earlier process has ended.
        let stop = AtomicBool::new(false);
        crate::article_local::ensure_writer(&mut owner, &storage.schema, &stop)
            .context("opening the local article store")?;
        {
            let mut tx = owner.transaction()?;
            super::history_gate::native(&mut tx).context("historical readiness before native cursor initialization")?;
            tx.commit()?;
            let pg = super::sql::Pg::new(&mut owner);
            let sql: &dyn super::sql::Sql = &pg;
            let lockstep = config.backfill_lockstep_days.unwrap_or(crate::chunks::LOCKSTEP_DAYS);
            crate::chunks::LOCKSTEP.store(lockstep, Ordering::Relaxed);
            println!("backfill lockstep window: {lockstep} day(s)");
            sql.tx(|connection| {
                crate::chunks::set_forward_start(
                    connection,
                    config.backfill_start_days_back,
                    chrono::Utc::now().timestamp(),
                )?;
                crate::chunks::release_left_over(connection, hosts)?;
                Ok(())
            })
            .context("initializing native indexer cursors")?;
        }
        let mut owner = Owner::with_cache_destination(owner, storage.clone(), identity.clone(), version, epoch);
        owner.schedule = (&config.postprocess).into();
        let owner = Arc::new(owner);
        let mut db = crate::indexer::owned_postgres_db(db, owner.clone(), PgWriteLimits::default())?;
        db.opaque_yenc_groups.clone_from(&config.opaque_yenc_groups);
        db.named_yenc_groups.clone_from(&config.named_yenc_groups);
        db.remux_tiers_only = config.remux_tiers_only;
        if let Some(n) =
            config.native_helper_writers.filter(|&n| n > 0).map(|n| n.min(super::ingest::HELPER_WRITERS_MOST))
        {
            // saves beside the owner session, fenced on its epoch by the write guard (migration 0016)
            let epoch = *owner.epoch().context("native owner epoch is unavailable")?.id();
            let pool = Arc::new(super::Pool::new(&super::StorageConfig { max_connections: n, ..storage.clone() })?);
            db = crate::indexer::with_helper_writers(db, super::ingest::Helpers::new(pool, &epoch).of(owner.clone()));
            println!("native saves: {n} helper writer sessions beside the owner");
        }
        if config.postprocess.enabled && config.postprocess.workers > 1 {
            owner.enable_stage_writers(&storage, config.postprocess.workers)?;
        }
        let readers = config.native_reader_sessions.unwrap_or(READER_SESSIONS);
        if readers > 0 {
            owner.set_readers(Arc::new(super::Pool::new(&super::StorageConfig {
                max_connections: readers,
                ..storage.clone()
            })?));
            println!("native reads: {readers} read-only sessions beside the owner");
        }
        Ok(Self {
            db,
            profile: Profile {
                storage,
                headers,
                opaque_yenc_groups: config.opaque_yenc_groups.clone(),
                named_yenc_groups: config.named_yenc_groups.clone(),
                remux_tiers_only: config.remux_tiers_only,
            },
            owner,
            identity,
        })
    }

    pub(crate) fn configured_headers(&self) -> HeaderStoreConfig {
        self.profile.headers.clone()
    }

    pub(crate) fn schema(&self) -> &str {
        &self.profile.storage.schema
    }

    pub(crate) fn header_config(&self) -> Result<HeaderStoreConfig> {
        self.owner.epoch().context("native owner epoch is unavailable")?.catalog().header_config(&self.profile.headers)
    }
}

fn owner_connection_config(storage: &super::StorageConfig) -> Result<postgres::Config> {
    // Keep ownership sessions under the same transport policy as pooled sessions.
    Ok(super::Pool::new(storage)?.config.clone())
}

#[cfg(test)]
#[path = "native_profile_tests.rs"]
mod native_profile_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[ignore = "requires an explicit isolated ATLAS_PG_TEST_URL"]
    fn original_owner_retains_typed_parameter_failure_for_safe_first_cause_diagnostic() {
        let schema = super::super::testing::Schema::new().expect("explicit isolated ATLAS_PG_TEST_URL required");
        let owner = Owner::new(postgres::Client::connect(&schema.url, postgres::NoTls).unwrap());
        let result: Result<()> = owner.with(|client| {
            client.query_one("select $1::bigint", &[&1_i32])?;
            Ok(())
        });
        let error = result.unwrap_err();
        assert!(error.downcast_ref::<postgres::Error>().is_some(), "original driver cause must survive");
        assert!(super::super::linker_runtime::failure_diagnostic(&error).contains("postgres_parameter:0"));
        assert_eq!(owner.failure(), Some(Failure::Fatal));
        assert!(owner.stop.load(Ordering::Acquire));
        owner.close();
    }

    #[test]
    fn native_failure_callsite_strips_private_prefixes_and_rejects_escape() {
        assert_eq!(
            source_callsite("/Users/private-sentinel/project/src/pg/stage_reads.rs", 53),
            "src/pg/stage_reads.rs:53"
        );
        assert_eq!(
            source_callsite(r"C:\private-sentinel\project\src\pg\stage_queue.rs", 108),
            "src/pg/stage_queue.rs:108"
        );
        assert_eq!(source_callsite("src/pg/../spotnet/native_step_reads.rs", 7), "src/spotnet/native_step_reads.rs:7");
        for path in ["/private-sentinel/no-source.rs", "src/../../private-sentinel", "src/private-sentinel:password.rs"]
        {
            assert_eq!(source_callsite(path, 1), "unknown:1");
        }
        let expected_line = line!() + 1;
        assert_eq!(caller_diagnostic(), format!("src/pg/indexer_runtime.rs:{expected_line}"));
    }

    #[test]
    fn cooperative_attempt_end_during_operator_stop_does_not_invent_storage_failure() {
        let Some(schema) = super::super::testing::Schema::new() else { return };
        let owner = Owner::new(postgres::Client::connect(&schema.url, postgres::NoTls).unwrap());
        let result: Result<()> = owner.with(|_| {
            owner.stop.store(true, Ordering::Release);
            Err(AttemptEnded.into())
        });
        assert!(super::super::outage::is_attempt_ended(&result.unwrap_err()));
        assert_eq!(owner.failure(), None);
        owner.fail(Failure::Fatal);
        let result: Result<()> = owner.with(|_| panic!("canceled owner callback executed"));
        assert!(result.is_err());
        assert_eq!(owner.failure(), Some(Failure::Fatal));
        owner.close();
    }

    #[test]
    fn close_waits_for_current_work_and_rejects_queued_stale_callbacks() {
        let Some(schema) = super::super::testing::Schema::new() else { return };
        let owner = Arc::new(Owner::new(postgres::Client::connect(&schema.url, postgres::NoTls).unwrap()));
        let (entered, ready) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let current = owner.clone();
        let work = std::thread::spawn(move || {
            current.with(|_| {
                entered.send(()).unwrap();
                proceed.recv().unwrap();
                Ok(())
            })
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let close_owner = owner.clone();
        let (closed, done) = std::sync::mpsc::channel();
        let close = std::thread::spawn(move || {
            close_owner.close();
            closed.send(()).unwrap();
        });
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while !owner.stop.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(done.try_recv().is_err(), "close abandoned active work");
        let queued_owner = owner.clone();
        let queued = std::thread::spawn(move || queued_owner.with(|_| panic!("stale callback ran")) as Result<()>);
        release.send(()).unwrap();
        work.join().unwrap().unwrap();
        close.join().unwrap();
        done.recv().unwrap();
        assert!(queued.join().unwrap().is_err());
        assert!(owner.with(|_| Ok(())).is_err());
    }

    #[test]
    fn owner_connection_uses_bounded_transport_defaults_and_url_overrides() {
        let mut storage = super::super::StorageConfig {
            backend: super::super::Backend::Postgres,
            url: "host=127.0.0.1 dbname=example".into(),
            schema: "example".into(),
            ..Default::default()
        };
        let connection = owner_connection_config(&storage).unwrap();
        assert_eq!(connection.get_connect_timeout(), Some(&Duration::from_secs(5)));
        assert_eq!(connection.get_keepalives_idle(), Duration::from_secs(30));
        assert_eq!(connection.get_keepalives_interval(), Some(Duration::from_secs(10)));
        assert_eq!(connection.get_keepalives_retries(), Some(3));
        assert_eq!(connection.get_tcp_user_timeout(), Some(&Duration::from_secs(30)));
        storage.url.push_str(
            " connect_timeout=7 keepalives_idle=9 keepalives_interval=2 keepalives_retries=4 tcp_user_timeout=11",
        );
        let connection = owner_connection_config(&storage).unwrap();
        assert_eq!(connection.get_connect_timeout(), Some(&Duration::from_secs(7)));
        assert_eq!(connection.get_keepalives_idle(), Duration::from_secs(9));
        assert_eq!(connection.get_keepalives_interval(), Some(Duration::from_secs(2)));
        assert_eq!(connection.get_keepalives_retries(), Some(4));
        assert_eq!(connection.get_tcp_user_timeout(), Some(&Duration::from_secs(11)));
    }
}

#[cfg(test)]
#[path = "owner_admission_tests.rs"]
mod owner_admission_tests;

#[cfg(test)]
#[path = "owner_epoch_protocol_tests.rs"]
mod owner_epoch_protocol_tests;

/// The error PostgreSQL gives a statement sent in a transaction an earlier error aborted (25P02).
fn is_aborted_transaction(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<postgres::Error>().and_then(postgres::Error::code)
            == Some(&postgres::error::SqlState::IN_FAILED_SQL_TRANSACTION)
    })
}

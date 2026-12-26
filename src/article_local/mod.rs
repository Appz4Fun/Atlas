//! The local article store: append-only `.nxv`-style segmented storage beside
//! the header store holding per-article rows (message id, part, bytes) of
//! every release. PostgreSQL stays the catalogue for releases and files and
//! hands out their ids; this store only answers which articles each release or
//! file has.
//!
//! The indexer is the single writer (`Store::open_writer`) and the web process
//! reads concurrently (`Store::open_reader`) via pinned snapshots and `pread`.
//! A save writes here first and names the PostgreSQL transaction it belongs to;
//! `settle` later asks PostgreSQL how that transaction ended and marks rolled-back
//! operations aborted in `tx/wal.log` and `tx/visibility.bin`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};

mod format;
mod reads;
mod reads_meta;
mod reads_nzb;
mod reads_services;
mod reads_stage;
mod runtime;
mod store;
#[cfg(test)]
mod tests;
mod tx;

pub(crate) use reads::*;
pub(crate) use runtime::{ensure_reader_snapshot, ensure_writer};
pub(crate) use store::{Store, StoreOptions};

/// What a nameless article said about itself, kept only for the article that won.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Envelope {
    pub subject: Vec<u8>,
    pub poster: Vec<u8>,
    pub posted_date: Vec<u8>,
    pub nzb_timestamp: i64,
    pub expected: Option<i64>,
    pub subject_file_index: Option<i64>,
    pub subject_file_total: Option<i64>,
}

/// One accepted article on its way in.
#[derive(Clone, Debug)]
pub(crate) struct NewRow<'a> {
    pub release_id: i64,
    pub file_id: i64,
    pub message_id: &'a [u8],
    pub part: Option<i64>,
    pub bytes: i64,
    pub envelope: Option<Envelope>,
}

/// The part numbers a save added to one file that the file did not have before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NewParts {
    pub file_id: i64,
    pub count: i64,
    pub first: i64,
    pub last: i64,
}

/// How PostgreSQL says a transaction ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Committed,
    RolledBack,
    /// Still running, so its rows stay as they are.
    Running,
}

/// An article's key in filters: the first 8 bytes of its message key.
pub(crate) fn seen_hash(message_id: &[u8]) -> i64 {
    i64::from_le_bytes(message_key(message_id)[..8].try_into().expect("8 bytes"))
}

/// The key PostgreSQL kept beside each article: the SHA-256 of its message id.
pub(crate) fn message_key(message_id: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(message_id).into()
}

/// The stores this process has open, by the PostgreSQL schema whose ids they
/// carry. A schema with no store keeps its articles in PostgreSQL as before.
static STORES: Mutex<Option<HashMap<String, Arc<Store>>>> = Mutex::new(None);
static OPEN: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn register(schema: &str, store: Store) -> Result<Arc<Store>> {
    let store = Arc::new(store);
    let mut stores = STORES.lock().map_err(|_| anyhow::anyhow!("the local article store registry is poisoned"))?;
    let stores = stores.get_or_insert_with(HashMap::new);
    if stores.contains_key(schema) {
        bail!("this process already opened a local article store for schema {schema}");
    }
    stores.insert(schema.to_owned(), store.clone());
    OPEN.store(stores.len(), Ordering::Release);
    Ok(store)
}

pub(crate) fn unregister(schema: &str) {
    if let Ok(mut stores) = STORES.lock()
        && let Some(stores) = stores.as_mut()
    {
        stores.remove(schema);
        OPEN.store(stores.len(), Ordering::Release);
    }
}

/// Some local store is open in this process.
pub(crate) fn any_open() -> bool {
    OPEN.load(Ordering::Acquire) != 0
}

pub(super) fn of_schema_raw(schema: &str) -> Option<Arc<Store>> {
    if OPEN.load(Ordering::Acquire) == 0 {
        return None;
    }
    STORES.lock().ok()?.as_ref()?.get(schema).cloned()
}

/// The store for a schema, if this process opened one. For a reader store,
/// refreshes and returns a request-scoped pinned snapshot so in-flight reads
/// stay consistent even if the writer rolls or expires segments.
pub(crate) fn of_schema(schema: &str) -> Option<Arc<Store>> {
    let store = of_schema_raw(schema)?;
    if store.is_writer() {
        return Some(store);
    }
    match store.snapshot() {
        Ok(snap) => Some(Arc::new(snap)),
        Err(_) => Some(store),
    }
}

/// The store for the schema this connection writes, if this process opened one.
/// Costs a query only when some store is open. In the writing process, saves
/// whose transaction has ended are settled first.
pub(crate) fn of(client: &mut impl postgres::GenericClient) -> Result<Option<Arc<Store>>> {
    if OPEN.load(Ordering::Acquire) == 0 {
        return Ok(None);
    }
    let schema: Option<String> = client.query_one("select current_schema()::text", &[])?.try_get(0)?;
    match schema {
        Some(schema) => of_named(client, &schema),
        None => Ok(None),
    }
}

/// `of` for a connection whose schema the caller already read in this transaction.
pub(crate) fn of_named(client: &mut impl postgres::GenericClient, schema: &str) -> Result<Option<Arc<Store>>> {
    let Some(store) = of_schema(schema) else { return Ok(None) };
    // A save PostgreSQL rolled back must not be read as stored. The writer
    // confirms a commit it saw, so this finds something only after a failure.
    if store.is_writer() && store.has_unsettled()? {
        store.settle(|xid| pg_ended(client, xid))?;
    }
    Ok(Some(store))
}

/// The transaction `tx` deleted these releases from the catalogue: when the
/// schema keeps its articles locally, returns `(store, xid)` so the caller can
/// call `store.confirm(&xid)` immediately after committing `tx`.
pub(crate) fn retract_in_returning(
    tx: &mut postgres::Transaction<'_>,
    releases: &[i64],
) -> Result<Option<(Arc<Store>, String)>> {
    if releases.is_empty() {
        return Ok(None);
    }
    let Some(store) = of(tx)? else { return Ok(None) };
    let xid: String = tx.query_one("select pg_current_xact_id()::text", &[])?.try_get(0)?;
    store.retract(&xid, releases)?;
    Ok(Some((store, xid)))
}

/// The transaction `tx` deleted these releases from the catalogue: when the
/// schema keeps its articles locally, theirs are dropped once it commits.
pub(crate) fn retract_in(tx: &mut postgres::Transaction<'_>, releases: &[i64]) -> Result<()> {
    let _ = retract_in_returning(tx, releases)?;
    Ok(())
}

/// Ask PostgreSQL how the transaction `xid` ended. One too old for PostgreSQL
/// to remember is taken as committed: its rows were visible long enough to be
/// read. One PostgreSQL says it has never handed out was lost when the server
/// crashed before writing it down, so it never committed; that answer is an
/// error, asked under a savepoint so the caller's transaction survives it.
pub(crate) fn pg_ended(client: &mut impl postgres::GenericClient, xid: &str) -> Result<Ended> {
    let mut ask = client.transaction()?;
    let status: Option<String> = match ask.query_one("select pg_xact_status($1::text::xid8)", &[&xid]) {
        Ok(row) => row.try_get(0)?,
        Err(error) if error.code() == Some(&postgres::error::SqlState::INVALID_PARAMETER_VALUE) => Some("lost".into()),
        Err(error) => return Err(error.into()),
    };
    ask.rollback()?;
    Ok(match status.as_deref() {
        Some("in progress") => Ended::Running,
        Some("aborted" | "lost") => Ended::RolledBack,
        _ => Ended::Committed,
    })
}

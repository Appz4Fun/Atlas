//! The sub-day segment header store: every overview line obfuscated per article that Atlas fetches, from every
//! server (`live::linker_row`; the indexer saves the others itself), kept as immutable `.nxv` blocks
//! in rolling sub-day files per group (default 1h buckets), with no database. Rows wait in per-slab logs (durable
//! within about 100 ms, soo read cursors can move) until a slab is sealed into a block, which a single committer
//! appends with one full drive flush per batch. Segments leave as whole files once nothing keeps them, and in any
//! case once not written for `[header_store] retention_hours` (default 8.0h: `Store::retention_sweep`).
//!
//! The design is written up in the architecture plan ("Atlas header store without SQLite").

pub mod linker;
pub mod live;
mod recovery_read;
pub mod segment;
pub mod slab;
pub mod store;
pub mod sync;
pub mod tools;

pub use store::{Clamp, KeepSet, Store, StoreConfig, Ticket};

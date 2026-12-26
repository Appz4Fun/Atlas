//! `.nxv`-style segmented local article store (`Store`), replacing SQLite shards.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use super::format::{
    self, ArticleBlockHeader, BlockView, ENTRY_LEN, FLAG_HAS_ENVELOPES, HEADER_LEN, ManifestEntry, SegmentKey,
};
use super::tx::{self, STORE_FORMAT, SegmentIdentity, StatIdentity, StoreMeta, WalRecord, WalWriter};
use super::{Ended, NewParts, NewRow};

pub(crate) const DEFAULT_BUCKET_SECS: i64 = 3600;
pub(crate) const DEFAULT_RETENTION_SECS: u64 = 8 * 3600;
pub(crate) const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 60;

/// Transactions `written` remembers at most: one forgotten is only asked about later.
const WRITTEN_KEPT: usize = 4096;

/// Commits kept buffered via `confirm_later` before flushing to `tx/wal.log`.
const CONFIRMED_KEPT: usize = 1024;

/// Compact `tx/wal.log` when dead records exceed this count during retention sweep.
const WAL_COMPACT_THRESHOLD: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StoreOptions {
    pub retention: Option<Duration>,
    pub bucket_secs: i64,
    pub sweep_interval_secs: u64,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            retention: Some(Duration::from_secs(DEFAULT_RETENTION_SECS)),
            bucket_secs: DEFAULT_BUCKET_SECS,
            sweep_interval_secs: DEFAULT_SWEEP_INTERVAL_SECS,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RetentionReport {
    pub expired_segments: usize,
    pub freed_bytes: u64,
    pub pruned_ops: usize,
    pub pruned_releases: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SortedPostings {
    ids: Box<[i64]>,
    seqs: Box<[u32]>,
}

impl SortedPostings {
    fn from_pairs(mut pairs: Vec<(i64, u32)>) -> Self {
        if pairs.is_empty() {
            return Self::default();
        }
        pairs.sort_unstable();
        pairs.dedup();
        let mut ids = Vec::with_capacity(pairs.len());
        let mut seqs = Vec::with_capacity(pairs.len());
        for (id, seq) in pairs {
            ids.push(id);
            seqs.push(seq);
        }
        Self { ids: ids.into_boxed_slice(), seqs: seqs.into_boxed_slice() }
    }

    fn from_sorted_single_block(distinct_ids: &[i64], seq: u32) -> Self {
        if distinct_ids.is_empty() {
            return Self::default();
        }
        debug_assert!(distinct_ids.windows(2).all(|w| w[0] < w[1]));
        let ids = distinct_ids.to_vec().into_boxed_slice();
        let seqs = vec![seq; distinct_ids.len()].into_boxed_slice();
        Self { ids, seqs }
    }

    fn seqs_for(&self, id: i64) -> &[u32] {
        if self.ids.is_empty() || id < self.ids[0] || id > self.ids[self.ids.len() - 1] {
            return &[];
        }
        let lo = self.ids.partition_point(|&x| x < id);
        if lo == self.ids.len() || self.ids[lo] != id {
            return &[];
        }
        let hi = lo + 1 + self.ids[lo + 1..].partition_point(|&x| x == id);
        &self.seqs[lo..hi]
    }

    fn merge_two(a: &Self, b: &Self) -> Self {
        if a.ids.is_empty() {
            return b.clone();
        }
        if b.ids.is_empty() {
            return a.clone();
        }
        let cap = a.ids.len() + b.ids.len();
        let mut ids = Vec::with_capacity(cap);
        let mut seqs = Vec::with_capacity(cap);
        let (mut i, mut j) = (0usize, 0usize);
        while i < a.ids.len() && j < b.ids.len() {
            let ka = (a.ids[i], a.seqs[i]);
            let kb = (b.ids[j], b.seqs[j]);
            match ka.cmp(&kb) {
                std::cmp::Ordering::Less => {
                    ids.push(ka.0);
                    seqs.push(ka.1);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    ids.push(kb.0);
                    seqs.push(kb.1);
                    j += 1;
                }
                std::cmp::Ordering::Equal => {
                    ids.push(ka.0);
                    seqs.push(ka.1);
                    i += 1;
                    j += 1;
                }
            }
        }
        if i < a.ids.len() {
            ids.extend_from_slice(&a.ids[i..]);
            seqs.extend_from_slice(&a.seqs[i..]);
        }
        if j < b.ids.len() {
            ids.extend_from_slice(&b.ids[j..]);
            seqs.extend_from_slice(&b.seqs[j..]);
        }
        Self { ids: ids.into_boxed_slice(), seqs: seqs.into_boxed_slice() }
    }
}

#[derive(Debug)]
pub(crate) struct IndexChunk {
    pub start_seq: u32,
    pub entries: Box<[ManifestEntry]>,
    pub rel_postings: SortedPostings,
    pub file_postings: SortedPostings,
}

impl IndexChunk {
    fn from_blocks(
        start_seq: u32,
        entries: Vec<ManifestEntry>,
        rel_pairs: Vec<(i64, u32)>,
        file_pairs: Vec<(i64, u32)>,
    ) -> Self {
        debug_assert!(entries.iter().enumerate().all(|(i, e)| e.seq == start_seq + i as u32));
        Self {
            start_seq,
            entries: entries.into_boxed_slice(),
            rel_postings: SortedPostings::from_pairs(rel_pairs),
            file_postings: SortedPostings::from_pairs(file_pairs),
        }
    }

    fn from_single_block(entry: ManifestEntry, distinct_releases: &[i64], distinct_files: &[i64]) -> Self {
        Self {
            start_seq: entry.seq,
            entries: Box::new([entry]),
            rel_postings: SortedPostings::from_sorted_single_block(distinct_releases, entry.seq),
            file_postings: SortedPostings::from_sorted_single_block(distinct_files, entry.seq),
        }
    }

    fn merge_adjacent(a: &Self, b: &Self) -> Self {
        debug_assert_eq!(a.start_seq as usize + a.entries.len(), b.start_seq as usize);
        let mut entries = Vec::with_capacity(a.entries.len() + b.entries.len());
        entries.extend_from_slice(&a.entries);
        entries.extend_from_slice(&b.entries);
        Self {
            start_seq: a.start_seq,
            entries: entries.into_boxed_slice(),
            rel_postings: SortedPostings::merge_two(&a.rel_postings, &b.rel_postings),
            file_postings: SortedPostings::merge_two(&a.file_postings, &b.file_postings),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SegmentIndex {
    chunks: Vec<Arc<IndexChunk>>,
    entry_count: usize,
    last_end_offset: u64,
}

impl SegmentIndex {
    fn from_chunk(chunk: IndexChunk) -> Self {
        if chunk.entries.is_empty() {
            return Self::default();
        }
        let mut idx = Self::default();
        idx.push_chunk(chunk);
        idx
    }

    fn entry_count(&self) -> usize {
        self.entry_count
    }

    fn last_end_offset(&self) -> u64 {
        self.last_end_offset
    }

    fn push_chunk(&mut self, chunk: IndexChunk) {
        if chunk.entries.is_empty() {
            return;
        }
        debug_assert_eq!(chunk.start_seq as usize, self.entry_count);
        let last = chunk.entries[chunk.entries.len() - 1];
        debug_assert!(last.offset >= self.last_end_offset);
        self.entry_count += chunk.entries.len();
        self.last_end_offset = last.offset + u64::from(last.len);
        self.chunks.push(Arc::new(chunk));
        while self.chunks.len() >= 2 {
            let len = self.chunks.len();
            let prev_n = self.chunks[len - 2].entries.len();
            let last_n = self.chunks[len - 1].entries.len();
            if prev_n <= last_n.saturating_mul(2) {
                let last = self.chunks.pop().expect("len >= 2");
                let prev = self.chunks.pop().expect("len >= 2");
                self.chunks.push(Arc::new(IndexChunk::merge_adjacent(&prev, &last)));
            } else {
                break;
            }
        }
    }

    fn collect_release_targets(
        &self,
        file: &Arc<SegmentFile>,
        rel: i64,
        aborted: &HashSet<u64>,
        retracted: &HashMap<i64, u64>,
        out: &mut Vec<BlockTarget>,
    ) {
        for chunk in &self.chunks {
            for &seq in chunk.rel_postings.seqs_for(rel) {
                let entry = chunk.entries[(seq - chunk.start_seq) as usize];
                if is_row_active(aborted, retracted, rel, entry.op_id) {
                    out.push(BlockTarget { file: Arc::clone(file), entry });
                }
            }
        }
    }

    fn collect_file_targets(
        &self,
        file_arc: &Arc<SegmentFile>,
        file_id: i64,
        aborted: &HashSet<u64>,
        out: &mut Vec<BlockTarget>,
    ) {
        for chunk in &self.chunks {
            for &seq in chunk.file_postings.seqs_for(file_id) {
                let entry = chunk.entries[(seq - chunk.start_seq) as usize];
                if !aborted.contains(&entry.op_id) {
                    out.push(BlockTarget { file: Arc::clone(file_arc), entry });
                }
            }
        }
    }

    fn collect_all_active_blocks(&self, file: &Arc<SegmentFile>, aborted: &HashSet<u64>, out: &mut Vec<BlockTarget>) {
        for chunk in &self.chunks {
            for &entry in chunk.entries.iter() {
                if !aborted.contains(&entry.op_id) {
                    out.push(BlockTarget { file: Arc::clone(file), entry });
                }
            }
        }
    }
}

pub(crate) struct SegmentFile {
    pub key: SegmentKey,
    pub nxv_path: PathBuf,
    pub nxvi_path: PathBuf,
    pub nxv_read: Arc<File>,
    pub nxvi_read: Arc<File>,
    pub identity: SegmentIdentity,
}

#[derive(Clone)]
pub(crate) struct BlockTarget {
    pub file: Arc<SegmentFile>,
    pub entry: ManifestEntry,
}

struct WriterSegment {
    file: Arc<SegmentFile>,
    nxv_write: File,
    nxvi_write: File,
    nxv_tail: u64,
    entries: Vec<ManifestEntry>,
    last_write_ts: i64,
}

pub(crate) struct WriterSegmentIndex {
    pub file: Arc<SegmentFile>,
    pub index: SegmentIndex,
}

pub(crate) struct ReaderSegment {
    pub file: Arc<SegmentFile>,
    pub index: SegmentIndex,
    pub nxvi_len: u64,
}

pub(crate) struct WriterIndex {
    segments: BTreeMap<SegmentKey, WriterSegmentIndex>,
    aborted_ops: Arc<HashSet<u64>>,
    retracted_releases: Arc<HashMap<i64, u64>>,
}

struct WriterTxState {
    wal: WalWriter,
    next_op_id: u64,
    visibility_seq: u64,
    committed_ops: HashSet<u64>,
    aborted_ops: HashSet<u64>,
    pending_ops: HashMap<u64, String>,
    ops_by_xid: HashMap<String, Vec<u64>>,
    op_xids: HashMap<u64, String>,
    pending_retracts: HashMap<String, (u64, Vec<i64>)>,
    retracted_releases: HashMap<i64, u64>,
    buffered_confirms: HashSet<String>,
    segments: BTreeMap<SegmentKey, WriterSegment>,
    /// Tracks all op_ids seen per segment (including aborted ones) so retention_sweep can prune them cleanly.
    segment_ops: HashMap<SegmentKey, Vec<u64>>,
    /// Tracks per-segment minimum `op_id` for every `release_id` present on disk in that segment,
    /// independent of `idx.routing.blocks` (which drops retracted blocks from active routing).
    segment_releases: HashMap<SegmentKey, HashMap<i64, u64>>,
}

struct WriterInner {
    root: PathBuf,
    options: StoreOptions,
    meta: Mutex<StoreMeta>,
    _lock_file: File,
    write_lock: Mutex<()>,
    tx: Mutex<WriterTxState>,
    index: RwLock<WriterIndex>,
    #[cfg(test)]
    now_override: std::sync::atomic::AtomicI64,
}

struct SweeperGuard {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SweeperGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) struct ReaderState {
    pub visibility_identity: Option<StatIdentity>,
    pub visibility_seq: u64,
    pub aborted_ops: Arc<HashSet<u64>>,
    pub retracted_releases: Arc<HashMap<i64, u64>>,
    pub segments: BTreeMap<SegmentKey, Arc<ReaderSegment>>,
}

struct ReaderInner {
    root: PathBuf,
    meta: StoreMeta,
    refresh_lock: Mutex<()>,
    shared: RwLock<Arc<ReaderState>>,
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestOverlay {
    /// Maps `(release_id, physical_mid) -> rewritten_mid`.
    pub rewritten_mids: RwLock<HashMap<(i64, Vec<u8>), Vec<u8>>>,
    /// Stores `(release_id, physical_mid)` of forgotten envelopes.
    pub forgotten_envelopes: RwLock<HashSet<(i64, Vec<u8>)>>,
}

pub(crate) struct Store {
    root: PathBuf,
    writer: Option<Arc<WriterInner>>,
    _sweeper: Option<SweeperGuard>,
    reader: Option<Arc<ReaderInner>>,
    pinned: Option<Arc<ReaderState>>,
    running: Mutex<HashMap<String, HashSet<String>>>,
    written: Mutex<HashSet<String>>,
    #[cfg(test)]
    pub(super) test_overlay: TestOverlay,
}

impl Store {
    pub(crate) fn open_writer(dir: &Path, catalogue: &str) -> Result<Self> {
        Self::open_writer_with_options(dir, catalogue, StoreOptions::default())
    }

    pub(crate) fn open_writer_with_options(dir: &Path, catalogue: &str, mut options: StoreOptions) -> Result<Self> {
        options.bucket_secs = options.bucket_secs.clamp(300, 43_200);
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let segments_dir = dir.join("segments");
        let tx_dir = dir.join("tx");
        std::fs::create_dir_all(&segments_dir).with_context(|| format!("creating {}", segments_dir.display()))?;
        std::fs::create_dir_all(&tx_dir).with_context(|| format!("creating {}", tx_dir.display()))?;

        let lock_path = dir.join("writer.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .with_context(|| format!("opening {}", lock_path.display()))?;
        // SAFETY: flock(LOCK_EX | LOCK_NB) on a valid file descriptor owned by `lock_file`.
        if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            bail!("another writer holds {}: {err}", lock_path.display());
        }

        let meta = match tx::load_meta(dir)? {
            Some(existing) => {
                ensure!(
                    existing.catalogue == catalogue,
                    "the local article store {} belongs to catalogue {}, not {catalogue}; move it away to start a new one",
                    dir.display(),
                    existing.catalogue
                );
                ensure!(
                    existing.id.starts_with("nxv:"),
                    "unsupported local article store id {} in {}",
                    existing.id,
                    dir.display()
                );
                existing
            }
            None => {
                let mut bytes = [0u8; 16];
                getrandom::fill(&mut bytes)
                    .map_err(|e| anyhow::anyhow!("no randomness for the local article store's id: {e}"))?;
                let id = format!("nxv:{}", encode_hex(&bytes));
                let created = StoreMeta {
                    format: STORE_FORMAT.to_owned(),
                    id,
                    catalogue: catalogue.to_owned(),
                    imported: Some("0".to_owned()),
                    import_next: None,
                    bucket_secs: options.bucket_secs,
                    next_op_id: 1,
                    extra: HashMap::new(),
                };
                tx::save_meta(dir, &created)?;
                created
            }
        };

        // Heal segments and load manifest entries.
        let mut healed_segments = heal_all_segments(&segments_dir)?;
        let (mut wal, replay) = WalWriter::open(&tx_dir)?;

        let mut committed_ops = replay.committed_ops;
        let mut aborted_ops = replay.aborted_ops;
        let mut op_xids = replay.op_xids;
        let pending_retracts = replay.pending_retracts;
        let retracted_releases = replay.retracted_releases;

        let mut pending_ops: HashMap<u64, String> = HashMap::new();
        let mut ops_by_xid: HashMap<String, Vec<u64>> = HashMap::new();
        let mut max_op_id = meta.next_op_id.saturating_sub(1).max(replay.max_next_op_id.saturating_sub(1));
        for &op in committed_ops.iter().chain(aborted_ops.iter()) {
            max_op_id = max_op_id.max(op);
        }
        for &(cutoff, _) in pending_retracts.values() {
            max_op_id = max_op_id.max(cutoff);
        }
        for &cutoff in retracted_releases.values() {
            max_op_id = max_op_id.max(cutoff);
        }

        let mut seg_indexes: BTreeMap<SegmentKey, WriterSegmentIndex> = BTreeMap::new();
        let mut segment_ops: HashMap<SegmentKey, Vec<u64>> = HashMap::new();
        let mut segment_releases: HashMap<SegmentKey, HashMap<i64, u64>> = HashMap::new();

        for (&key, seg) in &healed_segments {
            let ops_list = segment_ops.entry(key).or_default();
            let seg_rels = segment_releases.entry(key).or_default();
            let mut rel_pairs = Vec::new();
            let mut file_pairs = Vec::new();
            for &entry in &seg.entries {
                max_op_id = max_op_id.max(entry.op_id);
                ops_list.push(entry.op_id);
                if !committed_ops.contains(&entry.op_id) && !aborted_ops.contains(&entry.op_id) {
                    let xid = format::read_block_xid(&seg.file.nxv_read, &entry)?;
                    pending_ops.insert(entry.op_id, xid.clone());
                    ops_by_xid.entry(xid.clone()).or_default().push(entry.op_id);
                    op_xids.insert(entry.op_id, xid);
                }
                let (rels, files) = format::read_block_indexes(&seg.file.nxv_read, &entry)?;
                if !aborted_ops.contains(&entry.op_id) {
                    for &r in &rels {
                        let e = seg_rels.entry(r).or_insert(u64::MAX);
                        *e = (*e).min(entry.op_id);
                    }
                }
                for r in rels {
                    rel_pairs.push((r, entry.seq));
                }
                for f in files {
                    file_pairs.push((f, entry.seq));
                }
            }
            let index = if seg.entries.is_empty() {
                SegmentIndex::default()
            } else {
                SegmentIndex::from_chunk(IndexChunk::from_blocks(0, seg.entries.clone(), rel_pairs, file_pairs))
            };
            seg_indexes.insert(key, WriterSegmentIndex { file: Arc::clone(&seg.file), index });
        }

        let next_op_id = max_op_id.saturating_add(1).max(1);
        let mut meta = meta;
        if next_op_id > meta.next_op_id {
            meta.next_op_id = next_op_id;
            tx::save_meta(dir, &meta)?;
        }

        // Remove committed/aborted op records whose segments no longer exist on disk.
        let active_ops: HashSet<u64> = segment_ops.values().flatten().copied().collect();
        committed_ops.retain(|op| active_ops.contains(op));
        aborted_ops.retain(|op| active_ops.contains(op));
        op_xids.retain(|op, _| active_ops.contains(op));

        wal.compact(&committed_ops, &aborted_ops, &pending_retracts, &retracted_releases, &op_xids, next_op_id)?;

        let prev_vis_seq = tx::read_visibility_seq(&tx::visibility_path(&tx_dir)).unwrap_or(0);
        let visibility_seq = prev_vis_seq.saturating_add(1);
        tx::publish_visibility(&tx_dir, visibility_seq, &aborted_ops, &retracted_releases)?;

        let aborted_arc = Arc::new(aborted_ops.clone());
        let retracted_arc = Arc::new(retracted_releases.clone());

        let tx_state = WriterTxState {
            wal,
            next_op_id,
            visibility_seq,
            committed_ops,
            aborted_ops,
            pending_ops,
            ops_by_xid,
            op_xids,
            pending_retracts,
            retracted_releases,
            buffered_confirms: HashSet::new(),
            segments: std::mem::take(&mut healed_segments),
            segment_ops,
            segment_releases,
        };

        let inner = Arc::new(WriterInner {
            root: dir.to_path_buf(),
            options,
            meta: Mutex::new(meta),
            _lock_file: lock_file,
            write_lock: Mutex::new(()),
            tx: Mutex::new(tx_state),
            index: RwLock::new(WriterIndex {
                segments: seg_indexes,
                aborted_ops: aborted_arc,
                retracted_releases: retracted_arc,
            }),
            #[cfg(test)]
            now_override: std::sync::atomic::AtomicI64::new(i64::MIN),
        });

        let store = Self {
            root: dir.to_path_buf(),
            writer: Some(Arc::clone(&inner)),
            _sweeper: None,
            reader: None,
            pinned: None,
            running: Mutex::new(HashMap::new()),
            written: Mutex::new(HashSet::new()),
            #[cfg(test)]
            test_overlay: TestOverlay::default(),
        };

        if options.retention.is_some() {
            let now = chrono::Utc::now().timestamp();
            let _ = store.retention_sweep(now);
        }

        let sweeper = if options.retention.is_some() && options.sweep_interval_secs > 0 {
            let stop = Arc::new((Mutex::new(false), Condvar::new()));
            let stop_bg = Arc::clone(&stop);
            let inner_weak = Arc::downgrade(&inner);
            let interval = Duration::from_secs(options.sweep_interval_secs.clamp(10, 86_400));
            let handle = std::thread::Builder::new()
                .name("article-store-sweeper".into())
                .spawn(move || {
                    let (lock, cvar) = &*stop_bg;
                    loop {
                        let guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if *guard {
                            break;
                        }
                        let (guard, _) = cvar.wait_timeout(guard, interval).unwrap_or_else(|e| e.into_inner());
                        if *guard {
                            break;
                        }
                        drop(guard);
                        let Some(inner) = inner_weak.upgrade() else { break };
                        let now = chrono::Utc::now().timestamp();
                        let _ = retention_sweep_inner(&inner, now);
                    }
                })
                .context("spawning article-store sweeper thread")?;
            Some(SweeperGuard { stop, thread: Some(handle) })
        } else {
            None
        };

        Ok(Self { _sweeper: sweeper, ..store })
    }

    pub(crate) fn open_reader(dir: &Path) -> Result<Self> {
        let meta = tx::load_meta(dir)?
            .with_context(|| format!("the local article store {} has no store.meta yet", dir.display()))?;
        let state = load_reader_state(dir, None)?;
        let reader = Arc::new(ReaderInner {
            root: dir.to_path_buf(),
            meta,
            refresh_lock: Mutex::new(()),
            shared: RwLock::new(Arc::new(state)),
        });
        Ok(Self {
            root: dir.to_path_buf(),
            writer: None,
            _sweeper: None,
            reader: Some(reader),
            pinned: None,
            running: Mutex::new(HashMap::new()),
            written: Mutex::new(HashSet::new()),
            #[cfg(test)]
            test_overlay: TestOverlay::default(),
        })
    }

    /// Return a point-in-time pinned reader `Store` that refreshes once now and keeps its
    /// `ReaderSegment` file descriptors pinned for the lifetime of the snapshot.
    pub(crate) fn snapshot(&self) -> Result<Self> {
        if let Some(reader) = &self.reader {
            self.refresh_reader()?;
            let state = Arc::clone(&reader.shared.read().unwrap_or_else(std::sync::PoisonError::into_inner));
            return Ok(Self {
                root: self.root.clone(),
                writer: None,
                _sweeper: None,
                reader: Some(Arc::clone(reader)),
                pinned: Some(state),
                running: Mutex::new(HashMap::new()),
                written: Mutex::new(HashSet::new()),
                #[cfg(test)]
                test_overlay: TestOverlay::default(),
            });
        }
        bail!("snapshot called on a writer store");
    }

    pub(crate) fn refresh_reader(&self) -> Result<()> {
        let Some(reader) = &self.reader else { return Ok(()) };
        if self.pinned.is_some() {
            return Ok(());
        }
        let _guard = reader.refresh_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = Arc::clone(&reader.shared.read().unwrap_or_else(std::sync::PoisonError::into_inner));
        if !reader_needs_refresh(&reader.root, &prev)? {
            return Ok(());
        }
        let next = load_reader_state(&reader.root, Some(&prev))?;
        *reader.shared.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(next);
        Ok(())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.root
    }

    pub(crate) fn is_writer(&self) -> bool {
        self.writer.is_some()
    }

    pub(crate) fn catalogue(&self) -> Result<Option<String>> {
        if let Some(w) = &self.writer {
            return Ok(Some(w.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner).catalogue.clone()));
        }
        if let Some(r) = &self.reader {
            return Ok(Some(r.meta.catalogue.clone()));
        }
        Ok(None)
    }

    pub(crate) fn meta(&self, key: &str) -> Result<Option<String>> {
        let get_from = |m: &StoreMeta| -> Option<String> {
            match key {
                "format" => Some(m.format.clone()),
                "id" => Some(m.id.clone()),
                "catalogue" => Some(m.catalogue.clone()),
                "imported" => m.imported.clone(),
                "import_next" => m.import_next.clone(),
                "bucket_secs" => Some(m.bucket_secs.to_string()),
                other => m.extra.get(other).cloned(),
            }
        };
        if let Some(w) = &self.writer {
            return Ok(get_from(&w.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner)));
        }
        if let Some(r) = &self.reader {
            return Ok(get_from(&r.meta));
        }
        Ok(None)
    }

    pub(crate) fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        let mut meta = w.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match key {
            "id" => meta.id = value.to_owned(),
            "catalogue" => meta.catalogue = value.to_owned(),
            "imported" => meta.imported = Some(value.to_owned()),
            "import_next" => meta.import_next = Some(value.to_owned()),
            "bucket_secs" => {
                meta.bucket_secs = value.parse().context("bucket_secs must be an integer")?;
            }
            other => {
                meta.extra.insert(other.to_owned(), value.to_owned());
            }
        }
        tx::save_meta(&w.root, &meta)
    }

    pub(crate) fn sync(&self) -> Result<()> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        {
            let mut meta = w.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if tx.next_op_id > meta.next_op_id {
                meta.next_op_id = tx.next_op_id;
                tx::save_meta(&w.root, &meta)?;
            }
        }

        let mut files: Vec<File> = Vec::new();
        if let Ok(f) = File::open(tx::meta_path(&w.root)) {
            files.push(f);
        }
        let vis_path = tx::visibility_path(&w.root.join("tx"));
        if let Ok(f) = File::open(&vis_path) {
            files.push(f);
        }
        let mut refs: Vec<&File> = Vec::with_capacity(files.len() + 1 + tx.segments.len() * 2);
        for f in &files {
            refs.push(f);
        }
        refs.push(tx.wal.file());
        for seg in tx.segments.values() {
            refs.push(&seg.nxv_write);
            refs.push(&seg.nxvi_write);
        }
        tx::sync_all_durable(&refs)?;
        tx::sync_dir(&w.root.join("segments"))?;
        tx::sync_dir(&w.root.join("tx"))?;
        tx::sync_dir(&w.root)?;
        Ok(())
    }

    pub(crate) fn retention_sweep(&self, now_unix: i64) -> RetentionReport {
        let Some(w) = &self.writer else { return RetentionReport::default() };
        retention_sweep_inner(w, now_unix).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn set_test_now(&self, now_unix: i64) {
        if let Some(w) = &self.writer {
            w.now_override.store(now_unix, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn segment_chunk_counts(&self) -> Vec<(SegmentKey, usize)> {
        if let Some(w) = &self.writer {
            return w
                .index
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .segments
                .iter()
                .map(|(&k, s)| (k, s.index.chunks.len()))
                .collect();
        }
        if let Some(pinned) = &self.pinned {
            return pinned.segments.iter().map(|(&k, s)| (k, s.index.chunks.len())).collect();
        }
        if let Some(r) = &self.reader {
            let _ = self.refresh_reader();
            return r
                .shared
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .segments
                .iter()
                .map(|(&k, s)| (k, s.index.chunks.len()))
                .collect();
        }
        Vec::new()
    }

    #[cfg(test)]
    pub(crate) fn reader_segment_ptrs(&self, key: SegmentKey) -> Option<(usize, Option<usize>)> {
        let state = if let Some(pinned) = &self.pinned {
            Arc::clone(pinned)
        } else if let Some(r) = &self.reader {
            Arc::clone(&r.shared.read().unwrap_or_else(std::sync::PoisonError::into_inner))
        } else {
            return None;
        };
        let seg = state.segments.get(&key)?;
        let seg_ptr = Arc::as_ptr(seg) as usize;
        let first_chunk_ptr = seg.index.chunks.first().map(|c| Arc::as_ptr(c) as usize);
        Some((seg_ptr, first_chunk_ptr))
    }

    #[cfg(test)]
    pub(crate) fn segment_keys(&self) -> Vec<SegmentKey> {
        if let Some(w) = &self.writer {
            return w
                .index
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .segments
                .keys()
                .copied()
                .collect();
        }
        if let Some(pinned) = &self.pinned {
            return pinned.segments.keys().copied().collect();
        }
        if let Some(r) = &self.reader {
            let _ = self.refresh_reader();
            return r
                .shared
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .segments
                .keys()
                .copied()
                .collect();
        }
        Vec::new()
    }

    pub(crate) fn has(&self, keys: &[(i64, &[u8])]) -> Result<Vec<bool>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        if self.reader.is_some() && self.pinned.is_none() {
            self.refresh_reader()?;
        }

        let mut answers = vec![false; keys.len()];
        let unique_releases: HashSet<i64> = keys.iter().map(|&(r, _)| r).collect();
        let (targets_by_rel, aborted, retracted) = self.snapshot_release_targets(&unique_releases)?;

        // Group key indices by BlockLoc so each needed block is read at most once.
        let mut by_block: HashMap<(SegmentKey, u32), (BlockTarget, Vec<usize>)> = HashMap::new();
        for (idx, &(rel, _)) in keys.iter().enumerate() {
            if let Some(targets) = targets_by_rel.get(&rel) {
                for t in targets {
                    if is_row_active(&aborted, &retracted, rel, t.entry.op_id) {
                        by_block
                            .entry((t.file.key, t.entry.seq))
                            .or_insert_with(|| (t.clone(), Vec::new()))
                            .1
                            .push(idx);
                    }
                }
            }
        }

        #[cfg(test)]
        let rewrites = self.test_overlay.rewritten_mids.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(test)]
        let has_rewrites = !rewrites.is_empty();

        for (_coord, (target, key_indices)) in by_block {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for idx in key_indices {
                if answers[idx] {
                    continue;
                }
                let (rel, mid) = keys[idx];
                #[cfg(test)]
                if has_rewrites {
                    let range = view.release_row_range(rel);
                    for i in range {
                        let slot = view.row_at(i);
                        let phys = view.row_message_id(&slot);
                        let eff = rewrites.get(&(rel, phys.to_vec())).map_or(phys, Vec::as_slice);
                        if eff == mid {
                            answers[idx] = true;
                            break;
                        }
                    }
                    continue;
                }
                if view.find_row(rel, mid).is_some() {
                    answers[idx] = true;
                }
            }
        }
        Ok(answers)
    }

    pub(crate) fn add(&self, xid: &str, rows: &[NewRow<'_>], max_part: i64) -> Result<Vec<NewParts>> {
        self.add_fresh(xid, rows, max_part, &HashSet::new())
    }

    pub(crate) fn add_fresh(
        &self,
        xid: &str,
        rows: &[NewRow<'_>],
        max_part: i64,
        fresh: &HashSet<i64>,
    ) -> Result<Vec<NewParts>> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let row_refs: Vec<&NewRow<'_>> = rows.iter().collect();
        let mut encoded = format::encode_block(xid, &row_refs)?;

        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        // Check existing rows for duplicates & compute `had` parts under the write lock.
        let (dup_check_targets, file_targets, aborted, retracted) = {
            let idx = w.index.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut rel_targets: HashMap<i64, Vec<BlockTarget>> = HashMap::new();
            for &r in &encoded.distinct_releases {
                let mut list = Vec::new();
                for seg in idx.segments.values() {
                    seg.index.collect_release_targets(
                        &seg.file,
                        r,
                        &idx.aborted_ops,
                        &idx.retracted_releases,
                        &mut list,
                    );
                }
                if !list.is_empty() {
                    rel_targets.insert(r, list);
                }
            }
            let mut f_targets: HashMap<i64, Vec<BlockTarget>> = HashMap::new();
            for &f in &encoded.distinct_files {
                if fresh.contains(&f) {
                    continue;
                }
                let mut list = Vec::new();
                for seg in idx.segments.values() {
                    seg.index.collect_file_targets(&seg.file, f, &idx.aborted_ops, &mut list);
                }
                if !list.is_empty() {
                    f_targets.insert(f, list);
                }
            }
            (rel_targets, f_targets, Arc::clone(&idx.aborted_ops), Arc::clone(&idx.retracted_releases))
        };

        // Check duplicate `(release_id, message_id)` against active blocks.
        if !dup_check_targets.is_empty() {
            let mut rows_by_block: HashMap<(SegmentKey, u32), (&BlockTarget, Vec<(i64, &[u8])>)> = HashMap::new();
            for row in rows {
                if let Some(targets) = dup_check_targets.get(&row.release_id) {
                    for t in targets {
                        rows_by_block
                            .entry((t.file.key, t.entry.seq))
                            .or_insert_with(|| (t, Vec::new()))
                            .1
                            .push((row.release_id, row.message_id));
                    }
                }
            }
            for (_coord, (target, keys)) in rows_by_block {
                let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
                let view = BlockView::parse(&bytes)?;
                for (rel, mid) in keys {
                    if view.find_row(rel, mid).is_some() {
                        bail!("an article the release already has reached the local article store");
                    }
                }
            }
        }

        // Compute existing `(file_id, part)` for non-fresh files.
        let mut wanted_parts_by_file: HashMap<i64, HashSet<i64>> = HashMap::new();
        for row in rows {
            if !fresh.contains(&row.file_id)
                && let Some(part) = row.part.filter(|p| (0..=max_part).contains(p))
            {
                wanted_parts_by_file.entry(row.file_id).or_default().insert(part);
            }
        }
        let mut had: HashSet<(i64, i64)> = HashSet::new();
        if !wanted_parts_by_file.is_empty() && !file_targets.is_empty() {
            let mut by_block: HashMap<(SegmentKey, u32), (&BlockTarget, Vec<i64>)> = HashMap::new();
            for (&f, targets) in &file_targets {
                if wanted_parts_by_file.contains_key(&f) {
                    for t in targets {
                        by_block.entry((t.file.key, t.entry.seq)).or_insert_with(|| (t, Vec::new())).1.push(f);
                    }
                }
            }
            for (_coord, (target, files)) in by_block {
                let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
                let view = BlockView::parse(&bytes)?;
                for f in files {
                    let wanted = &wanted_parts_by_file[&f];
                    let range = view.file_order_range(f);
                    for pos in range {
                        let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                        if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                            continue;
                        }
                        if let Some(p) = slot.part
                            && wanted.contains(&p)
                        {
                            had.insert((f, p));
                        }
                    }
                }
            }
        }

        // Calculate NewParts in row-appearance order.
        let mut gained = HashMap::<i64, NewParts>::new();
        let mut order = Vec::new();
        {
            let mut seen = HashSet::new();
            for (at, row) in rows.iter().enumerate() {
                let Some(part) = row.part.filter(|part| (0..=max_part).contains(part)) else { continue };
                if !seen.insert((row.file_id, part)) || had.contains(&(row.file_id, part)) {
                    continue;
                }
                let entry = gained.entry(row.file_id).or_insert_with(|| {
                    order.push((at, row.file_id));
                    NewParts { file_id: row.file_id, count: 0, first: part, last: part }
                });
                entry.count += 1;
                entry.first = entry.first.min(part);
                entry.last = entry.last.max(part);
            }
        }

        let write_ts = current_now(w);
        let seg_key = format::bucket_key(write_ts, w.options.bucket_secs);

        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Flush any buffered `confirm_later` commits into `tx/wal.log` before assigning the new op_id.
        flush_buffered_confirms_locked(&mut tx)?;

        let op_id = tx.next_op_id;
        tx.next_op_id = tx.next_op_id.saturating_add(1);
        format::patch_block_header(&mut encoded.bytes, op_id, write_ts);

        let new_seg_file = ensure_writer_segment(&w.root.join("segments"), &mut tx.segments, seg_key)?;
        let seg = tx.segments.get_mut(&seg_key).expect("ensured above");
        let offset = seg.nxv_tail;
        let seq = seg.entries.len() as u32;
        let len = u32::try_from(encoded.bytes.len()).context("block exceeds u32")?;
        let flags = if encoded.envelope_count > 0 { FLAG_HAS_ENVELOPES } else { 0 };
        let entry = ManifestEntry {
            offset,
            len,
            seq,
            op_id,
            row_count: encoded.row_count,
            envelope_count: encoded.envelope_count,
            min_release_id: encoded.min_release_id,
            max_release_id: encoded.max_release_id,
            write_ts,
            flags,
        };

        // Append .nxv payload first, then publish .nxvi entry.
        seg.nxv_write.write_all_at(&encoded.bytes, offset)?;
        seg.nxvi_write.write_all_at(&entry.to_bytes(), u64::from(seq) * ENTRY_LEN as u64)?;
        seg.nxv_tail += u64::from(len);
        seg.entries.push(entry);
        seg.last_write_ts = seg.last_write_ts.max(write_ts);

        tx.segment_ops.entry(seg_key).or_default().push(op_id);
        {
            let seg_rels = tx.segment_releases.entry(seg_key).or_default();
            for &r in &encoded.distinct_releases {
                let e = seg_rels.entry(r).or_insert(u64::MAX);
                *e = (*e).min(op_id);
            }
        }
        tx.pending_ops.insert(op_id, xid.to_owned());
        tx.ops_by_xid.entry(xid.to_owned()).or_default().push(op_id);
        tx.op_xids.insert(op_id, xid.to_owned());

        {
            let mut idx = w.index.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(sf) = new_seg_file {
                idx.segments.insert(seg_key, WriterSegmentIndex { file: sf, index: SegmentIndex::default() });
            }
            let seg_idx = idx.segments.get_mut(&seg_key).expect("writer segment index present");
            seg_idx.index.push_chunk(IndexChunk::from_single_block(
                entry,
                &encoded.distinct_releases,
                &encoded.distinct_files,
            ));
        }
        drop(tx);
        self.wrote(xid);

        Ok(order.into_iter().map(|(_at, file)| gained[&file]).collect())
    }

    fn wrote(&self, xid: &str) {
        let mut written = self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if written.len() >= WRITTEN_KEPT && !written.contains(xid) {
            written.clear();
        }
        written.insert(xid.to_owned());
    }

    pub(crate) fn confirm(&self, xid: &str) -> Result<()> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(xid);

        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        tx.buffered_confirms.remove(xid);

        let mut vis_dirty = false;
        if let Some(ops) = tx.ops_by_xid.remove(xid) {
            for op_id in ops {
                tx.pending_ops.remove(&op_id);
                tx.committed_ops.insert(op_id);
                tx.wal.append(&WalRecord::CommitOp { op_id, xid: xid.to_owned() }, false)?;
            }
        }
        if let Some((cutoff, releases)) = tx.pending_retracts.remove(xid) {
            tx.wal.append(&WalRecord::CommitRetract { xid: xid.to_owned() }, false)?;
            for r in releases {
                let e = tx.retracted_releases.entry(r).or_insert(0);
                *e = (*e).max(cutoff);
            }
            vis_dirty = true;
        }
        if vis_dirty {
            publish_and_update_index(w, &mut tx)?;
        }
        Ok(())
    }

    pub(crate) fn retract(&self, xid: &str, releases: &[i64]) -> Result<()> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        if releases.is_empty() {
            return Ok(());
        }
        self.wrote(xid);

        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let cutoff_op_id = tx.next_op_id.saturating_sub(1);
        let entry = tx.pending_retracts.entry(xid.to_owned()).or_insert_with(|| (cutoff_op_id, Vec::new()));
        entry.0 = entry.0.max(cutoff_op_id);
        entry.1.extend_from_slice(releases);
        tx.wal.append(
            &WalRecord::PendingRetract { xid: xid.to_owned(), cutoff_op_id, release_ids: releases.to_vec() },
            true,
        )?;
        Ok(())
    }

    pub(crate) fn has_unsettled(&self) -> Result<bool> {
        self.has_unsettled_besides(None, None)
    }

    pub(crate) fn begin(&self, xid: &str, groups: &[String]) {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        running.entry(xid.to_owned()).or_default().extend(groups.iter().cloned());
    }

    pub(crate) fn locked(&self, xid: &str, group: &str) {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(groups) = running.get_mut(xid) {
            groups.insert(group.to_owned());
        }
    }

    pub(crate) fn end(&self, xid: &str) {
        self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(xid);
    }

    fn skips(&self, xid: &str, under: Option<&str>) -> bool {
        let running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        running.get(xid).is_some_and(|groups| under.is_none_or(|group| !groups.contains(group)))
    }

    pub(crate) fn confirm_later(&self, xid: &str) {
        let Some(w) = &self.writer else { return };
        if !self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(xid) {
            return;
        }
        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        // If `xid` has a pending retraction, commit the retraction immediately and publish visibility.bin
        // so readers and subsequent writes never see the retracted articles.
        if let Some((cutoff, releases)) = tx.pending_retracts.remove(xid)
            && tx.wal.append(&WalRecord::CommitRetract { xid: xid.to_owned() }, false).is_ok()
        {
            for r in releases {
                let e = tx.retracted_releases.entry(r).or_insert(0);
                *e = (*e).max(cutoff);
            }
            let _ = publish_and_update_index(w, &mut tx);
        }

        if tx.ops_by_xid.contains_key(xid) {
            tx.buffered_confirms.insert(xid.to_owned());
            if tx.buffered_confirms.len() > CONFIRMED_KEPT {
                let _ = flush_buffered_confirms_locked(&mut tx);
            }
        }
    }

    fn waiting(&self, under: Option<&str>) -> Result<Vec<String>> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        let tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut xids: HashSet<&str> = HashSet::new();
        for xid in tx.ops_by_xid.keys() {
            if !tx.buffered_confirms.contains(xid) {
                xids.insert(xid.as_str());
            }
        }
        for xid in tx.pending_retracts.keys() {
            if !tx.buffered_confirms.contains(xid) {
                xids.insert(xid.as_str());
            }
        }
        Ok(xids.into_iter().filter(|xid| !self.skips(xid, under)).map(str::to_owned).collect())
    }

    pub(crate) fn settle(&self, ended: impl FnMut(&str) -> Result<Ended>) -> Result<()> {
        self.settle_under(None, ended)
    }

    pub(crate) fn settle_under(&self, under: Option<&str>, mut ended: impl FnMut(&str) -> Result<Ended>) -> Result<()> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        let waiting = self.waiting(under)?;
        if waiting.is_empty() {
            return Ok(());
        }
        let mut answers = Vec::with_capacity(waiting.len());
        for xid in waiting {
            let how = ended(&xid)?;
            if how != Ended::Running {
                answers.push((xid, how));
            }
        }
        if answers.is_empty() {
            return Ok(());
        }

        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut vis_dirty = false;
        for (xid, how) in answers {
            self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&xid);
            tx.buffered_confirms.remove(&xid);
            match how {
                Ended::Committed => {
                    if let Some(ops) = tx.ops_by_xid.remove(&xid) {
                        for op_id in ops {
                            tx.pending_ops.remove(&op_id);
                            tx.committed_ops.insert(op_id);
                            tx.wal.append(&WalRecord::CommitOp { op_id, xid: xid.clone() }, false)?;
                        }
                    }
                    if let Some((cutoff, releases)) = tx.pending_retracts.remove(&xid) {
                        tx.wal.append(&WalRecord::CommitRetract { xid: xid.clone() }, false)?;
                        for r in releases {
                            let e = tx.retracted_releases.entry(r).or_insert(0);
                            *e = (*e).max(cutoff);
                        }
                        vis_dirty = true;
                    }
                }
                Ended::RolledBack => {
                    if let Some(ops) = tx.ops_by_xid.remove(&xid) {
                        for op_id in ops {
                            tx.pending_ops.remove(&op_id);
                            tx.aborted_ops.insert(op_id);
                            tx.wal.append(&WalRecord::AbortOp { op_id, xid: xid.clone() }, false)?;
                            vis_dirty = true;
                        }
                    }
                    if tx.pending_retracts.remove(&xid).is_some() {
                        tx.wal.append(&WalRecord::AbortRetract { xid: xid.clone() }, false)?;
                    }
                }
                Ended::Running => {}
            }
        }
        if vis_dirty {
            publish_and_update_index(w, &mut tx)?;
        }
        Ok(())
    }

    pub(crate) fn has_unsettled_besides(&self, own: Option<&str>, under: Option<&str>) -> Result<bool> {
        Ok(self.waiting(under)?.into_iter().any(|xid| Some(xid.as_str()) != own))
    }

    pub(crate) fn import(&self, rows: &[NewRow<'_>]) -> Result<u64> {
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        if rows.is_empty() {
            return Ok(0);
        }

        // Deduplicate intra-batch and against active rows (matching SQLite `insert or ignore`).
        let mut seen_batch = HashSet::with_capacity(rows.len());
        let mut candidates = Vec::with_capacity(rows.len());
        for row in rows {
            if seen_batch.insert((row.release_id, row.message_id)) {
                candidates.push(row);
            }
        }
        let keys: Vec<(i64, &[u8])> = candidates.iter().map(|r| (r.release_id, r.message_id)).collect();
        let existing = self.has(&keys)?;
        let filtered: Vec<&NewRow<'_>> =
            candidates.into_iter().zip(existing).filter(|&(_, has)| !has).map(|(r, _)| r).collect();
        if filtered.is_empty() {
            return Ok(0);
        }

        let mut encoded = format::encode_block("__import", &filtered)?;
        let added = encoded.row_count as u64;

        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let write_ts = current_now(w);
        let seg_key = format::bucket_key(write_ts, w.options.bucket_secs);

        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let op_id = tx.next_op_id;
        tx.next_op_id = tx.next_op_id.saturating_add(1);
        format::patch_block_header(&mut encoded.bytes, op_id, write_ts);

        let new_seg_file = ensure_writer_segment(&w.root.join("segments"), &mut tx.segments, seg_key)?;
        let seg = tx.segments.get_mut(&seg_key).expect("ensured above");
        let offset = seg.nxv_tail;
        let seq = seg.entries.len() as u32;
        let len = u32::try_from(encoded.bytes.len()).context("block exceeds u32")?;
        let flags = if encoded.envelope_count > 0 { FLAG_HAS_ENVELOPES } else { 0 };
        let entry = ManifestEntry {
            offset,
            len,
            seq,
            op_id,
            row_count: encoded.row_count,
            envelope_count: encoded.envelope_count,
            min_release_id: encoded.min_release_id,
            max_release_id: encoded.max_release_id,
            write_ts,
            flags,
        };

        seg.nxv_write.write_all_at(&encoded.bytes, offset)?;
        seg.nxvi_write.write_all_at(&entry.to_bytes(), u64::from(seq) * ENTRY_LEN as u64)?;
        seg.nxv_tail += u64::from(len);
        seg.entries.push(entry);
        seg.last_write_ts = seg.last_write_ts.max(write_ts);

        tx.segment_ops.entry(seg_key).or_default().push(op_id);
        {
            let seg_rels = tx.segment_releases.entry(seg_key).or_default();
            for &r in &encoded.distinct_releases {
                let e = seg_rels.entry(r).or_insert(u64::MAX);
                *e = (*e).min(op_id);
            }
        }
        tx.committed_ops.insert(op_id);
        tx.op_xids.insert(op_id, "__import".to_owned());
        tx.wal.append(&WalRecord::CommitOp { op_id, xid: "__import".to_owned() }, false)?;

        {
            let mut idx = w.index.write().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(sf) = new_seg_file {
                idx.segments.insert(seg_key, WriterSegmentIndex { file: sf, index: SegmentIndex::default() });
            }
            let seg_idx = idx.segments.get_mut(&seg_key).expect("writer segment index present");
            seg_idx.index.push_chunk(IndexChunk::from_single_block(
                entry,
                &encoded.distinct_releases,
                &encoded.distinct_files,
            ));
        }
        Ok(added)
    }

    #[cfg(test)]
    pub(crate) fn forget_releases(&self, releases: &[i64]) -> Result<u64> {
        if releases.is_empty() {
            return Ok(0);
        }
        let w = self.writer.as_ref().context("the local article store is open for reading only")?;
        let rel_set: HashSet<i64> = releases.iter().copied().collect();
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;

        // Count active rows for these releases before retracting them.
        let mut by_block: HashMap<(SegmentKey, u32), BlockTarget> = HashMap::new();
        for list in targets.values() {
            for t in list {
                by_block.insert((t.file.key, t.entry.seq), t.clone());
            }
        }
        let mut gone = 0u64;
        for target in by_block.into_values() {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for &rel in &rel_set {
                if is_row_active(&aborted, &retracted, rel, target.entry.op_id) {
                    let r = view.release_row_range(rel);
                    gone += (r.end - r.start) as u64;
                }
            }
        }

        let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let cutoff = tx.next_op_id.saturating_sub(1);
        let xid = format!("__forget_{cutoff}");
        tx.wal.append(
            &WalRecord::PendingRetract { xid: xid.clone(), cutoff_op_id: cutoff, release_ids: releases.to_vec() },
            false,
        )?;
        tx.wal.append(&WalRecord::CommitRetract { xid }, false)?;
        for &r in releases {
            let e = tx.retracted_releases.entry(r).or_insert(0);
            *e = (*e).max(cutoff);
        }
        publish_and_update_index(w, &mut tx)?;
        Ok(gone)
    }

    // --- Internal snapshot accessors for `reads*` modules ---

    pub(super) fn snapshot_release_targets(
        &self,
        releases: &HashSet<i64>,
    ) -> Result<(HashMap<i64, Vec<BlockTarget>>, Arc<HashSet<u64>>, Arc<HashMap<i64, u64>>)> {
        if self.reader.is_some() && self.pinned.is_none() {
            self.refresh_reader()?;
        }
        let mut out = HashMap::new();
        let (aborted, retracted) = self.with_segments(|segments, aborted, retracted| {
            for &rel in releases {
                let mut list = Vec::new();
                for seg in segments.values() {
                    seg.segment_index().collect_release_targets(seg.segment_file(), rel, aborted, retracted, &mut list);
                }
                if !list.is_empty() {
                    out.insert(rel, list);
                }
            }
            (Arc::clone(aborted), Arc::clone(retracted))
        })?;
        Ok((out, aborted, retracted))
    }

    pub(super) fn snapshot_file_targets(
        &self,
        files: &[i64],
    ) -> Result<(HashMap<i64, Vec<BlockTarget>>, Arc<HashSet<u64>>, Arc<HashMap<i64, u64>>)> {
        if self.reader.is_some() && self.pinned.is_none() {
            self.refresh_reader()?;
        }
        let mut out = HashMap::new();
        let (aborted, retracted) = self.with_segments(|segments, aborted, retracted| {
            for &f in files {
                if out.contains_key(&f) {
                    continue;
                }
                let mut list = Vec::new();
                for seg in segments.values() {
                    seg.segment_index().collect_file_targets(seg.segment_file(), f, aborted, &mut list);
                }
                if !list.is_empty() {
                    out.insert(f, list);
                }
            }
            (Arc::clone(aborted), Arc::clone(retracted))
        })?;
        Ok((out, aborted, retracted))
    }

    pub(super) fn snapshot_all_blocks(&self) -> Result<(Vec<BlockTarget>, Arc<HashSet<u64>>, Arc<HashMap<i64, u64>>)> {
        if self.reader.is_some() && self.pinned.is_none() {
            self.refresh_reader()?;
        }
        let mut blocks = Vec::new();
        let (aborted, retracted) = self.with_segments(|segments, aborted, retracted| {
            for seg in segments.values() {
                seg.segment_index().collect_all_active_blocks(seg.segment_file(), aborted, &mut blocks);
            }
            (Arc::clone(aborted), Arc::clone(retracted))
        })?;
        Ok((blocks, aborted, retracted))
    }

    fn with_segments<T>(
        &self,
        f: impl FnOnce(SegmentMapRef<'_>, &Arc<HashSet<u64>>, &Arc<HashMap<i64, u64>>) -> T,
    ) -> Result<T> {
        if let Some(w) = &self.writer {
            let idx = w.index.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            return Ok(f(SegmentMapRef::Writer(&idx.segments), &idx.aborted_ops, &idx.retracted_releases));
        }
        if let Some(pinned) = &self.pinned {
            return Ok(f(SegmentMapRef::Reader(&pinned.segments), &pinned.aborted_ops, &pinned.retracted_releases));
        }
        if let Some(r) = &self.reader {
            let state = r.shared.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            return Ok(f(SegmentMapRef::Reader(&state.segments), &state.aborted_ops, &state.retracted_releases));
        }
        bail!("store has neither writer nor reader state")
    }
}

#[derive(Clone, Copy)]
enum SegmentMapRef<'a> {
    Writer(&'a BTreeMap<SegmentKey, WriterSegmentIndex>),
    Reader(&'a BTreeMap<SegmentKey, Arc<ReaderSegment>>),
}

impl<'a> SegmentMapRef<'a> {
    fn values(self) -> Box<dyn Iterator<Item = &'a dyn SegmentEntryRef> + 'a> {
        match self {
            SegmentMapRef::Writer(map) => Box::new(map.values().map(|v| v as &dyn SegmentEntryRef)),
            SegmentMapRef::Reader(map) => Box::new(map.values().map(|v| v as &dyn SegmentEntryRef)),
        }
    }
}

trait SegmentEntryRef {
    fn segment_file(&self) -> &Arc<SegmentFile>;
    fn segment_index(&self) -> &SegmentIndex;
}

impl SegmentEntryRef for WriterSegmentIndex {
    fn segment_file(&self) -> &Arc<SegmentFile> {
        &self.file
    }

    fn segment_index(&self) -> &SegmentIndex {
        &self.index
    }
}

impl SegmentEntryRef for Arc<ReaderSegment> {
    fn segment_file(&self) -> &Arc<SegmentFile> {
        &self.file
    }

    fn segment_index(&self) -> &SegmentIndex {
        &self.index
    }
}

pub(super) fn is_row_active(
    aborted_ops: &HashSet<u64>,
    retracted_releases: &HashMap<i64, u64>,
    release_id: i64,
    op_id: u64,
) -> bool {
    !aborted_ops.contains(&op_id) && retracted_releases.get(&release_id).is_none_or(|&max_op| op_id > max_op)
}

fn current_now(w: &WriterInner) -> i64 {
    #[cfg(test)]
    {
        let over = w.now_override.load(Ordering::Acquire);
        if over != i64::MIN {
            return over;
        }
    }
    let _ = w;
    chrono::Utc::now().timestamp()
}

fn flush_buffered_confirms_locked(tx: &mut WriterTxState) -> Result<()> {
    if tx.buffered_confirms.is_empty() {
        return Ok(());
    }
    let xids: Vec<String> = tx.buffered_confirms.drain().collect();
    for xid in xids {
        if let Some(ops) = tx.ops_by_xid.remove(&xid) {
            for op_id in ops {
                tx.pending_ops.remove(&op_id);
                tx.committed_ops.insert(op_id);
                tx.wal.append(&WalRecord::CommitOp { op_id, xid: xid.clone() }, false)?;
            }
        }
    }
    Ok(())
}

fn publish_and_update_index(w: &WriterInner, tx: &mut WriterTxState) -> Result<()> {
    tx.visibility_seq = tx.visibility_seq.saturating_add(1);
    tx::publish_visibility(&w.root.join("tx"), tx.visibility_seq, &tx.aborted_ops, &tx.retracted_releases)?;
    let aborted_arc = Arc::new(tx.aborted_ops.clone());
    let retracted_arc = Arc::new(tx.retracted_releases.clone());
    let mut idx = w.index.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    idx.aborted_ops = aborted_arc;
    idx.retracted_releases = retracted_arc;
    Ok(())
}

fn retention_sweep_inner(w: &WriterInner, now_unix: i64) -> Result<RetentionReport> {
    let Some(retention) = w.options.retention else {
        return Ok(RetentionReport::default());
    };
    let age_secs = i64::try_from(retention.as_secs()).unwrap_or(i64::MAX);
    let _write_guard = w.write_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut tx = w.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

    let expired_keys: Vec<SegmentKey> = tx
        .segments
        .iter()
        .filter_map(|(&key, seg)| {
            let bucket_end = key.start_ts.saturating_add(key.span_secs);
            let expired_by_bucket = now_unix >= bucket_end.saturating_add(age_secs);
            let expired_by_write = now_unix >= seg.last_write_ts.saturating_add(age_secs);
            (expired_by_bucket && expired_by_write).then_some(key)
        })
        .collect();

    if expired_keys.is_empty() {
        return Ok(RetentionReport::default());
    }

    let mut report = RetentionReport::default();
    let mut expired_files = Vec::with_capacity(expired_keys.len() * 2);
    let mut expired_ops = Vec::new();

    {
        let mut idx = w.index.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        for &key in &expired_keys {
            idx.segments.remove(&key);
        }
    }

    for key in expired_keys {
        if let Some(seg) = tx.segments.remove(&key) {
            report.expired_segments += 1;
            let bytes = seg.nxv_tail + (seg.entries.len() as u64) * ENTRY_LEN as u64;
            report.freed_bytes += bytes;
            expired_files.push(seg.file.nxv_path.clone());
            expired_files.push(seg.file.nxvi_path.clone());
        }
        if let Some(ops) = tx.segment_ops.remove(&key) {
            expired_ops.extend(ops);
        }
        tx.segment_releases.remove(&key);
    }

    // Persist monotonic `next_op_id` before unlinking expired segments so restarts never reuse old op_ids.
    {
        let mut meta = w.meta.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if tx.next_op_id > meta.next_op_id {
            meta.next_op_id = tx.next_op_id;
            tx::save_meta(&w.root, &meta)?;
        }
    }

    // Drop FDs before unlinking on disk.
    for path in &expired_files {
        let _ = std::fs::remove_file(path);
    }

    // Prune op_ids belonging exclusively to expired segments.
    let active_ops: HashSet<u64> = tx.segment_ops.values().flatten().copied().collect();
    let mut vis_changed = false;
    for op_id in expired_ops {
        if active_ops.contains(&op_id) {
            continue;
        }
        tx.committed_ops.remove(&op_id);
        if tx.aborted_ops.remove(&op_id) {
            vis_changed = true;
            report.pruned_ops += 1;
        }
        tx.op_xids.remove(&op_id);
        if let Some(xid) = tx.pending_ops.remove(&op_id)
            && let Some(list) = tx.ops_by_xid.get_mut(&xid)
        {
            list.retain(|&o| o != op_id);
            if list.is_empty() {
                tx.ops_by_xid.remove(&xid);
            }
        }
    }

    // Prune retracted_releases only when NO surviving segment on disk holds that release with `op_id <= cutoff`.
    let old_retracted_len = tx.retracted_releases.len();
    {
        let tx_mut = &mut *tx;
        let seg_releases = &tx_mut.segment_releases;
        tx_mut.retracted_releases.retain(|&rel, &mut cutoff| {
            seg_releases.values().any(|rels| rels.get(&rel).is_some_and(|&min_op| min_op <= cutoff))
        });
    }
    let pruned_rels = old_retracted_len.saturating_sub(tx.retracted_releases.len());
    if pruned_rels > 0 {
        report.pruned_releases = pruned_rels;
        vis_changed = true;
    }

    if vis_changed
        && (report.pruned_ops + report.pruned_releases >= 64
            || (tx.aborted_ops.is_empty() && tx.retracted_releases.is_empty()))
    {
        publish_and_update_index(w, &mut tx)?;
    } else if vis_changed {
        let aborted_arc = Arc::new(tx.aborted_ops.clone());
        let retracted_arc = Arc::new(tx.retracted_releases.clone());
        let mut idx = w.index.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        idx.aborted_ops = aborted_arc;
        idx.retracted_releases = retracted_arc;
    }

    let live_wal_records =
        tx.committed_ops.len() + tx.aborted_ops.len() + tx.pending_retracts.len() + tx.retracted_releases.len() * 2;
    if tx.wal.records_written.saturating_sub(live_wal_records) >= WAL_COMPACT_THRESHOLD {
        let committed = tx.committed_ops.clone();
        let aborted = tx.aborted_ops.clone();
        let pending_retracts = tx.pending_retracts.clone();
        let retracted = tx.retracted_releases.clone();
        let op_xids = tx.op_xids.clone();
        let next_op_id = tx.next_op_id;
        tx.wal.compact(&committed, &aborted, &pending_retracts, &retracted, &op_xids, next_op_id)?;
    }

    Ok(report)
}

fn ensure_writer_segment(
    segments_dir: &Path,
    segments: &mut BTreeMap<SegmentKey, WriterSegment>,
    key: SegmentKey,
) -> Result<Option<Arc<SegmentFile>>> {
    if segments.contains_key(&key) {
        return Ok(None);
    }
    let name = format::segment_name(key);
    let nxv_path = segments_dir.join(format!("{name}.nxv"));
    let nxvi_path = segments_dir.join(format!("{name}.nxvi"));
    let nxv_write = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&nxv_path)?;
    let nxvi_write = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&nxvi_path)?;
    let nxv_read = Arc::new(File::open(&nxv_path)?);
    let nxvi_read = Arc::new(File::open(&nxvi_path)?);
    let identity = SegmentIdentity::of_file(&nxv_read)?;
    let seg_file = Arc::new(SegmentFile { key, nxv_path, nxvi_path, nxv_read, nxvi_read, identity });
    let wseg = WriterSegment {
        file: Arc::clone(&seg_file),
        nxv_write,
        nxvi_write,
        nxv_tail: 0,
        entries: Vec::new(),
        last_write_ts: 0,
    };
    segments.insert(key, wseg);
    Ok(Some(seg_file))
}

fn heal_all_segments(segments_dir: &Path) -> Result<BTreeMap<SegmentKey, WriterSegment>> {
    let mut keys = BTreeMap::new();
    for entry in std::fs::read_dir(segments_dir).with_context(|| format!("reading {}", segments_dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else { continue };
        if ext != "nxv" && ext != "nxvi" {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let Some(key) = format::parse_segment_name(stem) else { continue };
        keys.insert(key, stem.to_owned());
    }

    let mut out = BTreeMap::new();
    for (key, stem) in keys {
        let nxv_path = segments_dir.join(format!("{stem}.nxv"));
        let nxvi_path = segments_dir.join(format!("{stem}.nxvi"));
        if !nxv_path.exists() {
            let _ = std::fs::remove_file(&nxvi_path);
            continue;
        }
        let seg = heal_one_segment(key, nxv_path, nxvi_path)?;
        out.insert(key, seg);
    }
    Ok(out)
}

fn heal_one_segment(key: SegmentKey, nxv_path: PathBuf, nxvi_path: PathBuf) -> Result<WriterSegment> {
    let nxv_write = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&nxv_path)?;
    let nxvi_write = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&nxvi_path)?;
    let nxv_len = nxv_write.metadata()?.len();
    let nxvi_len = nxvi_write.metadata()?.len();

    let mut dirty = !nxvi_len.is_multiple_of(ENTRY_LEN as u64);
    let count = (nxvi_len / ENTRY_LEN as u64) as usize;
    let mut raw = vec![0u8; count * ENTRY_LEN];
    if count > 0 {
        nxvi_write.read_exact_at(&mut raw, 0)?;
    }

    let mut entries = Vec::with_capacity(count);
    let mut end = 0u64;
    for (seq, chunk) in raw.as_chunks::<ENTRY_LEN>().0.iter().enumerate() {
        let Some(e) = ManifestEntry::from_bytes(chunk) else { break };
        if e.offset != end || e.seq != seq as u32 || e.offset + u64::from(e.len) > nxv_len {
            break;
        }
        end += u64::from(e.len);
        entries.push(e);
    }
    if entries.len() < count {
        dirty = true;
    }

    // Verify the last manifest entry's block in .nxv.
    if let Some(&last) = entries.last() {
        let ok = format::read_block_bytes(&nxv_write, &last)
            .ok()
            .and_then(|b| BlockView::parse_verified(&b).ok().map(|v| v.header.op_id == last.op_id))
            .unwrap_or(false);
        if !ok {
            entries.pop();
            end = last.offset;
            dirty = true;
        }
    }

    // Roll forward any intact blocks written to .nxv before .nxvi was updated.
    while end + HEADER_LEN as u64 <= nxv_len {
        let mut hdr_buf = [0u8; HEADER_LEN];
        if nxv_write.read_exact_at(&mut hdr_buf, end).is_err() {
            break;
        }
        let Some(hdr) = ArticleBlockHeader::parse(&hdr_buf) else { break };
        let Some(block_end) = end.checked_add(u64::from(hdr.total_len)) else { break };
        if block_end > nxv_len {
            break;
        }
        let mut block = vec![0u8; hdr.total_len as usize];
        if nxv_write.read_exact_at(&mut block, end).is_err() {
            break;
        }
        let Ok(view) = BlockView::parse_verified(&block) else { break };
        let rels = view.distinct_releases();
        let entry = ManifestEntry {
            offset: end,
            len: hdr.total_len,
            seq: entries.len() as u32,
            op_id: hdr.op_id,
            row_count: hdr.row_count,
            envelope_count: hdr.envelope_count,
            min_release_id: rels.first().copied().unwrap_or(0),
            max_release_id: rels.last().copied().unwrap_or(0),
            write_ts: hdr.write_ts,
            flags: if hdr.envelope_count > 0 { FLAG_HAS_ENVELOPES } else { 0 },
        };
        entries.push(entry);
        end = block_end;
        dirty = true;
    }

    if end < nxv_len {
        nxv_write.set_len(end)?;
        tx::fsync_only(&nxv_write)?;
        tx::full_flush(&nxv_write)?;
    } else if dirty {
        tx::full_flush(&nxv_write)?;
    }

    if dirty {
        let mut manifest_bytes = Vec::with_capacity(entries.len() * ENTRY_LEN);
        for e in &entries {
            manifest_bytes.extend_from_slice(&e.to_bytes());
        }
        nxvi_write.write_all_at(&manifest_bytes, 0)?;
        nxvi_write.set_len(manifest_bytes.len() as u64)?;
        tx::fsync_only(&nxvi_write)?;
        tx::full_flush(&nxvi_write)?;
    }

    let last_write_ts = entries.iter().map(|e| e.write_ts).max().unwrap_or_else(|| {
        nxv_write
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64)
    });

    let nxv_read = Arc::new(File::open(&nxv_path)?);
    let nxvi_read = Arc::new(File::open(&nxvi_path)?);
    let identity = SegmentIdentity::of_file(&nxv_read)?;

    Ok(WriterSegment {
        file: Arc::new(SegmentFile { key, nxv_path, nxvi_path, nxv_read, nxvi_read, identity }),
        nxv_write,
        nxvi_write,
        nxv_tail: end,
        entries,
        last_write_ts,
    })
}

fn open_segment_pair(nxv_path: &Path, nxvi_path: &Path) -> Result<Option<(File, File, SegmentIdentity, u64, u64)>> {
    let nxv_file = match File::open(nxv_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let nxvi_file = match File::open(nxvi_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let identity = SegmentIdentity::of_file(&nxv_file)?;
    let nxv_len = nxv_file.metadata()?.len();
    let nxvi_len = nxvi_file.metadata()?.len();
    Ok(Some((nxv_file, nxvi_file, identity, nxv_len, nxvi_len)))
}

fn reader_needs_refresh(root: &Path, prev: &ReaderState) -> Result<bool> {
    let vis_path = tx::visibility_path(&root.join("tx"));
    let vis_id = StatIdentity::of_path(&vis_path)?;
    if vis_id != prev.visibility_identity {
        return Ok(true);
    }
    if vis_id.is_some() && tx::read_visibility_seq(&vis_path) != Some(prev.visibility_seq) {
        return Ok(true);
    }

    let segments_dir = root.join("segments");
    let entries = match std::fs::read_dir(&segments_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(!prev.segments.is_empty()),
        Err(e) => return Err(e.into()),
    };
    let mut count = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("nxvi") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let Some(key) = format::parse_segment_name(stem) else { continue };
        let nxv_path = segments_dir.join(format!("{stem}.nxv"));
        let Some((_nxv_file, _nxvi_file, identity, _nxv_len, nxvi_len)) = open_segment_pair(&nxv_path, &path)? else {
            if prev.segments.contains_key(&key) {
                return Ok(true);
            }
            continue;
        };
        count += 1;
        let Some(existing) = prev.segments.get(&key) else {
            return Ok(true);
        };
        if nxvi_len != existing.nxvi_len || identity != existing.file.identity {
            return Ok(true);
        }
    }
    Ok(count != prev.segments.len())
}

fn load_reader_state(root: &Path, prev: Option<&ReaderState>) -> Result<ReaderState> {
    let vis_path = tx::visibility_path(&root.join("tx"));
    let vis_id = StatIdentity::of_path(&vis_path)?;
    let (visibility_seq, aborted_ops, retracted_releases) = match prev {
        Some(p)
            if vis_id == p.visibility_identity
                && (vis_id.is_none() || tx::read_visibility_seq(&vis_path) == Some(p.visibility_seq)) =>
        {
            (p.visibility_seq, Arc::clone(&p.aborted_ops), Arc::clone(&p.retracted_releases))
        }
        _ => match tx::read_visibility(&vis_path)? {
            Some((seq, aborted, retracted)) => (seq, Arc::new(aborted), Arc::new(retracted)),
            None => (0, Arc::new(HashSet::new()), Arc::new(HashMap::new())),
        },
    };

    let segments_dir = root.join("segments");
    let mut disk_keys = BTreeMap::new();
    match std::fs::read_dir(&segments_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                };
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("nxvi") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                let Some(key) = format::parse_segment_name(stem) else { continue };
                let nxv_path = segments_dir.join(format!("{stem}.nxv"));
                disk_keys.insert(key, (nxv_path, path));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    let mut segments = BTreeMap::new();
    for (key, (nxv_path, nxvi_path)) in disk_keys {
        let Some((nxv_file, nxvi_file, identity, nxv_len, nxvi_len)) = open_segment_pair(&nxv_path, &nxvi_path)? else {
            continue;
        };
        if let Some(prev) = prev
            && let Some(old_seg) = prev.segments.get(&key)
            && old_seg.file.identity == identity
            && nxvi_len >= old_seg.nxvi_len
        {
            if nxvi_len == old_seg.nxvi_len {
                segments.insert(key, Arc::clone(old_seg));
                continue;
            }
            // Incremental tail read on `.nxvi`, sharing unchanged base chunks even across visibility updates.
            let old_count = old_seg.index.entry_count();
            let new_total_entries = (nxvi_len / ENTRY_LEN as u64) as usize;
            if new_total_entries > old_count {
                let delta_bytes = (new_total_entries - old_count) * ENTRY_LEN;
                let mut buf = vec![0u8; delta_bytes];
                old_seg.file.nxvi_read.read_exact_at(&mut buf, (old_count * ENTRY_LEN) as u64)?;
                let mut end = old_seg.index.last_end_offset();
                let mut new_entries = Vec::with_capacity(new_total_entries - old_count);
                let mut rel_pairs = Vec::new();
                let mut file_pairs = Vec::new();
                for (idx, chunk) in buf.as_chunks::<ENTRY_LEN>().0.iter().enumerate() {
                    let seq = (old_count + idx) as u32;
                    let Some(e) = ManifestEntry::from_bytes(chunk) else { break };
                    if e.offset != end || e.seq != seq || e.offset + u64::from(e.len) > nxv_len {
                        break;
                    }
                    end += u64::from(e.len);
                    let (rels, files) = format::read_block_indexes(&old_seg.file.nxv_read, &e)?;
                    for r in rels {
                        rel_pairs.push((r, seq));
                    }
                    for f in files {
                        file_pairs.push((f, seq));
                    }
                    new_entries.push(e);
                }
                if !new_entries.is_empty() {
                    let mut index = old_seg.index.clone();
                    index.push_chunk(IndexChunk::from_blocks(old_count as u32, new_entries, rel_pairs, file_pairs));
                    let parsed_len = (index.entry_count() * ENTRY_LEN) as u64;
                    segments.insert(
                        key,
                        Arc::new(ReaderSegment { file: Arc::clone(&old_seg.file), index, nxvi_len: parsed_len }),
                    );
                    continue;
                }
            }
            segments.insert(key, Arc::clone(old_seg));
            continue;
        }

        let rseg = open_reader_segment(key, nxv_path, nxvi_path, nxv_file, nxvi_file, identity, nxv_len, nxvi_len)?;
        segments.insert(key, Arc::new(rseg));
    }

    Ok(ReaderState { visibility_identity: vis_id, visibility_seq, aborted_ops, retracted_releases, segments })
}

fn open_reader_segment(
    key: SegmentKey,
    nxv_path: PathBuf,
    nxvi_path: PathBuf,
    nxv_file: File,
    nxvi_file: File,
    identity: SegmentIdentity,
    nxv_len: u64,
    nxvi_len: u64,
) -> Result<ReaderSegment> {
    let count = (nxvi_len / ENTRY_LEN as u64) as usize;
    let mut raw = vec![0u8; count * ENTRY_LEN];
    if count > 0 {
        nxvi_file.read_exact_at(&mut raw, 0)?;
    }
    let mut entries = Vec::with_capacity(count);
    let mut end = 0u64;
    for (seq, chunk) in raw.as_chunks::<ENTRY_LEN>().0.iter().enumerate() {
        let Some(e) = ManifestEntry::from_bytes(chunk) else { break };
        if e.offset != end || e.seq != seq as u32 || e.offset + u64::from(e.len) > nxv_len {
            break;
        }
        end += u64::from(e.len);
        entries.push(e);
    }
    let parsed_len = (entries.len() * ENTRY_LEN) as u64;
    let mut rel_pairs = Vec::new();
    let mut file_pairs = Vec::new();
    for &e in &entries {
        let (rels, files) = format::read_block_indexes(&nxv_file, &e)?;
        for r in rels {
            rel_pairs.push((r, e.seq));
        }
        for f in files {
            file_pairs.push((f, e.seq));
        }
    }
    let index = if entries.is_empty() {
        SegmentIndex::default()
    } else {
        SegmentIndex::from_chunk(IndexChunk::from_blocks(0, entries, rel_pairs, file_pairs))
    };
    let file = Arc::new(SegmentFile {
        key,
        nxv_path,
        nxvi_path,
        nxv_read: Arc::new(nxv_file),
        nxvi_read: Arc::new(nxvi_file),
        identity,
    });
    Ok(ReaderSegment { file, index, nxvi_len: parsed_len })
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

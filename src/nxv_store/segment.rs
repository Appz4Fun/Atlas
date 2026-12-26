//! One group's headers of one time bucket: `<seg>.nxv`, `.nxv` blocks back to back on 64-byte boundaries, and
//! `<seg>.nxvi`, a 64-byte entry per block in commit order. Blocks are only ever appended, by the store's single
//! committer, which reserves each block's space under the segment's writer lock before writing it, soo two blocks
//! never overlap and a crash never leaves a hole. Readers map the arena and see a block once its entry is published.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use memmap2::{Mmap, MmapOptions};
use nntp_xover_engine::container::NxvBlockView;

use super::recovery_read::{self, ReadKind, RecoveryReadPacer};
use super::sync::{fsync_only, full_flush};

pub const ENTRY_LEN: usize = 64;
const DAY: i64 = 86_400;

pub type SegmentKey = (i64, i64);

/// A block's manifest entry. Laid out by hand, little-endian:
/// `offset u64 | len u32 | rows u32 | min_art i64 | max_art i64 | min_ts i64 | max_ts i64 | seq u32 | slab_gen u32 |
/// server u16 | flags u16 | posters u32`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub offset: u64,
    pub len: u32,
    pub rows: u32,
    pub min_art: i64,
    pub max_art: i64,
    pub min_ts: i64,
    pub max_ts: i64,
    /// its position in the manifest, checked at recovery
    pub seq: u32,
    pub slab_gen: u32,
    pub server: u16,
    pub flags: u16,
    pub posters: u32,
}

impl Entry {
    pub fn to_bytes(&self) -> [u8; ENTRY_LEN] {
        let mut b = [0u8; ENTRY_LEN];
        b[0..8].copy_from_slice(&self.offset.to_le_bytes());
        b[8..12].copy_from_slice(&self.len.to_le_bytes());
        b[12..16].copy_from_slice(&self.rows.to_le_bytes());
        b[16..24].copy_from_slice(&self.min_art.to_le_bytes());
        b[24..32].copy_from_slice(&self.max_art.to_le_bytes());
        b[32..40].copy_from_slice(&self.min_ts.to_le_bytes());
        b[40..48].copy_from_slice(&self.max_ts.to_le_bytes());
        b[48..52].copy_from_slice(&self.seq.to_le_bytes());
        b[52..56].copy_from_slice(&self.slab_gen.to_le_bytes());
        b[56..58].copy_from_slice(&self.server.to_le_bytes());
        b[58..60].copy_from_slice(&self.flags.to_le_bytes());
        b[60..64].copy_from_slice(&self.posters.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Entry {
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"));
        let i64_at = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().expect("8 bytes"));
        Entry {
            offset: u64::from_le_bytes(b[0..8].try_into().expect("8 bytes")),
            len: u32_at(8),
            rows: u32_at(12),
            min_art: i64_at(16),
            max_art: i64_at(24),
            min_ts: i64_at(32),
            max_ts: i64_at(40),
            seq: u32_at(48),
            slab_gen: u32_at(52),
            server: u16::from_le_bytes([b[56], b[57]]),
            flags: u16::from_le_bytes([b[58], b[59]]),
            posters: u32_at(60),
        }
    }

    /// The entry for a block found at `offset` of a mapped arena, if a whole, intact block is there. Its time range is
    /// the block's clamped into `[start_ts, start_ts + span_secs - 1]`: a stray date stays in the row (lossless), and
    /// readers clamp a row's time into its entry's range.
    fn of_block(
        map: &[u8],
        offset: u64,
        seq: u32,
        start_ts: i64,
        span_secs: i64,
        mut pacer: Option<&mut RecoveryReadPacer>,
    ) -> Option<Entry> {
        let at = usize::try_from(offset).ok()?;
        let data = map.get(at..)?;
        if let Some(pacer) = pacer.as_deref_mut() {
            recovery_read::admit(Some(pacer), ReadKind::Metadata, recovery_read::metadata_allowance(data.len()));
        } else {
            #[cfg(test)]
            super::store::recovery_pacing_tests::observe_metadata(data.len());
        }
        let view = NxvBlockView::from_mmap_slice(data).ok()?;
        let intact = if let Some(pacer) = pacer {
            view.verify_body_with_admission(|bytes| recovery_read::admit(Some(&mut *pacer), ReadKind::Body, bytes))
        } else {
            #[cfg(test)]
            if !view.is_cold() {
                super::store::recovery_pacing_tests::observe(
                    super::store::recovery_pacing_tests::ReadKind::Body,
                    view.header.total_block_bytes as usize - nntp_xover_engine::container::DATA_START,
                );
            }
            view.verify_body()
        };
        if !intact {
            return None;
        }
        Some(Self::from_view(view, offset, seq, start_ts, span_secs))
    }

    fn from_view(view: NxvBlockView<'_>, offset: u64, seq: u32, start_ts: i64, span_secs: i64) -> Entry {
        let h = view.header;
        let meta = view.store_meta();
        let end_ts = start_ts.saturating_add(span_secs.max(1) - 1);
        Entry {
            offset,
            len: h.total_block_bytes,
            rows: h.row_count,
            min_art: h.min_art_num,
            max_art: h.max_art_num,
            min_ts: h.min_timestamp.clamp(start_ts, end_ts),
            max_ts: h.max_timestamp.clamp(start_ts, end_ts),
            seq,
            slab_gen: meta.slab_gen,
            server: meta.server_id,
            flags: h.flags,
            posters: view.poster_count(),
        }
    }
}

/// The entry a new block gets, given where it goes (`offset`, `seq`) in a legacy day segment; None when it isn't a block.
pub fn entry_for(block: &[u8], offset: u64, seq: u32, day: i64) -> Option<Entry> {
    entry_for_span(block, offset, seq, day * DAY, DAY)
}

/// The entry a new block gets, given where it goes (`offset`, `seq`) and its bucket span; None when it isn't a block.
pub fn entry_for_span(block: &[u8], offset: u64, seq: u32, start_ts: i64, span_secs: i64) -> Option<Entry> {
    let aligned = nntp_xover_engine::container::AlignedBytes::from_slice(block);
    let view = NxvBlockView::from_mmap_slice(&aligned).ok()?;
    if !view.verify_body() || (view.is_cold() && view.verify_cold_body().is_err()) {
        return None;
    }
    Some(Entry::from_view(view, offset, seq, start_ts, span_secs))
}

struct Writer {
    files: Option<(Arc<File>, Arc<File>)>,
    arena_tail: u64,
    index_tail: u64,
    next_seq: u32,
    /// commits holding space here: the idle closer and expiry leave the segment alone while any are
    in_flight: usize,
    last_write: Instant,
    /// a block was reserved here since open
    wrote: bool,
    expired: bool,
}

/// What readers see: the arena's map and the published entries.
pub struct View {
    pub map: Option<Arc<Mmap>>,
    pub entries: Vec<Entry>,
    /// (server, slab generation) of every committed block, soo recovery can tell a leftover log was committed
    pub committed: HashSet<(u16, u32)>,
}

pub struct Segment {
    /// UTC start timestamp of this segment's bucket
    pub start_ts: i64,
    /// Duration of this segment's bucket in seconds
    pub span_secs: i64,
    /// days since the epoch (UTC)
    pub day: i64,
    pub arena_path: PathBuf,
    pub index_path: PathBuf,
    identity: [u8; 32],
    bounded_maps: bool,
    writer: Mutex<Writer>,
    view: RwLock<View>,
}

/// A fixed published prefix with one pinned descriptor. It never clones a
/// retained whole-arena mapping; each current block is mapped independently.
pub struct Snapshot {
    segment: Arc<Segment>,
    arena: Arc<File>,
    pub count: usize,
    pub identity: [u8; 32],
}

impl Snapshot {
    /// Map exactly one manifest block from the original descriptor. Expiry may
    /// unlink/recreate the path, but cannot redirect this snapshot's reads.
    pub fn map_block(&self, entry: Entry) -> Result<BlockMap> {
        anyhow::ensure!((entry.seq as usize) < self.count, "block outside snapshot");
        anyhow::ensure!(self.entries(entry.seq as usize, 1).first() == Some(&entry), "snapshot manifest mismatch");
        anyhow::ensure!(file_identity(&self.arena)? == self.identity, "snapshot arena identity changed");
        let end = entry.offset.checked_add(u64::from(entry.len)).context("block extent overflow")?;
        anyhow::ensure!(end <= self.arena.metadata()?.len(), "snapshot block truncated");
        // SAFETY: committed prefix is immutable; the pinned file cannot be
        // replaced by reopening its path. memmap2 aligns the actual OS mapping
        // and exposes the requested 64-byte-aligned block boundary.
        let map = unsafe { MmapOptions::new().offset(entry.offset).len(entry.len as usize).map(self.arena.as_ref())? };
        Ok(BlockMap { map, _arena: Arc::clone(&self.arena) })
    }
    pub fn close_if_idle(&self, idle: Duration) {
        self.segment.close_if_idle(idle);
    }
    /// At most `limit` entries from the immutable published prefix.
    pub fn entries(&self, start: usize, limit: usize) -> Vec<Entry> {
        let v = self.segment.view.read().unwrap_or_else(|e| e.into_inner());
        let end = start.saturating_add(limit).min(self.count);
        if start >= end {
            return Vec::new();
        }
        v.entries[start..end].to_vec()
    }
}

pub struct BlockMap {
    map: Mmap,
    _arena: Arc<File>,
}
impl std::ops::Deref for BlockMap {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.map
    }
}

fn file_identity(file: &File) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let metadata = file.metadata()?;
    let mut identity = Sha256::new();
    identity.update(metadata.dev().to_le_bytes());
    identity.update(metadata.ino().to_le_bytes());
    if let Ok(created) = metadata.created() {
        let birth = created.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        identity.update(birth.as_secs().to_le_bytes());
        identity.update(birth.subsec_nanos().to_le_bytes());
    }
    Ok(identity.finalize().into())
}

/// Space a commit reserved in a segment, with its own handles on the files.
pub struct Reserved {
    pub seg: Arc<Segment>,
    pub arena: Arc<File>,
    pub index: Arc<File>,
    pub entry: Entry,
}

/// What recovery found and did at open.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Healed {
    pub blocks: usize,
    pub rolled_forward: usize,
    pub dropped_entries: usize,
    pub cut_arena_bytes: u64,
    pub rewrote_manifest: bool,
}

pub fn day_name(day: i64) -> String {
    let (y, m, d) = nntp_xover_engine::date::civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn parse_day_name(name: &str) -> Option<i64> {
    let mut it = name.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if it.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(nntp_xover_engine::date::days_from_civil(y, m, d))
}

pub fn segment_name(start_ts: i64, span_secs: i64) -> String {
    if span_secs == DAY && start_ts.rem_euclid(DAY) == 0 {
        return day_name(start_ts.div_euclid(DAY));
    }
    let day = start_ts.div_euclid(DAY);
    let sod = start_ts.rem_euclid(DAY);
    let (y, m, d) = nntp_xover_engine::date::civil_from_days(day);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    if span_secs > 0 && span_secs % 60 == 0 && ss == 0 {
        format!("{y:04}-{m:02}-{d:02}T{hh:02}{mm:02}p{}m", span_secs / 60)
    } else {
        format!("{y:04}-{m:02}-{d:02}T{hh:02}{mm:02}{ss:02}s{span_secs}")
    }
}

pub fn parse_segment_name(stem: &str) -> Option<(i64, i64)> {
    if !stem.contains('T') {
        return parse_day_name(stem).map(|day| (day * DAY, DAY));
    }
    let (date_part, rest) = stem.split_once('T')?;
    let day = parse_day_name(date_part)?;
    let (time_part, span_secs) = if let Some((tp, dur)) = rest.split_once('p') {
        let span = if let Some(mins) = dur.strip_suffix('m') {
            mins.parse::<i64>().ok()?.checked_mul(60)?
        } else {
            dur.strip_suffix('s')?.parse::<i64>().ok()?
        };
        (tp, span)
    } else if let Some((tp, secs)) = rest.split_once('s') {
        (tp, secs.parse::<i64>().ok()?)
    } else {
        return None;
    };
    if !(1..=DAY).contains(&span_secs) || !time_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hh, mm, ss): (i64, i64, i64) = match time_part.len() {
        4 => (time_part[0..2].parse().ok()?, time_part[2..4].parse().ok()?, 0),
        6 => (time_part[0..2].parse().ok()?, time_part[2..4].parse().ok()?, time_part[4..6].parse().ok()?),
        _ => return None,
    };
    if !(0..24).contains(&hh) || !(0..60).contains(&mm) || !(0..60).contains(&ss) {
        return None;
    }
    let sod = hh * 3600 + mm * 60 + ss;
    Some((day * DAY + sod, span_secs))
}

impl Segment {
    /// Opens (making if need be) the legacy day segment of `day` in `dir`, healing what a crash left.
    pub fn open(dir: &Path, day: i64) -> Result<(Arc<Segment>, Healed)> {
        Self::open_bucket(dir, day * DAY, DAY)
    }

    pub fn open_bucket(dir: &Path, start_ts: i64, span_secs: i64) -> Result<(Arc<Segment>, Healed)> {
        Self::open_bucket_with_mapping(dir, start_ts, span_secs, false)
    }

    pub(crate) fn open_with_mapping(dir: &Path, day: i64, bounded_maps: bool) -> Result<(Arc<Segment>, Healed)> {
        Self::open_bucket_with_mapping(dir, day * DAY, DAY, bounded_maps)
    }

    pub(crate) fn open_bucket_with_mapping(
        dir: &Path,
        start_ts: i64,
        span_secs: i64,
        bounded_maps: bool,
    ) -> Result<(Arc<Segment>, Healed)> {
        Self::open_bucket_with_recovery_read(dir, start_ts, span_secs, bounded_maps, None)
    }

    pub(super) fn open_bucket_with_recovery_read(
        dir: &Path,
        start_ts: i64,
        span_secs: i64,
        bounded_maps: bool,
        pacer: Option<&mut RecoveryReadPacer>,
    ) -> Result<(Arc<Segment>, Healed)> {
        anyhow::ensure!((1..=DAY).contains(&span_secs), "invalid segment span_secs: {span_secs}");
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        let name = segment_name(start_ts, span_secs);
        let arena_path = dir.join(format!("{name}.nxv"));
        let index_path = dir.join(format!("{name}.nxvi"));
        let rw = |p: &Path| OpenOptions::new().create(true).read(true).write(true).truncate(false).open(p);
        let arena = rw(&arena_path).with_context(|| format!("opening {}", arena_path.display()))?;
        let index = rw(&index_path).with_context(|| format!("opening {}", index_path.display()))?;
        let identity = file_identity(&arena)?;
        let (entries, arena_len, healed) = heal(&arena, &index, start_ts, span_secs, pacer)?;
        let map = if bounded_maps { None } else { map_arena(&arena, arena_len)? };
        let committed = entries.iter().map(|e| (e.server, e.slab_gen)).collect();
        let seg = Segment {
            start_ts,
            span_secs,
            day: start_ts.div_euclid(DAY),
            arena_path,
            index_path,
            identity,
            bounded_maps,
            writer: Mutex::new(Writer {
                files: None,
                arena_tail: arena_len,
                index_tail: (entries.len() * ENTRY_LEN) as u64,
                next_seq: entries.len() as u32,
                in_flight: 0,
                last_write: Instant::now(),
                wrote: false,
                expired: false,
            }),
            view: RwLock::new(View { map, entries, committed }),
        };
        Ok((Arc::new(seg), healed))
    }

    /// The published entries and the map they point into.
    pub fn snapshot(&self) -> (Option<Arc<Mmap>>, Vec<Entry>) {
        let v = self.view.read().unwrap_or_else(|e| e.into_inner());
        (v.map.clone(), v.entries.clone())
    }

    pub fn bounded_snapshot(self: &Arc<Self>) -> Result<Snapshot> {
        // Same lock order as expiry: writer before view. Open once per current
        // snapshot, not one permanently retained FD per historical segment.
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let arena = Arc::new(File::open(&self.arena_path)?);
        anyhow::ensure!(file_identity(&arena)? == self.identity, "segment was recreated before snapshot capture");
        let count = self.view.read().unwrap_or_else(|e| e.into_inner()).entries.len();
        Ok(Snapshot { segment: Arc::clone(self), arena, count, identity: self.identity })
    }

    pub fn block_count(&self) -> usize {
        self.view.read().unwrap_or_else(|e| e.into_inner()).entries.len()
    }

    pub fn is_committed(&self, server: u16, slab_gen: u32) -> bool {
        self.view.read().unwrap_or_else(|e| e.into_inner()).committed.contains(&(server, slab_gen))
    }

    pub fn highest_slab_gen(&self) -> u32 {
        self.view.read().unwrap_or_else(|e| e.into_inner()).entries.iter().map(|e| e.slab_gen).max().unwrap_or(0)
    }

    /// Space for a block of `len` bytes at the end, and its entry, reserved at once (the tails move now, soo a second
    /// block for this segment in the same batch goes after it). None when the segment has expired.
    pub fn reserve(self: &Arc<Self>, block: &[u8]) -> Result<Option<Reserved>> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.expired {
            return Ok(None);
        }
        if w.files.is_none() {
            let open = |p: &Path| OpenOptions::new().read(true).write(true).open(p);
            let a = open(&self.arena_path).with_context(|| format!("opening {}", self.arena_path.display()))?;
            let i = open(&self.index_path).with_context(|| format!("opening {}", self.index_path.display()))?;
            w.files = Some((Arc::new(a), Arc::new(i)));
        }
        let offset = w.arena_tail;
        let seq = w.next_seq;
        let entry =
            entry_for_span(block, offset, seq, self.start_ts, self.span_secs).context("not an intact .nxv block")?;
        w.arena_tail += block.len() as u64;
        w.index_tail += ENTRY_LEN as u64;
        w.next_seq += 1;
        w.in_flight += 1;
        w.wrote = true;
        w.last_write = Instant::now();
        let (a, i) = w.files.clone().expect("opened above");
        Ok(Some(Reserved { seg: Arc::clone(self), arena: a, index: i, entry }))
    }

    /// A committed block made visible: the arena mapped again and its entry published. Blocks are published in the
    /// order they were reserved, soo the entries readers see are always a prefix of the manifest (the linker counts
    /// them).
    pub fn publish(&self, r: &Reserved) -> Result<()> {
        let end = r.entry.offset + r.entry.len as u64;
        let map = if self.bounded_maps { None } else { map_arena(&r.arena, end)? };
        {
            let mut v = self.view.write().unwrap_or_else(|e| e.into_inner());
            anyhow::ensure!(
                r.entry.seq as usize == v.entries.len(),
                "block {} of {} published out of order",
                r.entry.seq,
                self.arena_path.display()
            );
            v.map = map;
            v.committed.insert((r.entry.server, r.entry.slab_gen));
            v.entries.push(r.entry);
        }
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        w.in_flight = w.in_flight.saturating_sub(1);
        w.last_write = Instant::now();
        drop(w);
        if std::env::var_os("ATLAS_OVERVIEW_SOURCES").is_some() {
            let _ = crate::api::lookup::note(self, r.entry);
        }
        Ok(())
    }

    /// Closes the writer's files when the segment hasn't been written for `idle` and no commit holds it.
    pub fn close_if_idle(&self, idle: Duration) -> bool {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.in_flight == 0 && w.files.is_some() && w.last_write.elapsed() >= idle {
            w.files = None;
            return true;
        }
        false
    }

    /// The arena's identity (device, inode, birth): what a snapshot of it pins.
    pub fn identity(&self) -> [u8; 32] {
        self.identity
    }

    /// When the segment was last written: the later modification time of its two files, or of a commit made by this
    /// process (which the files' times already show, unless the clock moved). None when neither file can be read.
    pub fn written_at(&self) -> Option<std::time::SystemTime> {
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let files = mtime(&self.arena_path).into_iter().chain(mtime(&self.index_path)).max()?;
        let w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let here = if w.in_flight > 0 {
            std::time::SystemTime::now()
        } else {
            std::time::SystemTime::now().checked_sub(w.last_write.elapsed()).unwrap_or(std::time::UNIX_EPOCH)
        };
        // last_write starts at open, soo it only ever makes a segment look younger, never older
        Some(if w.wrote { files.max(here) } else { files })
    }

    /// Bytes its two files take on disk.
    pub fn disk_bytes(&self) -> u64 {
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.blocks() * 512);
        size(&self.arena_path) + size(&self.index_path)
    }

    /// Marks the segment expired and deletes its files, unless a commit holds it (then false: try again later).
    pub fn expire(&self) -> bool {
        self.expire_checked(None)
    }

    /// Coverage of an earlier prefix never authorizes deleting a new suffix.
    pub fn expire_covered(&self, identity: [u8; 32], count: usize) -> bool {
        self.expire_checked(Some((identity, count)))
    }

    fn expire_checked(&self, covered: Option<([u8; 32], usize)>) -> bool {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.in_flight > 0
            || covered.is_some_and(|(identity, count)| identity != self.identity || self.block_count() != count)
        {
            return false;
        }
        w.expired = true;
        w.files = None;
        let _ = std::fs::remove_file(&self.arena_path);
        let _ = std::fs::remove_file(&self.index_path);
        true
    }
}

fn map_arena(arena: &File, len: u64) -> Result<Option<Arc<Mmap>>> {
    if len == 0 {
        return Ok(None);
    }
    // SAFETY: the arena is only appended to (by this process's committer) and never cut while mapped: recovery cuts
    // it before mapping, and expiry deletes rather than truncates
    let map = unsafe { MmapOptions::new().len(len as usize).map(arena)? };
    Ok(Some(Arc::new(map)))
}

fn recovery_entry(
    arena: &File,
    arena_len: u64,
    offset: u64,
    seq: u32,
    start_ts: i64,
    span_secs: i64,
    mut pacer: Option<&mut RecoveryReadPacer>,
) -> Result<Option<Entry>> {
    if arena_len.saturating_sub(offset) < 64 {
        return Ok(None);
    }
    let mut header = [0; 64];
    recovery_read::read_exact_at(arena, &mut header, offset, pacer.as_deref_mut(), ReadKind::Header)?;
    let len = u32::from_le_bytes(header[48..52].try_into().expect("fixed header field")) as usize;
    if len < nntp_xover_engine::container::DATA_START
        || !len.is_multiple_of(64)
        || offset.checked_add(len as u64).is_none_or(|end| end > arena_len)
    {
        return Ok(None);
    }
    // SAFETY: recovery is exclusive, and no truncation happens until this
    // single-block mapping has been dropped by returning from this helper.
    let map = unsafe { MmapOptions::new().offset(offset).len(len).map(arena)? };
    Ok(Entry::of_block(&map, 0, seq, start_ts, span_secs, pacer).map(|mut entry| {
        entry.offset = offset;
        entry
    }))
}

/// Recovery at open: the entries to keep, the arena's good length, and what was done.
fn heal(
    arena: &File,
    index: &File,
    start_ts: i64,
    span_secs: i64,
    mut pacer: Option<&mut RecoveryReadPacer>,
) -> Result<(Vec<Entry>, u64, Healed)> {
    let arena_len = arena.metadata()?.len();
    let index_len = index.metadata()?.len();
    let mut healed = Healed::default();
    let mut dirty = index_len % ENTRY_LEN as u64 != 0;
    let count = (index_len / ENTRY_LEN as u64) as usize;
    let mut raw = vec![0u8; count * ENTRY_LEN];
    if count > 0 {
        if let Some(pacer) = pacer.as_deref_mut() {
            recovery_read::read_exact_at(index, &mut raw, 0, Some(pacer), ReadKind::Index)?;
        } else {
            #[cfg(test)]
            super::store::recovery_pacing_tests::observe(
                super::store::recovery_pacing_tests::ReadKind::Index,
                raw.len(),
            );
            index.read_exact_at(&mut raw, 0)?;
        }
    }
    let mut entries: Vec<Entry> = Vec::with_capacity(count);
    let mut end = 0u64;
    for (seq, chunk) in raw.as_chunks::<ENTRY_LEN>().0.iter().enumerate() {
        let e = Entry::from_bytes(chunk);
        let ok = e.offset == end
            && e.seq == seq as u32
            && e.len as usize >= nntp_xover_engine::container::DATA_START
            && e.len.is_multiple_of(64)
            && e.offset + e.len as u64 <= arena_len;
        if !ok {
            break;
        }
        end += e.len as u64;
        entries.push(e);
    }
    if entries.len() < count {
        healed.dropped_entries = count - entries.len();
        dirty = true;
    }
    // Recovery faults in at most one block, then unmaps it before inspecting
    // the next tail block. A large roll-forward cannot retain arena-wide RSS.
    if let Some(last) = entries.last().copied()
        && recovery_entry(arena, arena_len, last.offset, last.seq, start_ts, span_secs, pacer.as_deref_mut())?.is_none()
    {
        entries.pop();
        healed.dropped_entries += 1;
        dirty = true;
        end = last.offset;
    }
    while end < arena_len {
        match recovery_entry(arena, arena_len, end, entries.len() as u32, start_ts, span_secs, pacer.as_deref_mut())? {
            Some(entry) => {
                end += u64::from(entry.len);
                entries.push(entry);
                healed.rolled_forward += 1;
                dirty = true;
            }
            None => break,
        }
    }
    if end < arena_len {
        healed.cut_arena_bytes = arena_len - end;
        arena.set_len(end)?;
        fsync_only(arena)?;
        full_flush(arena)?;
    }
    if healed.rolled_forward > 0 && healed.cut_arena_bytes == 0 {
        // A stopped process can leave complete blocks in cache before the arena's durability barrier.
        full_flush(arena)?;
    }
    if dirty {
        // written over in place first, then cut: a crash between leaves a manifest with its old tail, never empty
        let mut out = Vec::with_capacity(entries.len() * ENTRY_LEN);
        for e in &entries {
            out.extend_from_slice(&e.to_bytes());
        }
        index.write_all_at(&out, 0)?;
        index.set_len(out.len() as u64)?;
        fsync_only(index)?;
        full_flush(index)?;
        healed.rewrote_manifest = true;
    }
    healed.blocks = entries.len();
    Ok((entries, end, healed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nntp_xover_engine::container::{BlockMeta, NxvBlockBuilder};

    fn block(first_art: u64, n: u64, slab_gen: u32) -> Vec<u8> {
        let lines: Vec<Vec<u8>> = (0..n)
            .map(|k| {
                let a = first_art + k;
                format!(
                    "{a}\t[1/9] - \"x.part{k:02}.rar\" yEnc (1/50)\tposter{k}@x\tSun, 08 Nov 2026 10:00:{:02} +0000\t<m{a}@x>\t\t700000\t5000",
                    k % 60
                )
                .into_bytes()
            })
            .collect();
        let refs: Vec<&[u8]> = lines.iter().map(|l| l.as_slice()).collect();
        NxvBlockBuilder::build_hot_block_meta(&refs, BlockMeta { server_id: 3, slab_gen }).unwrap()
    }

    /// Commits one block the way the committer does, without the batching.
    fn commit(seg: &Arc<Segment>, b: &[u8]) -> Entry {
        let r = seg.reserve(b).unwrap().unwrap();
        r.arena.write_all_at(b, r.entry.offset).unwrap();
        r.index.write_all_at(&r.entry.to_bytes(), r.entry.seq as u64 * ENTRY_LEN as u64).unwrap();
        seg.publish(&r).unwrap();
        r.entry
    }

    #[test]
    fn bounded_snapshot_pins_prefix_across_append_and_recreation() {
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open(dir.path(), day).unwrap();
        commit(&seg, &block(1, 2, 1));
        let old = seg.bounded_snapshot().unwrap();
        commit(&seg, &block(10, 2, 2));
        assert_eq!(old.count, 1);
        assert!(!seg.expire_covered(old.identity, old.count), "staged prefix cannot expire appended suffix");
        assert_eq!(old.entries(0, 100).len(), 1);
        assert!(old.entries(1, 1).is_empty());
        assert_eq!(seg.bounded_snapshot().unwrap().entries(0, 1).len(), 1);
        let identity = old.identity;
        std::fs::remove_file(&seg.arena_path).unwrap();
        std::fs::remove_file(&seg.index_path).unwrap();
        let (replacement, _) = Segment::open(dir.path(), day).unwrap();
        commit(&replacement, &block(20, 2, 1));
        assert_ne!(replacement.bounded_snapshot().unwrap().identity, identity);
        assert_eq!(old.entries(0, 1)[0].min_art, 1);
        assert!(NxvBlockView::from_mmap_slice(&old.map_block(old.entries(0, 1)[0]).unwrap()).is_ok());
    }

    #[test]
    fn bounded_maps_are_block_sized_and_never_retained_in_segment_views() {
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open_with_mapping(dir.path(), day, true).unwrap();
        for n in 0..19 {
            commit(&seg, &block(n * 100 + 1, 70, (n + 1) as u32));
            assert!(seg.snapshot().0.is_none());
        }
        let snapshot = seg.bounded_snapshot().unwrap();
        for offset in 0..snapshot.count {
            let entry = snapshot.entries(offset, 1)[0];
            let mapped = snapshot.map_block(entry).unwrap();
            assert_eq!(mapped.len(), entry.len as usize);
            assert!(NxvBlockView::from_mmap_slice(&mapped).is_ok());
        }
        drop(snapshot);
        drop(seg);
        let (seg, healed) = Segment::open_with_mapping(dir.path(), day, true).unwrap();
        assert_eq!(healed.blocks, 19);
        assert!(seg.snapshot().0.is_none());
        let old = seg.bounded_snapshot().unwrap();
        std::fs::remove_file(&seg.arena_path).unwrap();
        std::fs::remove_file(&seg.index_path).unwrap();
        let (replacement, _) = Segment::open_with_mapping(dir.path(), day, true).unwrap();
        commit(&replacement, &block(9999, 2, 1));
        assert!(seg.bounded_snapshot().is_err());
        assert_eq!(old.map_block(old.entries(0, 1)[0]).unwrap().len(), old.entries(0, 1)[0].len as usize);
        assert!(replacement.snapshot().0.is_none());
    }

    #[test]
    fn day_names_round_trip() {
        let d = parse_day_name("2026-11-08").unwrap();
        assert_eq!(day_name(d), "2026-11-08");
        assert_eq!(parse_day_name("2026-13-01"), None);
        assert_eq!(parse_day_name("x"), None);
    }

    #[test]
    fn subday_segment_names_round_trip() {
        let d = parse_day_name("2026-11-08").unwrap();
        assert_eq!(segment_name(d * DAY, DAY), "2026-11-08");
        assert_eq!(parse_segment_name("2026-11-08"), Some((d * DAY, DAY)));

        let ts = d * DAY + 14 * 3600;
        let name = segment_name(ts, 3600);
        assert_eq!(name, "2026-11-08T1400p60m");
        assert_eq!(parse_segment_name(&name), Some((ts, 3600)));

        let ts_sec = d * DAY + 14 * 3600 + 30;
        let name_sec = segment_name(ts_sec, 305);
        assert_eq!(name_sec, "2026-11-08T140030s305");
        assert_eq!(parse_segment_name(&name_sec), Some((ts_sec, 305)));

        assert_eq!(parse_segment_name("2026-11-08T2400p60m"), None);
        assert_eq!(parse_segment_name("2026-11-08T1400p0m"), None);
    }

    #[test]
    fn entries_round_trip() {
        let e = Entry {
            offset: 64,
            len: 640,
            rows: 9,
            min_art: -1,
            max_art: 7,
            min_ts: 1,
            max_ts: 2,
            seq: 4,
            slab_gen: 5,
            server: 6,
            flags: 7,
            posters: 8,
        };
        assert_eq!(Entry::from_bytes(&e.to_bytes()), e);
    }

    #[test]
    fn two_blocks_reserved_together_get_their_own_space_and_reopen_intact() {
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, healed) = Segment::open(dir.path(), day).unwrap();
        assert_eq!(healed, Healed::default());
        let (b1, b2) = (block(100, 50, 1), block(200, 70, 2));
        // both reserved before either is written, as one batch does
        let r1 = seg.reserve(&b1).unwrap().unwrap();
        let r2 = seg.reserve(&b2).unwrap().unwrap();
        assert_eq!(r2.entry.offset, b1.len() as u64);
        assert_eq!((r1.entry.seq, r2.entry.seq), (0, 1));
        for (r, b) in [(&r1, &b1), (&r2, &b2)] {
            r.arena.write_all_at(b, r.entry.offset).unwrap();
            r.index.write_all_at(&r.entry.to_bytes(), r.entry.seq as u64 * 64).unwrap();
        }
        assert!(seg.publish(&r2).is_err(), "out of order");
        seg.publish(&r1).unwrap();
        seg.publish(&r2).unwrap();
        let (_, entries) = seg.snapshot();
        assert_eq!(entries.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![0, 1]);
        assert_eq!((entries[1].server, entries[1].slab_gen, entries[1].rows), (3, 2, 70));
        assert!(seg.is_committed(3, 1) && !seg.is_committed(3, 9));
        drop(seg);
        let (seg, healed) = Segment::open(dir.path(), day).unwrap();
        assert_eq!(healed, Healed { blocks: 2, ..Healed::default() });
        assert_eq!(seg.block_count(), 2);
        assert_eq!(seg.highest_slab_gen(), 2);
    }

    #[test]
    fn a_block_the_manifest_missed_is_rolled_forward_and_a_torn_tail_cut() {
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open(dir.path(), day).unwrap();
        commit(&seg, &block(1, 10, 1));
        let e2 = commit(&seg, &block(20, 10, 2));
        drop(seg);
        let index = dir.path().join("2026-11-08.nxvi");
        let arena = dir.path().join("2026-11-08.nxv");
        // the second entry lost, half an entry left, and garbage after the last block
        let f = OpenOptions::new().write(true).open(&index).unwrap();
        f.set_len(64 + 30).unwrap();
        let a = OpenOptions::new().write(true).open(&arena).unwrap();
        let len = a.metadata().unwrap().len();
        a.write_all_at(&[0xAB; 350], len).unwrap();
        let (seg, healed) = Segment::open(dir.path(), day).unwrap();
        assert_eq!(healed.rolled_forward, 1);
        assert_eq!(healed.cut_arena_bytes, 350);
        assert!(healed.rewrote_manifest);
        let (_, entries) = seg.snapshot();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1], e2);
        assert_eq!(std::fs::metadata(&index).unwrap().len(), 128);
    }

    #[test]
    fn a_damaged_last_block_is_dropped_with_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open(dir.path(), day).unwrap();
        commit(&seg, &block(1, 10, 1));
        let e2 = commit(&seg, &block(20, 10, 2));
        drop(seg);
        // a byte of the second block's body flipped
        let a = OpenOptions::new().read(true).write(true).open(dir.path().join("2026-11-08.nxv")).unwrap();
        let at = e2.offset + e2.len as u64 - 70;
        let mut b = [0u8; 1];
        a.read_exact_at(&mut b, at).unwrap();
        a.write_all_at(&[b[0] ^ 0xFF], at).unwrap();
        let (seg, healed) = Segment::open(dir.path(), day).unwrap();
        assert_eq!(healed.blocks, 1);
        assert_eq!(healed.dropped_entries, 1);
        assert_eq!(healed.cut_arena_bytes, e2.len as u64);
        assert_eq!(seg.block_count(), 1);
    }

    #[test]
    fn expiry_waits_for_a_commit_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open(dir.path(), day).unwrap();
        let b = block(1, 10, 1);
        let r = seg.reserve(&b).unwrap().unwrap();
        assert!(!seg.expire(), "a commit holds it");
        assert!(!seg.close_if_idle(Duration::ZERO), "a commit holds its files");
        r.arena.write_all_at(&b, r.entry.offset).unwrap();
        seg.publish(&r).unwrap();
        assert!(seg.expire());
        assert!(seg.reserve(&b).unwrap().is_none(), "expired: refused");
        assert!(!dir.path().join("2026-11-08.nxv").exists());
    }
}

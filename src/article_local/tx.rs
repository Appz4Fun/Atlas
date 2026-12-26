//! Transaction WAL (`tx/wal.log`), visibility snapshots (`tx/visibility.bin`), `store.meta`, and durable sync.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub(crate) const STORE_FORMAT: &str = "nxv-article-v1";
const VIS_MAGIC: [u8; 4] = *b"NXVV";
const VIS_VERSION: u32 = 1;

const REC_COMMIT_OP: u8 = 1;
const REC_ABORT_OP: u8 = 2;
const REC_PENDING_RETRACT: u8 = 3;
const REC_COMMIT_RETRACT: u8 = 4;
const REC_ABORT_RETRACT: u8 = 5;
const REC_NEXT_OP_ID: u8 = 6;

pub(crate) fn fsync_only(file: &File) -> io::Result<()> {
    // SAFETY: fsync on a valid descriptor owned by `file`.
    if unsafe { libc::fsync(file.as_raw_fd()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn full_flush(file: &File) -> io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: fcntl(F_FULLFSYNC) on a valid descriptor owned by `file`.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        fsync_only(file)
    }
}

pub(crate) fn sync_all_durable(files: &[&File]) -> io::Result<()> {
    let mut seen: Vec<i32> = Vec::with_capacity(files.len());
    let mut unique: Vec<&File> = Vec::with_capacity(files.len());
    for f in files {
        let fd = f.as_raw_fd();
        if !seen.contains(&fd) {
            seen.push(fd);
            unique.push(f);
        }
    }
    let Some((last, rest)) = unique.split_last() else { return Ok(()) };
    for f in rest {
        fsync_only(f)?;
    }
    full_flush(last)
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    let d = File::open(dir)?;
    full_flush(&d)
}

pub(crate) fn write_atomic_durable(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target.parent().context("atomic target has no parent")?;
    std::fs::create_dir_all(parent)?;
    let mut tmp_name = target.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = target.with_file_name(tmp_name);
    {
        let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
        f.write_all(bytes)?;
        full_flush(&f)?;
    }
    std::fs::rename(&tmp, target)?;
    sync_dir(parent)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StatIdentity {
    pub dev: u64,
    pub ino: u64,
    pub ctime_ns: i128,
    pub len: u64,
}

impl StatIdentity {
    pub(crate) fn of_path(path: &Path) -> io::Result<Option<Self>> {
        match std::fs::metadata(path) {
            Ok(m) => Ok(Some(Self {
                dev: m.dev(),
                ino: m.ino(),
                ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()),
                len: m.len(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SegmentIdentity {
    pub dev: u64,
    pub ino: u64,
    pub created: Option<(u64, u32)>,
}

impl SegmentIdentity {
    pub(crate) fn of_file(file: &File) -> io::Result<Self> {
        let m = file.metadata()?;
        let created = m
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (d.as_secs(), d.subsec_nanos()));
        Ok(Self { dev: m.dev(), ino: m.ino(), created })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoreMeta {
    pub format: String,
    pub id: String,
    pub catalogue: String,
    pub imported: Option<String>,
    pub import_next: Option<String>,
    pub bucket_secs: i64,
    #[serde(default)]
    pub next_op_id: u64,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra: HashMap<String, String>,
}

pub(crate) fn meta_path(root: &Path) -> PathBuf {
    root.join("store.meta")
}

pub(crate) fn load_meta(root: &Path) -> Result<Option<StoreMeta>> {
    let path = meta_path(root);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let meta: StoreMeta =
                serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
            ensure!(
                meta.format == STORE_FORMAT,
                "unsupported local article store format {} in {}",
                meta.format,
                path.display()
            );
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub(crate) fn save_meta(root: &Path, meta: &StoreMeta) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(meta)?;
    write_atomic_durable(&meta_path(root), &bytes)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WalRecord {
    CommitOp { op_id: u64, xid: String },
    AbortOp { op_id: u64, xid: String },
    PendingRetract { xid: String, cutoff_op_id: u64, release_ids: Vec<i64> },
    CommitRetract { xid: String },
    AbortRetract { xid: String },
    NextOpId { next_op_id: u64 },
}

impl WalRecord {
    fn encode(&self) -> Result<Vec<u8>> {
        let mut payload = Vec::new();
        let kind = match self {
            WalRecord::CommitOp { op_id, xid } => {
                payload.extend_from_slice(&op_id.to_le_bytes());
                payload.extend_from_slice(xid.as_bytes());
                REC_COMMIT_OP
            }
            WalRecord::AbortOp { op_id, xid } => {
                payload.extend_from_slice(&op_id.to_le_bytes());
                payload.extend_from_slice(xid.as_bytes());
                REC_ABORT_OP
            }
            WalRecord::PendingRetract { xid, cutoff_op_id, release_ids } => {
                let xid_len = u32::try_from(xid.len()).context("xid too long for wal")?;
                let count = u32::try_from(release_ids.len()).context("too many retracted releases for wal")?;
                payload.extend_from_slice(&xid_len.to_le_bytes());
                payload.extend_from_slice(xid.as_bytes());
                payload.extend_from_slice(&cutoff_op_id.to_le_bytes());
                payload.extend_from_slice(&count.to_le_bytes());
                for r in release_ids {
                    payload.extend_from_slice(&r.to_le_bytes());
                }
                REC_PENDING_RETRACT
            }
            WalRecord::CommitRetract { xid } => {
                payload.extend_from_slice(xid.as_bytes());
                REC_COMMIT_RETRACT
            }
            WalRecord::AbortRetract { xid } => {
                payload.extend_from_slice(xid.as_bytes());
                REC_ABORT_RETRACT
            }
            WalRecord::NextOpId { next_op_id } => {
                payload.extend_from_slice(&next_op_id.to_le_bytes());
                REC_NEXT_OP_ID
            }
        };
        let len = u32::try_from(payload.len()).context("wal record too large")?;
        let mut crc_input = Vec::with_capacity(1 + 4 + payload.len());
        crc_input.push(kind);
        crc_input.extend_from_slice(&len.to_le_bytes());
        crc_input.extend_from_slice(&payload);
        let crc = crc32fast::hash(&crc_input);

        let mut frame = Vec::with_capacity(9 + payload.len());
        frame.push(kind);
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(&crc.to_le_bytes());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    fn decode(kind: u8, payload: &[u8]) -> Option<Self> {
        match kind {
            REC_COMMIT_OP | REC_ABORT_OP => {
                if payload.len() < 8 {
                    return None;
                }
                let op_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                let xid = std::str::from_utf8(&payload[8..]).ok()?.to_owned();
                Some(if kind == REC_COMMIT_OP {
                    WalRecord::CommitOp { op_id, xid }
                } else {
                    WalRecord::AbortOp { op_id, xid }
                })
            }
            REC_PENDING_RETRACT => {
                if payload.len() < 16 {
                    return None;
                }
                let xid_len = u32::from_le_bytes(payload[0..4].try_into().ok()?) as usize;
                if payload.len() < 4 + xid_len + 12 {
                    return None;
                }
                let xid = std::str::from_utf8(&payload[4..4 + xid_len]).ok()?.to_owned();
                let mut pos = 4 + xid_len;
                let cutoff_op_id = u64::from_le_bytes(payload[pos..pos + 8].try_into().ok()?);
                pos += 8;
                let count = u32::from_le_bytes(payload[pos..pos + 4].try_into().ok()?) as usize;
                pos += 4;
                if payload.len() != pos + count * 8 {
                    return None;
                }
                let mut release_ids = Vec::with_capacity(count);
                for i in 0..count {
                    let off = pos + i * 8;
                    release_ids.push(i64::from_le_bytes(payload[off..off + 8].try_into().ok()?));
                }
                Some(WalRecord::PendingRetract { xid, cutoff_op_id, release_ids })
            }
            REC_COMMIT_RETRACT => {
                let xid = std::str::from_utf8(payload).ok()?.to_owned();
                Some(WalRecord::CommitRetract { xid })
            }
            REC_ABORT_RETRACT => {
                let xid = std::str::from_utf8(payload).ok()?.to_owned();
                Some(WalRecord::AbortRetract { xid })
            }
            REC_NEXT_OP_ID => {
                if payload.len() != 8 {
                    return None;
                }
                let next_op_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
                Some(WalRecord::NextOpId { next_op_id })
            }
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct WalReplay {
    pub committed_ops: HashSet<u64>,
    pub aborted_ops: HashSet<u64>,
    pub pending_retracts: HashMap<String, (u64, Vec<i64>)>,
    pub retracted_releases: HashMap<i64, u64>,
    pub op_xids: HashMap<u64, String>,
    pub max_next_op_id: u64,
    pub valid_bytes: u64,
    pub total_records: usize,
}

pub(crate) struct WalWriter {
    tx_dir: PathBuf,
    path: PathBuf,
    file: File,
    newly_created: bool,
    pub records_written: usize,
}

impl WalWriter {
    pub(crate) fn open(tx_dir: &Path) -> Result<(Self, WalReplay)> {
        std::fs::create_dir_all(tx_dir)?;
        let path = tx_dir.join("wal.log");
        let existed = path.exists();
        let file_len = if existed { std::fs::metadata(&path)?.len() } else { 0 };
        let replay = if file_len > 0 { replay_wal(&path)? } else { WalReplay::default() };
        if file_len > replay.valid_bytes {
            let f = OpenOptions::new().write(true).open(&path)?;
            f.set_len(replay.valid_bytes)?;
            full_flush(&f)?;
        }
        let file = OpenOptions::new().create(true).read(true).append(true).open(&path)?;
        let records_written = replay.total_records;
        Ok((Self { tx_dir: tx_dir.to_path_buf(), path, file, newly_created: !existed, records_written }, replay))
    }

    pub(crate) fn append(&mut self, rec: &WalRecord, flush_os: bool) -> Result<()> {
        let frame = rec.encode()?;
        self.file.write_all(&frame)?;
        if self.newly_created {
            full_flush(&self.file)?;
            sync_dir(&self.tx_dir)?;
            self.newly_created = false;
        } else if flush_os {
            self.file.flush()?;
        }
        self.records_written += 1;
        Ok(())
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn compact(
        &mut self,
        committed_ops: &HashSet<u64>,
        aborted_ops: &HashSet<u64>,
        pending_retracts: &HashMap<String, (u64, Vec<i64>)>,
        retracted_releases: &HashMap<i64, u64>,
        op_xids: &HashMap<u64, String>,
        next_op_id: u64,
    ) -> Result<()> {
        let mut buf = Vec::new();
        let mut count = 0usize;

        if next_op_id > 1 {
            buf.extend_from_slice(&WalRecord::NextOpId { next_op_id }.encode()?);
            count += 1;
        }

        let mut committed: Vec<u64> = committed_ops.iter().copied().collect();
        committed.sort_unstable();
        for op_id in committed {
            let xid = op_xids.get(&op_id).cloned().unwrap_or_default();
            buf.extend_from_slice(&WalRecord::CommitOp { op_id, xid }.encode()?);
            count += 1;
        }

        let mut aborted: Vec<u64> = aborted_ops.iter().copied().collect();
        aborted.sort_unstable();
        for op_id in aborted {
            let xid = op_xids.get(&op_id).cloned().unwrap_or_default();
            buf.extend_from_slice(&WalRecord::AbortOp { op_id, xid }.encode()?);
            count += 1;
        }

        let mut by_cutoff: HashMap<u64, Vec<i64>> = HashMap::new();
        for (&release_id, &cutoff) in retracted_releases {
            by_cutoff.entry(cutoff).or_default().push(release_id);
        }
        let mut cutoffs: Vec<u64> = by_cutoff.keys().copied().collect();
        cutoffs.sort_unstable();
        for (idx, cutoff_op_id) in cutoffs.into_iter().enumerate() {
            let mut release_ids = by_cutoff.remove(&cutoff_op_id).unwrap_or_default();
            release_ids.sort_unstable();
            let xid = format!("__compact_{idx}");
            buf.extend_from_slice(&WalRecord::PendingRetract { xid: xid.clone(), cutoff_op_id, release_ids }.encode()?);
            buf.extend_from_slice(&WalRecord::CommitRetract { xid }.encode()?);
            count += 2;
        }

        let mut pending_xids: Vec<&String> = pending_retracts.keys().collect();
        pending_xids.sort();
        for xid in pending_xids {
            let (cutoff_op_id, release_ids) = &pending_retracts[xid];
            buf.extend_from_slice(
                &WalRecord::PendingRetract {
                    xid: xid.clone(),
                    cutoff_op_id: *cutoff_op_id,
                    release_ids: release_ids.clone(),
                }
                .encode()?,
            );
            count += 1;
        }

        write_atomic_durable(&self.path, &buf)?;
        self.file = OpenOptions::new().create(true).read(true).append(true).open(&self.path)?;
        self.newly_created = false;
        self.records_written = count;
        Ok(())
    }
}

fn replay_wal(path: &Path) -> Result<WalReplay> {
    let bytes = std::fs::read(path)?;
    let mut replay = WalReplay::default();
    let mut pos = 0usize;
    while pos + 9 <= bytes.len() {
        let kind = bytes[pos];
        let len = u32::from_le_bytes(bytes[pos + 1..pos + 5].try_into().expect("4 bytes")) as usize;
        let stored_crc = u32::from_le_bytes(bytes[pos + 5..pos + 9].try_into().expect("4 bytes"));
        let Some(end) = pos.checked_add(9).and_then(|p| p.checked_add(len)) else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        let mut crc_input = Vec::with_capacity(5 + len);
        crc_input.extend_from_slice(&bytes[pos..pos + 5]);
        crc_input.extend_from_slice(&bytes[pos + 9..end]);
        if crc32fast::hash(&crc_input) != stored_crc {
            break;
        }
        let Some(rec) = WalRecord::decode(kind, &bytes[pos + 9..end]) else {
            break;
        };
        match rec {
            WalRecord::CommitOp { op_id, xid } => {
                replay.aborted_ops.remove(&op_id);
                replay.committed_ops.insert(op_id);
                replay.op_xids.insert(op_id, xid);
            }
            WalRecord::AbortOp { op_id, xid } => {
                replay.committed_ops.remove(&op_id);
                replay.aborted_ops.insert(op_id);
                replay.op_xids.insert(op_id, xid);
            }
            WalRecord::PendingRetract { xid, cutoff_op_id, release_ids } => {
                let entry = replay.pending_retracts.entry(xid).or_insert_with(|| (cutoff_op_id, Vec::new()));
                entry.0 = entry.0.max(cutoff_op_id);
                entry.1.extend(release_ids);
            }
            WalRecord::CommitRetract { xid } => {
                if let Some((cutoff, releases)) = replay.pending_retracts.remove(&xid) {
                    for r in releases {
                        let e = replay.retracted_releases.entry(r).or_insert(0);
                        *e = (*e).max(cutoff);
                    }
                }
            }
            WalRecord::AbortRetract { xid } => {
                replay.pending_retracts.remove(&xid);
            }
            WalRecord::NextOpId { next_op_id } => {
                replay.max_next_op_id = replay.max_next_op_id.max(next_op_id);
            }
        }
        pos = end;
        replay.valid_bytes = pos as u64;
        replay.total_records += 1;
    }
    Ok(replay)
}

pub(crate) fn visibility_path(tx_dir: &Path) -> PathBuf {
    tx_dir.join("visibility.bin")
}

pub(crate) fn publish_visibility(
    tx_dir: &Path,
    seq: u64,
    aborted_ops: &HashSet<u64>,
    retracted_releases: &HashMap<i64, u64>,
) -> Result<()> {
    let mut ops: Vec<u64> = aborted_ops.iter().copied().collect();
    ops.sort_unstable();
    let mut rels: Vec<(i64, u64)> = retracted_releases.iter().map(|(&r, &op)| (r, op)).collect();
    rels.sort_unstable_by_key(|&(r, _)| r);

    let aborted_count = u32::try_from(ops.len()).context("too many aborted ops for visibility.bin")?;
    let retracted_count = u32::try_from(rels.len()).context("too many retracted releases for visibility.bin")?;

    let mut buf = Vec::with_capacity(24 + ops.len() * 8 + rels.len() * 16 + 4);
    buf.extend_from_slice(&VIS_MAGIC);
    buf.extend_from_slice(&VIS_VERSION.to_le_bytes());
    buf.extend_from_slice(&seq.to_le_bytes());
    buf.extend_from_slice(&aborted_count.to_le_bytes());
    buf.extend_from_slice(&retracted_count.to_le_bytes());
    for op in ops {
        buf.extend_from_slice(&op.to_le_bytes());
    }
    for (r, op) in rels {
        buf.extend_from_slice(&r.to_le_bytes());
        buf.extend_from_slice(&op.to_le_bytes());
    }
    let crc = crc32fast::hash(&buf);
    buf.extend_from_slice(&crc.to_le_bytes());
    write_atomic_durable(&visibility_path(tx_dir), &buf)
}

pub(crate) fn read_visibility_seq(path: &Path) -> Option<u64> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 16];
    f.read_exact(&mut hdr).ok()?;
    if hdr[0..4] != VIS_MAGIC || u32::from_le_bytes(hdr[4..8].try_into().ok()?) != VIS_VERSION {
        return None;
    }
    Some(u64::from_le_bytes(hdr[8..16].try_into().ok()?))
}

pub(crate) fn read_visibility(path: &Path) -> Result<Option<(u64, HashSet<u64>, HashMap<i64, u64>)>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(bytes.len() >= 28, "visibility.bin truncated");
    ensure!(bytes[0..4] == VIS_MAGIC, "visibility.bin invalid magic");
    let version = u32::from_le_bytes(bytes[4..8].try_into()?);
    ensure!(version == VIS_VERSION, "visibility.bin unsupported version {version}");
    let seq = u64::from_le_bytes(bytes[8..16].try_into()?);
    let aborted_count = u32::from_le_bytes(bytes[16..20].try_into()?) as usize;
    let retracted_count = u32::from_le_bytes(bytes[20..24].try_into()?) as usize;
    let expected_len = 24 + aborted_count * 8 + retracted_count * 16 + 4;
    ensure!(bytes.len() == expected_len, "visibility.bin length mismatch");
    let stored_crc = u32::from_le_bytes(bytes[expected_len - 4..expected_len].try_into()?);
    ensure!(crc32fast::hash(&bytes[..expected_len - 4]) == stored_crc, "visibility.bin crc32 mismatch");

    let mut aborted_ops = HashSet::with_capacity(aborted_count);
    let mut pos = 24;
    for _ in 0..aborted_count {
        aborted_ops.insert(u64::from_le_bytes(bytes[pos..pos + 8].try_into()?));
        pos += 8;
    }
    let mut retracted_releases = HashMap::with_capacity(retracted_count);
    for _ in 0..retracted_count {
        let rel = i64::from_le_bytes(bytes[pos..pos + 8].try_into()?);
        let op = u64::from_le_bytes(bytes[pos + 8..pos + 16].try_into()?);
        retracted_releases.insert(rel, op);
        pos += 16;
    }
    Ok(Some((seq, aborted_ops, retracted_releases)))
}

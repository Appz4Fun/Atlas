//! Binary `.nxv` article block and `.nxvi` manifest formats plus sub-day segment naming.

use std::collections::HashMap;
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;

use anyhow::{Context, Result, bail, ensure};

use super::{Envelope, NewRow, seen_hash};

pub(crate) const MAGIC: [u8; 4] = *b"NXVA";
pub(crate) const FORMAT_VERSION: u16 = 1;
pub(crate) const HEADER_LEN: usize = 64;
pub(crate) const SECTION_OFFSETS_LEN: usize = 32;
pub(crate) const BODY_START: usize = HEADER_LEN + SECTION_OFFSETS_LEN;
pub(crate) const ENTRY_LEN: usize = 64;
pub(crate) const ROW_SLOT_LEN: usize = 40;
pub(crate) const ENVELOPE_SLOT_LEN: usize = 80;
pub(crate) const FLAG_HAS_ENVELOPES: u32 = 1;
pub(crate) const HAS_PART_BIT: u32 = 1 << 31;
pub(crate) const MAX_MESSAGE_ID_LEN: usize = (HAS_PART_BIT - 1) as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SegmentKey {
    pub start_ts: i64,
    pub span_secs: i64,
}

pub(crate) fn bucket_key(unix_ts: i64, span_secs: i64) -> SegmentKey {
    let span = span_secs.max(1);
    let start_ts = unix_ts.div_euclid(span) * span;
    SegmentKey { start_ts, span_secs: span }
}

pub(crate) fn segment_name(key: SegmentKey) -> String {
    let days = key.start_ts.div_euclid(86_400);
    let rem = key.start_ts.rem_euclid(86_400);
    let (y, m, d) = nntp_xover_engine::date::civil_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    if key.span_secs % 60 == 0 && ss == 0 {
        format!("{y:04}-{m:02}-{d:02}T{hh:02}{mm:02}p{}m", key.span_secs / 60)
    } else {
        format!("{y:04}-{m:02}-{d:02}T{hh:02}{mm:02}{ss:02}s{}", key.span_secs)
    }
}

pub(crate) fn parse_segment_name(stem: &str) -> Option<SegmentKey> {
    let (date_str, time_str) = stem.split_once('T')?;
    let mut parts = date_str.split('-');
    let y_str = parts.next()?;
    let m_str = parts.next()?;
    let d_str = parts.next()?;
    if parts.next().is_some() || y_str.len() != 4 || m_str.len() != 2 || d_str.len() != 2 {
        return None;
    }
    let y: i64 = y_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    let d: u32 = d_str.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = nntp_xover_engine::date::days_from_civil(y, m, d);
    if nntp_xover_engine::date::civil_from_days(days) != (y, m, d) {
        return None;
    }
    if let Some(rest) = time_str.strip_suffix('m')
        && let Some((hhmm, mins_str)) = rest.split_once('p')
    {
        if hhmm.len() != 4 {
            return None;
        }
        let hh: i64 = hhmm[0..2].parse().ok()?;
        let mm: i64 = hhmm[2..4].parse().ok()?;
        let mins: i64 = mins_str.parse().ok()?;
        if !(0..24).contains(&hh) || !(0..60).contains(&mm) || mins <= 0 {
            return None;
        }
        let span_secs = mins.checked_mul(60)?;
        let start_ts = days.checked_mul(86_400)?.checked_add(hh * 3600 + mm * 60)?;
        return Some(SegmentKey { start_ts, span_secs });
    }
    if let Some((hhmmss, secs_str)) = time_str.split_once('s') {
        if hhmmss.len() != 6 {
            return None;
        }
        let hh: i64 = hhmmss[0..2].parse().ok()?;
        let mm: i64 = hhmmss[2..4].parse().ok()?;
        let ss: i64 = hhmmss[4..6].parse().ok()?;
        let span_secs: i64 = secs_str.parse().ok()?;
        if !(0..24).contains(&hh) || !(0..60).contains(&mm) || !(0..60).contains(&ss) || span_secs <= 0 {
            return None;
        }
        let start_ts = days.checked_mul(86_400)?.checked_add(hh * 3600 + mm * 60 + ss)?;
        return Some(SegmentKey { start_ts, span_secs });
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManifestEntry {
    pub offset: u64,
    pub len: u32,
    pub seq: u32,
    pub op_id: u64,
    pub row_count: u32,
    pub envelope_count: u32,
    pub min_release_id: i64,
    pub max_release_id: i64,
    pub write_ts: i64,
    pub flags: u32,
}

impl ManifestEntry {
    pub(crate) fn to_bytes(self) -> [u8; ENTRY_LEN] {
        let mut b = [0u8; ENTRY_LEN];
        b[0..8].copy_from_slice(&self.offset.to_le_bytes());
        b[8..12].copy_from_slice(&self.len.to_le_bytes());
        b[12..16].copy_from_slice(&self.seq.to_le_bytes());
        b[16..24].copy_from_slice(&self.op_id.to_le_bytes());
        b[24..28].copy_from_slice(&self.row_count.to_le_bytes());
        b[28..32].copy_from_slice(&self.envelope_count.to_le_bytes());
        b[32..40].copy_from_slice(&self.min_release_id.to_le_bytes());
        b[40..48].copy_from_slice(&self.max_release_id.to_le_bytes());
        b[48..56].copy_from_slice(&self.write_ts.to_le_bytes());
        b[56..60].copy_from_slice(&self.flags.to_le_bytes());
        let crc = crc32fast::hash(&b[0..60]);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
        b
    }

    pub(crate) fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < ENTRY_LEN {
            return None;
        }
        let stored_crc = u32_at(b, 60);
        if stored_crc != crc32fast::hash(&b[0..60]) {
            return None;
        }
        let offset = u64_at(b, 0);
        let len = u32_at(b, 8);
        if !offset.is_multiple_of(64) || (len as usize) < BODY_START || !len.is_multiple_of(64) {
            return None;
        }
        Some(Self {
            offset,
            len,
            seq: u32_at(b, 12),
            op_id: u64_at(b, 16),
            row_count: u32_at(b, 24),
            envelope_count: u32_at(b, 28),
            min_release_id: i64_at(b, 32),
            max_release_id: i64_at(b, 40),
            write_ts: i64_at(b, 48),
            flags: u32_at(b, 56),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArticleBlockHeader {
    pub flags: u16,
    pub op_id: u64,
    pub write_ts: i64,
    pub row_count: u32,
    pub envelope_count: u32,
    pub rel_index_count: u32,
    pub file_index_count: u32,
    pub xid_len: u16,
    pub total_len: u32,
    pub header_crc32: u32,
    pub body_crc32: u32,
}

impl ArticleBlockHeader {
    pub(crate) fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < HEADER_LEN {
            return None;
        }
        if b[0..4] != MAGIC {
            return None;
        }
        let version = u16_at(b, 4);
        if version != FORMAT_VERSION {
            return None;
        }
        let stored_header_crc = u32_at(b, 48);
        if stored_header_crc != crc32fast::hash(&b[0..48]) {
            return None;
        }
        let total_len = u32_at(b, 44);
        if (total_len as usize) < BODY_START || !total_len.is_multiple_of(64) {
            return None;
        }
        Some(Self {
            flags: u16_at(b, 6),
            op_id: u64_at(b, 8),
            write_ts: i64_at(b, 16),
            row_count: u32_at(b, 24),
            envelope_count: u32_at(b, 28),
            rel_index_count: u32_at(b, 32),
            file_index_count: u32_at(b, 36),
            xid_len: u16_at(b, 40),
            total_len,
            header_crc32: stored_header_crc,
            body_crc32: u32_at(b, 52),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SectionOffsets {
    pub rel_filter: u32,
    pub distinct_rels: u32,
    pub distinct_files: u32,
    pub primary_rows: u32,
    pub file_order_idx: u32,
    pub envelopes: u32,
    pub string_blob: u32,
    pub total_len: u32,
}

impl SectionOffsets {
    pub(crate) fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < SECTION_OFFSETS_LEN {
            return None;
        }
        Some(Self {
            rel_filter: u32_at(b, 0),
            distinct_rels: u32_at(b, 4),
            distinct_files: u32_at(b, 8),
            primary_rows: u32_at(b, 12),
            file_order_idx: u32_at(b, 16),
            envelopes: u32_at(b, 20),
            string_blob: u32_at(b, 24),
            total_len: u32_at(b, 28),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowSlot {
    pub release_id: i64,
    pub file_id: i64,
    pub part: Option<i64>,
    pub bytes: i64,
    pub mid_offset: u32,
    pub mid_len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EnvelopeSlot {
    pub release_id: i64,
    pub mid_offset: u32,
    pub mid_len: u32,
    pub subj_offset: u32,
    pub subj_len: u32,
    pub poster_offset: u32,
    pub poster_len: u32,
    pub date_offset: u32,
    pub date_len: u32,
    pub nzb_timestamp: i64,
    pub expected: Option<i64>,
    pub subject_file_index: Option<i64>,
    pub subject_file_total: Option<i64>,
}

pub(crate) struct EncodedBlock {
    pub bytes: Vec<u8>,
    pub row_count: u32,
    pub envelope_count: u32,
    pub min_release_id: i64,
    pub max_release_id: i64,
    pub distinct_releases: Vec<i64>,
    pub distinct_files: Vec<i64>,
}

#[inline]
fn align8(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
fn align64(n: usize) -> usize {
    (n + 63) & !63
}

pub(crate) fn release_filter_hash(release_id: i64, message_id: &[u8]) -> u64 {
    let h = seen_hash(message_id) as u64;
    let mut z = (release_id as u64).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31) ^ h
}

/// Encode a batch into a 64-byte-aligned `.nxv` block and compute `body_crc32` off-lock.
/// Errors if `rows` contains duplicate `(release_id, message_id)` pairs.
pub(crate) fn encode_block(xid: &str, rows: &[&NewRow<'_>]) -> Result<EncodedBlock> {
    let xid_bytes = xid.as_bytes();
    let xid_len = u16::try_from(xid_bytes.len()).context("xid too long for .nxv block")?;

    let mut primary_order: Vec<usize> = (0..rows.len()).collect();
    primary_order.sort_unstable_by(|&a, &b| {
        (rows[a].release_id, rows[a].message_id).cmp(&(rows[b].release_id, rows[b].message_id))
    });

    for pair in primary_order.windows(2) {
        let a = rows[pair[0]];
        let b = rows[pair[1]];
        if a.release_id == b.release_id && a.message_id == b.message_id {
            bail!("an article the release already has reached the local article store");
        }
    }

    let mut distinct_releases: Vec<i64> = Vec::new();
    for &idx in &primary_order {
        let r = rows[idx].release_id;
        if distinct_releases.last() != Some(&r) {
            distinct_releases.push(r);
        }
    }

    let mut file_order: Vec<usize> = (0..primary_order.len()).collect();
    file_order.sort_unstable_by(|&a, &b| {
        let ra = rows[primary_order[a]];
        let rb = rows[primary_order[b]];
        (ra.file_id, ra.part, ra.release_id, ra.message_id).cmp(&(rb.file_id, rb.part, rb.release_id, rb.message_id))
    });

    let mut distinct_files: Vec<i64> = Vec::new();
    for &pidx in &file_order {
        let f = rows[primary_order[pidx]].file_id;
        if distinct_files.last() != Some(&f) {
            distinct_files.push(f);
        }
    }

    let mut envelope_indices: Vec<usize> =
        primary_order.iter().copied().filter(|&idx| rows[idx].envelope.is_some()).collect();
    // Already sorted by (release_id, message_id) because `primary_order` is sorted by that key.

    let row_count = u32::try_from(primary_order.len()).context("too many rows in block")?;
    let envelope_count = u32::try_from(envelope_indices.len()).context("too many envelopes in block")?;
    let rel_index_count = u32::try_from(distinct_releases.len()).context("too many releases in block")?;
    let file_index_count = u32::try_from(distinct_files.len()).context("too many files in block")?;

    let mut string_blob = Vec::new();
    let mut mid_spans: Vec<(u32, u32)> = Vec::with_capacity(primary_order.len());
    let mut shared_mids: HashMap<(i64, &[u8]), (u32, u32)> = HashMap::with_capacity(envelope_indices.len());
    for &idx in &primary_order {
        let r = rows[idx];
        ensure!(r.message_id.len() <= MAX_MESSAGE_ID_LEN, "message id too long for .nxv block");
        let off = u32::try_from(string_blob.len()).context("string blob overflow")?;
        let len = r.message_id.len() as u32;
        string_blob.extend_from_slice(r.message_id);
        mid_spans.push((off, len));
        if r.envelope.is_some() {
            shared_mids.insert((r.release_id, r.message_id), (off, len));
        }
    }

    struct EnvEncoded {
        release_id: i64,
        mid_off: u32,
        mid_len: u32,
        subj_off: u32,
        subj_len: u32,
        poster_off: u32,
        poster_len: u32,
        date_off: u32,
        date_len: u32,
        nzb_timestamp: i64,
        expected: Option<i64>,
        subject_file_index: Option<i64>,
        subject_file_total: Option<i64>,
    }

    let mut env_encoded = Vec::with_capacity(envelope_indices.len());
    for idx in envelope_indices.drain(..) {
        let r = rows[idx];
        let env = r.envelope.as_ref().expect("filtered above");
        let (mid_off, mid_len) = shared_mids[&(r.release_id, r.message_id)];
        let subj_off = u32::try_from(string_blob.len()).context("string blob overflow")?;
        let subj_len = u32::try_from(env.subject.len()).context("subject too long")?;
        string_blob.extend_from_slice(&env.subject);

        let poster_off = u32::try_from(string_blob.len()).context("string blob overflow")?;
        let poster_len = u32::try_from(env.poster.len()).context("poster too long")?;
        string_blob.extend_from_slice(&env.poster);

        let date_off = u32::try_from(string_blob.len()).context("string blob overflow")?;
        let date_len = u32::try_from(env.posted_date.len()).context("posted_date too long")?;
        string_blob.extend_from_slice(&env.posted_date);

        env_encoded.push(EnvEncoded {
            release_id: r.release_id,
            mid_off,
            mid_len,
            subj_off,
            subj_len,
            poster_off,
            poster_len,
            date_off,
            date_len,
            nzb_timestamp: env.nzb_timestamp,
            expected: env.expected,
            subject_file_index: env.subject_file_index,
            subject_file_total: env.subject_file_total,
        });
    }

    let rel_filter_off = align8(BODY_START + xid_bytes.len());
    let distinct_rels_off = align8(rel_filter_off + primary_order.len() * 8);
    let distinct_files_off = align8(distinct_rels_off + distinct_releases.len() * 8);
    let primary_rows_off = align8(distinct_files_off + distinct_files.len() * 8);
    let file_order_off = align8(primary_rows_off + primary_order.len() * ROW_SLOT_LEN);
    let envelopes_off = align8(file_order_off + primary_order.len() * 4);
    let string_blob_off = align8(envelopes_off + env_encoded.len() * ENVELOPE_SLOT_LEN);
    let total_len = align64(string_blob_off + string_blob.len());
    let total_len_u32 = u32::try_from(total_len).context(".nxv block exceeds 4 GiB")?;

    let mut buf = vec![0u8; total_len];
    let flags: u16 = if env_encoded.is_empty() { 0 } else { FLAG_HAS_ENVELOPES as u16 };
    buf[0..4].copy_from_slice(&MAGIC);
    buf[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&flags.to_le_bytes());
    // op_id (8..16) and write_ts (16..24) are patched under the append lock
    buf[24..28].copy_from_slice(&row_count.to_le_bytes());
    buf[28..32].copy_from_slice(&envelope_count.to_le_bytes());
    buf[32..36].copy_from_slice(&rel_index_count.to_le_bytes());
    buf[36..40].copy_from_slice(&file_index_count.to_le_bytes());
    buf[40..42].copy_from_slice(&xid_len.to_le_bytes());
    buf[44..48].copy_from_slice(&total_len_u32.to_le_bytes());

    let offsets = [
        rel_filter_off as u32,
        distinct_rels_off as u32,
        distinct_files_off as u32,
        primary_rows_off as u32,
        file_order_off as u32,
        envelopes_off as u32,
        string_blob_off as u32,
        total_len_u32,
    ];
    for (i, off) in offsets.iter().enumerate() {
        buf[HEADER_LEN + i * 4..HEADER_LEN + (i + 1) * 4].copy_from_slice(&off.to_le_bytes());
    }
    buf[BODY_START..BODY_START + xid_bytes.len()].copy_from_slice(xid_bytes);

    let mut rel_hashes: Vec<u64> =
        primary_order.iter().map(|&idx| release_filter_hash(rows[idx].release_id, rows[idx].message_id)).collect();
    rel_hashes.sort_unstable();
    for (i, h) in rel_hashes.iter().enumerate() {
        let p = rel_filter_off + i * 8;
        buf[p..p + 8].copy_from_slice(&h.to_le_bytes());
    }

    for (i, r) in distinct_releases.iter().enumerate() {
        let p = distinct_rels_off + i * 8;
        buf[p..p + 8].copy_from_slice(&r.to_le_bytes());
    }
    for (i, f) in distinct_files.iter().enumerate() {
        let p = distinct_files_off + i * 8;
        buf[p..p + 8].copy_from_slice(&f.to_le_bytes());
    }

    for (i, (&idx, &(mid_off, mid_len))) in primary_order.iter().zip(&mid_spans).enumerate() {
        let r = rows[idx];
        let p = primary_rows_off + i * ROW_SLOT_LEN;
        let packed_len = mid_len | if r.part.is_some() { HAS_PART_BIT } else { 0 };
        buf[p..p + 8].copy_from_slice(&r.release_id.to_le_bytes());
        buf[p + 8..p + 16].copy_from_slice(&r.file_id.to_le_bytes());
        buf[p + 16..p + 24].copy_from_slice(&r.part.unwrap_or(0).to_le_bytes());
        buf[p + 24..p + 32].copy_from_slice(&r.bytes.to_le_bytes());
        buf[p + 32..p + 36].copy_from_slice(&mid_off.to_le_bytes());
        buf[p + 36..p + 40].copy_from_slice(&packed_len.to_le_bytes());
    }

    for (i, &pidx) in file_order.iter().enumerate() {
        let p = file_order_off + i * 4;
        buf[p..p + 4].copy_from_slice(&(pidx as u32).to_le_bytes());
    }

    for (i, env) in env_encoded.iter().enumerate() {
        let p = envelopes_off + i * ENVELOPE_SLOT_LEN;
        let mut presence = 0u32;
        if env.expected.is_some() {
            presence |= 1;
        }
        if env.subject_file_index.is_some() {
            presence |= 2;
        }
        if env.subject_file_total.is_some() {
            presence |= 4;
        }
        buf[p..p + 8].copy_from_slice(&env.release_id.to_le_bytes());
        buf[p + 8..p + 12].copy_from_slice(&env.mid_off.to_le_bytes());
        buf[p + 12..p + 16].copy_from_slice(&env.mid_len.to_le_bytes());
        buf[p + 16..p + 20].copy_from_slice(&env.subj_off.to_le_bytes());
        buf[p + 20..p + 24].copy_from_slice(&env.subj_len.to_le_bytes());
        buf[p + 24..p + 28].copy_from_slice(&env.poster_off.to_le_bytes());
        buf[p + 28..p + 32].copy_from_slice(&env.poster_len.to_le_bytes());
        buf[p + 32..p + 36].copy_from_slice(&env.date_off.to_le_bytes());
        buf[p + 36..p + 40].copy_from_slice(&env.date_len.to_le_bytes());
        buf[p + 40..p + 48].copy_from_slice(&env.nzb_timestamp.to_le_bytes());
        buf[p + 48..p + 56].copy_from_slice(&env.expected.unwrap_or(0).to_le_bytes());
        buf[p + 56..p + 64].copy_from_slice(&env.subject_file_index.unwrap_or(0).to_le_bytes());
        buf[p + 64..p + 72].copy_from_slice(&env.subject_file_total.unwrap_or(0).to_le_bytes());
        buf[p + 72..p + 76].copy_from_slice(&presence.to_le_bytes());
    }

    buf[string_blob_off..string_blob_off + string_blob.len()].copy_from_slice(&string_blob);

    let body_crc32 = crc32fast::hash(&buf[HEADER_LEN..total_len]);
    buf[52..56].copy_from_slice(&body_crc32.to_le_bytes());

    let min_release_id = distinct_releases.first().copied().unwrap_or(0);
    let max_release_id = distinct_releases.last().copied().unwrap_or(0);

    Ok(EncodedBlock {
        bytes: buf,
        row_count,
        envelope_count,
        min_release_id,
        max_release_id,
        distinct_releases,
        distinct_files,
    })
}

/// Patch `op_id`, `write_ts`, and `header_crc32` into an already body-checksummed `.nxv` block under the append lock.
pub(crate) fn patch_block_header(buf: &mut [u8], op_id: u64, write_ts: i64) {
    buf[8..16].copy_from_slice(&op_id.to_le_bytes());
    buf[16..24].copy_from_slice(&write_ts.to_le_bytes());
    let header_crc = crc32fast::hash(&buf[0..48]);
    buf[48..52].copy_from_slice(&header_crc.to_le_bytes());
}

pub(crate) struct BlockView<'a> {
    bytes: &'a [u8],
    pub header: ArticleBlockHeader,
    pub offsets: SectionOffsets,
}

impl<'a> BlockView<'a> {
    pub(crate) fn parse(bytes: &'a [u8]) -> Result<Self> {
        let header = ArticleBlockHeader::parse(bytes).context("invalid .nxv article block header")?;
        let total = header.total_len as usize;
        ensure!(bytes.len() >= total, ".nxv article block truncated");
        let offsets = SectionOffsets::parse(&bytes[HEADER_LEN..BODY_START]).context("invalid .nxv section offsets")?;
        ensure!(offsets.total_len == header.total_len, ".nxv total_len mismatch in section offsets");
        let xid_end = BODY_START + header.xid_len as usize;
        ensure!(
            xid_end <= offsets.rel_filter as usize
                && offsets.rel_filter <= offsets.distinct_rels
                && offsets.distinct_rels <= offsets.distinct_files
                && offsets.distinct_files <= offsets.primary_rows
                && offsets.primary_rows <= offsets.file_order_idx
                && offsets.file_order_idx <= offsets.envelopes
                && offsets.envelopes <= offsets.string_blob
                && offsets.string_blob <= offsets.total_len,
            ".nxv section offsets out of order"
        );
        ensure!(
            (offsets.distinct_rels - offsets.rel_filter) as usize >= header.row_count as usize * 8
                && (offsets.distinct_files - offsets.distinct_rels) as usize >= header.rel_index_count as usize * 8
                && (offsets.primary_rows - offsets.distinct_files) as usize >= header.file_index_count as usize * 8
                && (offsets.file_order_idx - offsets.primary_rows) as usize >= header.row_count as usize * ROW_SLOT_LEN
                && (offsets.envelopes - offsets.file_order_idx) as usize >= header.row_count as usize * 4
                && (offsets.string_blob - offsets.envelopes) as usize
                    >= header.envelope_count as usize * ENVELOPE_SLOT_LEN,
            ".nxv section sizes too small for counts"
        );
        Ok(Self { bytes: &bytes[..total], header, offsets })
    }

    pub(crate) fn parse_verified(bytes: &'a [u8]) -> Result<Self> {
        let view = Self::parse(bytes)?;
        let actual_body_crc = crc32fast::hash(&view.bytes[HEADER_LEN..view.header.total_len as usize]);
        ensure!(actual_body_crc == view.header.body_crc32, ".nxv block body CRC32 mismatch");
        let _ = view.xid()?;
        Ok(view)
    }

    pub(crate) fn xid(&self) -> Result<&'a str> {
        let raw = &self.bytes[BODY_START..BODY_START + self.header.xid_len as usize];
        std::str::from_utf8(raw).context("non-UTF-8 xid in .nxv block")
    }

    pub(crate) fn distinct_releases(&self) -> Vec<i64> {
        let n = self.header.rel_index_count as usize;
        let base = self.offsets.distinct_rels as usize;
        (0..n).map(|i| i64_at(self.bytes, base + i * 8)).collect()
    }

    pub(crate) fn distinct_files(&self) -> Vec<i64> {
        let n = self.header.file_index_count as usize;
        let base = self.offsets.distinct_files as usize;
        (0..n).map(|i| i64_at(self.bytes, base + i * 8)).collect()
    }

    pub(crate) fn row_count(&self) -> usize {
        self.header.row_count as usize
    }

    pub(crate) fn envelope_count(&self) -> usize {
        self.header.envelope_count as usize
    }

    pub(crate) fn may_contain(&self, release_id: i64, message_id: &[u8]) -> bool {
        let n = self.header.row_count as usize;
        if n == 0 {
            return false;
        }
        let target = release_filter_hash(release_id, message_id);
        let base = self.offsets.rel_filter as usize;
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let val = u64_at(self.bytes, base + mid * 8);
            match val.cmp(&target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return true,
            }
        }
        false
    }

    pub(crate) fn row_at(&self, idx: usize) -> RowSlot {
        let p = self.offsets.primary_rows as usize + idx * ROW_SLOT_LEN;
        let packed = u32_at(self.bytes, p + 36);
        let has_part = (packed & HAS_PART_BIT) != 0;
        let part_val = i64_at(self.bytes, p + 16);
        RowSlot {
            release_id: i64_at(self.bytes, p),
            file_id: i64_at(self.bytes, p + 8),
            part: has_part.then_some(part_val),
            bytes: i64_at(self.bytes, p + 24),
            mid_offset: u32_at(self.bytes, p + 32),
            mid_len: packed & !HAS_PART_BIT,
        }
    }

    pub(crate) fn blob_slice(&self, off: u32, len: u32) -> &'a [u8] {
        let base = self.offsets.string_blob as usize;
        let start = base.saturating_add(off as usize);
        let end = start.saturating_add(len as usize).min(self.bytes.len());
        if start >= end { &[] } else { &self.bytes[start..end] }
    }

    pub(crate) fn row_message_id(&self, slot: &RowSlot) -> &'a [u8] {
        self.blob_slice(slot.mid_offset, slot.mid_len)
    }

    pub(crate) fn file_order_idx_at(&self, pos: usize) -> u32 {
        let p = self.offsets.file_order_idx as usize + pos * 4;
        u32_at(self.bytes, p)
    }

    pub(crate) fn release_row_range(&self, release_id: i64) -> Range<usize> {
        let n = self.row_count();
        let lo = partition_point(0, n, |i| self.row_at(i).release_id < release_id);
        let hi = partition_point(lo, n, |i| self.row_at(i).release_id <= release_id);
        lo..hi
    }

    pub(crate) fn find_row(&self, release_id: i64, message_id: &[u8]) -> Option<RowSlot> {
        if !self.may_contain(release_id, message_id) {
            return None;
        }
        let range = self.release_row_range(release_id);
        let mut lo = range.start;
        let mut hi = range.end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let slot = self.row_at(mid);
            let slot_mid = self.row_message_id(&slot);
            match slot_mid.cmp(message_id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(slot),
            }
        }
        None
    }

    pub(crate) fn file_order_range(&self, file_id: i64) -> Range<usize> {
        let n = self.row_count();
        let lo = partition_point(0, n, |pos| {
            let idx = self.file_order_idx_at(pos) as usize;
            self.row_at(idx).file_id < file_id
        });
        let hi = partition_point(lo, n, |pos| {
            let idx = self.file_order_idx_at(pos) as usize;
            self.row_at(idx).file_id <= file_id
        });
        lo..hi
    }

    pub(crate) fn envelope_at(&self, idx: usize) -> EnvelopeSlot {
        let p = self.offsets.envelopes as usize + idx * ENVELOPE_SLOT_LEN;
        let presence = u32_at(self.bytes, p + 72);
        EnvelopeSlot {
            release_id: i64_at(self.bytes, p),
            mid_offset: u32_at(self.bytes, p + 8),
            mid_len: u32_at(self.bytes, p + 12),
            subj_offset: u32_at(self.bytes, p + 16),
            subj_len: u32_at(self.bytes, p + 20),
            poster_offset: u32_at(self.bytes, p + 24),
            poster_len: u32_at(self.bytes, p + 28),
            date_offset: u32_at(self.bytes, p + 32),
            date_len: u32_at(self.bytes, p + 36),
            nzb_timestamp: i64_at(self.bytes, p + 40),
            expected: ((presence & 1) != 0).then(|| i64_at(self.bytes, p + 48)),
            subject_file_index: ((presence & 2) != 0).then(|| i64_at(self.bytes, p + 56)),
            subject_file_total: ((presence & 4) != 0).then(|| i64_at(self.bytes, p + 64)),
        }
    }

    pub(crate) fn envelope_message_id(&self, slot: &EnvelopeSlot) -> &'a [u8] {
        self.blob_slice(slot.mid_offset, slot.mid_len)
    }

    pub(crate) fn envelope_subject(&self, slot: &EnvelopeSlot) -> &'a [u8] {
        self.blob_slice(slot.subj_offset, slot.subj_len)
    }

    pub(crate) fn envelope_poster(&self, slot: &EnvelopeSlot) -> &'a [u8] {
        self.blob_slice(slot.poster_offset, slot.poster_len)
    }

    pub(crate) fn envelope_posted_date(&self, slot: &EnvelopeSlot) -> &'a [u8] {
        self.blob_slice(slot.date_offset, slot.date_len)
    }

    pub(crate) fn to_envelope(&self, slot: &EnvelopeSlot) -> Envelope {
        Envelope {
            subject: self.envelope_subject(slot).to_vec(),
            poster: self.envelope_poster(slot).to_vec(),
            posted_date: self.envelope_posted_date(slot).to_vec(),
            nzb_timestamp: slot.nzb_timestamp,
            expected: slot.expected,
            subject_file_index: slot.subject_file_index,
            subject_file_total: slot.subject_file_total,
        }
    }

    pub(crate) fn release_envelope_range(&self, release_id: i64) -> Range<usize> {
        let n = self.envelope_count();
        let lo = partition_point(0, n, |i| self.envelope_at(i).release_id < release_id);
        let hi = partition_point(lo, n, |i| self.envelope_at(i).release_id <= release_id);
        lo..hi
    }

    pub(crate) fn find_envelope(&self, release_id: i64, message_id: &[u8]) -> Option<EnvelopeSlot> {
        let range = self.release_envelope_range(release_id);
        let mut lo = range.start;
        let mut hi = range.end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let slot = self.envelope_at(mid);
            let slot_mid = self.envelope_message_id(&slot);
            match slot_mid.cmp(message_id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(slot),
            }
        }
        None
    }
}

pub(crate) fn read_block_bytes(nxv: &File, entry: &ManifestEntry) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; entry.len as usize];
    nxv.read_exact_at(&mut buf, entry.offset)
        .with_context(|| format!("reading .nxv block at offset {} len {}", entry.offset, entry.len))?;
    Ok(buf)
}

pub(crate) fn read_block_indexes(nxv: &File, entry: &ManifestEntry) -> Result<(Vec<i64>, Vec<i64>)> {
    let mut hdr_and_offs = [0u8; BODY_START];
    nxv.read_exact_at(&mut hdr_and_offs, entry.offset)
        .with_context(|| format!("reading .nxv block header at offset {}", entry.offset))?;
    let header = ArticleBlockHeader::parse(&hdr_and_offs).context("invalid .nxv block header")?;
    let offsets =
        SectionOffsets::parse(&hdr_and_offs[HEADER_LEN..BODY_START]).context("invalid .nxv section offsets")?;
    let start = offsets.distinct_rels as usize;
    let end = offsets.primary_rows as usize;
    ensure!(start <= end && end <= header.total_len as usize, "corrupt .nxv index offsets");
    let mut slice = vec![0u8; end - start];
    if !slice.is_empty() {
        nxv.read_exact_at(&mut slice, entry.offset + start as u64)?;
    }
    let rel_n = header.rel_index_count as usize;
    let file_n = header.file_index_count as usize;
    let file_rel_off = offsets.distinct_files as usize - start;
    ensure!(rel_n * 8 <= file_rel_off && file_rel_off + file_n * 8 <= slice.len(), "corrupt .nxv index counts");
    let rels = (0..rel_n).map(|i| i64_at(&slice, i * 8)).collect();
    let files = (0..file_n).map(|i| i64_at(&slice, file_rel_off + i * 8)).collect();
    Ok((rels, files))
}

pub(crate) fn read_block_xid(nxv: &File, entry: &ManifestEntry) -> Result<String> {
    let mut hdr = [0u8; HEADER_LEN];
    nxv.read_exact_at(&mut hdr, entry.offset)?;
    let header = ArticleBlockHeader::parse(&hdr).context("invalid .nxv block header")?;
    let mut xid = vec![0u8; header.xid_len as usize];
    if !xid.is_empty() {
        nxv.read_exact_at(&mut xid, entry.offset + BODY_START as u64)?;
    }
    String::from_utf8(xid).context("non-UTF-8 xid in .nxv block")
}

/// Binary search helper over an integer index range `[lo, hi)`.
pub(crate) fn partition_point(mut lo: usize, mut hi: usize, mut pred: impl FnMut(usize) -> bool) -> usize {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if pred(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[inline]
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().expect("2 bytes"))
}

#[inline]
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}

#[inline]
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().expect("8 bytes"))
}

#[inline]
fn i64_at(b: &[u8], o: usize) -> i64 {
    i64::from_le_bytes(b[o..o + 8].try_into().expect("8 bytes"))
}

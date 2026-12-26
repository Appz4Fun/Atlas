//! What post-processing steps ask the local article store.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use anyhow::Result;

use super::Store;
use super::format::{self, BlockView};
use super::store::{BlockTarget, is_row_active};

/// One article of a file as a step reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StepSegment {
    pub message_id: Vec<u8>,
    pub part: Option<i64>,
    pub bytes: i64,
}

impl Store {
    /// The first `limit` articles of a file by part (unnumbered first) then
    /// message id, or with `last` the last `limit` of that order. Either way
    /// they come back ascending. `None` when their ids exceed `max_id_bytes`.
    pub(crate) fn file_ends(
        &self,
        file: i64,
        last: bool,
        limit: usize,
        max_id_bytes: i64,
    ) -> Result<Option<Vec<StepSegment>>> {
        if limit == 0 {
            return Ok(Some(Vec::new()));
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Some(Vec::new()));
        };
        let rewrites = self.has_rewrites();
        let mut raw_blocks = Vec::with_capacity(blocks.len());
        for target in blocks {
            raw_blocks.push((target.entry.op_id, format::read_block_bytes(&target.file.nxv_read, &target.entry)?));
        }

        if rewrites {
            let mut rows = Vec::new();
            for (op_id, raw) in &raw_blocks {
                let view = BlockView::parse(raw)?;
                for pos in view.file_order_range(file) {
                    let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                    if !is_row_active(&aborted, &retracted, slot.release_id, *op_id) {
                        continue;
                    }
                    let mid = self.effective_mid(slot.release_id, view.row_message_id(&slot)).into_owned();
                    rows.push((
                        slot.part,
                        slot.release_id,
                        StepSegment { message_id: mid, part: slot.part, bytes: slot.bytes },
                    ));
                }
            }
            rows.sort_by(|a, b| (a.0, a.1, &a.2.message_id).cmp(&(b.0, b.1, &b.2.message_id)));
            rows.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1 && a.2.message_id == b.2.message_id);
            if last {
                rows.reverse();
            }
            let mut out = Vec::new();
            let mut id_bytes = 0i64;
            for (_, _, seg) in rows.into_iter().take(limit) {
                id_bytes = id_bytes.saturating_add(seg.message_id.len() as i64);
                if id_bytes > max_id_bytes {
                    return Ok(None);
                }
                out.push(seg);
            }
            if last {
                out.reverse();
            }
            return Ok(Some(out));
        }

        let views: Vec<(u64, BlockView<'_>)> =
            raw_blocks.iter().map(|(op_id, raw)| Ok((*op_id, BlockView::parse(raw)?))).collect::<Result<Vec<_>>>()?;

        #[derive(Eq, PartialEq)]
        struct Cursor<'a> {
            part: Option<i64>,
            release_id: i64,
            mid: &'a [u8],
            bytes: i64,
            bidx: usize,
            pos: usize,
            start: usize,
            end: usize,
        }
        impl Ord for Cursor<'_> {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                (self.part, self.release_id, self.mid)
                    .cmp(&(other.part, other.release_id, other.mid))
                    .then_with(|| self.bidx.cmp(&other.bidx))
            }
        }
        impl PartialOrd for Cursor<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        let step_fwd = |bidx: usize, mut pos: usize, start: usize, end: usize| -> Option<Cursor<'_>> {
            let (op_id, view) = &views[bidx];
            while pos < end {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if is_row_active(&aborted, &retracted, slot.release_id, *op_id) {
                    return Some(Cursor {
                        part: slot.part,
                        release_id: slot.release_id,
                        mid: view.row_message_id(&slot),
                        bytes: slot.bytes,
                        bidx,
                        pos,
                        start,
                        end,
                    });
                }
                pos += 1;
            }
            None
        };

        let step_rev = |bidx: usize, mut pos_plus_1: usize, start: usize, end: usize| -> Option<Cursor<'_>> {
            let (op_id, view) = &views[bidx];
            while pos_plus_1 > start {
                pos_plus_1 -= 1;
                let slot = view.row_at(view.file_order_idx_at(pos_plus_1) as usize);
                if is_row_active(&aborted, &retracted, slot.release_id, *op_id) {
                    return Some(Cursor {
                        part: slot.part,
                        release_id: slot.release_id,
                        mid: view.row_message_id(&slot),
                        bytes: slot.bytes,
                        bidx,
                        pos: pos_plus_1,
                        start,
                        end,
                    });
                }
            }
            None
        };

        let mut out = Vec::new();
        let mut id_bytes = 0i64;
        if !last {
            let mut heap = BinaryHeap::new();
            for (bidx, (_op_id, view)) in views.iter().enumerate() {
                let range = view.file_order_range(file);
                if let Some(cur) = step_fwd(bidx, range.start, range.start, range.end) {
                    heap.push(Reverse(cur));
                }
            }
            while let Some(Reverse(cur)) = heap.pop() {
                id_bytes = id_bytes.saturating_add(cur.mid.len() as i64);
                if id_bytes > max_id_bytes {
                    return Ok(None);
                }
                out.push(StepSegment { message_id: cur.mid.to_vec(), part: cur.part, bytes: cur.bytes });
                if out.len() >= limit {
                    break;
                }
                if let Some(next) = step_fwd(cur.bidx, cur.pos + 1, cur.start, cur.end) {
                    heap.push(Reverse(next));
                }
            }
        } else {
            let mut heap = BinaryHeap::new();
            for (bidx, (_op_id, view)) in views.iter().enumerate() {
                let range = view.file_order_range(file);
                if let Some(cur) = step_rev(bidx, range.end, range.start, range.end) {
                    heap.push(cur);
                }
            }
            while let Some(cur) = heap.pop() {
                id_bytes = id_bytes.saturating_add(cur.mid.len() as i64);
                if id_bytes > max_id_bytes {
                    return Ok(None);
                }
                out.push(StepSegment { message_id: cur.mid.to_vec(), part: cur.part, bytes: cur.bytes });
                if out.len() >= limit {
                    break;
                }
                if let Some(next) = step_rev(cur.bidx, cur.pos, cur.start, cur.end) {
                    heap.push(next);
                }
            }
            out.reverse();
        }
        Ok(Some(out))
    }

    /// Up to `per_part` articles, lowest message ids first, for each of the
    /// named parts of a file, ordered by part then message id. `None` when
    /// their ids exceed `max_id_bytes`.
    pub(crate) fn file_part_copies(
        &self,
        file: i64,
        parts: &[i64],
        per_part: usize,
        max_id_bytes: i64,
    ) -> Result<Option<Vec<StepSegment>>> {
        let mut parts = parts.to_vec();
        parts.sort_unstable();
        parts.dedup();
        if parts.is_empty() || per_part == 0 {
            return Ok(Some(Vec::new()));
        }
        let wanted: HashSet<i64> = parts.iter().copied().collect();
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Some(Vec::new()));
        };
        let rewrites = self.has_rewrites();
        let mut matches: Vec<(i64, i64, Vec<u8>, i64)> = Vec::new();
        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                let Some(part) = slot.part else { continue };
                if !wanted.contains(&part) {
                    continue;
                }
                let mid = if rewrites {
                    self.effective_mid(slot.release_id, view.row_message_id(&slot)).into_owned()
                } else {
                    view.row_message_id(&slot).to_vec()
                };
                matches.push((part, slot.release_id, mid, slot.bytes));
            }
        }
        matches.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));

        let mut out = Vec::new();
        let mut id_bytes = 0i64;
        let mut current: Option<i64> = None;
        let mut taken = 0usize;
        for (part, _rel, mid, bytes) in matches {
            if current != Some(part) {
                current = Some(part);
                taken = 0;
            }
            if taken < per_part {
                id_bytes = id_bytes.saturating_add(mid.len() as i64);
                if id_bytes > max_id_bytes {
                    return Ok(None);
                }
                taken += 1;
                out.push(StepSegment { message_id: mid, part: Some(part), bytes });
            }
        }
        Ok(Some(out))
    }

    /// The message ids of up to `per_part` articles, lowest first, of each part
    /// `from..=to` of a file, ordered by part then message id.
    pub(crate) fn file_part_copies_capped(
        &self,
        file: i64,
        from: i64,
        to: i64,
        per_part: usize,
    ) -> Result<Vec<(i64, Vec<u8>)>> {
        if per_part == 0 || from > to {
            return Ok(Vec::new());
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Vec::new());
        };
        let rewrites = self.has_rewrites();
        let mut matches: Vec<(i64, i64, Vec<u8>)> = Vec::new();
        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                let Some(part) = slot.part else { continue };
                if part < from || part > to {
                    continue;
                }
                let mid = if rewrites {
                    self.effective_mid(slot.release_id, view.row_message_id(&slot)).into_owned()
                } else {
                    view.row_message_id(&slot).to_vec()
                };
                matches.push((part, slot.release_id, mid));
            }
        }
        matches.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));

        let mut out = Vec::new();
        let mut current: Option<i64> = None;
        let mut taken = 0usize;
        for (part, _rel, mid) in matches {
            if current != Some(part) {
                current = Some(part);
                taken = 0;
            }
            if taken < per_part {
                taken += 1;
                out.push((part, mid));
            }
        }
        Ok(out)
    }

    /// The summed `bytes` of each file's articles, 0 for a file with none, in
    /// the order the files were named.
    pub(crate) fn files_bytes(&self, files: &[i64]) -> Result<Vec<i64>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(files)?;
        let mut by_block: HashMap<(format::SegmentKey, u32), (&BlockTarget, Vec<i64>)> = HashMap::new();
        for &f in files {
            if let Some(list) = targets.get(&f) {
                for t in list {
                    by_block.entry((t.file.key, t.entry.seq)).or_insert_with(|| (t, Vec::new())).1.push(f);
                }
            }
        }
        let mut sums: HashMap<i64, i64> = HashMap::new();
        for (_coord, (target, mut block_files)) in by_block {
            block_files.sort_unstable();
            block_files.dedup();
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for f in block_files {
                let mut add_sum = 0i64;
                for pos in view.file_order_range(f) {
                    let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                    if is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                        add_sum = add_sum.saturating_add(slot.bytes);
                    }
                }
                let entry = sums.entry(f).or_insert(0);
                *entry = entry.saturating_add(add_sum);
            }
        }
        Ok(files.iter().map(|f| sums.get(f).copied().unwrap_or(0)).collect())
    }

    /// The first non-empty message id of a release's file by part (unnumbered
    /// first) then message id: its length, and the id itself unless it is
    /// longer than `max_len`.
    pub(crate) fn first_message_id(
        &self,
        file: i64,
        release: i64,
        max_len: usize,
    ) -> Result<Option<(usize, Option<Vec<u8>>)>> {
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(None);
        };
        let rewrites = self.has_rewrites();
        let mut best: Option<(Option<i64>, Vec<u8>)> = None;

        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if slot.release_id != release
                    || !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id)
                {
                    continue;
                }
                let mid = if rewrites {
                    self.effective_mid(release, view.row_message_id(&slot)).into_owned()
                } else {
                    view.row_message_id(&slot).to_vec()
                };
                if mid.is_empty() {
                    continue;
                }
                let better = match &best {
                    None => true,
                    Some((bp, bm)) => (slot.part, mid.as_slice()) < (*bp, bm.as_slice()),
                };
                if better {
                    best = Some((slot.part, mid));
                }
                if !rewrites {
                    // FileOrderIndex is already sorted by (part, release_id, message_id) for this file.
                    break;
                }
            }
        }

        Ok(best.map(|(_, mid)| {
            let len = mid.len();
            (len, (len <= max_len).then_some(mid))
        }))
    }

    /// The distinct part numbers `0..=max_part` a file has above `after`,
    /// ascending: what PostgreSQL's `file_parts` held for the file.
    pub(crate) fn file_parts_page(
        &self,
        file: i64,
        after: Option<i64>,
        max_part: i64,
        limit: usize,
    ) -> Result<Vec<i64>> {
        if limit == 0 || max_part < 0 {
            return Ok(Vec::new());
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Vec::new());
        };
        let mut parts = Vec::new();
        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                if let Some(p) = slot.part
                    && (0..=max_part).contains(&p)
                    && after.is_none_or(|a| p > a)
                {
                    parts.push(p);
                }
            }
        }
        parts.sort_unstable();
        parts.dedup();
        parts.truncate(limit);
        Ok(parts)
    }
}

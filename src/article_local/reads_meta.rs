//! What the web metadata pages ask the local article store.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use anyhow::Result;

use super::format::{self, BlockView};
use super::store::is_row_active;
use super::{Segment, Store};

impl Store {
    /// How many articles a release has, counting no further than `cap`.
    pub(crate) fn release_count(&self, release: i64, cap: i64) -> Result<i64> {
        if cap <= 0 {
            return Ok(0);
        }
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(0);
        };
        let mut total = 0i64;
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            let r = view.release_row_range(release);
            total = total.saturating_add((r.end - r.start) as i64);
            if total >= cap {
                return Ok(cap);
            }
        }
        Ok(total)
    }

    /// The length of the message id `file_edge` would return, so the caller can admit it first.
    pub(crate) fn file_edge_len(&self, release: i64, file: i64, last: bool) -> Result<Option<i64>> {
        Ok(self.file_edge(release, file, last)?.map(|seg| seg.message_id.len() as i64))
    }

    /// The first or last article of a release's file, ordered by `coalesce(part, 0), message_id`
    /// (`desc` when `last == true`).
    pub(crate) fn file_edge(&self, release: i64, file: i64, last: bool) -> Result<Option<Segment>> {
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(None);
        };
        let rewrites = self.has_rewrites();
        let mut best: Option<Segment> = None;

        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            let range = view.file_order_range(file);
            for pos in range {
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
                let key = (slot.part.unwrap_or(0), mid.as_slice());
                let better = match &best {
                    None => true,
                    Some(cur) => {
                        let cur_key = (cur.part.unwrap_or(0), cur.message_id.as_slice());
                        if last { key > cur_key } else { key < cur_key }
                    }
                };
                if better {
                    best = Some(Segment {
                        release_id: slot.release_id,
                        file_id: slot.file_id,
                        message_id: mid,
                        part: slot.part,
                        bytes: slot.bytes,
                    });
                }
            }
        }
        Ok(best)
    }

    /// For each inclusive part range, how many distinct part numbers the file has in it.
    pub(crate) fn file_range_counts(&self, file: i64, ranges: &[(i64, i64)]) -> Result<Vec<i64>> {
        if ranges.is_empty() {
            return Ok(Vec::new());
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(vec![0; ranges.len()]);
        };
        let mut parts: Vec<i64> = Vec::new();
        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                if let Some(p) = slot.part {
                    parts.push(p);
                }
            }
        }
        parts.sort_unstable();
        parts.dedup();

        let mut counts = Vec::with_capacity(ranges.len());
        for (at, &(lo, hi)) in ranges.iter().enumerate() {
            let count = match at.checked_sub(1).filter(|&before| ranges[before] == (lo, hi)) {
                Some(before) => counts[before],
                None => {
                    if lo > hi {
                        0
                    } else {
                        let start = parts.partition_point(|&p| p < lo);
                        let end = parts.partition_point(|&p| p <= hi);
                        (end - start) as i64
                    }
                }
            };
            counts.push(count);
        }
        Ok(counts)
    }

    /// The smallest and largest article of a file and how many of its part
    /// numbers (unnumbered counted as 0) came more than once. `None` for a file
    /// without articles.
    pub(crate) fn file_numbers(&self, file: i64) -> Result<Option<(Option<i64>, Option<i64>, i64)>> {
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(None);
        };
        let mut count = 0usize;
        let mut min_bytes = i64::MAX;
        let mut max_bytes = i64::MIN;
        let mut part_counts: HashMap<i64, usize> = HashMap::new();

        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                count += 1;
                min_bytes = min_bytes.min(slot.bytes);
                max_bytes = max_bytes.max(slot.bytes);
                *part_counts.entry(slot.part.unwrap_or(0)).or_insert(0) += 1;
            }
        }
        if count == 0 {
            return Ok(None);
        }
        let dups = part_counts.values().filter(|&&c| c > 1).count() as i64;
        Ok(Some((Some(min_bytes), Some(max_bytes), dups)))
    }

    /// A release's message ids in order, resuming behind `after`. A page ends
    /// after `rows` ids or once it holds `bytes` of them, whichever comes first.
    pub(crate) fn release_ids(
        &self,
        release: i64,
        after: Option<&[u8]>,
        rows: usize,
        bytes: usize,
    ) -> Result<Vec<Vec<u8>>> {
        if rows == 0 {
            return Ok(Vec::new());
        }
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(Vec::new());
        };
        let rewrites = self.has_rewrites();
        let mut raw_blocks = Vec::new();
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            raw_blocks.push(format::read_block_bytes(&target.file.nxv_read, &target.entry)?);
        }
        if raw_blocks.is_empty() {
            return Ok(Vec::new());
        }

        if rewrites {
            let mut all = Vec::new();
            for raw in &raw_blocks {
                let view = BlockView::parse(raw)?;
                for i in view.release_row_range(release) {
                    let slot = view.row_at(i);
                    let mid = self.effective_mid(release, view.row_message_id(&slot)).into_owned();
                    if after.is_none_or(|a| mid.as_slice() > a) {
                        all.push(mid);
                    }
                }
            }
            all.sort();
            all.dedup();
            let mut ids = Vec::new();
            let mut held = 0usize;
            for id in all {
                held = held.saturating_add(id.len());
                ids.push(id);
                if ids.len() >= rows || held >= bytes {
                    break;
                }
            }
            return Ok(ids);
        }

        let views: Vec<BlockView<'_>> = raw_blocks.iter().map(|b| BlockView::parse(b)).collect::<Result<Vec<_>>>()?;

        #[derive(Eq, PartialEq)]
        struct Cursor<'a> {
            mid: &'a [u8],
            bidx: usize,
            ridx: usize,
            end: usize,
        }
        impl Ord for Cursor<'_> {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.mid.cmp(other.mid).then_with(|| self.bidx.cmp(&other.bidx))
            }
        }
        impl PartialOrd for Cursor<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        let mut heap = BinaryHeap::new();
        for (bidx, view) in views.iter().enumerate() {
            let range = view.release_row_range(release);
            let start = match after {
                Some(a) => format::partition_point(range.start, range.end, |i| {
                    let slot = view.row_at(i);
                    view.row_message_id(&slot) <= a
                }),
                None => range.start,
            };
            if start < range.end {
                let slot = view.row_at(start);
                heap.push(Reverse(Cursor { mid: view.row_message_id(&slot), bidx, ridx: start, end: range.end }));
            }
        }

        let mut ids: Vec<Vec<u8>> = Vec::new();
        let mut held = 0usize;
        while let Some(Reverse(cur)) = heap.pop() {
            if ids.last().map(Vec::as_slice) != Some(cur.mid) {
                held = held.saturating_add(cur.mid.len());
                ids.push(cur.mid.to_vec());
                if ids.len() >= rows || held >= bytes {
                    break;
                }
            }
            let next = cur.ridx + 1;
            if next < cur.end {
                let view = &views[cur.bidx];
                let slot = view.row_at(next);
                heap.push(Reverse(Cursor {
                    mid: view.row_message_id(&slot),
                    bidx: cur.bidx,
                    ridx: next,
                    end: cur.end,
                }));
            }
        }
        Ok(ids)
    }

    /// The numbered articles `lo..=hi` of a release's file by part, then message
    /// id. `after` is the part and message id to resume behind; without a
    /// message id it resumes at the next part.
    pub(crate) fn file_part_ids(
        &self,
        release: i64,
        file: i64,
        lo: i64,
        hi: i64,
        after: Option<(i64, Option<&[u8]>)>,
        limit: usize,
    ) -> Result<Vec<(i64, Vec<u8>)>> {
        if limit == 0 || lo > hi {
            return Ok(Vec::new());
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Vec::new());
        };
        let rewrites = self.has_rewrites();

        let mut out: Vec<(i64, Vec<u8>)> = Vec::new();
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            let range = view.file_order_range(file);
            for pos in range {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if slot.release_id != release
                    || !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id)
                {
                    continue;
                }
                let Some(part) = slot.part else { continue };
                if part < lo || part > hi {
                    continue;
                }
                let mid = if rewrites {
                    self.effective_mid(release, view.row_message_id(&slot)).into_owned()
                } else {
                    view.row_message_id(&slot).to_vec()
                };
                let ok = match after {
                    None => true,
                    Some((ap, None)) => part > ap,
                    Some((ap, Some(aid))) => part > ap || (part == ap && mid.as_slice() > aid),
                };
                if ok {
                    out.push((part, mid));
                }
            }
        }
        out.sort();
        out.dedup();
        out.truncate(limit);
        Ok(out)
    }
}

//! What NZB building and file lists ask the local article store.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use anyhow::Result;

use super::format::{self, BlockView};
use super::store::is_row_active;
use super::{Segment, Store};

/// What a nameless article's envelope holds, without its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EnvelopeExtent {
    pub expected: Option<i64>,
    pub subject_bytes: i64,
    pub poster_bytes: i64,
    pub nzb_timestamp: i64,
}

impl Store {
    /// Whether a release has any article.
    pub(crate) fn nzb_release_has_articles(&self, release: i64) -> Result<bool> {
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(false);
        };
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            let r = view.release_row_range(release);
            if r.start < r.end {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How many articles of a release one file holds.
    pub(crate) fn nzb_file_articles(&self, release: i64, file: i64) -> Result<i64> {
        Ok(self.nzb_file_totals(release, file)?.0)
    }

    /// How many articles of a release one file holds, and the bytes they add up to.
    pub(crate) fn nzb_file_totals(&self, release: i64, file: i64) -> Result<(i64, i64)> {
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok((0, 0));
        };
        let mut count = 0i64;
        let mut bytes_sum = 0i64;
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if slot.release_id == release
                    && is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id)
                {
                    count += 1;
                    bytes_sum = bytes_sum.saturating_add(slot.bytes);
                }
            }
        }
        Ok((count, bytes_sum))
    }

    /// A file's articles in NZB order: unnumbered parts first, then part, then
    /// message id. `after` resumes behind the last row of the page before. A
    /// page ends at `limit` rows or once its message ids pass `max_bytes`, so
    /// the end of the file is an empty page, not a short one.
    pub(crate) fn nzb_page(
        &self,
        release: i64,
        file: i64,
        after: Option<(Option<i64>, &[u8])>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<Segment>> {
        let limit = limit.max(1);
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Vec::new());
        };
        let rewrites = self.has_rewrites();

        let mut raw_blocks = Vec::new();
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            raw_blocks.push((target.entry.op_id, format::read_block_bytes(&target.file.nxv_read, &target.entry)?));
        }
        if raw_blocks.is_empty() {
            return Ok(Vec::new());
        }

        if rewrites {
            let mut rows = Vec::new();
            for (op_id, raw) in &raw_blocks {
                let view = BlockView::parse(raw)?;
                for pos in view.file_order_range(file) {
                    let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                    if slot.release_id != release || !is_row_active(&aborted, &retracted, slot.release_id, *op_id) {
                        continue;
                    }
                    let mid = self.effective_mid(release, view.row_message_id(&slot)).into_owned();
                    let ok = match after {
                        None => true,
                        Some((ap, aid)) => (slot.part, mid.as_slice()) > (ap, aid),
                    };
                    if ok {
                        rows.push(Segment {
                            release_id: slot.release_id,
                            file_id: slot.file_id,
                            message_id: mid,
                            part: slot.part,
                            bytes: slot.bytes,
                        });
                    }
                }
            }
            rows.sort_by(|a, b| (a.part, &a.message_id).cmp(&(b.part, &b.message_id)));
            rows.dedup_by(|a, b| a.part == b.part && a.message_id == b.message_id);
            let mut out = Vec::new();
            let mut held = 0usize;
            for row in rows {
                held += row.message_id.len();
                out.push(row);
                if out.len() >= limit || held > max_bytes {
                    break;
                }
            }
            return Ok(out);
        }

        let views: Vec<(u64, BlockView<'_>)> =
            raw_blocks.iter().map(|(op_id, raw)| Ok((*op_id, BlockView::parse(raw)?))).collect::<Result<Vec<_>>>()?;

        #[derive(Eq, PartialEq)]
        struct Cursor<'a> {
            part: Option<i64>,
            mid: &'a [u8],
            bytes: i64,
            bidx: usize,
            pos: usize,
            end: usize,
        }
        impl Ord for Cursor<'_> {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                (self.part, self.mid).cmp(&(other.part, other.mid)).then_with(|| self.bidx.cmp(&other.bidx))
            }
        }
        impl PartialOrd for Cursor<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        let next_matching = |bidx: usize, start: usize, end: usize| -> Option<Cursor<'_>> {
            let (op_id, view) = &views[bidx];
            let mut pos = start;
            while pos < end {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if slot.release_id == release && is_row_active(&aborted, &retracted, slot.release_id, *op_id) {
                    let mid = view.row_message_id(&slot);
                    if after.is_none_or(|(ap, aid)| (slot.part, mid) > (ap, aid)) {
                        return Some(Cursor { part: slot.part, mid, bytes: slot.bytes, bidx, pos, end });
                    }
                }
                pos += 1;
            }
            None
        };

        let mut heap = BinaryHeap::new();
        for (bidx, (_op_id, view)) in views.iter().enumerate() {
            let range = view.file_order_range(file);
            let start = match after {
                Some((ap, aid)) => format::partition_point(range.start, range.end, |pos| {
                    let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                    (slot.part, slot.release_id, view.row_message_id(&slot)) <= (ap, release, aid)
                }),
                None => range.start,
            };
            if let Some(cur) = next_matching(bidx, start, range.end) {
                heap.push(Reverse(cur));
            }
        }

        let mut out: Vec<Segment> = Vec::new();
        let mut held = 0usize;
        let mut last_key: Option<(Option<i64>, Vec<u8>)> = None;
        while let Some(Reverse(cur)) = heap.pop() {
            let is_dup = last_key.as_ref().is_some_and(|(p, m)| *p == cur.part && m.as_slice() == cur.mid);
            if !is_dup {
                last_key = Some((cur.part, cur.mid.to_vec()));
                held += cur.mid.len();
                out.push(Segment {
                    release_id: release,
                    file_id: file,
                    message_id: cur.mid.to_vec(),
                    part: cur.part,
                    bytes: cur.bytes,
                });
                if out.len() >= limit || held > max_bytes {
                    break;
                }
            }
            if let Some(next) = next_matching(cur.bidx, cur.pos + 1, cur.end) {
                heap.push(Reverse(next));
            }
        }
        Ok(out)
    }

    /// The sizes of the envelope kept for a nameless article, if one was kept.
    pub(crate) fn nzb_envelope_extent(&self, release: i64, message_id: &[u8]) -> Result<Option<EnvelopeExtent>> {
        let Some(env) = self.envelope(release, message_id)? else {
            return Ok(None);
        };
        Ok(Some(EnvelopeExtent {
            expected: env.expected,
            subject_bytes: env.subject.len() as i64,
            poster_bytes: env.poster.len() as i64,
            nzb_timestamp: env.nzb_timestamp,
        }))
    }

    /// `count` bytes of an envelope's subject (or else its poster) from byte `at`; None when the envelope is gone.
    pub(crate) fn nzb_envelope_range(
        &self,
        release: i64,
        message_id: &[u8],
        subject: bool,
        at: i64,
        count: i64,
    ) -> Result<Option<Vec<u8>>> {
        let Some(env) = self.envelope(release, message_id)? else {
            return Ok(None);
        };
        let blob = if subject { &env.subject } else { &env.poster };
        if count <= 0 || at >= blob.len() as i64 {
            return Ok(Some(Vec::new()));
        }
        let start = at.max(0) as usize;
        let end = start.saturating_add(count as usize).min(blob.len());
        Ok(Some(blob[start..end].to_vec()))
    }

    /// Give an article another message id, as a test's fixture SQL did in PostgreSQL.
    #[cfg(test)]
    pub(crate) fn test_rewrite_message_id(&self, release: i64, from: &[u8], to: &[u8]) -> Result<usize> {
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(0);
        };

        let mut rewrites = self.test_overlay.rewritten_mids.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut matched = 0usize;

        // First check if an already-rewritten entry currently maps to `from`.
        let mut existing_phys: Option<Vec<u8>> = None;
        for ((r, phys), cur) in rewrites.iter() {
            if *r == release && cur.as_slice() == from {
                existing_phys = Some(phys.clone());
                break;
            }
        }
        if let Some(phys) = existing_phys {
            if to == phys.as_slice() {
                rewrites.remove(&(release, phys));
            } else {
                rewrites.insert((release, phys), to.to_vec());
            }
            return Ok(1);
        }

        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            if let Some(slot) = view.find_row(release, from) {
                let phys = view.row_message_id(&slot).to_vec();
                if !rewrites.contains_key(&(release, phys.clone())) {
                    if from != to {
                        rewrites.insert((release, phys), to.to_vec());
                    }
                    matched += 1;
                    break;
                }
            }
        }
        Ok(matched)
    }

    /// Drop one article's envelope and leave the article.
    #[cfg(test)]
    pub(crate) fn test_forget_envelope(&self, release: i64, message_id: &[u8]) -> Result<usize> {
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(0);
        };
        let rewrites = self.test_overlay.rewritten_mids.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut forgotten =
            self.test_overlay.forgotten_envelopes.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) || target.entry.envelope_count == 0 {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for i in view.release_envelope_range(release) {
                let slot = view.envelope_at(i);
                let phys = view.envelope_message_id(&slot).to_vec();
                if forgotten.contains(&(release, phys.clone())) {
                    continue;
                }
                let eff = rewrites.get(&(release, phys.clone())).map_or(phys.as_slice(), Vec::as_slice);
                if eff == message_id {
                    forgotten.insert((release, phys));
                    return Ok(1);
                }
            }
        }
        Ok(0)
    }

    #[cfg(test)]
    pub(crate) fn test_envelope_count(&self) -> Result<i64> {
        let (blocks, aborted, retracted) = self.snapshot_all_blocks()?;
        let forgotten = self.test_overlay.forgotten_envelopes.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut count = 0i64;
        for (target, _releases) in blocks {
            if target.entry.envelope_count == 0 || aborted.contains(&target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for i in 0..view.envelope_count() {
                let slot = view.envelope_at(i);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                let phys = view.envelope_message_id(&slot).to_vec();
                if !forgotten.contains(&(slot.release_id, phys)) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NewRow, Store};

    #[test]
    fn nzb_pages_walk_a_file_unnumbered_parts_first_whatever_the_page_size() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_writer(dir.path(), "test").unwrap();
        let long = vec![b'm'; 300];
        let rows: Vec<(i64, i64, &[u8], Option<i64>)> = vec![
            (1, 7, b"<z>", None),
            (1, 7, b"<a>", None),
            (1, 7, b"<b>", Some(2)),
            (1, 7, b"<a2>", Some(2)),
            (1, 7, b"<c>", Some(1)),
            (1, 7, &long, Some(2)),
            (1, 7, b"<d>", Some(0)),
            (1, 7, b"<e>", Some(300_000)),
            (1, 8, b"<other-file>", Some(1)),
            (2, 9, b"<other-release>", None),
        ];
        let new: Vec<_> = rows
            .iter()
            .map(|&(release_id, file_id, message_id, part)| NewRow {
                release_id,
                file_id,
                message_id,
                part,
                bytes: 10,
                envelope: None,
            })
            .collect();
        store.add("1", &new, 250_000).unwrap();
        let mut expected: Vec<_> =
            rows.iter().filter(|row| row.1 == 7).map(|&(_, _, id, part)| (part, id.to_vec())).collect();
        // None sorts before Some: PostgreSQL's `part nulls first, message_id`.
        expected.sort();
        for (limit, max_bytes) in
            [(1, usize::MAX), (2, usize::MAX), (3, usize::MAX), (100, usize::MAX), (100, 5), (100, 0)]
        {
            let mut walked = Vec::new();
            let mut after: Option<(Option<i64>, Vec<u8>)> = None;
            loop {
                let page = store
                    .nzb_page(1, 7, after.as_ref().map(|(part, id)| (*part, id.as_slice())), limit, max_bytes)
                    .unwrap();
                assert!(page.len() <= limit);
                let Some(last) = page.last() else { break };
                after = Some((last.part, last.message_id.clone()));
                walked.extend(page.into_iter().map(|row| (row.part, row.message_id)));
            }
            assert_eq!(walked, expected, "limit {limit}, bytes {max_bytes}");
        }
        assert!(store.nzb_page(1, 8, Some((Some(1), b"<other-file>")), 10, usize::MAX).unwrap().is_empty());
        assert_eq!(store.nzb_file_articles(1, 7).unwrap(), 8);
        assert_eq!(store.nzb_file_totals(1, 7).unwrap(), (8, 80));
        assert_eq!(store.nzb_file_totals(1, 99).unwrap(), (0, 0));
        assert!(store.nzb_release_has_articles(2).unwrap() && !store.nzb_release_has_articles(3).unwrap());
    }
}

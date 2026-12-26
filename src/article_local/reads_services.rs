//! What the inferred, repair and Spotnet services ask the local article store.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use anyhow::Result;

use super::Store;
use super::format::{self, BlockView};
use super::store::is_row_active;

/// One article of a file as the inferred-parts proof reads it. A message id
/// longer than `longest` stays in the store and only its length comes back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProofRow {
    pub release_id: i64,
    pub part: Option<i64>,
    pub message_id: Option<Vec<u8>>,
    pub message_id_len: i64,
}

impl Store {
    /// A file's articles in the order of the `(file_id, part)` index:
    /// unnumbered parts first, then by part, release and message id. `after`
    /// is the `(part, release_id, message_id)` of the last row of the page
    /// before, so each page seeks cleanly.
    pub(crate) fn proof_page(
        &self,
        file: i64,
        longest: i64,
        after: Option<(Option<i64>, i64, &[u8])>,
        limit: usize,
    ) -> Result<Vec<ProofRow>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(Vec::new());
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
                    let ok = match after {
                        None => true,
                        Some((ap, ar, aid)) => (slot.part, slot.release_id, mid.as_slice()) > (ap, ar, aid),
                    };
                    if ok {
                        let len = mid.len() as i64;
                        rows.push((
                            (slot.part, slot.release_id, mid.clone()),
                            ProofRow {
                                release_id: slot.release_id,
                                part: slot.part,
                                message_id: (len <= longest).then_some(mid),
                                message_id_len: len,
                            },
                        ));
                    }
                }
            }
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            rows.dedup_by(|a, b| a.0 == b.0);
            rows.truncate(limit);
            return Ok(rows.into_iter().map(|(_, r)| r).collect());
        }

        let views: Vec<(u64, BlockView<'_>)> =
            raw_blocks.iter().map(|(op_id, raw)| Ok((*op_id, BlockView::parse(raw)?))).collect::<Result<Vec<_>>>()?;

        #[derive(Eq, PartialEq)]
        struct Cursor<'a> {
            part: Option<i64>,
            release_id: i64,
            mid: &'a [u8],
            bidx: usize,
            pos: usize,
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

        let next_matching = |bidx: usize, start: usize, end: usize| -> Option<Cursor<'_>> {
            let (op_id, view) = &views[bidx];
            let mut pos = start;
            while pos < end {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if is_row_active(&aborted, &retracted, slot.release_id, *op_id) {
                    let mid = view.row_message_id(&slot);
                    if after.is_none_or(|(ap, ar, aid)| (slot.part, slot.release_id, mid) > (ap, ar, aid)) {
                        return Some(Cursor { part: slot.part, release_id: slot.release_id, mid, bidx, pos, end });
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
                Some((ap, ar, aid)) => format::partition_point(range.start, range.end, |pos| {
                    let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                    (slot.part, slot.release_id, view.row_message_id(&slot)) <= (ap, ar, aid)
                }),
                None => range.start,
            };
            if let Some(cur) = next_matching(bidx, start, range.end) {
                heap.push(Reverse(cur));
            }
        }

        let mut out = Vec::new();
        let mut last_key: Option<(Option<i64>, i64, Vec<u8>)> = None;
        while let Some(Reverse(cur)) = heap.pop() {
            let is_dup = last_key
                .as_ref()
                .is_some_and(|(p, r, m)| *p == cur.part && *r == cur.release_id && m.as_slice() == cur.mid);
            if !is_dup {
                last_key = Some((cur.part, cur.release_id, cur.mid.to_vec()));
                let len = cur.mid.len() as i64;
                out.push(ProofRow {
                    release_id: cur.release_id,
                    part: cur.part,
                    message_id: (len <= longest).then(|| cur.mid.to_vec()),
                    message_id_len: len,
                });
                if out.len() >= limit {
                    break;
                }
            }
            if let Some(next) = next_matching(cur.bidx, cur.pos + 1, cur.end) {
                heap.push(Reverse(next));
            }
        }
        Ok(out)
    }

    /// The article size a file has most often, the larger of two equally
    /// common ones. `except` leaves out the articles of that one part number.
    pub(crate) fn common_bytes(&self, file: i64, except: Option<i64>) -> Result<Option<i64>> {
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(None);
        };
        let mut counts: HashMap<i64, usize> = HashMap::new();
        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                if except.is_some_and(|p| slot.part == Some(p)) {
                    continue;
                }
                *counts.entry(slot.bytes).or_insert(0) += 1;
            }
        }
        Ok(counts.into_iter().max_by_key(|&(bytes, count)| (count, bytes)).map(|(bytes, _)| bytes))
    }

    /// The highest and the lowest part number a file has within `0..=max_part`,
    /// the range `file_parts` kept.
    pub(crate) fn file_part_bounds(&self, file: i64, max_part: i64) -> Result<(Option<i64>, Option<i64>)> {
        if max_part < 0 {
            return Ok((None, None));
        }
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok((None, None));
        };
        let mut max_p: Option<i64> = None;
        let mut min_p: Option<i64> = None;
        for target in blocks {
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for pos in view.file_order_range(file) {
                let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    continue;
                }
                if let Some(p) = slot.part.filter(|&p| (0..=max_part).contains(&p)) {
                    max_p = Some(max_p.map_or(p, |cur| cur.max(p)));
                    min_p = Some(min_p.map_or(p, |cur| cur.min(p)));
                }
            }
        }
        Ok((max_p, min_p))
    }

    /// The distinct part numbers a file has above `after` and within
    /// `0..=max_part`, ascending: a page of what `file_parts` kept.
    pub(crate) fn file_parts_within(&self, file: i64, after: i64, max_part: i64, limit: usize) -> Result<Vec<i64>> {
        if limit == 0 || max_part < 0 || after >= max_part {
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
                if let Some(p) = slot.part.filter(|&p| p > after && (0..=max_part).contains(&p)) {
                    parts.push(p);
                }
            }
        }
        parts.sort_unstable();
        parts.dedup();
        parts.truncate(limit);
        Ok(parts)
    }

    /// The bytes of every article one file of a release has; 0 when it has none.
    pub(crate) fn file_bytes(&self, release: i64, file: i64) -> Result<i64> {
        let (targets, aborted, retracted) = self.snapshot_file_targets(&[file])?;
        let Some(blocks) = targets.get(&file) else {
            return Ok(0);
        };
        let mut sum = 0i64;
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
                    sum = sum.saturating_add(slot.bytes);
                }
            }
        }
        Ok(sum)
    }

    /// For each message id, the file of `release` that has that article.
    pub(crate) fn files_of(&self, release: i64, message_ids: &[Vec<u8>]) -> Result<Vec<Option<i64>>> {
        if message_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(vec![None; message_ids.len()]);
        };
        let mut answers = vec![None; message_ids.len()];
        let rewrites = self.has_rewrites();
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for (idx, id) in message_ids.iter().enumerate() {
                if answers[idx].is_some() {
                    continue;
                }
                if rewrites {
                    for i in view.release_row_range(release) {
                        let slot = view.row_at(i);
                        if self.effective_mid(release, view.row_message_id(&slot)).as_ref() == id.as_slice() {
                            answers[idx] = Some(slot.file_id);
                            break;
                        }
                    }
                } else if let Some(slot) = view.find_row(release, id) {
                    answers[idx] = Some(slot.file_id);
                }
            }
        }
        Ok(answers)
    }

    /// Whether the store holds no article and no envelope at all.
    pub(crate) fn holds_nothing(&self) -> Result<bool> {
        let (blocks, aborted, retracted) = self.snapshot_all_blocks()?;
        for target in blocks {
            if aborted.contains(&target.entry.op_id)
                || (target.entry.row_count == 0 && target.entry.envelope_count == 0)
            {
                continue;
            }
            let maybe_retracted = !retracted.is_empty()
                && retracted.iter().any(|(&r, &max_op)| {
                    r >= target.entry.min_release_id && r <= target.entry.max_release_id && target.entry.op_id <= max_op
                });
            if !maybe_retracted {
                return Ok(false);
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for i in 0..view.row_count() {
                let slot = view.row_at(i);
                if is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    return Ok(false);
                }
            }
            for i in 0..view.envelope_count() {
                let slot = view.envelope_at(i);
                if is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id)
                    && !self.is_envelope_forgotten(slot.release_id, view.envelope_message_id(&slot))
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// How many articles the store holds.
    pub(crate) fn segment_count(&self) -> Result<i64> {
        let (blocks, aborted, retracted) = self.snapshot_all_blocks()?;
        let mut count = 0i64;
        for target in blocks {
            if aborted.contains(&target.entry.op_id) {
                continue;
            }
            let maybe_retracted = !retracted.is_empty()
                && retracted.iter().any(|(&r, &max_op)| {
                    r >= target.entry.min_release_id && r <= target.entry.max_release_id && target.entry.op_id <= max_op
                });
            if !maybe_retracted {
                count = count.saturating_add(i64::from(target.entry.row_count));
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for i in 0..view.row_count() {
                let slot = view.row_at(i);
                if is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }
}

/// One article and the file it belongs to, as a test's assertions read it.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TestArticle {
    pub release_id: i64,
    pub file_id: i64,
    pub message_id: Vec<u8>,
    pub part: Option<i64>,
    pub filename: Vec<u8>,
}

#[cfg(test)]
impl Store {
    /// Every article of the catalogue `client` reads, by release and message
    /// id, from the local store when the schema has one and from PostgreSQL
    /// otherwise: what a fixture's `select .. from segments` asked.
    pub(crate) fn articles_for_test(client: &mut impl postgres::GenericClient) -> Vec<TestArticle> {
        let names: HashMap<i64, Vec<u8>> = client
            .query("select id, original_filename from files", &[])
            .unwrap()
            .into_iter()
            .map(|row| (row.get(0), row.get::<_, Option<Vec<u8>>>(1).unwrap_or_default()))
            .collect();
        let rows: Vec<(i64, i64, Vec<u8>, Option<i64>)> = match super::of(client).unwrap() {
            Some(store) => {
                let (blocks, aborted, retracted) = store.snapshot_all_blocks().unwrap();
                let mut rows = Vec::new();
                for target in blocks {
                    if aborted.contains(&target.entry.op_id) {
                        continue;
                    }
                    let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry).unwrap();
                    let view = BlockView::parse(&bytes).unwrap();
                    for i in 0..view.row_count() {
                        let slot = view.row_at(i);
                        if !is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                            continue;
                        }
                        let mid = store.effective_mid(slot.release_id, view.row_message_id(&slot)).into_owned();
                        rows.push((slot.release_id, slot.file_id, mid, slot.part));
                    }
                }
                rows.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
                rows
            }
            None => client
                .query(
                    "select release_id, file_id, message_id, part from segments order by release_id, message_id",
                    &[],
                )
                .unwrap()
                .into_iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect(),
        };
        rows.into_iter()
            .map(|(release_id, file_id, message_id, part)| TestArticle {
                release_id,
                file_id,
                message_id,
                part,
                filename: names.get(&file_id).cloned().unwrap_or_default(),
            })
            .collect()
    }

    /// How many `(file, part)` pairs `file_parts` would hold for that catalogue.
    pub(crate) fn file_parts_for_test(client: &mut impl postgres::GenericClient) -> i64 {
        let parts: std::collections::BTreeSet<(i64, i64)> = Self::articles_for_test(client)
            .into_iter()
            .filter_map(|a| {
                a.part.filter(|part| (0..=crate::parser::MAX_PARTS).contains(part)).map(|part| (a.file_id, part))
            })
            .collect();
        parts.len() as i64
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NewRow, Store};

    fn row<'a>(release: i64, file: i64, id: &'a [u8], part: Option<i64>, bytes: i64) -> NewRow<'a> {
        NewRow { release_id: release, file_id: file, message_id: id, part, bytes, envelope: None }
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_writer(dir.path(), "test").unwrap();
        (dir, store)
    }

    #[test]
    fn a_proof_walk_meets_every_article_of_the_file_once_and_keeps_long_ids_back() {
        let (_dir, store) = store();
        let long = vec![b'x'; 40];
        let ids: Vec<Vec<u8>> = (0..40).map(|n| format!("<{n:02}>").into_bytes()).collect();
        let mut rows =
            vec![row(1, 7, b"<none-b>", None, 1), row(1, 7, b"<none-a>", None, 1), row(1, 7, &long, Some(2), 1)];
        rows.extend(
            ids.iter().enumerate().map(|(n, id)| row(1, if n % 5 == 4 { 8 } else { 7 }, id, Some(n as i64 / 3), 1)),
        );
        store.add("1", &rows, 100).unwrap();
        for page in [1, 2, 3, 16, 100] {
            let mut seen = Vec::new();
            let mut after: Option<(Option<i64>, i64, Vec<u8>)> = None;
            loop {
                let rows =
                    store.proof_page(7, 30, after.as_ref().map(|(p, r, m)| (*p, *r, m.as_slice())), page).unwrap();
                if rows.is_empty() {
                    break;
                }
                assert!(rows.len() <= page);
                for row in rows {
                    assert_eq!(row.message_id.is_none(), row.message_id_len > 30);
                    let id = row.message_id.unwrap_or_else(|| long.clone());
                    assert_eq!(id.len() as i64, row.message_id_len);
                    after = Some((row.part, row.release_id, id.clone()));
                    seen.push((row.part, id));
                }
            }
            let mut expected: Vec<(Option<i64>, Vec<u8>)> =
                vec![(None, b"<none-a>".to_vec()), (None, b"<none-b>".to_vec()), (Some(2), long.clone())];
            expected.extend(
                ids.iter().enumerate().filter(|(n, _)| n % 5 != 4).map(|(n, id)| (Some(n as i64 / 3), id.clone())),
            );
            expected.sort();
            assert_eq!(seen, expected, "page size {page}");
        }
        assert!(store.proof_page(9, 30, None, 16).unwrap().is_empty());
    }

    #[test]
    fn the_common_size_prefers_the_larger_of_a_tie_and_can_leave_one_part_out() {
        let (_dir, store) = store();
        store
            .add(
                "1",
                &[
                    row(1, 7, b"<a>", Some(1), 500),
                    row(1, 7, b"<b>", Some(2), 700),
                    row(1, 7, b"<c>", Some(3), 90),
                    row(1, 7, b"<d>", Some(3), 90),
                    row(1, 7, b"<e>", Some(3), 90),
                    row(1, 7, b"<f>", None, 700),
                    row(1, 8, b"<g>", Some(4), 33),
                ],
                100,
            )
            .unwrap();
        assert_eq!(store.common_bytes(7, None).unwrap(), Some(90));
        assert_eq!(store.common_bytes(7, Some(3)).unwrap(), Some(700));
        assert_eq!(store.common_bytes(7, Some(9)).unwrap(), Some(90));
        assert_eq!(store.common_bytes(8, Some(4)).unwrap(), None);
        assert_eq!(store.common_bytes(8, None).unwrap(), Some(33));
        assert_eq!(store.common_bytes(9, None).unwrap(), None);
        assert_eq!(store.file_bytes(1, 7).unwrap(), 2170);
        assert_eq!(store.file_bytes(2, 7).unwrap(), 0);
        assert_eq!(store.file_bytes(1, 9).unwrap(), 0);
    }

    #[test]
    fn a_files_parts_are_its_distinct_numbers_within_the_bound() {
        let (_dir, store) = store();
        assert!(store.holds_nothing().unwrap());
        assert_eq!(store.segment_count().unwrap(), 0);
        store
            .add(
                "1",
                &[
                    row(1, 7, b"<a>", Some(0), 1),
                    row(1, 7, b"<b>", Some(5), 1),
                    row(1, 7, b"<c>", Some(5), 1),
                    row(1, 7, b"<d>", Some(100), 1),
                    row(1, 7, b"<e>", Some(101), 1),
                    row(1, 7, b"<f>", Some(-3), 1),
                    row(1, 7, b"<g>", None, 1),
                    row(1, 8, b"<h>", Some(101), 1),
                    row(1, 8, b"<i>", None, 1),
                ],
                100,
            )
            .unwrap();
        assert!(!store.holds_nothing().unwrap());
        assert_eq!(store.segment_count().unwrap(), 9);
        assert_eq!(store.file_part_bounds(7, 100).unwrap(), (Some(100), Some(0)));
        assert_eq!(store.file_part_bounds(8, 100).unwrap(), (None, None));
        assert_eq!(store.file_parts_within(7, -1, 100, 4096).unwrap(), vec![0, 5, 100]);
        assert_eq!(store.file_parts_within(7, -1, 100, 2).unwrap(), vec![0, 5]);
        assert_eq!(store.file_parts_within(7, 5, 100, 2).unwrap(), vec![100]);
        assert!(store.file_parts_within(7, 100, 100, 2).unwrap().is_empty());
        assert!(store.file_parts_within(8, -1, 100, 2).unwrap().is_empty());
        assert_eq!(
            store.files_of(1, &[b"<a>".to_vec(), b"<h>".to_vec(), b"<zz>".to_vec()]).unwrap(),
            vec![Some(7), Some(8), None]
        );
        assert_eq!(store.files_of(2, &[b"<a>".to_vec()]).unwrap(), vec![None]);
    }
}

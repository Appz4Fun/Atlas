//! What readers ask the local article store.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::format::{self, BlockView};
use super::store::{BlockTarget, is_row_active};
use super::{Envelope, Store};

/// One stored article.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Segment {
    pub release_id: i64,
    pub file_id: i64,
    pub message_id: Vec<u8>,
    pub part: Option<i64>,
    pub bytes: i64,
}

impl Store {
    #[cfg(test)]
    pub(super) fn effective_mid<'a>(&self, release_id: i64, phys_mid: &'a [u8]) -> Cow<'a, [u8]> {
        let map = self.test_overlay.rewritten_mids.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        match map.get(&(release_id, phys_mid.to_vec())) {
            Some(rewritten) => Cow::Owned(rewritten.clone()),
            None => Cow::Borrowed(phys_mid),
        }
    }

    #[cfg(not(test))]
    #[inline]
    pub(super) fn effective_mid<'a>(&self, _release_id: i64, phys_mid: &'a [u8]) -> Cow<'a, [u8]> {
        Cow::Borrowed(phys_mid)
    }

    #[cfg(test)]
    pub(super) fn has_rewrites(&self) -> bool {
        !self.test_overlay.rewritten_mids.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
    }

    #[cfg(not(test))]
    #[inline]
    pub(super) fn has_rewrites(&self) -> bool {
        false
    }

    #[cfg(test)]
    pub(super) fn is_envelope_forgotten(&self, release_id: i64, phys_mid: &[u8]) -> bool {
        self.test_overlay
            .forgotten_envelopes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&(release_id, phys_mid.to_vec()))
    }

    #[cfg(not(test))]
    #[inline]
    pub(super) fn is_envelope_forgotten(&self, _release_id: i64, _phys_mid: &[u8]) -> bool {
        false
    }

    pub(crate) fn envelope(&self, release: i64, message_id: &[u8]) -> Result<Option<Envelope>> {
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(None);
        };
        let rewrites = self.has_rewrites();
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) || target.entry.envelope_count == 0 {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            if rewrites {
                for i in view.release_envelope_range(release) {
                    let slot = view.envelope_at(i);
                    let phys = view.envelope_message_id(&slot);
                    if self.is_envelope_forgotten(release, phys) {
                        continue;
                    }
                    if self.effective_mid(release, phys).as_ref() == message_id {
                        return Ok(Some(view.to_envelope(&slot)));
                    }
                }
            } else if let Some(slot) = view.find_envelope(release, message_id) {
                let phys = view.envelope_message_id(&slot);
                if !self.is_envelope_forgotten(release, phys) {
                    return Ok(Some(view.to_envelope(&slot)));
                }
            }
        }
        Ok(None)
    }

    /// How many articles each `(release, file, cap)` names has, counting no further than `cap`.
    pub(crate) fn file_counts(&self, files: &[(i64, i64, i64)]) -> Result<Vec<i64>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let file_ids: Vec<i64> = files.iter().map(|&(_, f, _)| f).collect();
        let (targets, aborted, retracted) = self.snapshot_file_targets(&file_ids)?;

        // Group queries by file_id, computing max cap per file so each file is scanned once.
        let mut max_cap_by_file: HashMap<i64, i64> = HashMap::new();
        for &(_, f, cap) in files {
            if cap > 0 {
                let e = max_cap_by_file.entry(f).or_insert(0);
                *e = (*e).max(cap);
            }
        }

        // Group blocks by `(SegmentKey, seq)` across queried files to read each needed block once.
        let mut by_block: HashMap<(format::SegmentKey, u32), (&BlockTarget, Vec<i64>)> = HashMap::new();
        for &f in max_cap_by_file.keys() {
            if let Some(list) = targets.get(&f) {
                for t in list {
                    by_block.entry((t.file.key, t.entry.seq)).or_insert_with(|| (t, Vec::new())).1.push(f);
                }
            }
        }

        let mut counts_by_file: HashMap<i64, i64> = HashMap::with_capacity(max_cap_by_file.len());
        for (_coord, (target, block_files)) in by_block {
            let need_any = block_files.iter().any(|f| counts_by_file.get(f).copied().unwrap_or(0) < max_cap_by_file[f]);
            if !need_any {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            for f in block_files {
                let cap = max_cap_by_file[&f];
                let count = counts_by_file.entry(f).or_insert(0);
                if *count >= cap {
                    continue;
                }
                for pos in view.file_order_range(f) {
                    let slot = view.row_at(view.file_order_idx_at(pos) as usize);
                    if is_row_active(&aborted, &retracted, slot.release_id, target.entry.op_id) {
                        *count += 1;
                        if *count >= cap {
                            break;
                        }
                    }
                }
            }
        }

        Ok(files
            .iter()
            .map(|&(_, f, cap)| if cap <= 0 { 0 } else { counts_by_file.get(&f).copied().unwrap_or(0).min(cap) })
            .collect())
    }

    pub(crate) fn get(&self, release: i64, message_id: &[u8]) -> Result<Option<Segment>> {
        let rel_set = HashSet::from([release]);
        let (targets, aborted, retracted) = self.snapshot_release_targets(&rel_set)?;
        let Some(blocks) = targets.get(&release) else {
            return Ok(None);
        };
        let rewrites = self.has_rewrites();
        for target in blocks {
            if !is_row_active(&aborted, &retracted, release, target.entry.op_id) {
                continue;
            }
            let bytes = format::read_block_bytes(&target.file.nxv_read, &target.entry)?;
            let view = BlockView::parse(&bytes)?;
            if rewrites {
                for i in view.release_row_range(release) {
                    let slot = view.row_at(i);
                    let eff = self.effective_mid(release, view.row_message_id(&slot));
                    if eff.as_ref() == message_id {
                        return Ok(Some(Segment {
                            release_id: slot.release_id,
                            file_id: slot.file_id,
                            message_id: eff.into_owned(),
                            part: slot.part,
                            bytes: slot.bytes,
                        }));
                    }
                }
            } else if let Some(slot) = view.find_row(release, message_id) {
                return Ok(Some(Segment {
                    release_id: slot.release_id,
                    file_id: slot.file_id,
                    message_id: view.row_message_id(&slot).to_vec(),
                    part: slot.part,
                    bytes: slot.bytes,
                }));
            }
        }
        Ok(None)
    }
}

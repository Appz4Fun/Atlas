//! Exercise the same durable header-staging page as the native linker.
//! Keep the generated segment pinned until the last transaction returns.

use crate::nxv_store::segment::{ENTRY_LEN, Segment, parse_day_name};
use crate::pg::indexer_runtime::Owner;
use crate::pg::linker_stage::{Budget, VerifiedBlock, stage_verified_bucket};
use nntp_rs::xover::container::{BlockMeta, NxvBlockBuilder};
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) fn run(owner: Arc<Owner>, stop: &AtomicBool) -> (usize, f64, f64) {
    let mut pages = Vec::new();
    let dir = tempfile::tempdir().unwrap();
    let day = parse_day_name("2026-11-08").unwrap();
    let (seg, _) = Segment::open(dir.path(), day).unwrap();
    let mut staged = 0;
    let mut number = 0u64;
    while !stop.load(Ordering::Acquire) {
        let next = Instant::now() + Duration::from_millis(350);
        // One tenth of this mixed overview page has opaque, retained subjects.
        let rows: Vec<_> = (1..=9_500)
            .map(|n| {
                number += 1;
                let id = format!("{number:032x}");
                let subject = if n % 10 == 0 { &id } else { "[1/1] - \"file.part01.rar\" yEnc (1/3)" };
                format!("{number}\t{subject}\tposter@example.invalid\tSun, 08 Nov 2026 10:00:00 +0000\t<{id}@example.invalid>\t\t700000\t5000").into_bytes()
            })
            .collect();
        let refs: Vec<&[u8]> = rows.iter().map(Vec::as_slice).collect();
        let bytes = NxvBlockBuilder::build_hot_block_meta(&refs, BlockMeta { server_id: 1, slab_gen: 1 }).unwrap();
        let reserved = seg.reserve(&bytes).unwrap().unwrap();
        reserved.arena.write_all_at(&bytes, reserved.entry.offset).unwrap();
        reserved.index.write_all_at(&reserved.entry.to_bytes(), reserved.entry.seq as u64 * ENTRY_LEN as u64).unwrap();
        seg.publish(&reserved).unwrap();
        let snap = seg.bounded_snapshot().unwrap();
        let block = VerifiedBlock::new(&snap, reserved.entry).unwrap();
        loop {
            let progress = owner
                .with(|c| {
                    let started = Instant::now();
                    let progress =
                        stage_verified_bucket(c, &block, "group.example", day, 86_400, Budget::source_scan())?;
                    pages.push(started.elapsed().as_secs_f64());
                    Ok(progress)
                })
                .unwrap();
            if !progress.complete {
                continue;
            }
            assert_eq!(progress.scanned, 9_500);
            break;
        }
        staged += 950;
        while Instant::now() < next && !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let persisted: i64 =
        owner.with(|c| Ok(c.query_one("select count(*) from linker_staged_rows s join linker_source_blocks b on s.source=b.id where b.group_name='group.example'", &[])?.get(0))).unwrap();
    assert_eq!(persisted as usize, staged);
    pages.sort_by(f64::total_cmp);
    (staged, pages[pages.len() * 95 / 100], pages.iter().sum())
}

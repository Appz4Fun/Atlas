//! Bounded source capture and staging steps. The caller holds the store's
//! retention pin until this phase finishes; source receipts are not publication
//! acknowledgements. Every inventory page and every block mapping is durable.
//! The pin holds off keep-set and coverage expiry only: the store's age retention deletes regardless, and a source it
//! retired (`Store::retired`) counts as consumed instead of as damage.

use super::linker_stage::Budget;
use crate::indexer::{Db, on_native_db};
use crate::nxv_store::Store;
use anyhow::{Context, Result, ensure};
use std::sync::Arc;

const INVENTORY_PAGE: usize = 32;
const DAY: i64 = 86_400;

#[derive(Default)]
pub(crate) struct Cache {
    block: Option<super::linker_stage::VerifiedBlock>,
    pub(crate) verifications: u64,
}

/// Advance one barrier, inventory or NXV row page. True means staging is
/// complete, including exact block source identities. Safe to retry after any
/// ambiguous commit; the persisted high-watermarks never widen on replay.
pub(crate) async fn step(
    db: &Db,
    store: &Arc<Store>,
    epoch: i64,
    budget: Budget,
    scan: Budget,
    cache: &mut Cache,
) -> Result<bool> {
    let state = on_native_db(db, move |c| {
        let r = c.query_one(
            "select phase,logical_now,flush_complete,flush_after_day,inventory_sealed,
            inventory_after_group,inventory_after_day,inventory_after_span,flush_identity,flush_through
            from linker_epochs where id=$1",
            &[&epoch],
        )?;
        Ok((
            r.get::<_, String>(0),
            r.get::<_, i64>(1),
            r.get::<_, bool>(2),
            r.get::<_, Option<i64>>(3),
            r.get::<_, bool>(4),
            r.get::<_, Option<String>>(5),
            r.get::<_, Option<i64>>(6),
            r.get::<_, Option<i32>>(7),
            r.get::<_, Option<Vec<u8>>>(8),
            r.get::<_, i64>(9),
        ))
    })
    .await?;
    ensure!(state.0 == "stage", "native source step requires staging phase");
    if !state.2 {
        if state.8.as_deref() != Some(store.barrier_identity().as_slice()) {
            let (identity, through) = store.flush_barrier();
            let through = i64::try_from(through)?;
            on_native_db(db, move |c| {
                super::linker::durable_execute(
                    c,
                    "update linker_epochs set flush_identity=$2,flush_through=$3 where id=$1",
                    &[&epoch, &&identity[..], &through],
                )?;
                Ok(())
            })
            .await?;
        } else if store.flush_barrier_page(u64::try_from(state.9)?, budget.rows)? == 0 {
            on_native_db(db, move |c| {
                super::linker::durable_execute(
                    c,
                    "update linker_epochs set flush_complete=true where id=$1",
                    &[&epoch],
                )?;
                Ok(())
            })
            .await?;
        } else {
            // The independent batcher/sealers own the existing commit pipeline.
            // Yield instead of blocking a database callback or rescanning slabs.
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        return Ok(false);
    }
    if !state.4 {
        let after = state.5.as_deref().and_then(|g| state.6.map(|ts| (g, ts, i64::from(state.7.unwrap_or(86_400)))));
        let page = store.bucket_inventory_page(after, INVENTORY_PAGE);
        let mut captured = Vec::with_capacity(page.entries.len());
        for (group, start_ts, span_secs, _) in page.entries {
            let Some(snapshot) = store.bucket_snapshot(&group, start_ts, span_secs)? else {
                // deleted for age between the page and now: nothing left to stage
                ensure!(
                    store.retired_segment(&group, start_ts, span_secs, None),
                    "native source disappeared while retention was pinned"
                );
                continue;
            };
            let bucket_id = start_ts.div_euclid(span_secs);
            let seg_span = i32::try_from(span_secs)?;
            captured.push((group, bucket_id, start_ts, seg_span, snapshot.identity, i64::try_from(snapshot.count)?));
        }
        let now = state.1;
        on_native_db(db, move |c| {
            let mut tx = super::linker::durable_transaction(c)?;
            let reconcile: bool = tx
                .query_one(
                    "select coalesce((select not counts_reconciled from linker_bootstrap where singleton),false)",
                    &[],
                )?
                .get(0);
            for (group, bucket_id, start_ts, seg_span, generation, blocks) in &captured {
                let legacy: i64 = if reconcile && *seg_span == 86_400 {
                    tx.query_opt(
                        "select blocks from linker_legacy_counts where group_name=$1 and day=$2 limit 1",
                        &[group, bucket_id],
                    )?
                    .map_or(0, |r| r.get(0))
                } else {
                    0
                };
                let legacy = if legacy <= *blocks { legacy } else { 0 };
                tx.execute(
                    "insert into linker_epoch_inventory(epoch,group_name,day,seg_span,generation,blocks,legacy_prefix)
                    values($1,$2,$3,$4,$5,$6,$7) on conflict do nothing",
                    &[&epoch, group, bucket_id, seg_span, &&generation[..], blocks, &legacy],
                )?;
                if *blocks > 0 {
                    let first_day = start_ts.div_euclid(DAY);
                    let last_day = start_ts.saturating_add(i64::from(*seg_span) - 1).div_euclid(DAY);
                    for day in first_day..=last_day {
                        tx.execute("insert into linker_day_seen values($1,$2) on conflict do nothing", &[&day, &now])?;
                    }
                }
            }
            if let Some((group, start_ts, span_secs)) = &page.after {
                let after_span = i32::try_from((*span_secs).clamp(1, i64::from(i32::MAX)))?;
                tx.execute(
                    "update linker_epochs set inventory_after_group=$2,inventory_after_day=$3,inventory_after_span=$4 where id=$1",
                    &[&epoch, group, start_ts, &after_span],
                )?;
            }
            if page.complete {
                tx.execute("update linker_epochs set inventory_sealed=true where id=$1", &[&epoch])?;
                tx.execute("update linker_bootstrap set counts_reconciled=true where singleton", &[])?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
        return Ok(false);
    }
    let next = on_native_db(db, move |c| {
        Ok(c.query_opt(
            "select group_name,day,seg_span,generation,blocks,scanned_blocks,legacy_prefix from linker_epoch_inventory
            where epoch=$1 and scanned_blocks<blocks order by group_name,day,seg_span limit 1",
            &[&epoch],
        )?
        .map(|r| {
            (
                r.get::<_, String>(0),
                r.get::<_, i64>(1),
                r.get::<_, i32>(2),
                r.get::<_, Vec<u8>>(3),
                r.get::<_, i64>(4),
                r.get::<_, i64>(5),
                r.get::<_, i64>(6),
            )
        }))
    })
    .await?;
    let Some((group, day, seg_span, generation, blocks, index, legacy)) = next else {
        cache.block = None;
        return Ok(true);
    };
    let span_secs = i64::from(seg_span);
    let start_ts = day * span_secs;
    let snapshot = match store.bucket_snapshot(&group, start_ts, span_secs)? {
        Some(snapshot) if snapshot.identity.as_slice() == generation.as_slice() => snapshot,
        found if store.retired_segment(&group, start_ts, span_secs, Some(&generation)) => {
            // the header store's retention deleted this source for age (`Store::retention_sweep`): what wasn't staged
            // of it is gone by design, soo the row counts as scanned and the epoch moves on
            drop(found);
            cache.block = None;
            let unstaged = (blocks - index).max(0);
            eprintln!(
                "header store linker: {group} segment {} was deleted by retention with {unstaged} of {blocks} blocks not \
                 staged; counting it as scanned",
                crate::nxv_store::segment::segment_name(start_ts, span_secs)
            );
            crate::metrics::names::HEADER_STORE_RETIRED_UNSTAGED.inc(&[], unstaged as u64);
            on_native_db(db, move |c| {
                super::linker::durable_execute(
                    c,
                    "update linker_epoch_inventory set scanned_blocks=blocks
                    where epoch=$1 and group_name=$2 and day=$3 and seg_span=$4 and generation=$5",
                    &[&epoch, &group, &day, &seg_span, &generation],
                )?;
                Ok(())
            })
            .await?;
            return Ok(false);
        }
        Some(_) => anyhow::bail!("native source generation changed before staging completed"),
        None => anyhow::bail!("native source disappeared before durable staging completed"),
    };
    ensure!(snapshot.count >= usize::try_from(blocks)?, "native source prefix shrank before staging completed");
    let entry = snapshot
        .entries(usize::try_from(index)?, 1)
        .into_iter()
        .next()
        .context("native source manifest entry missing")?;
    ensure!(entry.seq as i64 == index, "native source manifest sequence changed");
    let prior = cache.block.take();
    let (verified,fresh,result)=on_native_db(db,move|c| {
        let known=c.query_opt("select id,scanned from linker_source_blocks where group_name=$1 and day=$2 and seg_span=$3 and generation=$4 and seq=$5 and manifest=$6 and complete order by id limit 1",
            &[&group,&day,&seg_span,&&snapshot.identity[..],&index,&&entry.to_bytes()[..]])?;
        let (mut verified,fresh,progress)=if let Some(row)=known {
            drop(prior);
            (None,false,Ok(super::linker_stage::Progress{source:row.get(0),scanned:row.get(1),complete:true}))
        }else{
            let (verified,fresh)=match prior {
                Some(block) if block.identity==snapshot.identity && block.entry==entry => (block,false),
                other=>{drop(other);(super::linker_stage::VerifiedBlock::new(&snapshot,entry)?,true)},
            };
            let progress=super::linker_stage::stage_verified_bucket(c,&verified,&group,day,seg_span,scan);
            (Some(verified),fresh,progress)
        };
        let result=(||->Result<()> {
            let progress=progress?;
            ensure!(progress.scanned<=i64::from(entry.rows),"native source cursor exceeds manifest rows");
            if progress.complete {
                ensure!(progress.scanned==i64::from(entry.rows),"native completed source cursor differs from manifest rows");
                let mut tx=super::linker::durable_transaction(c)?;
                tx.execute("insert into linker_inventory_blocks(epoch,group_name,day,seg_span,seq,source) values($1,$2,$3,$4,$5,$6) on conflict do nothing",&[&epoch,&group,&day,&seg_span,&index,&progress.source])?;
                if index<legacy {tx.execute("update linker_source_blocks set legacy_priority=true where id=$1",&[&progress.source])?;}
                tx.execute("update linker_epoch_inventory set scanned_blocks=$5+1 where epoch=$1 and group_name=$2 and day=$3 and seg_span=$4 and scanned_blocks=$5",
                    &[&epoch,&group,&day,&seg_span,&index])?;
                super::linker_stage::record_coverage_bucket(&mut tx,&group,day,seg_span,snapshot.identity,index)?;
                tx.commit()?;
                verified=None;
            }
            Ok(())
        })();
        Ok((verified,fresh,result))
    }).await?;
    cache.block = verified;
    cache.verifications += u64::from(fresh);
    result?;
    Ok(false)
}

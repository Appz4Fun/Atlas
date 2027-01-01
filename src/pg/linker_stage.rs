//! Recoverable bounded staging of one immutable NXV block. The original block
//! must stay pinned until complete. Each transaction persists both its retained
//! rows and its raw-row cursor; filtered rows count toward scan progress too.

use anyhow::{Context, Result, ensure};
use nntp_rs::xover::container::NxvBlockView;
use nntp_rs::xover::streamer::FieldCursor;
use postgres::Client;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::nxv_store::segment::{BlockMap, Entry, Snapshot};

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub rows: usize,
    pub bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self { rows: 256, bytes: 1024 * 1024 }
    }
}

impl Budget {
    // Filtered headers still consume scan rows. Amortize the durable cursor
    // and owner handoffs without widening the retained byte or reducer budgets.
    pub(crate) fn source_scan() -> Self {
        Self { rows: 16_384, ..Self::default() }
    }
}

pub(crate) struct Progress {
    pub source: i64,
    pub scanned: i64,
    pub complete: bool,
}

// Unlike the sequential NXV scan, each retained message digest can miss
// a different B-tree leaf. Bound the number of those writes per owner turn
// independently from the raw scan and byte limits. Only confirmed commits
// tune the next page. A restart can discard this hint without losing progress.
const MAX_RETAINED: usize = 512;
const MIN_RETAINED: usize = 64;
fn next_retained(limit: usize, inserted: usize, elapsed: Duration) -> usize {
    if elapsed >= Duration::from_millis(100) {
        (limit / 2).max(MIN_RETAINED)
    } else if inserted == limit && elapsed < Duration::from_millis(25) {
        (limit * 2).min(MAX_RETAINED)
    } else {
        limit
    }
}

/// A verified immutable block prefix. Retaining one mapping and digest avoids
/// rehashing the entire block at each database page boundary. Recreated files
/// and a different manifest entry cannot reuse this verification.
pub(crate) struct VerifiedBlock {
    pub(crate) identity: [u8; 32],
    pub(crate) entry: Entry,
    map: BlockMap,
    digest: [u8; 32],
    retained_limit: Cell<usize>,
}
impl VerifiedBlock {
    pub(crate) fn new(snapshot: &Snapshot, entry: Entry) -> Result<Self> {
        ensure!((entry.seq as usize) < snapshot.count, "block is outside native linker snapshot");
        let map = snapshot.map_block(entry)?;
        let bytes = &map[..];
        let digest = Sha256::digest(bytes).into();
        let view = NxvBlockView::from_mmap_slice(bytes).context("reading native linker source block")?;
        ensure!(view.verify_body(), "native linker source block checksum failed");
        Ok(Self { identity: snapshot.identity, entry, map, digest, retained_limit: Cell::new(MAX_RETAINED) })
    }
}

#[cfg(test)]
pub(crate) fn stage_block(
    client: &mut Client,
    snapshot: &Snapshot,
    group: &str,
    day: i64,
    entry: &Entry,
    budget: Budget,
) -> Result<Progress> {
    stage_verified_bucket(client, &VerifiedBlock::new(snapshot, *entry)?, group, day, 86_400, budget)
}

pub(crate) fn stage_verified_bucket(
    client: &mut Client,
    block: &VerifiedBlock,
    group: &str,
    day: i64,
    seg_span: i32,
    budget: Budget,
) -> Result<Progress> {
    ensure!(budget.rows > 0 && budget.bytes > 0, "native linker staging budget must be positive");
    ensure!(seg_span > 0, "native linker segment span must be positive");
    let _stage = crate::metrics::span("linker.stage_page");
    let started = Instant::now();
    let limit = block.retained_limit.get();
    let entry = &block.entry;
    let view = NxvBlockView::from_mmap_slice(&block.map).context("reading verified native source block")?;
    let mut tx = super::linker::durable_transaction(client)?;
    let source = tx.query_one(
        "insert into linker_source_blocks(group_name,day,seg_span,generation,seq,digest,rows,manifest)
         values($1,$2,$3,$4,$5,$6,$7,$8) on conflict(group_name,day,seg_span,generation,seq,digest)
         do update set rows=linker_source_blocks.rows,manifest=excluded.manifest returning id,scanned,complete,rows",
        &[
            &group,
            &day,
            &seg_span,
            &&block.identity[..],
            &(entry.seq as i64),
            &&block.digest[..],
            &(entry.rows as i64),
            &&entry.to_bytes()[..],
        ],
    )?;
    let id: i64 = source.get(0);
    let before: i64 = source.get(1);
    let complete: bool = source.get(2);
    ensure!(source.get::<_, i64>(3) == entry.rows as i64, "native linker source row count changed");
    if complete {
        tx.commit()?;
        return Ok(Progress { source: id, scanned: before, complete });
    }
    // Resume from the format checkpoint: at most 128 numeric rows, with no
    // committed-prefix strings reconstructed on normal pages or restart.
    let mut cursor = FieldCursor::new_at_row(view, usize::try_from(before)?)
        .context("opening native linker source cursor at durable offset")?;
    let mut scanned = before;
    let mut retained_bytes = 0usize;
    let mut read = 0usize;
    let mut ended = false;
    // The page's rows, inserted with one statement: one round trip a row held the owner session's transaction open
    // for the whole page, and on prod staging was its biggest user.
    let mut rows = StagedRows::default();
    while read < budget.rows && retained_bytes < budget.bytes && rows.ordinal.len() < limit {
        let Some(r) = cursor.next_row() else {
            ended = true;
            break;
        };
        scanned += 1;
        read += 1;
        let parsed;
        let (author, msgid, posted, bytes, lines, number);
        if let Some(line) = r.literal {
            let Some(overview) = crate::nntp::overview_of(line) else { continue };
            parsed = overview.into_article();
            if !crate::xref::keeps(&parsed) {
                continue;
            }
            let Some(wall) = crate::dates::naive_timestamp(&parsed.date) else { continue };
            (author, msgid, posted, bytes, lines, number) = (
                parsed.author.as_bytes(),
                parsed.message_id.as_bytes(),
                wall,
                parsed.bytes,
                parsed.lines,
                parsed.number,
            );
        } else {
            if !crate::xref::keeps_fields(r.subject, r.author, r.msgid) {
                continue;
            }
            let (b, l) = (r.bytes.unwrap_or(0), r.lines.unwrap_or(0));
            (author, msgid, posted, bytes, lines, number) =
                (r.author, r.msgid, r.wall, if b > 0 { b } else { crate::nntp::bytes_from_lines(l) }, l, r.art);
        }
        let message = String::from_utf8_lossy(msgid);
        let poster = if author.is_ascii() {
            String::from_utf8_lossy(author).into_owned()
        } else {
            crate::nntp::undo_mojibake(String::from_utf8_lossy(author).into_owned())
        };
        let key: [u8; 32] = Sha256::digest(message.as_bytes()).into();
        // Reinterpret u64 bits, rather than narrowing its identity. Historical
        // hash-only records use the same representation in PostgreSQL bigint.
        let legacy_hash = nntp_rs::xover::msgid_index::msgid_hash(message.as_bytes()) as i64;
        rows.ordinal.push(scanned);
        rows.message_key.push(key.to_vec());
        rows.legacy_hash.push(legacy_hash);
        rows.message_id.push(message.as_bytes().to_vec());
        rows.poster.push(poster.as_bytes().to_vec());
        rows.posted.push(posted);
        rows.article_number.push(number as i64);
        rows.bytes.push(bytes);
        rows.lines.push(lines);
        retained_bytes = retained_bytes.saturating_add(message.len()).saturating_add(poster.len()).saturating_add(128);
    }
    ensure!(scanned <= entry.rows as i64, "native linker source exceeds manifest row count");
    if scanned == entry.rows as i64 {
        ensure!(cursor.next_row().is_none(), "native linker source exceeds manifest row count");
        ended = true;
    }
    ensure!(!ended || scanned == entry.rows as i64, "native linker source ended before manifest row count");
    if !rows.ordinal.is_empty() {
        let inserted = tx.execute(
            "insert into linker_staged_rows(source,ordinal,message_key,legacy_hash,message_id,poster,posted,group_id,article_number,bytes,lines,published)
             select $1,u.o,u.k,u.h,u.m,u.p,u.t,$2,u.n,u.b,u.l,exists(select 1 from linker_linked_ids x where x.message_key=u.k and x.message_id=u.m)
             from unnest($3::bigint[],$4::bytea[],$5::bigint[],$6::bytea[],$7::bytea[],$8::bigint[],$9::bigint[],$10::bigint[],$11::bigint[])
                as u(o,k,h,m,p,t,n,b,l)",
            &[
                &id,
                &crate::nxv_store::linker::group_id(group),
                &rows.ordinal,
                &rows.message_key,
                &rows.legacy_hash,
                &rows.message_id,
                &rows.poster,
                &rows.posted,
                &rows.article_number,
                &rows.bytes,
                &rows.lines,
            ],
        )?;
        ensure!(inserted == rows.ordinal.len() as u64, "native linker staged a different row count");
    }
    tx.execute("update linker_source_blocks set scanned=$2,complete=$3 where id=$1", &[&id, &scanned, &ended])?;
    tx.commit()?;
    block.retained_limit.set(next_retained(limit, rows.ordinal.len(), started.elapsed()));
    Ok(Progress { source: id, scanned, complete: ended })
}

/// The rows of one staging page, column by column, for a single `unnest` insert.
#[derive(Default)]
struct StagedRows {
    ordinal: Vec<i64>,
    message_key: Vec<Vec<u8>>,
    legacy_hash: Vec<i64>,
    message_id: Vec<Vec<u8>>,
    poster: Vec<Vec<u8>>,
    posted: Vec<i64>,
    article_number: Vec<i64>,
    bytes: Vec<i64>,
    lines: Vec<i64>,
}

pub(crate) fn record_coverage_bucket(
    tx: &mut postgres::Transaction<'_>,
    group: &str,
    day: i64,
    seg_span: i32,
    identity: [u8; 32],
    seq: i64,
) -> Result<()> {
    tx.execute(
        "insert into linker_coverage(group_name,day,seg_span,generation,through) values($1,$2,$3,$4,0) on conflict do nothing",
        &[&group, &day, &seg_span, &&identity[..]],
    )?;
    tx.execute(
        "update linker_coverage set through=$5+1 where group_name=$1 and day=$2 and seg_span=$3 and generation=$4 and through=$5",
        &[&group, &day, &seg_span, &&identity[..], &seq],
    )?;
    Ok(())
}

/// Missing/out-of-order coverage repairs at most 32 sequence keys per callback.
/// Until that cursor catches up, expiry fails closed and the next sweep resumes.
#[cfg(test)]
pub(crate) fn covered(client: &mut Client, group: &str, day: i64, identity: [u8; 32], count: usize) -> Result<bool> {
    covered_bucket(client, group, day, 86_400, identity, count)
}

pub(crate) fn covered_span(
    client: &mut Client,
    group: &str,
    start_ts: i64,
    span_secs: i64,
    identity: [u8; 32],
    count: usize,
) -> Result<bool> {
    let seg_span = i32::try_from(span_secs)?;
    ensure!(seg_span > 0, "native linker segment span must be positive");
    let bucket_id = start_ts.div_euclid(span_secs);
    covered_bucket(client, group, bucket_id, seg_span, identity, count)
}

pub(crate) fn covered_bucket(
    client: &mut Client,
    group: &str,
    day: i64,
    seg_span: i32,
    identity: [u8; 32],
    count: usize,
) -> Result<bool> {
    let count = i64::try_from(count)?;
    let prior = client.query_opt(
        "select through from linker_coverage where group_name=$1 and day=$2 and seg_span=$3 and generation=$4",
        &[&group, &day, &seg_span, &&identity[..]],
    )?;
    let mut through = prior.map_or(0, |row| row.get::<_, i64>(0));
    if through >= count {
        return Ok(true);
    }
    let mut tx = super::linker::durable_transaction(client)?;
    for _ in 0..32 {
        if through >= count {
            break;
        }
        let complete: bool = tx
            .query_one(
                "select exists(select 1 from linker_source_blocks where group_name=$1 and day=$2 and seg_span=$3 and generation=$4 and seq=$5 and complete)",
                &[&group, &day, &seg_span, &&identity[..], &through],
            )?
            .get(0);
        if !complete {
            break;
        }
        through += 1;
    }
    tx.execute(
        "insert into linker_coverage(group_name,day,seg_span,generation,through) values($1,$2,$3,$4,$5)
         on conflict(group_name,day,seg_span,generation) do update set through=greatest(linker_coverage.through,excluded.through)",
        &[&group, &day, &seg_span, &&identity[..], &through],
    )?;
    tx.commit()?;
    Ok(through >= count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nxv_store::segment::{ENTRY_LEN, Segment, parse_day_name};
    use nntp_rs::xover::container::{BlockMeta, NxvBlockBuilder};
    use std::os::unix::fs::FileExt;

    #[test]
    fn coverage_repairs_only_a_fixed_prefix_and_keeps_gaps_and_new_generations() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut c = schema.pool.get().unwrap();
        let identity = [7u8; 32];
        c.execute("insert into linker_source_blocks(group_name,day,generation,seq,digest,rows,scanned,complete) select 'group.example',1,$1,n,decode(md5(n::text),'hex'),1,1,true from generate_series(0,999) n where n<>70", &[&&identity[..]]).unwrap();
        c.batch_execute("set synchronous_commit=off").unwrap();
        assert!(!covered(&mut c, "group.example", 1, identity, 1000).unwrap());
        assert_eq!(c.query_one("select through from linker_coverage", &[]).unwrap().get::<_, i64>(0), 32);
        drop(c);
        let mut c = schema.pool.get().unwrap();
        assert!(!covered(&mut c, "group.example", 1, identity, 1000).unwrap());
        assert_eq!(c.query_one("select through from linker_coverage", &[]).unwrap().get::<_, i64>(0), 64);
        assert!(!covered(&mut c, "group.example", 1, identity, 1000).unwrap());
        assert_eq!(c.query_one("select through from linker_coverage", &[]).unwrap().get::<_, i64>(0), 70);
        assert!(!covered(&mut c, "group.example", 1, [8; 32], 1000).unwrap());
        c.execute("insert into linker_source_blocks(group_name,day,generation,seq,digest,rows,scanned,complete) values('group.example',1,$1,70,$1,1,1,true)", &[&&identity[..]]).unwrap();
        let mut previous = 70;
        loop {
            let done = covered(&mut c, "group.example", 1, identity, 1000).unwrap();
            let through: i64 = c
                .query_one("select through from linker_coverage where generation=$1", &[&&identity[..]])
                .unwrap()
                .get(0);
            assert!(through > previous && through - previous <= 32);
            previous = through;
            if done {
                break;
            }
        }
        assert_eq!(previous, 1000);
        assert!(!covered(&mut c, "group.example", 1, identity, 1001).unwrap());
        assert!(covered(&mut c, "group.example", 1, identity, 1000).unwrap());
        c.batch_execute("analyze linker_source_blocks").unwrap();
        let plans=c.query("explain (analyze,format text) select exists(select 1 from linker_source_blocks where group_name=$1 and day=$2 and seg_span=86400 and generation=$3 and seq=$4 and complete)", &[&"group.example",&1i64,&&identity[..],&998i64]).unwrap();
        let text = plans.iter().map(|r| r.get::<_, String>(0)).collect::<Vec<_>>().join("\n");
        assert!(text.contains("Index"), "{text}");
        assert!(!text.contains("Seq Scan"), "{text}");
    }

    #[test]
    fn slow_staging_yields_more_often_and_only_full_fast_pages_grow() {
        let slow = Duration::from_millis(125);
        assert_eq!(next_retained(MAX_RETAINED, MAX_RETAINED, slow), MAX_RETAINED / 2);
        assert_eq!(next_retained(MIN_RETAINED, MIN_RETAINED, slow), MIN_RETAINED);
        assert_eq!(next_retained(128, 127, Duration::ZERO), 128);
        assert_eq!(next_retained(128, 128, Duration::ZERO), 256);
        assert_eq!(next_retained(128, 128, Duration::from_millis(50)), 128);
        assert_eq!(next_retained(MAX_RETAINED, MAX_RETAINED, Duration::ZERO), MAX_RETAINED);
    }

    #[test]
    fn source_scan_batches_mixed_headers_and_resumes_at_byte_boundary() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open(dir.path(), day).unwrap();
        let rows: Vec<_> = (1..=2048).map(|n| {
            let id=format!("{:032x}",n);
            let subject=if n%2==0 {"[1/1] - \"file.part01.rar\" yEnc (1/3)".to_string()}else{id.clone()};
            format!("{n}\t{subject}\tposter@example.invalid\tSun, 08 Nov 2026 10:00:00 +0000\t<{id}@example.invalid>\t\t700000\t5000").into_bytes()
        }).collect();
        let refs: Vec<&[u8]> = rows.iter().map(Vec::as_slice).collect();
        let bytes = NxvBlockBuilder::build_hot_block_meta(&refs, BlockMeta { server_id: 1, slab_gen: 1 }).unwrap();
        let reserved = seg.reserve(&bytes).unwrap().unwrap();
        reserved.arena.write_all_at(&bytes, reserved.entry.offset).unwrap();
        reserved.index.write_all_at(&reserved.entry.to_bytes(), reserved.entry.seq as u64 * ENTRY_LEN as u64).unwrap();
        seg.publish(&reserved).unwrap();
        let snap = seg.bounded_snapshot().unwrap();
        let mut client = schema.pool.get().unwrap();
        let page = |client: &mut Client, budget| {
            stage_block(client, &snap, "group.example", day, &reserved.entry, budget).unwrap()
        };
        let scan = Budget::source_scan();
        assert_eq!(scan.bytes, Budget::default().bytes);
        let first = page(&mut client, Budget { bytes: 1, ..scan });
        assert_eq!(first.scanned, 1);
        assert!(!first.complete);
        // Dense pages must yield to indexing and post-processing before
        // completing the block even when retained bytes fit in one page.
        let middle = page(&mut client, scan);
        assert_eq!(middle.source, first.source);
        assert!(!middle.complete);
        assert_eq!(middle.scanned, 1025);
        let last = page(&mut client, scan);
        assert_eq!(last.source, first.source);
        assert_eq!(last.scanned, 2048);
        assert!(last.complete);
        let count: i64 = client
            .query_one("select count(*) from linker_staged_rows where source=$1", &[&first.source])
            .unwrap()
            .get(0);
        assert_eq!(count, 1024);
    }

    #[test]
    fn staged_block_resumes_small_pages_without_dropping_filtered_rows() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let dir = tempfile::tempdir().unwrap();
        let day = parse_day_name("2026-11-08").unwrap();
        let (seg, _) = Segment::open(dir.path(), day).unwrap();
        let rows: Vec<_> = (1..=5).map(|n| {
            let id=format!("{:032x}",n);
            let subject=if n==3 {"[1/1] - \"file.part01.rar\" yEnc (1/3)".to_string()}else{id.clone()};
            format!("{n}\t{subject}\tposter@example.invalid\tSun, 08 Nov 2026 10:00:00 +0000\t<{id}@example.invalid>\t\t700000\t5000").into_bytes()
        }).collect();
        let refs: Vec<&[u8]> = rows.iter().map(Vec::as_slice).collect();
        let bytes = NxvBlockBuilder::build_hot_block_meta(&refs, BlockMeta { server_id: 1, slab_gen: 1 }).unwrap();
        let reserved = seg.reserve(&bytes).unwrap().unwrap();
        reserved.arena.write_all_at(&bytes, reserved.entry.offset).unwrap();
        reserved.index.write_all_at(&reserved.entry.to_bytes(), reserved.entry.seq as u64 * ENTRY_LEN as u64).unwrap();
        seg.publish(&reserved).unwrap();
        let snap = seg.bounded_snapshot().unwrap();
        let budget = Budget { rows: 2, bytes: 1024 };
        let mut client = schema.pool.get().unwrap();
        let first = stage_block(&mut client, &snap, "group.example", day, &reserved.entry, budget).unwrap();
        assert_eq!(first.scanned, 2);
        assert!(!first.complete);
        // Inject the database's disk-full SQLSTATE at the next page boundary.
        // The same connection is usable after rollback, and its cursor has not
        // acknowledged rows whose insert could not be made durable.
        client
            .batch_execute(
                "create function fail_linker_stage() returns trigger language plpgsql as $$
            begin raise exception 'synthetic storage exhaustion' using errcode='53100'; end $$;
            create trigger fail_linker_stage before insert on linker_staged_rows
            for each row execute function fail_linker_stage()",
            )
            .unwrap();
        assert!(stage_block(&mut client, &snap, "group.example", day, &reserved.entry, budget).is_err());
        let scanned: i64 =
            client.query_one("select scanned from linker_source_blocks where id=$1", &[&first.source]).unwrap().get(0);
        assert_eq!(scanned, 2);
        client.batch_execute("drop trigger fail_linker_stage on linker_staged_rows").unwrap();
        drop(client);
        let mut client = schema.pool.get().unwrap();
        let second = stage_block(&mut client, &snap, "group.example", day, &reserved.entry, budget).unwrap();
        assert_eq!(second.scanned, 4);
        let last = stage_block(&mut client, &snap, "group.example", day, &reserved.entry, budget).unwrap();
        assert!(last.complete);
        assert_eq!(last.scanned, 5);
        assert_eq!(last.source, first.source);
        assert!(stage_block(&mut client, &snap, "group.example", day, &reserved.entry, budget).unwrap().complete);
        let count: i64 = client
            .query_one("select count(*) from linker_staged_rows where source=$1", &[&first.source])
            .unwrap()
            .get(0);
        assert_eq!(count, 4);
    }

    #[test]
    fn subday_coverage_tracks_distinct_spans_without_colliding() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut c = schema.pool.get().unwrap();
        let id1 = [1u8; 32];
        let id2 = [2u8; 32];
        let start_ts = 100 * 3600;
        let mut tx = super::super::linker::durable_transaction(&mut c).unwrap();
        record_coverage_bucket(&mut tx, "group.example", start_ts / 3600, 3600, id1, 0).unwrap();
        record_coverage_bucket(&mut tx, "group.example", start_ts / 1800, 1800, id2, 0).unwrap();
        tx.commit().unwrap();
        assert!(covered_span(&mut c, "group.example", start_ts, 3600, id1, 1).unwrap());
        assert!(covered_span(&mut c, "group.example", start_ts, 1800, id2, 1).unwrap());
        assert!(!covered_span(&mut c, "group.example", start_ts, 3600, id1, 2).unwrap());
    }
}

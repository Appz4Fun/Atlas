//! Durable storage for sealed NXV blocks. The source identifies a store generation. A group and
//! day's sequence numbers must remain stable within that generation.

use anyhow::{Context, Result, ensure};
use postgres::binary_copy::BinaryCopyInWriter;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{ToSql, Type};
use postgres::{Client, IsolationLevel};

use crate::nxv_store::segment::{ENTRY_LEN, Entry, entry_for_span};

/// A complete sealed block with its manifest entry.
#[derive(Clone, Copy)]
pub struct Block<'a> {
    group: &'a str,
    day: i64,
    seg_span: i32,
    entry: Entry,
    bytes: &'a [u8],
}

impl<'a> Block<'a> {
    pub fn new(group: &'a str, day: i64, entry: Entry, bytes: &'a [u8]) -> Result<Self> {
        Self::new_bucket(group, day, 86_400, entry, bytes)
    }

    pub fn new_bucket(group: &'a str, bucket: i64, seg_span: i32, entry: Entry, bytes: &'a [u8]) -> Result<Self> {
        ensure!(!group.is_empty() && !group.contains('\0'), "invalid header block group");
        ensure!(seg_span > 0 && seg_span <= 86_400, "invalid header segment span");
        let span = i64::from(seg_span);
        let start_ts = bucket
            .checked_mul(span)
            .filter(|start| start.checked_add(span - 1).is_some())
            .context("invalid header day")?;
        ensure!(entry.offset.is_multiple_of(64), "header block offset is not 64-byte aligned");
        ensure!(entry.len as usize == bytes.len(), "header block length differs from the manifest");
        ensure!(
            entry.rows > 0 && entry_for_span(bytes, entry.offset, entry.seq, start_ts, span) == Some(entry),
            "invalid header block or manifest"
        );
        Ok(Self { group, day: bucket, seg_span, entry, bytes })
    }
}

/// Commit a batch atomically with synchronous commit. Replaying a committed block is safe.
/// Reusing a key with different bytes fails the entire batch.
pub fn append(conn: &mut Client, source: &str, blocks: &[Block<'_>]) -> Result<u64> {
    ensure!(!source.is_empty() && !source.contains('\0'), "invalid header block source");
    if blocks.is_empty() {
        return Ok(0);
    }
    // The conflict check needs a fresh snapshot if an overlapping append committed while we waited.
    let mut tx = conn.build_transaction().isolation_level(IsolationLevel::ReadCommitted).start()?;
    super::history_gate::native(&mut tx)?;
    tx.batch_execute(
        "set local synchronous_commit = on;
         create temporary table if not exists atlas_header_batch (like header_blocks) on commit delete rows;",
    )?;
    {
        let sink = tx.copy_in(
            "copy pg_temp.atlas_header_batch (source, group_name, day, seg_span, sequence, header_count, manifest, payload)
             from stdin binary",
        )?;
        let types = [Type::TEXT, Type::TEXT, Type::INT8, Type::INT4, Type::INT8, Type::INT8, Type::BYTEA, Type::BYTEA];
        let mut writer = BinaryCopyInWriter::new(sink, &types);
        for block in blocks {
            writer.write(&[
                &source,
                &block.group,
                &block.day,
                &block.seg_span,
                &i64::from(block.entry.seq),
                &i64::from(block.entry.rows),
                &block.entry.to_bytes().as_slice(),
                &block.bytes,
            ])?;
        }
        writer.finish()?;
    }
    let inserted = tx.execute(
        "insert into header_blocks (source, group_name, day, seg_span, sequence, header_count, manifest, payload)
         select source, group_name, day, seg_span, sequence, header_count, manifest, payload
         from pg_temp.atlas_header_batch order by source, group_name, day, seg_span, sequence
         on conflict (source, group_name, day, seg_span, sequence) do nothing",
        &[],
    )?;
    if inserted != blocks.len() as u64 {
        let conflict = tx.query_one(
            "select exists (
               select 1 from pg_temp.atlas_header_batch b join header_blocks h using (source, group_name, day, seg_span, sequence)
               where b.header_count <> h.header_count or b.manifest <> h.manifest or b.payload <> h.payload
             )",
            &[],
        )?;
        ensure!(!conflict.get::<_, bool>(0), "a header block key already holds different data");
    }
    tx.commit()?;
    Ok(inserted)
}

/// Read up to `limit` blocks of a day from the given inclusive sequence, in sequence order.
pub fn read_page(
    conn: &mut Client,
    source: &str,
    group: &str,
    day: i64,
    first_sequence: u32,
    limit: u32,
) -> Result<Vec<(Entry, Vec<u8>)>> {
    read_page_bucket(conn, source, group, day, 86_400, first_sequence, limit)
}

/// Read up to `limit` blocks of a bucket from the given inclusive sequence, in sequence order.
pub fn read_page_bucket(
    conn: &mut Client,
    source: &str,
    group: &str,
    bucket: i64,
    seg_span: i32,
    first_sequence: u32,
    limit: u32,
) -> Result<Vec<(Entry, Vec<u8>)>> {
    let (first_sequence, limit) = (i64::from(first_sequence), i64::from(limit));
    let params: [&(dyn ToSql + Sync); 6] = [&source, &group, &bucket, &seg_span, &first_sequence, &limit];
    let mut rows = conn.query_raw(
        "select sequence, header_count, manifest, payload from header_blocks
         where source = $1 and group_name = $2 and day = $3 and seg_span = $4 and sequence >= $5 order by sequence limit $6",
        params,
    )?;
    let mut blocks = Vec::new();
    while let Some(row) = rows.next()? {
        let manifest: &[u8] = row.get(2);
        ensure!(manifest.len() == ENTRY_LEN, "invalid stored manifest");
        let entry = Entry::from_bytes(manifest);
        ensure!(
            row.get::<_, i64>(0) == i64::from(entry.seq) && row.get::<_, i64>(1) == i64::from(entry.rows),
            "stored header block key or count differs from its manifest"
        );
        let bytes: &[u8] = row.get(3);
        Block::new_bucket(group, bucket, seg_span, entry, bytes).context("checking the stored header block")?;
        blocks.push((entry, bytes.to_vec()));
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nxv_store::segment::entry_for;
    use nntp_xover_engine::container::{AlignedBytes, NxvBlockBuilder, NxvBlockView, compress_block_to_cold};

    const DAY: i64 = 20_766;
    const GROUP: &str = "alt.binaries.test";

    fn fixture() -> (Entry, Vec<u8>) {
        let line = b"1\tExample\tPoster\tMon, 09 Nov 2026 12:00:00 +0000\t<a@example.test>\t\t1024\t8";
        let bytes = NxvBlockBuilder::build_hot_block(&[line.as_slice()]).unwrap();
        let entry = entry_for(&bytes, 0, 3, DAY).unwrap();
        (entry, bytes)
    }

    #[test]
    fn a_manifest_must_describe_its_block() {
        let (entry, bytes) = fixture();
        assert!(Block::new(GROUP, DAY, entry, &bytes).is_ok());
        assert!(Block::new(GROUP, DAY, Entry { rows: entry.rows + 1, ..entry }, &bytes).is_err());
        assert!(Block::new(GROUP, DAY, entry, &bytes[..bytes.len() - 1]).is_err());
        assert!(Block::new(GROUP, DAY, Entry { offset: 1, ..entry }, &bytes).is_err());
    }

    #[test]
    fn a_cold_block_must_have_an_intact_compressed_body() {
        let (_, hot) = fixture();
        let mut bytes = compress_block_to_cold(&hot, 1).unwrap();
        let aligned = AlignedBytes::from_slice(&bytes);
        let view = NxvBlockView::from_mmap_slice(&aligned).unwrap();
        let entry = entry_for(&bytes, 0, 3, DAY).unwrap();
        assert!(Block::new(GROUP, DAY, entry, &bytes).is_ok());
        bytes[view.header.cold_prefix_bytes as usize + 8] ^= 0xff;
        assert!(Block::new(GROUP, DAY, entry, &bytes).is_err());
    }

    #[test]
    fn read_page_rejects_manifest_sequence_or_count_mismatches() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut conn = schema.pool.get().unwrap();
        let (entry, bytes) = fixture();
        let block = Block::new(GROUP, DAY, entry, &bytes).unwrap();
        append(&mut conn, "test-source", &[block]).unwrap();
        conn.execute("update header_blocks set sequence = 2", &[]).unwrap();
        assert!(read_page(&mut conn, "test-source", GROUP, DAY, 0, 10).is_err());
        conn.execute("update header_blocks set sequence = 3, header_count = 2", &[]).unwrap();
        assert!(read_page(&mut conn, "test-source", GROUP, DAY, 0, 10).is_err());
        assert!(append(&mut conn, "test-source", &[block]).is_err());
    }

    #[test]
    fn committed_blocks_can_be_retried_and_read_back() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut conn = schema.pool.get().unwrap();
        let (entry, bytes) = fixture();
        let block = Block::new(GROUP, DAY, entry, &bytes).unwrap();
        assert_eq!(append(&mut conn, "test-source", &[block]).unwrap(), 1);
        assert_eq!(append(&mut conn, "test-source", &[block, block]).unwrap(), 0);
        let blocks = read_page(&mut conn, "test-source", GROUP, DAY, 0, 10).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].0, entry);
        assert_eq!(blocks[0].1, bytes);

        let incompatible_entry = Entry { offset: 64, ..entry };
        let incompatible = Block::new(GROUP, DAY, incompatible_entry, &bytes).unwrap();
        let new = Block::new(GROUP, DAY, Entry { seq: 4, ..entry }, &bytes).unwrap();
        assert!(append(&mut conn, "test-source", &[new, incompatible]).is_err());
        assert_eq!(read_page(&mut conn, "test-source", GROUP, DAY, 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn subday_bucket_blocks_round_trip_and_isolation() {
        let Some(schema) = crate::pg::testing::Schema::new() else { return };
        let mut conn = schema.pool.get().unwrap();
        let line = b"1\tExample\tPoster\tMon, 09 Nov 2026 12:00:00 +0000\t<a@example.test>\t\t1024\t8";
        let bytes = NxvBlockBuilder::build_hot_block(&[line.as_slice()]).unwrap();
        let span = 3600i64;
        let bucket = (DAY * 86_400 + 12 * 3600) / span;
        let entry = crate::nxv_store::segment::entry_for_span(&bytes, 0, 0, bucket * span, span).unwrap();
        let block = Block::new_bucket(GROUP, bucket, 3600, entry, &bytes).unwrap();
        assert_eq!(append(&mut conn, "test-source", &[block]).unwrap(), 1);
        let got = read_page_bucket(&mut conn, "test-source", GROUP, bucket, 3600, 0, 10).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, entry);
        assert!(read_page_bucket(&mut conn, "test-source", GROUP, bucket, 1800, 0, 10).unwrap().is_empty());
    }
}

//! Content identity over native normalized rows, using the exact raw-cache hash
//! encoding. Release/file database IDs never contribute to the digest.

use anyhow::{Result, ensure};
use postgres::GenericClient;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

/// Caller owns the read snapshot (or the locked release in its write txn).
/// Each page and value is admitted before PostgreSQL returns its payload.
pub(crate) fn read(client: &mut impl GenericClient, release: i64, stop: &AtomicBool) -> Result<Option<Vec<u8>>> {
    let store = crate::article_local::of(client)?;
    read_with(client, release, stop, store.as_deref())
}
/// As `read`, for a caller that already knows where this schema keeps its
/// articles: `store` when they are in the local article store, else PostgreSQL.
pub(crate) fn read_with(
    client: &mut impl GenericClient,
    release: i64,
    stop: &AtomicBool,
    store: Option<&crate::article_local::Store>,
) -> Result<Option<Vec<u8>>> {
    let mut hash = Sha256::new();
    let mut after: Option<(Vec<u8>, i64)> = None;
    let mut files = 0u64;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(super::outage::AttemptEnded.into());
        }
        let rows = client.query(
            "select id,case when octet_length(original_filename)<=65536 then original_filename else null end,
            case when octet_length(subject_mid)<=65536 then subject_mid else null end,expected,
            octet_length(original_filename),octet_length(subject_mid)
            from files where release_id=$1 and ($2::bytea is null or (original_filename,id)>($2,$3::bigint))
            order by original_filename,id limit 64",
            &[&release, &after.as_ref().map(|(name, _)| name.as_slice()), &after.as_ref().map(|(_, id)| *id)],
        )?;
        // A nullable original is not part of the keyset ordering. Refuse it
        // explicitly instead of silently omitting it or treating it as a miss.
        let missing: bool = client
            .query_one(
                "select exists(select 1 from files where release_id=$1 and original_filename is null)",
                &[&release],
            )?
            .try_get(0)?;
        ensure!(!missing, "native content identity lacks original filename bytes");
        if rows.is_empty() {
            break;
        }
        for row in rows {
            if stop.load(Ordering::Acquire) {
                return Err(super::outage::AttemptEnded.into());
            }
            let id: i64 = row.try_get(0)?;
            let length: Option<i32> = row.try_get(4)?;
            ensure!(
                length.is_some_and(|bytes| (0..=65536).contains(&bytes)),
                "native content filename exceeds read admission"
            );
            let filename: Vec<u8> = row.try_get(1)?;
            let mid_length: Option<i32> = row.try_get(5)?;
            ensure!(
                mid_length.is_none_or(|bytes| (0..=65536).contains(&bytes)),
                "native first message ID exceeds read admission"
            );
            let subject: Option<Vec<u8>> = row.try_get(2)?;
            let first = match subject.filter(|mid| !mid.is_empty()) {
                Some(mid) => mid,
                None => {
                    if let Some(store) = store {
                        match store.first_message_id(id, release, 65536)? {
                            Some((_, Some(mid))) => mid,
                            Some((_, None)) => anyhow::bail!("native first message ID exceeds read admission"),
                            None => Vec::new(),
                        }
                    } else {
                        let row=client.query_opt("select case when octet_length(message_id)<=65536 then message_id else null end,
                        octet_length(message_id) from segments where file_id=$1 and release_id=$2 and octet_length(message_id)>0
                        order by part nulls first,message_id limit 1",&[&id,&release])?;
                        match row {
                            Some(row) => {
                                ensure!(
                                    row.try_get::<_, i32>(1)? <= 65536,
                                    "native first message ID exceeds read admission"
                                );
                                row.try_get(0)?
                            }
                            None => Vec::new(),
                        }
                    }
                }
            };
            let mut seen = Vec::new();
            let mut part_after = None;
            loop {
                if stop.load(Ordering::Acquire) {
                    return Err(super::outage::AttemptEnded.into());
                }
                if let Some(store) = store {
                    // The part numbers `file_parts` held: the file's distinct parts within 0..=MAX_PARTS.
                    let parts = store.file_parts_page(id, part_after, crate::parser::MAX_PARTS, 4096)?;
                    if parts.is_empty() {
                        break;
                    }
                    for part in parts {
                        crate::catalog_facts::insert_part(&mut seen, part);
                        part_after = Some(part);
                    }
                    continue;
                }
                let parts = client.query(
                    "select part from file_parts where file_id=$1 and ($2::bigint is null or part>$2)
                    order by part limit 4096",
                    &[&id, &part_after],
                )?;
                if parts.is_empty() {
                    break;
                }
                for part in parts {
                    let part: i64 = part.try_get(0)?;
                    ensure!(
                        (0..=crate::parser::MAX_PARTS).contains(&part),
                        "native part bitmap contains an unsupported part"
                    );
                    crate::catalog_facts::insert_part(&mut seen, part);
                    part_after = Some(part);
                }
            }
            crate::raw_store::hash_file_fields_into(
                &mut hash,
                std::str::from_utf8(&filename)?,
                std::str::from_utf8(&first)?,
                row.try_get(3)?,
                &seen,
            );
            after = Some((filename, id));
            files = files.checked_add(1).ok_or_else(|| anyhow::anyhow!("native file count overflow"))?;
        }
    }
    Ok((files > 0).then(|| hash.finalize().to_vec()))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires an explicit isolated ATLAS_PG_TEST_URL"]
    fn native_content_identity_matches_the_legacy_cache_encoding() {
        use sha2::Digest;
        let schema = crate::pg::testing::Schema::native_writer().expect("explicit isolated ATLAS_PG_TEST_URL required");
        let release = crate::parser::Release {
            name: "Example.Release".into(),
            group: "example.group".into(),
            articles: vec![
                crate::parser::Article {
                    filename: Some("a\0.bin".into()),
                    message_id: "<one@example.test>".into(),
                    part: Some(1),
                    total_parts: Some(2),
                    bytes: 10,
                    ..Default::default()
                },
                crate::parser::Article {
                    filename: Some("a\0.bin".into()),
                    message_id: "<two@example.test>".into(),
                    part: Some(2),
                    total_parts: Some(2),
                    bytes: 11,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut client = schema.pool.get().unwrap();
        crate::pg::release_writer::save(&mut client, &[release], 1).unwrap();
        let id: i64 = client.query_one("select id from releases", &[]).unwrap().get(0);
        // Literal historical cache framing: filename length+bytes, exact first MID,
        // expected count, bitmap length+bytes. Database row IDs never participate.
        let encoded =
            b"\x06\0\0\0\0\0\0\0a\0.bin\x12\0\0\0\0\0\0\0<one@example.test>\x02\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\x06";
        let expected = sha2::Sha256::digest(encoded).to_vec();
        let mut tx = client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .unwrap();
        assert_eq!(
            super::read(&mut tx, id, &std::sync::atomic::AtomicBool::new(false)).unwrap(),
            Some(expected.clone())
        );
        drop(tx);
        // Without a subject message ID the file's first article by part stands in for it.
        client.execute("update files set subject_mid=null", &[]).unwrap();
        let mut tx = client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .unwrap();
        assert_eq!(super::read(&mut tx, id, &std::sync::atomic::AtomicBool::new(false)).unwrap(), Some(expected));
    }
}

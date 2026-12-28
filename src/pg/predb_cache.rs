//! Read only the Explorer keys needed by this release. Record misses as well
//! as hits so an intervening title insert invalidates a prepared no-match.
use crate::predb::matcher::{self, Evidence, Match, TitleRow};
use anyhow::{Result, ensure};
use postgres::{GenericClient, Transaction};
use sha2::{Digest, Sha256};

const TEXT_BYTES: i64 = 4096;
#[derive(Debug)]
pub(crate) struct Lookup {
    pub(crate) found: Option<Match>,
    pub(crate) revision: Snapshot,
}
#[derive(Debug)]
pub(crate) enum LookupStatus {
    Pending,
    Ready(Lookup),
}
#[derive(Debug)]
pub(crate) struct StaleRead;
impl std::fmt::Display for StaleRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Explorer PreDB candidates changed before settlement")
    }
}
impl std::error::Error for StaleRead {}
/// A missing view is different from a successful lookup with no rows.
pub(crate) fn find_in(tx: &mut Transaction<'_>, evidence: &Evidence<'_>) -> Result<LookupStatus> {
    bounded(tx, |tx| lookup(tx, evidence))
}

// Never relax a caller's stricter deadline or leave our limit on subsequent writes.
// Errors abort the surrounding transaction, which restores transaction-local settings.
fn bounded<T>(tx: &mut Transaction<'_>, read: impl FnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T> {
    let previous: String = tx.query_one("show statement_timeout", &[])?.try_get(0)?;
    tx.query_one(
        "select set_config('statement_timeout',
        least(nullif(setting::int,0),3000)::text,true)
        from pg_settings where name='statement_timeout'",
        &[],
    )?;
    let result = read(tx)?;
    tx.query_one("select set_config('statement_timeout',$1,true)", &[&previous])?;
    Ok(result)
}

fn lookup(tx: &mut Transaction<'_>, evidence: &Evidence<'_>) -> Result<LookupStatus> {
    let isolation: String = tx.query_one("select current_setting('transaction_isolation')", &[])?.try_get(0)?;
    ensure!(
        isolation == "repeatable read" || isolation == "serializable",
        "PreDB matcher requires a fixed read snapshot"
    );

    if !tx.query_one("select to_regclass('explorer_predb_titles') is not null and to_regclass('explorer_predb_title_keys') is not null",&[])?.try_get::<_,bool>(0)? {
        return Ok(LookupStatus::Pending);
    }
    let mut revision = Snapshot::new();
    let found = matcher::find_with::<anyhow::Error>(evidence, |key| {
        let rows = rows_for_key(tx, key)?;
        revision.insert(key, fingerprint(&rows)?);
        Ok(rows)
    })?;
    Ok(LookupStatus::Ready(Lookup { found, revision }))
}

pub(crate) type Snapshot = std::collections::BTreeMap<i64, [u8; 32]>;

fn fingerprint(rows: &[TitleRow]) -> Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(rows)?).into())
}

pub(crate) fn verify_read_in(tx: &mut Transaction<'_>, expected: &Snapshot) -> Result<()> {
    bounded(tx, |tx| {
        for (&key, rows) in expected {
            if fingerprint(&rows_for_key(tx, key)?)? != *rows {
                return Err(StaleRead.into());
            }
        }
        Ok(())
    })
}
fn rows_for_key(client: &mut impl GenericClient, key: i64) -> Result<Vec<TitleRow>> {
    let rows = client.query("select t.id,octet_length(t.title)::bigint+coalesce(octet_length(t.category)::bigint,0)<=$2 as admitted,
        case when octet_length(t.title)::bigint+coalesce(octet_length(t.category)::bigint,0)<=$2 then t.title end as title,
        case when octet_length(t.title)::bigint+coalesce(octet_length(t.category)::bigint,0)<=$2 then t.category end as category,
        t.size_bytes,t.pre_at,t.nuked from explorer_predb_title_keys k join explorer_predb_titles t on t.id=k.title_id
        where k.key=$1 order by t.id limit 17", &[&key,&TEXT_BYTES])?;
    rows.into_iter()
        .map(|row| {
            ensure!(row.try_get::<_, bool>("admitted")?, "PreDB candidate exceeds matcher admission");
            Ok(TitleRow {
                id: row.try_get("id")?,
                title: row.try_get("title")?,
                category: row.try_get("category")?,
                size_bytes: row.try_get("size_bytes")?,
                pre_at: row.try_get("pre_at")?,
                nuked: row.try_get("nuked")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::predb::keys::{hash_key, md5_hex};
    #[test]
    fn explorer_hash_lookup_rechecks_metadata_and_never_uses_local_titles() -> Result<()> {
        let Some(schema) = super::super::testing::Schema::new() else { return Ok(()) };
        let mut c = schema.pool.get()?;
        let title = "Some.Movie.2019.1080p.WEB-DL.DD5.1.H264-GRP";
        let name = md5_hex(title);
        let key = hash_key(&name).unwrap();
        let evidence = Evidence { name: &name, display_name: None, size: 100, files: vec![], inner: vec![] };
        let read = |c: &mut postgres::Client| -> Result<LookupStatus> {
            let mut tx = c
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()?;
            let result = find_in(&mut tx, &evidence)?;
            tx.commit()?;
            Ok(result)
        };
        assert!(matches!(read(&mut c)?, LookupStatus::Pending));
        c.batch_execute("create table explorer_predb_titles(id bigint primary key,title text,category text,size_bytes bigint,pre_at bigint,nuked bigint);
             create table explorer_predb_title_keys(key bigint,title_id bigint,primary key(key,title_id))")?;
        c.execute("insert into explorer_predb_titles values(42,$1,'Movies',100,123,0)", &[&title])?;
        c.execute("insert into explorer_predb_title_keys values($1,42)", &[&key])?;
        let LookupStatus::Ready(hit) = read(&mut c)? else { panic!("views present") };
        let matched = hit.found.unwrap();
        assert_eq!(matched.kind, matcher::Kind::Hash);
        assert_eq!(matched.title.id, 42);
        let mut tx = c.transaction()?;
        verify_read_in(&mut tx, &hit.revision)?;
        tx.commit()?;
        let mut blocker = schema.pool.get()?;
        let mut lock = blocker.transaction()?;
        lock.batch_execute("lock table explorer_predb_titles in access exclusive mode")?;
        c.batch_execute("set statement_timeout='15s'")?;
        for verify in [false, true] {
            let started = std::time::Instant::now();
            let error = if verify {
                let mut check = c.transaction()?;
                verify_read_in(&mut check, &hit.revision).unwrap_err()
            } else {
                read(&mut c).unwrap_err()
            };
            assert_eq!(
                error.downcast_ref::<postgres::Error>().and_then(|e| e.code()),
                Some(&postgres::error::SqlState::QUERY_CANCELED)
            );
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
        }
        lock.rollback()?;
        let mut tx = c.transaction()?;
        tx.batch_execute("set local statement_timeout='750ms'")?;
        verify_read_in(&mut tx, &hit.revision)?;
        assert_eq!(tx.query_one("show statement_timeout", &[])?.get::<_, String>(0), "750ms");
        tx.execute("update explorer_predb_titles set nuked=1", &[])?;
        assert!(verify_read_in(&mut tx, &hit.revision).unwrap_err().is::<StaleRead>());
        Ok(())
    }
}

//! Read-only fresh-catalog Tantivy input/hydration. The canonical indexer
//! owns the delivery queue ACK; a web reader has no write/keeper capability.
use super::{fresh_reader::ReadView, stage::CatalogIdentity};
use crate::word_index::native::{self, Budget, BuildSource, Record, SearchSource};
use anyhow::{Context, Result, ensure};
use postgres::fallible_iterator::FallibleIterator;
use sha2::{Digest, Sha256};

pub(super) const VISIBLE: &str = "(r.display_name is not null or (not r.is_obfuscated and (length(r.name)<16 or r.name collate \"C\" ~ '[^A-Za-z0-9]')))";
const JOINS: &str = "from releases r left join release_category c on c.release_id=r.id
    left join media_release m on m.release_id=r.id
    left join ext_media_titles t on t.title_key=m.title_key
        and (r.name collate \"C\" ~ '^AC[0-9]{4}' or r.display_name collate \"C\" ~ '^AC[0-9]{4}')";

/// Shared catalog/codec namespace for the readonly builder and the sole-owner
/// delivery lane. It derives from an actual typed catalog identity, not a raw
/// caller nonce or a mutable revision/ready flag.
pub(crate) fn catalog_stamp(identity: &CatalogIdentity) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"atlas.fresh.word.source.v1\0");
    digest.update(identity.nonce());
    digest.update(identity.codec_version().to_le_bytes());
    digest.update(native::codec_stamp().as_bytes());
    digest.finalize().into()
}

pub(crate) struct Search<'view, 'client> {
    view: &'view ReadView<'client>,
    stamp: [u8; 32],
}
impl<'view, 'client> Search<'view, 'client> {
    pub(crate) fn open(view: &'view ReadView<'client>) -> Result<Self> {
        view.before_query()?;
        let identity = CatalogIdentity::read_in(&mut *view.tx.borrow_mut())?;
        // Revision is intentionally excluded: newly indexed rows queue normal
        // catch-up instead of invalidating/rebuilding the entire catalog.
        Ok(Self { view, stamp: catalog_stamp(&identity) })
    }
    pub(crate) fn page(&self, after: i64, budget: Budget) -> Result<Vec<Record>> {
        budget.check()?;
        ensure!(
            budget.rows <= self.view.budget.rows && budget.bytes <= self.view.budget.bytes,
            "native word page exceeds reader admission"
        );
        let mut cursor = after;
        loop {
            self.view.before_query()?;
            let ids = self
                .view
                .tx
                .borrow_mut()
                .query(
                    &format!(
                        "select r.id from releases r where {VISIBLE}
                and r.id>$1 order by r.id limit $2"
                    ),
                    &[&cursor, &i64::try_from(budget.rows)?],
                )?
                .into_iter()
                .map(|row| row.try_get(0))
                .collect::<std::result::Result<Vec<i64>, _>>()?;
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            cursor = *ids.last().unwrap();
            let rows = self.records(&ids, budget)?;
            if !rows.is_empty() || ids.len() < budget.rows {
                return Ok(rows);
            }
        }
    }
    /// Every variable-length selected input is admitted before decoding. Both
    /// ext cache lookup and local release facts use this same read-only RR tx;
    /// no media provider switch controls whether a retained title is readable.
    pub(crate) fn records(&self, ids: &[i64], budget: Budget) -> Result<Vec<Record>> {
        budget.check()?;
        ensure!(ids.len() <= budget.rows, "native index ID batch exceeds admission");
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.view.before_query()?;
        let extents = self.view.tx.borrow_mut().query(
            &format!(
                "select r.id,
            octet_length(r.name)::bigint,coalesce(octet_length(r.display_name),0)::bigint,
            octet_length(r.group_name)::bigint,octet_length(r.posted_date)::bigint,
            coalesce(octet_length(t.found_title),0)::bigint,coalesce(octet_length(t.title),0)::bigint
            {JOINS} where r.id=any($1) and {VISIBLE} order by r.id"
            ),
            &[&ids],
        )?;
        let mut extent = 65536u64 + (ids.len() as u64) * 2048;
        for row in &extents {
            for at in 1..=6 {
                let size: i64 = row.try_get(at)?;
                ensure!(size >= 0, "native word input has negative extent");
                extent = extent
                    .checked_add((size as u64).checked_mul(3).context("native word input extent overflow")?)
                    .context("native word admission overflow")?;
            }
        }
        ensure!(extent <= budget.bytes, "native word input exceeds page byte admission");
        self.view.before_query()?;
        let rows = self.view.tx.borrow_mut().query(
            &format!(
                "select r.id,r.name,r.display_name,r.group_name,r.posted_date,
            r.size,c.category,t.found_title,t.title {JOINS} where r.id=any($1) and {VISIBLE} order by r.id"
            ),
            &[&ids],
        )?;
        ensure!(rows.len() == extents.len(), "native word source changed within snapshot");
        let mut result = Vec::with_capacity(rows.len());
        for (row, extent) in rows.into_iter().zip(extents) {
            let found: Option<String> = row.try_get(7)?;
            let asked: Option<String> = row.try_get(8)?;
            let record = Record {
                id: row.try_get(0)?,
                name: row.try_get(1)?,
                display_name: row.try_get(2)?,
                group: row.try_get(3)?,
                posted: row.try_get(4)?,
                size: row.try_get(5)?,
                category: row.try_get(6)?,
                known_as: asked.as_deref().and_then(|asked| native::decoded_title(found.as_deref(), asked)),
            };
            ensure!(record.id == extent.try_get::<_, i64>(0)?, "native word identity changed");
            let sizes = [
                record.name.len(),
                record.display_name.as_ref().map_or(0, String::len),
                record.group.len(),
                record.posted.as_ref().map_or(0, String::len),
                found.as_ref().map_or(0, String::len),
                asked.as_ref().map_or(0, String::len),
            ];
            for (at, size) in sizes.into_iter().enumerate() {
                ensure!(i64::try_from(size)? == extent.try_get::<_, i64>(at + 1)?, "native word extent changed");
            }
            if !crate::filters::group_blocked(&record.group) {
                result.push(record);
            }
        }
        Ok(result)
    }
}
impl SearchSource for Search<'_, '_> {
    fn remux_tiers_only(&self) -> bool {
        self.view.remux_tiers_only
    }

    fn stamp(&mut self) -> Result<[u8; 32]> {
        Ok(self.stamp)
    }
    fn pending(&mut self) -> Result<bool> {
        self.view.before_query()?;
        Ok(self.view.tx.borrow_mut().query_one("select exists(select 1 from word_queue)", &[])?.try_get(0)?)
    }
    fn visible_rows(&mut self, ids: &[i64], budget: Budget) -> Result<Vec<crate::search::ReleaseRow>> {
        budget.check()?;
        ensure!(ids.len() <= budget.rows, "native index hydration exceeds admission");
        self.view.rows(ids)
    }
}
/// A readonly build view has no ACK method. The indexer's sole-owner adapter
/// separately implements delivery Source using owner-minted queue batches.
impl BuildSource for Search<'_, '_> {
    fn expected_documents(&mut self) -> Result<u64> {
        // Count in the same snapshot as the build. Stream bounded group names
        // so the Rust blocklist stays authoritative without hydrating titles.
        self.view.before_query()?;
        let mut tx = self.view.tx.borrow_mut();
        let mut groups = tx.query_raw(
            &format!(
                "select r.group_name collate \"C\", count(*) from releases r
                 where r.id > 0 and {VISIBLE} and octet_length(r.group_name) <= $1 group by 1"
            ),
            [&i32::try_from(crate::filters::MAX_GROUP_NAME)?],
        )?;
        let mut count = 0u64;
        while let Some(row) = groups.next()? {
            self.view.check_deadline()?;
            if !crate::filters::group_blocked(row.try_get(0)?) {
                let n = u64::try_from(row.try_get::<_, i64>(1)?)?;
                count = count.checked_add(n).context("native word count overflow")?;
            }
        }
        Ok(count)
    }
    fn build_page(&mut self, after: i64, budget: Budget) -> Result<Vec<Record>> {
        self.page(after, budget)
    }
}

#[cfg(test)]
mod group_search_tests {
    use super::*;
    use crate::{
        parser::{Article, Release},
        pg::{self, Backend, StorageConfig},
        word_index::{By, WordIndex},
    };
    use std::time::{Duration, Instant};
    #[test]
    #[ignore = "requires explicit isolated fresh schema, original owner, and owned Tantivy directory"]
    fn actual_pg_group_filter_keeps_tantivy_words_tags_and_case_sensitive_scope() {
        // open_epoch initializes the catalogue key and needs a pristine schema.
        let schema = pg::testing::Schema::new().expect("explicit fresh schema");
        let mut client = schema.pool.get().unwrap();
        client.query_one("select pg_advisory_lock(hashtext('atlas.indexer'),hashtext($1))", &[&schema.name]).unwrap();
        let root = tempfile::tempdir().unwrap();
        let headers = crate::config::HeaderStoreConfig { enabled: true, dir: root.path().to_str().unwrap().into() };
        let storage = StorageConfig {
            backend: Backend::Postgres,
            url: schema.url.clone(),
            schema: schema.name.clone(),
            max_connections: 4,
            allow_plaintext: true,
        };
        let version = pg::migrate::version(&mut client, &schema.name).unwrap();
        let epoch = pg::stage::open_epoch(&mut client, &storage, &headers, version).unwrap();
        let releases = ["alt.binaries.a", "alt.binaries.b"]
            .into_iter()
            .enumerate()
            .map(|(n, group)| Release {
                name: "Alpha.Movie.2020.1080p".into(),
                display_name: (n == 0).then(|| "Alpha.Movie.2020.1080p.REMUX-TEPES".into()),
                group: group.into(),
                poster: "poster".into(),
                date: "Wed, 01 Jan 2020 00:00:00 +0000".into(),
                articles: vec![Article {
                    filename: Some("sample.bin".into()),
                    subject: "sample.bin yEnc (1/1)".into(),
                    message_id: format!("<group{n}@example.test>"),
                    part: Some(1),
                    total_parts: Some(1),
                    bytes: 17,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect::<Vec<_>>();
        pg::release_writer::save(&mut client, &releases, 1).unwrap();
        let actual: i64 =
            client.query_one("select id from releases where group_name='alt.binaries.a'", &[]).unwrap().get(0);
        let directory = epoch.catalog().word_index_root(&headers).unwrap();
        let mut view = ReadView::open(
            &mut client,
            &schema.name,
            super::super::fresh_reader::Budget { rows: 100, ..Default::default() },
            Instant::now() + Duration::from_secs(15),
        )
        .unwrap();
        let mut source = Search::open(&view).unwrap();
        let stamp = source.stamp().unwrap();
        let before = view.guard_query_count();
        assert_eq!(source.expected_documents().unwrap(), 2);
        assert_eq!(view.guard_query_count() - before, 1, "count must not hydrate document pages");
        let writer = WordIndex::open_native(&directory, stamp).unwrap();
        assert_eq!(writer.build_native(&mut source, Budget::default(), || true).unwrap().documents, 2);
        drop(writer);
        let reader = WordIndex::read_native(&directory, stamp).unwrap();
        let all =
            reader.search_native(&mut source, "alpha", None, &[], By::Newest, true, 0, 10, Budget::default()).unwrap();
        assert_eq!(all.total, 2);
        let scoped = reader
            .search_native_in_group(
                &mut source,
                "alpha",
                None,
                &["1080p"],
                Some("alt.binaries.a"),
                By::Newest,
                true,
                0,
                10,
                Budget::default(),
            )
            .unwrap();
        assert_eq!(scoped.total, 1);
        assert_eq!(scoped.rows.iter().map(|row| row.id).collect::<Vec<_>>(), [actual]);
        for (word, tags, group) in [
            ("gamma", &[][..], "alt.binaries.a"),
            ("alpha", &["2160p"][..], "alt.binaries.a"),
            ("alpha", &[][..], "Alt.Binaries.a"),
        ] {
            let scoped = reader
                .search_native_in_group(
                    &mut source,
                    word,
                    None,
                    tags,
                    Some(group),
                    By::Newest,
                    true,
                    0,
                    10,
                    Budget::default(),
                )
                .unwrap();
            assert_eq!(scoped.total, 0);
            assert!(scoped.rows.is_empty());
        }

        // Switch the read scope over the same index and snapshot. Only the
        // first release acquired a qualifying display name.
        view.remux_tiers_only = true;
        assert_eq!(view.visible_count().unwrap(), 1);
        assert_eq!(view.recent(0, 1).unwrap()[0].id, actual);
        assert!(view.recent(1, 1).unwrap().is_empty());
        assert!(view.visible(actual).unwrap());
        let other = all.rows.iter().find(|r| r.id != actual).unwrap().id;
        assert!(!view.visible(other).unwrap());
        assert!(view.download_head(other).unwrap().is_none());
        let mut source = Search::open(&view).unwrap();
        assert_eq!(source.expected_documents().unwrap(), 2, "the shared index covers both scopes");
        let scoped =
            reader.search_native(&mut source, "alpha", None, &[], By::Newest, true, 0, 1, Budget::default()).unwrap();
        assert_eq!(scoped.total, 1);
        assert_eq!(scoped.rows[0].id, actual);
        assert_eq!(reader.count_native(&mut source, "alpha", None, &[]).unwrap(), 1);
    }
}

#[cfg(test)]
mod shipping_cache_title_tests {
    use super::*;
    use crate::{
        parser::{Article, Release},
        pg::{self, Backend, StorageConfig},
    };
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires explicit isolated PostgreSQL source and original-owner admission"]
    fn native_word_rows_use_only_applicable_decoded_pg_cache_titles() {
        // open_epoch initializes the catalogue key and needs a pristine schema.
        let schema = pg::testing::Schema::new().expect("explicit isolated native PG schema");
        let mut client = schema.pool.get().unwrap();
        client.query_one("select pg_advisory_lock(hashtext('atlas.indexer'),hashtext($1))", &[&schema.name]).unwrap();
        let root = tempfile::tempdir().unwrap();
        let headers = crate::config::HeaderStoreConfig { enabled: true, dir: root.path().to_str().unwrap().into() };
        let storage = StorageConfig {
            backend: Backend::Postgres,
            url: schema.url.clone(),
            schema: schema.name.clone(),
            max_connections: 4,
            allow_plaintext: true,
        };
        let version = pg::migrate::version(&mut client, &schema.name).unwrap();
        let _epoch = pg::stage::open_epoch(&mut client, &storage, &headers, version).unwrap();
        let names =
            ["AC317772.2026.MULTi.2160p.WEB-X", "AC267335.2026.MULTi.1080p.WEB-X", "Other.Movie.2026.2160p.WEB-X"];
        let releases = names
            .iter()
            .enumerate()
            .map(|(n, name)| Release {
                name: (*name).into(),
                group: "alt.binaries.word-cache".into(),
                poster: "fixture".into(),
                date: "Wed, 01 Jan 2020 00:00:00 +0000".into(),
                articles: vec![Article {
                    message_id: format!("word-cache-{n}@example.invalid"),
                    subject: format!("\"file{n}.mkv\" yEnc (1/1)"),
                    filename: Some(format!("file{n}.mkv")),
                    part: Some(1),
                    total_parts: Some(1),
                    bytes: 64,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            pg::release_writer::save(&mut client, &releases, 1).unwrap(),
            pg::release_writer::SaveStats { releases: 3, files: 3, parts: 3 }
        );
        for (name, key, title, found) in [
            (names[0], 11i64, "Matchbox: The Movie", Some("Matchbox the Movie")),
            (names[1], 22i64, "AC267335", None),
            (names[2], 33i64, "Coyote vs. Acme", Some("Coyote vs. Acme")),
        ] {
            let id: i64 = client.query_one("select id from releases where name=$1", &[&name]).unwrap().get(0);
            client
                .execute(
                    "insert into ext_media_titles(title_key,kind,title,state,checked_mask,checked_at,found_title)
                values($1,1,$2,1,0,1,$3)",
                    &[&key, &title, &found],
                )
                .unwrap();
            client
                .execute("insert into media_release(release_id,kind,title_key,quality) values($1,1,$2,0)", &[&id, &key])
                .unwrap();
        }
        let view = ReadView::open(
            &mut client,
            &schema.name,
            super::super::fresh_reader::Budget { rows: 100, ..Default::default() },
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap();
        let mut source = Search::open(&view).unwrap();
        let rows = source.build_page(0, Budget::default()).unwrap();
        assert_eq!(rows.len(), 3);
        let known = |name: &str| rows.iter().find(|row| row.name == name).unwrap().known_as.as_deref();
        assert_eq!(known(names[0]), Some("Matchbox the Movie"));
        assert_eq!(known(names[1]), None, "an undecoded AC identifier is not a title");
        assert_eq!(known(names[2]), None, "a plain title never inherits an unrelated cache title");
    }
}

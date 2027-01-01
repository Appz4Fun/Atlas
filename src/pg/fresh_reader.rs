//! Direct fresh-catalog reads. A transaction contains actual native rows,
//! including an ordinary empty database; there is no historical publication,
//! imported release identity, or caller-supplied empty-fact certificate.
use crate::search::ReleaseRow;
use anyhow::{Context, Result, ensure};
use postgres::{Client, IsolationLevel, Transaction};
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub rows: usize,
    pub bytes: u64,
}
impl Default for Budget {
    fn default() -> Self {
        Self { rows: 64, bytes: 4 * 1024 * 1024 }
    }
}

type PageDescriptors = (Vec<(i64, bool)>, Option<u64>);

pub(crate) struct ReadView<'client> {
    pub(super) tx: RefCell<Transaction<'client>>,
    pub(super) budget: Budget,
    until: Instant,
    statement_limit: Duration,
    pub(crate) remux_tiers_only: bool,
    owned: Cell<u64>,
    /// The local article store of this schema, when its articles are kept there and not in PostgreSQL.
    pub(crate) local: Option<std::sync::Arc<crate::article_local::Store>>,
    #[cfg(test)]
    guard_queries: Cell<u64>,
}

impl<'client> ReadView<'client> {
    /// This is read data, not a runtime/startup/activation capability. The
    /// outer fresh runtime separately binds its actual owner and cache import.
    pub(crate) fn open(client: &'client mut Client, schema: &str, budget: Budget, until: Instant) -> Result<Self> {
        Self::open_with_local(client, schema, budget, until, crate::article_local::of_schema(schema))
    }

    pub(crate) fn open_without_local(
        client: &'client mut Client,
        schema: &str,
        budget: Budget,
        until: Instant,
    ) -> Result<Self> {
        Self::open_with_local(client, schema, budget, until, None)
    }

    pub(crate) fn open_with_local(
        client: &'client mut Client,
        schema: &str,
        budget: Budget,
        until: Instant,
        local: Option<std::sync::Arc<crate::article_local::Store>>,
    ) -> Result<Self> {
        ensure!(
            super::valid_schema(schema) && budget.rows > 0 && budget.bytes >= 131_072,
            "invalid native reader admission"
        );
        let tx = client.build_transaction().isolation_level(IsolationLevel::RepeatableRead).read_only(true).start()?;
        let view = Self {
            tx: RefCell::new(tx),
            budget,
            until,
            statement_limit: Duration::MAX,
            owned: Cell::new(0),
            remux_tiers_only: crate::config::remux_tiers_only(),
            local,
            #[cfg(test)]
            guard_queries: Cell::new(0),
        };
        view.before_query()?;
        let row = view.tx.borrow_mut().query_one(
            "select current_schema()=$1 and current_setting('transaction_read_only')='on'
            and current_setting('transaction_isolation')='repeatable read'",
            &[&schema],
        )?;
        ensure!(row.try_get::<_, bool>(0)?, "native reader destination changed");
        Ok(view)
    }

    pub(crate) fn header_config(
        &self,
        configured: &crate::config::HeaderStoreConfig,
    ) -> Result<crate::config::HeaderStoreConfig> {
        self.before_query()?;
        super::stage::CatalogIdentity::read_in(&mut *self.tx.borrow_mut())?.header_config(configured)
    }

    pub(crate) fn word_index_root(&self, configured: &crate::config::HeaderStoreConfig) -> Result<std::path::PathBuf> {
        self.before_query()?;
        super::stage::CatalogIdentity::read_in(&mut *self.tx.borrow_mut())?.word_index_root(configured)
    }

    pub(super) fn remaining_owned(&self) -> u64 {
        self.budget.bytes - self.owned.get()
    }
    // Only copy fixed-size descriptors out of the temporary page. The caller
    // reserves their space separately before scanning.
    pub(super) fn page_descriptors(
        &self,
        query: impl FnOnce() -> Result<super::fresh_query::QueryPage>,
    ) -> Result<PageDescriptors> {
        let before = self.owned.get();
        let page = query()?;
        let descriptors = page.rows.into_iter().map(|row| (row.id, row.complete)).collect();
        self.owned.set(before);
        Ok((descriptors, page.total))
    }

    pub(super) fn admit_owned(&self, bytes: u64) -> Result<()> {
        let total = self.owned.get().checked_add(bytes).context("native request allocation admission overflow")?;
        ensure!(total <= self.budget.bytes, "native request owned data exceeds byte admission");
        self.owned.set(total);
        Ok(())
    }
    // The word index retains every normally visible document so switching
    // acquisition scope does not require rewriting the catalogue.
    pub(super) fn visibility(&self) -> &'static str {
        use super::fresh_words::VISIBLE;
        static FILTERED: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| format!("({VISIBLE} and {})", crate::remux::predicate()));
        if self.remux_tiers_only { &FILTERED } else { VISIBLE }
    }

    pub(crate) fn visible(&self, id: i64) -> Result<bool> {
        self.before_query()?;
        let row = self.tx.borrow_mut().query_opt(
            &format!(
                "select group_name from releases r where id=$1 and octet_length(group_name)<=$2
            and {}",
                self.visibility()
            ),
            &[&id, &(crate::filters::MAX_GROUP_NAME as i32)],
        )?;
        Ok(match row {
            Some(row) => !crate::filters::group_blocked(&row.try_get::<_, String>(0)?),
            None => false,
        })
    }
    pub(super) fn download_head(&self, id: i64) -> Result<Option<(String, String, bool)>> {
        if !self.visible(id)? {
            return Ok(None);
        }
        self.before_query()?;
        let row = self.tx.borrow_mut().query_one(
            "select octet_length(group_name)::bigint,octet_length(posted_date)::bigint from releases where id=$1",
            &[&id],
        )?;
        let bytes = [row.try_get::<_, i64>(0)?, row.try_get::<_, i64>(1)?].into_iter().try_fold(
            4096u64,
            |sum, n| -> Result<u64> {
                ensure!(n >= 0, "native head extent is negative");
                sum.checked_add((n as u64).checked_mul(3).context("native head overflow")?)
                    .context("native head overflow")
            },
        )?;
        self.admit_owned(bytes)?;
        self.before_query()?;
        let row = self
            .tx
            .borrow_mut()
            .query_one("select group_name,posted_date,complete from releases where id=$1", &[&id])?;
        Ok(Some((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
    }

    pub(super) fn check_deadline(&self) -> Result<()> {
        ensure!(Instant::now() < self.until, super::outage::ReadExpired);
        Ok(())
    }

    pub(super) fn limit_statement_time(&mut self, limit: Duration) {
        self.statement_limit = limit;
    }

    pub(super) fn before_query(&self) -> Result<()> {
        let remaining = self
            .until
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or(super::outage::ReadExpired)?;
        let timeout = remaining.min(self.statement_limit).as_millis().clamp(1, i32::MAX as u128).to_string();
        self.tx.borrow_mut().query_one("select set_config('statement_timeout',$1,true)", &[&timeout])?;
        #[cfg(test)]
        self.guard_queries.set(self.guard_queries.get() + 1);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn guard_query_count(&self) -> u64 {
        self.guard_queries.get()
    }

    pub(crate) fn count(&self) -> Result<i64> {
        self.before_query()?;
        let count: i64 = self.tx.borrow_mut().query_one("select count(*) from releases", &[])?.try_get(0)?;
        ensure!(count >= 0, "native release count is invalid");
        Ok(count)
    }

    pub(crate) fn visible_count(&self) -> Result<u64> {
        use postgres::fallible_iterator::FallibleIterator;
        self.before_query()?;
        let mut tx = self.tx.borrow_mut();
        let mut rows = tx.query_raw(
            &format!(
                "select group_name,count(*) from releases r where octet_length(group_name)<=$1
            and {}
            group by group_name",
                self.visibility()
            ),
            [&(crate::filters::MAX_GROUP_NAME as i32)],
        )?;
        let mut total = 0u64;
        while let Some(row) = rows.next()? {
            self.check_deadline()?;
            let group: String = row.try_get(0)?;
            ensure!(group.len() <= crate::filters::MAX_GROUP_NAME, "native group exceeded visibility admission");
            if !crate::filters::group_blocked(&group) {
                total = total
                    .checked_add(u64::try_from(row.try_get::<_, i64>(1)?)?)
                    .context("native visible count overflow")?;
            }
        }
        Ok(total)
    }

    pub(crate) fn release(&self, id: i64) -> Result<Option<ReleaseRow>> {
        let mut rows = self.rows(&[id])?;
        Ok(rows.pop())
    }

    /// Bound owned strings BEFORE postgres decodes any selected text. SQL
    /// lengths and payload are read in the same RR snapshot. Large text for
    /// streamed NZB/metadata is handled by a separate range reader, never cut.
    pub(crate) fn rows(&self, ids: &[i64]) -> Result<Vec<ReleaseRow>> {
        ensure!(ids.len() <= self.budget.rows, "native row count exceeds admission");
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.before_query()?;
        let extents = self.tx.borrow_mut().query(
            &format!(
                "select id,octet_length(coalesce(display_name,name))::bigint,
            octet_length(group_name)::bigint,octet_length(poster)::bigint,octet_length(posted_date)::bigint
            from releases r where id=any($1) and {} order by id",
                self.visibility()
            ),
            &[&ids],
        )?;
        let mut expected = std::collections::HashMap::new();
        let mut owned = 65_536u64 + ids.len() as u64 * 2048;
        for row in &extents {
            let id: i64 = row.try_get(0)?;
            ensure!(ids.contains(&id), "native row identity changed");
            let lengths: [i64; 4] = [row.try_get(1)?, row.try_get(2)?, row.try_get(3)?, row.try_get(4)?];
            for length in lengths {
                ensure!(length >= 0, "native text extent is negative");
                owned = owned
                    .checked_add((length as u64).checked_mul(2).context("native text extent overflow")?)
                    .context("native page admission overflow")?;
            }
            ensure!(expected.insert(id, lengths).is_none(), "native row identity repeated");
        }
        self.admit_owned(owned)?;
        self.before_query()?;
        let rows = self.tx.borrow_mut().query(
            &format!(
                "select id,coalesce(display_name,name),group_name,poster,posted_date,size,complete,parts,posted_at
            from releases r where id=any($1) and {} order by id",
                self.visibility()
            ),
            &[&ids],
        )?;
        ensure!(rows.len() == expected.len(), "native read changed within snapshot");
        let mut found = std::collections::HashMap::new();
        for row in rows {
            let row = ReleaseRow {
                id: row.try_get(0)?,
                name: row.try_get(1)?,
                group_name: row.try_get(2)?,
                poster: row.try_get(3)?,
                posted_date: row.try_get(4)?,
                posted_at: row.try_get(8)?,
                size: row.try_get(5)?,
                complete: row.try_get(6)?,
                parts: row.try_get(7)?,
            };
            let lengths = expected.remove(&row.id).context("native row lost its extent")?;
            ensure!(
                [
                    row.name.len() as i64,
                    row.group_name.len() as i64,
                    row.poster.as_ref().map_or(0, |s| s.len()) as i64,
                    row.posted_date.as_ref().map_or(0, |s| s.len()) as i64
                ] == lengths,
                "native text extent changed"
            );
            if !crate::filters::group_blocked(&row.group_name) {
                found.insert(row.id, row);
            }
        }
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    pub(crate) fn recent(&self, offset: i64, limit: usize) -> Result<Vec<ReleaseRow>> {
        self.recent_matching(offset, limit, false)
    }

    /// A Newznab feed entry needs both a complete release and current article inventory.
    pub(crate) fn recent_nzbs(&self, offset: i64, limit: usize) -> Result<Vec<ReleaseRow>> {
        self.recent_matching(offset, limit, true)
    }

    fn recent_matching(&self, offset: i64, limit: usize, require_nzb: bool) -> Result<Vec<ReleaseRow>> {
        ensure!(offset >= 0 && limit <= self.budget.rows, "native recent page exceeds admission");
        if limit == 0 {
            return Ok(Vec::new());
        }
        // Skipped rows carry only a fixed ID and an admitted group descriptor.
        // Their temporary workspace ends before the single page hydration;
        // rows() retains every charge for the values actually returned.
        let available =
            self.budget.bytes.checked_sub(self.owned.get()).context("native reader ownership exceeded admission")?;
        let selection = (limit as u64)
            .checked_mul(16)
            .and_then(|n| n.checked_add(4096))
            .context("native recent selection extent overflow")?;
        let room = available.checked_sub(selection).context("native recent descriptor workspace exceeds admission")?;
        let page_size = self.budget.rows.min(128).min(usize::try_from(room / 2048).unwrap_or(usize::MAX));
        ensure!(page_size > 0, "native recent descriptor workspace exceeds admission");
        let mut before: Option<i64> = None;
        let mut skipped = 0i64;
        let mut rejected = 0usize;
        let mut ids = Vec::with_capacity(limit);
        'pages: loop {
            self.before_query()?;
            let descriptors = self.tx.borrow_mut().query(
                &format!(
                    "select id,case when octet_length(group_name)<=$3 then group_name else null::text end
                from releases r where {}
                and(not $4 or r.complete) and($1::bigint is null or id<$1) order by id desc limit $2",
                    self.visibility()
                ),
                &[&before, &i64::try_from(page_size)?, &(crate::filters::MAX_GROUP_NAME as i32), &require_nzb],
            )?;
            let count = descriptors.len();
            if count == 0 {
                break;
            }
            for descriptor in descriptors {
                self.check_deadline()?;
                let id: i64 = descriptor.try_get(0)?;
                before = Some(id);
                let group: Option<String> = descriptor.try_get(1)?;
                if group.as_deref().is_some_and(|group| !crate::filters::group_blocked(group))
                    && (!require_nzb || self.nzb_has_articles(id)?)
                {
                    if skipped < offset {
                        skipped = skipped.checked_add(1).context("native recent offset overflow")?;
                    } else {
                        ids.push(id);
                    }
                } else {
                    rejected += 1;
                }
                if ids.len() == limit || rejected > crate::search::Bounds::DEFAULT.rejects {
                    break 'pages;
                }
            }
            if count < page_size {
                break;
            }
        }
        let rows = self.rows(&ids)?;
        ensure!(rows.len() == ids.len(), "native recent visibility changed during page hydration");
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn open_without_local_ignores_registered_article_store() {
        let Some(schema) = super::super::testing::Schema::native_writer() else { return };
        let registered_here = crate::article_local::of_schema(&schema.name).is_none();
        let dir = tempfile::tempdir().unwrap();
        if registered_here {
            let store = crate::article_local::Store::open_writer(dir.path(), "test").unwrap();
            crate::article_local::register(&schema.name, store).unwrap();
        }

        let mut client = schema.pool.get().unwrap();
        let with_local =
            ReadView::open(&mut client, &schema.name, Budget::default(), Instant::now() + Duration::from_secs(5))
                .unwrap();
        assert!(with_local.local.is_some());
        drop(with_local);

        let without_local = ReadView::open_without_local(
            &mut client,
            &schema.name,
            Budget::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(without_local.local.is_none());
        let args = std::collections::HashMap::from([("t".to_string(), "caps".to_string())]);
        let caps = crate::api::fresh::dispatch(&without_local, &args, "http://127.0.0.1:9090", "k").unwrap();
        assert_eq!(caps.status, 200);
        assert!(caps.body.contains("<caps>"));
        drop(without_local);

        if registered_here {
            crate::article_local::unregister(&schema.name);
        }
    }

    // Real empty SQL results are the baseline. This does not insert a nonce,
    // epoch, historical generation, receipt or hand-written ready flag.
    #[test]
    #[ignore = "requires explicit isolated fresh PostgreSQL schema and runtime admission"]
    fn actual_empty_native_catalog_returns_zero_empty_and_missing() {
        let db = super::super::testing::Schema::new().expect("explicit native PG admission requires a test database");
        let mut client = db.pool.get().unwrap();
        let view =
            ReadView::open(&mut client, &db.name, Budget::default(), Instant::now() + Duration::from_secs(3)).unwrap();
        assert_eq!(view.count().unwrap(), 0);
        assert!(view.recent(0, 50).unwrap().is_empty());
        assert!(view.release(1).unwrap().is_none());
    }
}

#[cfg(test)]
mod recent_pagination_tests {
    use super::*;
    use crate::{
        parser::{Article, Release},
        pg,
    };
    use std::time::Duration;
    #[test]
    #[ignore = "requires explicit isolated PostgreSQL and bounded native reader admission"]
    fn deep_recent_pages_skip_descriptors_without_spending_returned_value_budget() {
        let schema = pg::testing::Schema::native_writer().expect("explicit isolated PostgreSQL");
        let mut client = schema.pool.get().unwrap();
        let releases = (0..2305)
            .map(|n| Release {
                name: format!("Recent.Visible.{n:04}"),
                group: "alt.binaries.test".into(),
                poster: "p".into(),
                date: "Wed, 01 Jan 2020 00:00:00 +0000".into(),
                articles: vec![Article {
                    filename: Some("f.bin".into()),
                    subject: "f.bin yEnc (1/1)".into(),
                    message_id: format!("recent-{n}@example.invalid"),
                    part: Some(1),
                    total_parts: Some(1),
                    bytes: 1,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect::<Vec<_>>();
        assert_eq!(pg::release_writer::save(&mut client, &releases, 1).unwrap().releases, 2305);
        let all = client
            .query("select id from releases order by id desc", &[])
            .unwrap()
            .into_iter()
            .map(|row| row.get::<_, i64>(0))
            .collect::<Vec<_>>();
        // A stored group can become blocked after ingestion. Offset is over
        // visible rows, so these descriptors must not consume visible places.
        let blocked = vec![all[10], all[1500], all[1650], all[2100]];
        client
            .execute(
                "update releases set group_name='alt.binaries.pictures.erotica.teen' where id=any($1)",
                &[&blocked],
            )
            .unwrap();
        let expected = all.into_iter().filter(|id| !blocked.contains(id)).collect::<Vec<_>>();
        let view =
            ReadView::open(&mut client, &schema.name, Budget::default(), Instant::now() + Duration::from_secs(10))
                .unwrap();
        let first = view.recent(1600, 50).unwrap();
        let second = view.recent(1650, 50).unwrap();
        let third = view.recent(2000, 50).unwrap();
        assert_eq!(first.iter().map(|row| row.id).collect::<Vec<_>>(), expected[1600..1650]);
        assert_eq!(second.iter().map(|row| row.id).collect::<Vec<_>>(), expected[1650..1700]);
        assert_eq!(third.iter().map(|row| row.id).collect::<Vec<_>>(), expected[2000..2050]);
        assert!(
            first
                .iter()
                .chain(&second)
                .chain(&third)
                .all(|row| row.name.starts_with("Recent.Visible.") && row.group_name == "alt.binaries.test")
        );
        drop(view);
        // Retained results remain charged: a fix that clears all ownership at
        // page return would incorrectly admit the second hydration below.
        let view = ReadView::open(
            &mut client,
            &schema.name,
            Budget { bytes: 220000, ..Budget::default() },
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap();
        let retained = view.recent(0, 50).unwrap();
        assert_eq!(retained.len(), 50);
        assert!(view.recent(50, 1).is_err(), "live returned values must retain their ownership charges");
        assert_eq!(retained[0].id, expected[0]);
    }
}

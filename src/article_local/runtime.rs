//! Opening and registering the local article store with PostgreSQL, including
//! clean cutover from legacy `meta('article_store')` ids without opening SQLite.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, ensure};

use super::tx::STORE_FORMAT;
use super::{Store, StoreOptions};

/// Which catalogue a store's ids belong to: its nonce when it has one, since
/// a schema dropped and made again under the same name hands out the same ids.
fn binding(client: &mut impl postgres::GenericClient, schema: &str) -> Result<String> {
    let known: bool = client
        .query_one(
            "select exists(select 1 from information_schema.tables where table_schema = $1 and table_name = 'native_catalog_identity')",
            &[&schema],
        )?
        .try_get(0)?;
    if known
        && let Some(row) = client.query_opt("select encode(catalog_nonce, 'hex') from native_catalog_identity", &[])?
    {
        return Ok(format!("nonce:{}", row.try_get::<_, String>(0)?));
    }
    Ok(format!("schema:{schema}"))
}

/// The store PostgreSQL's counts are of, as the catalogue names it.
pub(super) fn named(client: &mut impl postgres::GenericClient) -> Result<Option<String>> {
    Ok(client.query_opt("select text_value from meta where key = 'article_store'", &[])?.and_then(|row| row.get(0)))
}

impl From<&crate::config::ArticleStoreConfig> for StoreOptions {
    fn from(config: &crate::config::ArticleStoreConfig) -> Self {
        Self {
            retention: config.retention(),
            bucket_secs: config.segment_secs(),
            sweep_interval_secs: config.sweep_interval_secs,
        }
    }
}

/// The store the indexer writes for `schema`, opened and registered on first
/// use when config.toml turns it on. Saves a dead process left half done are
/// settled. Legacy SQLite `article-store` ids cut over cleanly to a fresh
/// `nxv-article-v1` store without opening or migrating SQLite files.
pub(crate) fn ensure_writer(
    owner: &mut postgres::Client,
    schema: &str,
    stop: &AtomicBool,
) -> Result<Option<Arc<Store>>> {
    let (root, options) = match configured() {
        Some((root, options)) => (Some(root), options),
        None => (None, StoreOptions::default()),
    };
    ensure_writer_with_root_and_options(owner, schema, stop, root.as_deref(), options)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn ensure_writer_with_root(
    owner: &mut postgres::Client,
    schema: &str,
    stop: &AtomicBool,
    configured_root: Option<&Path>,
) -> Result<Option<Arc<Store>>> {
    ensure_writer_with_root_and_options(owner, schema, stop, configured_root, StoreOptions::default())
}

fn ensure_writer_with_root_and_options(
    owner: &mut postgres::Client,
    schema: &str,
    _stop: &AtomicBool,
    configured_root: Option<&Path>,
    options: StoreOptions,
) -> Result<Option<Arc<Store>>> {
    let binding_str = binding(owner, schema)?;
    let named = named(owner)?;
    let mut created_fresh = false;
    let already_registered = super::of_schema_raw(schema);
    let mut newly_opened = None;

    if already_registered.is_none() {
        let Some(root) = configured_root else {
            ensure!(
                named.is_none(),
                "this catalogue's articles are in a local article store: turn [article_store] back on"
            );
            return Ok(None);
        };
        created_fresh = !super::tx::meta_path(root).exists();
        newly_opened = Some(Store::open_writer_with_options(root, &binding_str, options)?);
    }

    let store: &Store =
        already_registered.as_deref().or(newly_opened.as_ref()).expect("either already registered or newly opened");
    ensure!(store.is_writer(), "the local article store of this schema is open for reading only");
    let id = store.meta("id")?.context("the local article store is missing its id")?;

    if store.has_unsettled()? {
        store.settle(|xid| super::pg_ended(owner, xid))?;
    }

    match named.as_deref() {
        None => {
            store.sync()?;
            owner.execute("insert into meta (key, text_value) values ('article_store', $1)", &[&id])?;
        }
        Some(existing) if existing.starts_with("nxv:") => {
            ensure!(
                existing == id,
                "the catalogue counts the articles of another local article store than {}: put that store back, or start a new catalogue",
                store.path().display()
            );
        }
        Some(_legacy_id) => {
            // Clean cutover from retired SQLite article-store without opening or migrating SQLite rows.
            if !created_fresh {
                ensure!(
                    store.holds_nothing()?,
                    "the catalogue has a legacy article_store id, and {} already holds articles from an incompatible store",
                    store.path().display()
                );
            }
            store.sync()?;
            owner.execute("update meta set text_value = $1 where key = 'article_store'", &[&id])?;
        }
    }

    match (already_registered, newly_opened) {
        (Some(store), _) => Ok(Some(store)),
        (None, Some(store)) => Ok(Some(super::register(schema, store)?)),
        (None, None) => unreachable!(),
    }
}

/// The store a reading process uses for `schema`, opened on first use when
/// config.toml turns it on. Until the indexer has created/cut over to an
/// `nxv:` store, reads never open SQLite. A store filled for another catalogue is refused.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn ensure_reader(client: &mut impl postgres::GenericClient, schema: &str) -> Result<()> {
    let root = configured().map(|(root, _)| root);
    ensure_reader_with_root(client, schema, root.as_deref())
}

/// Ensure the local reader store for `schema` is opened, validated, and return a
/// single request-scoped pinned snapshot without refreshing twice per request.
pub(crate) fn ensure_reader_snapshot(
    client: &mut impl postgres::GenericClient,
    schema: &str,
) -> Result<Option<Arc<Store>>> {
    let root = configured().map(|(root, _)| root);
    ensure_reader_snapshot_with_root(client, schema, root.as_deref())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn ensure_reader_with_root(
    client: &mut impl postgres::GenericClient,
    schema: &str,
    configured_root: Option<&Path>,
) -> Result<()> {
    let _ = ensure_reader_snapshot_with_root(client, schema, configured_root)?;
    Ok(())
}

pub(super) fn ensure_reader_snapshot_with_root(
    client: &mut impl postgres::GenericClient,
    schema: &str,
    configured_root: Option<&Path>,
) -> Result<Option<Arc<Store>>> {
    if let Some(store) = super::of_schema_raw(schema) {
        if store.is_writer() {
            return Ok(Some(store));
        }
        return Ok(Some(Arc::new(store.snapshot()?)));
    }
    let Some(root) = configured_root else { return Ok(None) };
    let Some(named) = named(client)? else { return Ok(None) };
    if !named.starts_with("nxv:") {
        return Ok(None);
    }
    let store = Store::open_reader(root).context("opening the local article store the catalogue names")?;
    ensure!(
        store.meta("format")?.as_deref() == Some(STORE_FORMAT)
            && store.meta("id")?.as_deref() == Some(named.as_str())
            && store.catalogue()?.as_deref() == Some(binding(client, schema)?.as_str()),
        "the local article store {} is not the one this catalogue counts",
        store.path().display()
    );
    let _ = super::register(schema, store);
    Ok(super::of_schema(schema))
}

#[cfg(not(test))]
fn configured() -> Option<(std::path::PathBuf, StoreOptions)> {
    let config = crate::config::article_store_config();
    config.enabled.then(|| (config.root(), StoreOptions::from(&config)))
}

/// Tests register the stores they want themselves and never read config.toml.
#[cfg(test)]
fn configured() -> Option<(std::path::PathBuf, StoreOptions)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{Article, Release};

    #[test]
    fn a_save_postgresql_rolled_back_leaves_nothing_in_the_store() {
        let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
        let registered_here = crate::article_local::of_schema(&schema.name).is_none();
        let dir = tempfile::tempdir().unwrap();
        if registered_here {
            crate::article_local::register(&schema.name, Store::open_writer(dir.path(), "test").unwrap()).unwrap();
        }
        let store = crate::article_local::of_schema(&schema.name).unwrap();
        let mut client = schema.pool.get().unwrap();
        let release = |id: &str, part: i64| Release {
            name: "sample".into(),
            group: "alt.binaries.test".into(),
            articles: vec![Article {
                filename: Some("sample.rar".into()),
                message_id: id.into(),
                subject: "sample.rar yEnc".into(),
                part: Some(part),
                total_parts: Some(2),
                bytes: 7,
                ..Article::default()
            }],
            ..Release::default()
        };
        crate::pg::release_writer::save(&mut client, &[release("<kept@x>", 1)], 1).unwrap();
        let id: i64 = client.query_one("select id from releases", &[]).unwrap().get(0);
        {
            let mut tx = client.transaction().unwrap();
            crate::pg::release_writer::save_in(&mut tx, &[release("<lost@x>", 2)], 2).unwrap();
            assert_eq!(store.has(&[(id, b"<lost@x>")]).unwrap(), vec![true], "written before PostgreSQL commits");
            // dropped without a commit: PostgreSQL rolls the save back
        }
        // The next save settles it, so the same article is new again and counted once.
        let replay = crate::pg::release_writer::save(&mut client, &[release("<lost@x>", 2)], 3);
        let row = client.query_one("select parts, complete from releases", &[]).unwrap();
        if registered_here {
            crate::article_local::unregister(&schema.name);
        }
        assert_eq!(replay.unwrap().parts, 1);
        assert_eq!((row.get::<_, i64>(0), row.get::<_, bool>(1)), (2, true));
        assert_eq!(store.has(&[(id, b"<kept@x>"), (id, b"<lost@x>")]).unwrap(), vec![true, true]);
    }

    #[test]
    fn a_catalogue_names_its_store_and_refuses_another() {
        let Some(schema) = crate::pg::testing::Schema::native_writer() else { return };
        if crate::article_local::of_schema(&schema.name).is_some() {
            crate::article_local::unregister(&schema.name);
        }
        let mut owner = postgres::Client::connect(&schema.url, postgres::NoTls).unwrap();
        owner.batch_execute(&format!("set search_path to \"{}\"", schema.name)).unwrap();
        let stop = AtomicBool::new(false);
        assert!(ensure_writer(&mut owner, &schema.name, &stop).unwrap().is_none(), "nothing configured, nothing named");
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        crate::article_local::register(&schema.name, Store::open_writer(first.path(), "test").unwrap()).unwrap();
        let store = ensure_writer(&mut owner, &schema.name, &stop).unwrap().unwrap();
        assert_eq!(named(&mut owner).unwrap(), store.meta("id").unwrap());
        assert!(ensure_writer(&mut owner, &schema.name, &stop).is_ok(), "the same store again");
        crate::article_local::unregister(&schema.name);
        // Turned off again, or an emptied store put in its place: the counts would be added twice.
        assert!(ensure_writer(&mut owner, &schema.name, &stop).is_err());
        crate::article_local::register(&schema.name, Store::open_writer(second.path(), "test").unwrap()).unwrap();
        let refused = ensure_writer(&mut owner, &schema.name, &stop);
        crate::article_local::unregister(&schema.name);
        assert!(refused.is_err());
    }
}

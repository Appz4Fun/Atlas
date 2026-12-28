//! The schema's versions, applied in order, each in its own transaction. `schema_migrations` notes each one
//! applied; an advisory lock keyed on the schema lets only one process migrate at a time, so two starting at once
//! don't both apply the same version. A migration is never edited once released: a change is a new version.

use postgres::Client;

/// Every migration, in order: (version, name, SQL).
pub const MIGRATIONS: &[(i32, &str, &str)] = &[
    (1, "main", include_str!("migrations/0001_main.sql")),
    (2, "header_blocks", include_str!("migrations/0002_header_blocks.sql")),
    (3, "release_writer", include_str!("migrations/0003_release_writer.sql")),
    (4, "main_compat", include_str!("migrations/0004_main_compat.sql")),
    (5, "queue_claim", include_str!("migrations/0005_queue_claim.sql")),
    (6, "linker", include_str!("migrations/0006_linker.sql")),
    (7, "ext", include_str!("migrations/0007_ext.sql")),
    (8, "history_catalog", include_str!("migrations/0008_history_catalog.sql")),
    (9, "native_stage", include_str!("migrations/0009_native_stage.sql")),
    (10, "valuable_caches", include_str!("migrations/0010_valuable_caches.sql")),
    (11, "native_workers", include_str!("migrations/0011_native_workers.sql")),
    (12, "media_trakt_identity", include_str!("migrations/0012_media_trakt_identity.sql")),
    (13, "repair_utc", include_str!("migrations/0013_repair_utc.sql")),
    (14, "statement_release_triggers", include_str!("migrations/0014_statement_release_triggers.sql")),
    (15, "writer_bumps_inputs", include_str!("migrations/0015_writer_bumps_inputs.sql")),
    (16, "helper_writers", include_str!("migrations/0016_helper_writers.sql")),
    (17, "metric_add_concurrent", include_str!("migrations/0017_metric_add_concurrent.sql")),
    (18, "metric_shards", include_str!("migrations/0018_metric_shards.sql")),
    (19, "word_queue_order", include_str!("migrations/0019_word_queue_order.sql")),
    (20, "chunk_resume", include_str!("migrations/0020_chunk_resume.sql")),
    (21, "metric_shards_64", include_str!("migrations/0021_metric_shards_64.sql")),
    (22, "save_sql_costs", include_str!("migrations/0022_save_sql_costs.sql")),
    (23, "subday_segments", include_str!("migrations/0023_subday_segments.sql")),
    (24, "recovery_queue", include_str!("migrations/0024_recovery_queue.sql")),
    (25, "explorer_predb", include_str!("migrations/0025_explorer_predb.sql")),
    (26, "chunk_heartbeat", include_str!("migrations/0026_chunk_heartbeat.sql")),
    (27, "chunk_resume_offsets", include_str!("migrations/0027_chunk_resume_offsets.sql")),
];

/// Bring the schema `schema` up to the last migration. Returns the versions applied now.
pub fn run(c: &mut Client, schema: &str) -> Result<Vec<i32>, postgres::Error> {
    let mut tx = c.transaction()?;
    let applied = run_in_transaction(&mut tx, schema)?;
    tx.commit()?;
    Ok(applied)
}

/// Apply migrations inside a caller's transaction so a staging import can commit schema and rows together.
pub(crate) fn run_in_transaction(
    tx: &mut postgres::Transaction<'_>,
    schema: &str,
) -> Result<Vec<i32>, postgres::Error> {
    assert!(super::valid_schema(schema), "schema {schema:?}");
    // held to the end of this transaction: a second process waits here, then finds the versions applied
    tx.execute("select pg_advisory_xact_lock(hashtext('atlas.migrate.' || $1))", &[&schema])?;
    // only made when missing: `create schema if not exists` needs the right to create schemas in the database even
    // when it's there, which a role given a schema made for it by hand hasn't got
    if tx.query_opt("select 1 from pg_namespace where nspname = $1", &[&schema])?.is_none() {
        tx.batch_execute(&format!("create schema \"{schema}\""))?;
    }
    tx.batch_execute(&format!(
        "set local search_path to \"{schema}\";
         create table if not exists schema_migrations (
             version    integer primary key,
             name       text not null,
             applied_at timestamptz not null default now()
         );"
    ))?;
    let done: Vec<i32> = tx.query("select version from schema_migrations", &[])?.iter().map(|r| r.get(0)).collect();
    let mut applied = Vec::new();
    for &(version, name, sql) in MIGRATIONS {
        if done.contains(&version) {
            continue;
        }
        tx.batch_execute(sql)?;
        tx.execute("insert into schema_migrations (version, name) values ($1, $2)", &[&version, &name])?;
        applied.push(version);
    }
    Ok(applied)
}

/// The highest version applied to `schema`, 0 for none.
pub fn version(c: &mut Client, schema: &str) -> Result<i32, postgres::Error> {
    let has = c.query_one(
        "select exists (select 1 from information_schema.tables where table_schema = $1 and table_name = 'schema_migrations')",
        &[&schema],
    )?;
    if !has.get::<_, bool>(0) {
        return Ok(0);
    }
    let row = c.query_one(&format!("select coalesce(max(version), 0) from \"{schema}\".schema_migrations"), &[])?;
    Ok(row.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_in_order_and_unique() {
        for w in MIGRATIONS.windows(2) {
            assert!(w[0].0 < w[1].0, "{} then {}", w[0].0, w[1].0);
        }
        assert_eq!(MIGRATIONS[0].0, 1);
    }

    #[test]
    fn migrating_twice_applies_each_version_once() {
        let Some(t) = crate::pg::testing::Schema::empty() else { return };
        let mut c = t.pool.get().unwrap();
        assert_eq!(version(&mut c, &t.name).unwrap(), 0);
        let all: Vec<i32> = MIGRATIONS.iter().map(|m| m.0).collect();
        assert_eq!(run(&mut c, &t.name).unwrap(), all);
        assert!(run(&mut c, &t.name).unwrap().is_empty());
        assert_eq!(version(&mut c, &t.name).unwrap(), *all.last().unwrap());
        // the main tables are there, constraints included
        c.execute("insert into groups (name) values ('a.b.c')", &[]).unwrap();
        assert!(c.execute("insert into groups (name) values ('a.b.c')", &[]).is_err(), "a group's name is unique");
    }

    #[test]
    fn fresh_stage_migration_refuses_nondefault_meta_and_occupied_workers() {
        let Some(t) = crate::pg::testing::Schema::empty() else { return };
        let mut c = t.pool.get().unwrap();
        c.batch_execute("create table schema_migrations(version integer primary key,name text not null,applied_at timestamptz not null default now())").unwrap();
        for &(version, name, sql) in MIGRATIONS.iter().filter(|migration| migration.0 < 9) {
            let mut tx = c.transaction().unwrap();
            tx.batch_execute(sql).unwrap();
            tx.execute("insert into schema_migrations(version,name) values($1,$2)", &[&version, &name]).unwrap();
            tx.commit().unwrap();
        }
        for (value, text) in [(Some(0i64), None), (Some(2), None), (None, None), (Some(1), Some("stale"))] {
            c.execute("update meta set value=$1,text_value=$2 where key='next_seq'", &[&value, &text]).unwrap();
            let error = run(&mut c, &t.name).expect_err("only canonical bootstrap meta is harmless");
            assert_eq!(error.code().map(|code| code.code()), Some("55000"));
            assert_eq!(version(&mut c, &t.name).unwrap(), 8);
        }
        c.execute("update meta set value=1,text_value=null where key='next_seq'", &[]).unwrap();
        c.execute("insert into meta(key,value) values('worker_cursor',0)", &[]).unwrap();
        assert_eq!(run(&mut c, &t.name).unwrap_err().code().map(|code| code.code()), Some("55000"));
        c.execute("delete from meta where key='worker_cursor'", &[]).unwrap();
        c.execute("insert into groups(name) values('example.group')", &[]).unwrap();
        assert_eq!(run(&mut c, &t.name).unwrap_err().code().map(|code| code.code()), Some("55000"));
        c.execute("delete from groups where name='example.group'", &[]).unwrap();
        let remaining =
            MIGRATIONS.iter().filter(|migration| migration.0 >= 9).map(|migration| migration.0).collect::<Vec<_>>();
        assert_eq!(run(&mut c, &t.name).unwrap(), remaining);
        assert_eq!(c.query_one("select value from meta where key='next_seq'", &[]).unwrap().get::<_, i64>(0), 1);
    }

    #[test]
    fn two_processes_migrating_at_once_both_succeed() {
        let Some(t) = crate::pg::testing::Schema::empty() else { return };
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (url, name) = (t.url.clone(), t.name.clone());
                std::thread::spawn(move || {
                    let mut c = postgres::Client::connect(&url, postgres::NoTls).unwrap();
                    run(&mut c, &name).unwrap().len()
                })
            })
            .collect();
        let applied: usize = threads.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(applied, MIGRATIONS.len(), "each version applied by exactly one of them");
    }

    #[test]
    #[ignore = "requires isolated PostgreSQL; verifies migrated ASCII sidecar index and real lookup/rollback"]
    fn native_sidecar_ascii_lookup_has_matching_ordered_migration_index() {
        let schema = crate::pg::testing::Schema::new().expect("explicit isolated PostgreSQL required");
        let mut client = schema.pool.get().unwrap();
        let index=client.query_one("select i.indisvalid,i.indisready from pg_index i join pg_class c on c.oid=i.indexrelid join pg_namespace n on n.oid=c.relnamespace where n.nspname=$1 and c.relname='native_sidecars_ascii_name'",&[&schema.name]).unwrap();
        assert!(index.get::<_, bool>(0) && index.get::<_, bool>(1), "migration must install a usable index");
        let mut tx = client.transaction().unwrap();
        for (id, name, at) in [
            (1i64, Some("Ascii.Title"), 10i64),
            (2, Some("ASCII.TITLE"), 20),
            (3, Some("ascii.title"), 20),
            (4, Some("ÄSCII.TITLE"), 30),
            (5, Some("äscii.title"), 40),
            (6, None, 50),
        ] {
            tx.execute("insert into sidecars(release_id,name,group_name,kind,release_name,at) values($1,'info','alt.binaries.test','nfo',$2,$3)",&[&id,&name,&at]).unwrap();
        }
        let query = "select release_id from sidecars where translate(release_name,'ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz') collate \"C\"=translate($1,'ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz') collate \"C\" and release_id<>$2 and octet_length(group_name)<=$3 order by at desc,release_id desc";
        let lookup = |tx: &mut postgres::Transaction<'_>, name: &str| -> Vec<i64> {
            tx.query(query, &[&name, &99i64, &512i32]).unwrap().iter().map(|row| row.get(0)).collect()
        };
        assert_eq!(lookup(&mut tx, "aScIi.TiTlE"), vec![3, 2, 1]);
        assert_eq!(lookup(&mut tx, "Äscii.Title"), vec![4], "ASCII NOCASE must not fold non-ASCII letters");
        assert_eq!(lookup(&mut tx, "äscii.Title"), vec![5]);
        tx.batch_execute("savepoint changed; update sidecars set release_name='other' where release_id=3").unwrap();
        assert_eq!(lookup(&mut tx, "ascii.title"), vec![2, 1]);
        tx.batch_execute("rollback to changed").unwrap();
        assert_eq!(lookup(&mut tx, "ascii.title"), vec![3, 2, 1]);
        // This small fixture proves predicate/order index eligibility, not production-scale plan qualification.
        tx.batch_execute("set local enable_seqscan=off; set local enable_bitmapscan=off").unwrap();
        let plan = tx
            .query(&format!("explain {query}"), &[&"ascii.title", &99i64, &512i32])
            .unwrap()
            .iter()
            .map(|row| row.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plan.contains("native_sidecars_ascii_name"), "{plan}");
        assert!(!plan.contains("Sort"), "index must also provide the exact newest/tie ordering: {plan}");
    }
}

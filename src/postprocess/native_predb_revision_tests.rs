use super::*;
use crate::pg::{
    indexer_runtime::Runtime,
    stage_queue::{Claim, Queue, Settlement},
};
use std::sync::atomic::Ordering::Relaxed;

const MOVIE: &str = "Some.Movie.2019.1080p.WEB-DL.DD5.1.H264-GRP";
const MOVIE_KEY: i64 = 7_250_957_560_060_540_805;
const DONE: i64 = (1 << 16) | (1 << 24) | (1 << 32);

fn observed<T>(runtime: &Runtime, body: impl FnOnce(&mut postgres::Transaction<'_>) -> Result<T>) -> T {
    runtime
        .owner
        .with(|client| {
            let mut tx = client
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::RepeatableRead)
                .read_only(true)
                .start()?;
            tx.batch_execute("set local statement_timeout='3s'; set local lock_timeout='250ms'")?;
            let value = body(&mut tx)?;
            tx.commit()?;
            Ok(value)
        })
        .unwrap()
}
#[derive(Debug, PartialEq, Eq)]
struct Durable {
    revision: i64,
    state: Option<(i64, i64)>,
    category: Option<i64>,
    media: Option<(i64, i64)>,
    receipts: i64,
    queue: Option<(i64, i64, Option<i64>, Option<i64>)>,
}
fn durable(runtime: &Runtime, claim: &Claim) -> Durable {
    observed(runtime, |tx| {
        let id = claim.release_id();
        let revision = tx.query_one("select native_work_revision from releases where id=$1", &[&id])?.try_get(0)?;
        let state = tx
            .query_opt("select done,failed from pp_state where release_id=$1", &[&id])?
            .map(|r| Ok::<_, anyhow::Error>((r.try_get(0)?, r.try_get(1)?)))
            .transpose()?;
        let category = tx
            .query_opt("select category from release_category where release_id=$1", &[&id])?
            .map(|r| r.try_get(0))
            .transpose()?;
        let media = tx
            .query_opt("select kind,title_key from media_release where release_id=$1", &[&id])?
            .map(|r| Ok::<_, anyhow::Error>((r.try_get(0)?, r.try_get(1)?)))
            .transpose()?;
        let receipts = tx
            .query_one("select count(*) from native_operations where operation_id=$1", &[&&claim.operation_id()[..]])?
            .try_get(0)?;
        let queue = tx
            .query_opt(
                "select generation,work_serial,lease_token,lease_until from pp_queue where release_id=$1",
                &[&id],
            )?
            .map(|r| Ok::<_, anyhow::Error>((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?, r.try_get(3)?)))
            .transpose()?;
        Ok(Durable { revision, state, category, media, receipts, queue })
    })
}
fn unpublished(facts: &Durable) {
    assert_eq!((&facts.state, &facts.category, &facts.media, facts.receipts), (&None, &None, &None, 0));
}
fn classified(settlement: Settlement, facts: &Durable, runtime: &Runtime) {
    assert_eq!(
        (
            settlement,
            facts.state,
            facts.category,
            facts.media,
            facts.receipts,
            facts.queue.is_none(),
            runtime.owner.failure(),
            runtime.owner.stop.load(Relaxed)
        ),
        (Settlement::Applied, Some((DONE, 0)), Some(2040), Some((2, MOVIE_KEY)), 1, true, None, false),
        "durable movie classification after actual settlement: {facts:?}"
    );
}
fn superseded(facts: &Durable, before: &Durable) {
    unpublished(facts);
    assert_eq!(facts.revision, before.revision);
    let (generation, serial, _, _) = before.queue.unwrap();
    assert_eq!(facts.queue, Some((generation, serial + 1, None, None)));
}

fn save_movie(runtime: &Runtime, ordinal: usize) -> i64 {
    let release = crate::parser::Release {
        name: MOVIE.into(),
        group: "alt.binaries.movies".into(),
        poster: "fixture".into(),
        date: "Wed, 01 Jan 2020 00:00:00 +0000".into(),
        articles: (1..=2)
            .map(|part| crate::parser::Article {
                filename: Some("movie.mkv".into()),
                subject: format!("movie.mkv yEnc ({part}/2)"),
                message_id: format!("revision-{ordinal}-{part}@example.invalid"),
                part: Some(part),
                total_parts: Some(2),
                file_index: Some(1),
                file_total: Some(1),
                bytes: 1 << 20,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    runtime
        .owner
        .with(|client| {
            let saved = crate::pg::release_writer::save(client, &[release], 20)?;
            assert_eq!(saved, crate::pg::release_writer::SaveStats { releases: 1, files: 1, parts: 2 });
            Ok(client.query_one("select id from releases where name=$1", &[&MOVIE])?.try_get(0)?)
        })
        .unwrap()
}
fn runner(runtime: &Runtime) -> (tokio::runtime::Runtime, Runner) {
    let mut config = crate::config::Config::default();
    config.predb.enabled = true;
    config.category.enabled = true;
    config.media.parse = true;
    config.postprocess.min_size_bytes = 0;
    config.postprocess.min_files = 1;
    config.postprocess.settle_secs = 1;
    config.postprocess.complete_settle_secs = 1;
    let handle = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut runner =
        Runner::new(&runtime.owner, &config, Arc::new(crate::nntp::Pool::new(&[])), handle.handle().clone()).unwrap();
    let [parse, _, _] = crate::media::native_steps(&runtime.owner, &config).unwrap();
    let ordered: Vec<Arc<dyn Step>> =
        vec![Arc::new(crate::predb::step::PredbMatch), Arc::new(crate::category::CategoryStep::new()), parse];
    assert_eq!(ordered.iter().map(|s| s.rank()).collect::<Vec<_>>(), vec![300, 400, 500]);
    let mut enabled = 0;
    for step in &ordered {
        assert!(step.enabled(&config));
        assert_eq!(step.needs(), Needs::Database);
        enabled |= mask(step.id());
    }
    assert_eq!(enabled, DONE);
    runner.steps = Steps { ordered, enabled, database: enabled, network: 0, on_growth: enabled, stamps: Vec::new() };
    (handle, runner)
}
fn prepare(runtime: &Runtime, runner: &Runner, queue: &Queue, id: i64, now: i64) -> (Claim, Prepared, Durable) {
    let mut claims = queue.claim(now, 1, 60).unwrap();
    assert_eq!(claims.len(), 1);
    let claim = claims.remove(0);
    assert_eq!(claim.release_id(), id);
    let before = durable(runtime, &claim);
    unpublished(&before);
    let attempted = runner.stats.steps_done.load(Relaxed);
    let prepared = runner.database(&claim, claim.redo_mask(), now).unwrap();
    assert_eq!(runner.stats.steps_done.load(Relaxed) - attempted, 3, "all three real Steps must finish before import");
    assert_eq!(durable(runtime, &claim), before, "Prepared must buffer all classification and done writes");
    (claim, prepared, before)
}
fn now(runtime: &Runtime) -> i64 {
    observed(runtime, |tx| {
        Ok(tx.query_one("select greatest(coalesce(max(due_at),0),(select coalesce(max(touched_at),0) from files)) + 10 from pp_queue", &[])?.try_get(0)?)
    })
}
fn positive_control(runtime: &Runtime, ordinal: usize) {
    let id = save_movie(runtime, ordinal);
    let at = now(runtime);
    let (_handle, runner) = runner(runtime);
    let queue = Queue::for_owner(&runtime.owner).unwrap();
    let (claim, prepared, _) = prepare(runtime, &runner, &queue, id, at);
    let settlement = prepared.settle(&queue, &claim, at + 1).unwrap();
    let facts = durable(runtime, &claim);
    eprintln!(
        "PreDB revision phase=no-import settlement={settlement:?} durable={facts:?} owner={:?}",
        runtime.owner.failure()
    );
    classified(settlement, &facts, runtime);
    runtime.owner.with(|client| Ok(client.execute("delete from releases where id=$1", &[&id])?)).unwrap();
}

#[test]
fn no_import_control_persists_buffered_movie_classification() {
    crate::media::with_native_test_runtime(
        "postprocess::native::predb_revision_tests::no_import_control_persists_buffered_movie_classification",
        |runtime| {
            setup(runtime);
            positive_control(runtime, 0);
        },
    );
}
#[test]
fn matching_title_insert_supersedes_old_no_match_and_retry_applies() {
    crate::media::with_native_test_runtime(
        "postprocess::native::predb_revision_tests::matching_title_insert_supersedes_old_no_match_and_retry_applies",
        |runtime| {
            setup(runtime);
            let id = save_movie(runtime, 0);
            let at = now(runtime);
            let (_handle, runner) = runner(runtime);
            let queue = Queue::for_owner(&runtime.owner).unwrap();
            let (claim, prepared, before) = prepare(runtime, &runner, &queue, id, at);

            runtime
                .owner
                .with(|c| {
                    c.execute("insert into source_titles(id,title,nuked) values(1,$1,0)", &[&MOVIE])?;
                    c.execute("insert into source_keys values($1,1)", &[&crate::predb::keys::name_key(MOVIE)])?;
                    Ok(())
                })
                .unwrap();
            // The external import has changed neither header input nor the claim.
            assert_eq!(durable(runtime, &claim), before);
            assert_eq!(prepared.settle(&queue, &claim, at + 1).unwrap(), Settlement::Superseded);
            superseded(&durable(runtime, &claim), &before);
            let (retry, prepared, _) = prepare(runtime, &runner, &queue, id, at + 2);
            let settled = prepared.settle(&queue, &retry, at + 3).unwrap();
            classified(settled, &durable(runtime, &retry), runtime);
            observed(runtime, |tx| {
                let row=tx.query_one("select t.title from predb_match p join explorer_predb_titles t on t.id=p.title_id where p.release_id=$1", &[&id])?;
                assert_eq!(row.try_get::<_, String>(0)?, MOVIE);
                Ok(())
            });
        },
    );
}

fn setup(runtime: &Runtime) {
    runtime.owner.with(|c| {
        c.batch_execute("create table source_titles(id bigint primary key,title text,category text,size_bytes bigint,pre_at bigint,nuked bigint);
            create table source_keys(key bigint,title_id bigint,primary key(key,title_id));
            create view explorer_predb_titles as select * from source_titles;
            create view explorer_predb_title_keys as select * from source_keys")?;
        Ok(())
    }).unwrap();
}

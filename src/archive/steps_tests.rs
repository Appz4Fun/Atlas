use super::*;
use crate::archive::Password;
use std::sync::{Arc, atomic::AtomicBool};

#[test]
fn nested_nzb_combines_writes_and_reruns_but_junk_discards_the_other_result() {
    let outer = || Outcome {
        writes: vec![StepWrite::for_mutation(1, StepMutation::ClearContentFingerprint)],
        rerun: 1,
        ..Default::default()
    };
    let nested = || Outcome {
        matched: true,
        writes: vec![StepWrite::for_mutation(1, StepMutation::MarkPointed { name: "Fixture".into() })],
        rerun: 2,
        ..Default::default()
    };
    let merged = merge_nzb(outer(), nested());
    assert!(merged.matched);
    assert_eq!(merged.rerun, 3);
    assert_eq!(merged.writes.len(), 2);
    assert!(matches!(merged.writes[0].mutation(), StepMutation::ClearContentFingerprint));
    assert!(matches!(merged.writes[1].mutation(), StepMutation::MarkPointed { name } if name == "Fixture"));

    let junk = || Outcome { junk: Some(crate::junk::EXECUTABLE_INSIDE), ..Default::default() };
    for rejected in [merge_nzb(junk(), nested()), merge_nzb(outer(), junk())] {
        assert_eq!(rejected.junk, Some(crate::junk::EXECUTABLE_INSIDE));
        assert!(rejected.writes.is_empty());
        assert_eq!(rejected.rerun, 0);
        assert!(!rejected.matched);
    }
}

fn listing(name: &str) -> Listing {
    Listing { files: vec![InnerFile::new(name.into(), Some(100_000_000))], complete: true, ..Default::default() }
}

#[test]
fn stored_nzb_requires_a_named_entry_and_prefers_metadata_over_the_filename() {
    let entry = listing("Next.{{fallback}}.nzb");
    let body = |head: &str| {
        format!(
            r#"prefix<nzb>{head}<file subject="movie.mkv"><groups><group>alt.test</group></groups><segments><segment bytes="1" number="1">part@example.invalid</segment></segments></file></nzb>"#
        )
    };
    let plain = body("");
    assert!(nzb_stored_in(&listing("movie.mkv"), plain.as_bytes(), None).is_none());
    assert!(nzb_stored_in(&entry, b"prefix<nzb></nzb>", None).is_none());
    let (inside, hint) = nzb_stored_in(&entry, plain.as_bytes(), None).unwrap();
    assert_eq!(inside.files.len(), 1);
    assert_eq!(inside.files[0].name, "movie.mkv");
    assert_eq!(hint.as_deref(), Some("fallback"));
    let with_meta = body(r#"<head><meta type="password">explicit</meta></head>"#);
    let (_, hint) = nzb_stored_in(&entry, with_meta.as_bytes(), None).unwrap();
    assert_eq!(hint.as_deref(), Some("explicit"));
}

fn check_archive_writes(ctx: &StepCtx<'_>) {
    // Plan writes only. Each case sees the same unmodified catalogue.
    let plan = |source, listing, limits| finish_with_override(ctx, source, listing, None, None, false, limits).unwrap();
    let limits = ArchiveConfig::default();
    let movie = "Fixture.mkv";
    let good = plan(SOURCE_ZIP, listing(movie), &limits);
    assert!(good.matched);
    assert_eq!(good.rerun, RERUN_ON_INNER_FILES);
    let fingerprint = duplicates::content_fingerprint(std::iter::once((movie, Some(100_000_000)))).unwrap();
    let writes = good.writes.iter().map(|w| w.native_mutation_for(ctx.release().id).unwrap()).collect::<Vec<_>>();
    assert!(
        writes.iter().any(|m| matches!(m, StepMutation::SetContentFingerprint { content } if *content == fingerprint))
    );
    assert!(writes.iter().any(|m| matches!(m, StepMutation::SetArchivePassword { password: Password::No })));
    assert!(
        writes
            .iter()
            .any(|m| matches!(m, StepMutation::KeepArchiveFile { source: SOURCE_ZIP, file, .. } if file.name == movie))
    );
    assert!(
        writes
            .iter()
            .any(|m| matches!(m, StepMutation::AdjustArchiveNameBytes { delta } if *delta == movie.len() as i64 + 32))
    );

    for partial in [Listing { complete: false, ..listing(movie) }, Listing { damaged: true, ..listing(movie) }] {
        let outcome = plan(SOURCE_ZIP, partial, &limits);
        assert!(outcome.writes.iter().any(|w| matches!(w.mutation(), StepMutation::ClearContentFingerprint)));
        assert!(!outcome.writes.iter().any(|w| matches!(w.mutation(), StepMutation::SetContentFingerprint { .. })));
    }
    for (source, name) in [(SOURCE_NZB, movie), (SOURCE_PAR2, "Fixture.zip")] {
        let outcome = plan(source, listing(name), &limits);
        assert!(outcome.matched);
        assert!(!outcome.writes.iter().any(|w| matches!(
            w.mutation(),
            StepMutation::SetContentFingerprint { .. }
                | StepMutation::ClearContentFingerprint
                | StepMutation::SetArchivePassword { .. }
        )));
    }
    let rejected = plan(SOURCE_ZIP, listing("setup.exe"), &limits);
    assert_eq!(rejected.junk, Some(crate::junk::EXECUTABLE_INSIDE));
    assert!(rejected.writes.is_empty());

    let full = plan(SOURCE_ZIP, listing(movie), &ArchiveConfig { max_names_mb: 0, ..limits });
    assert!(!full.matched);
    assert_eq!(full.rerun, 0);
    assert!(full.writes.iter().any(|w| matches!(w.mutation(), StepMutation::ArchiveNamesOverQuota)));
    assert!(!full.writes.iter().any(|w| matches!(
        w.mutation(),
        StepMutation::ClearArchiveSource { .. }
            | StepMutation::KeepArchiveFile { .. }
            | StepMutation::AdjustArchiveNameBytes { .. }
    )));
}

#[test]
#[ignore = "requires an isolated PostgreSQL catalogue and native owner"]
fn native_zip_inventory_and_listing_decisions_need_no_body_fetches() {
    use crate::raw_store::native_pg_opensubtitles_cache_tests::{WorkerCase, native_worker_parent};
    native_worker_parent(WorkerCase::ArchiveListing);
}

#[test]
#[ignore = "requires an isolated PostgreSQL catalogue and native owner"]
fn posted_zip_is_listed_and_probed_then_restored_offline() {
    use crate::raw_store::native_pg_opensubtitles_cache_tests::{WorkerCase, native_worker_parent};
    native_worker_parent(WorkerCase::PostedZip);
}

async fn serve_zip(listener: std::net::TcpListener) {
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    loop {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::spawn(reply_with_zip(socket));
    }
}

async fn reply_with_zip(socket: tokio::net::TcpStream) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut socket = BufReader::new(socket);
    socket.get_mut().write_all(b"200 fixture\r\n").await.unwrap();
    let zip = stored_zip(b"Feature.mkv", b"fixture");
    let mut wire = format!("=ybegin line=256 size={} name=Fixture.zip\r\n", zip.len()).into_bytes();
    for byte in &zip {
        let mut encoded = byte.wrapping_add(42);
        if matches!(encoded, 0 | 10 | 13 | b'=') {
            wire.push(b'=');
            encoded = encoded.wrapping_add(64);
        }
        wire.push(encoded);
    }
    wire.extend_from_slice(format!("\r\n=yend size={}\r\n.\r\n", zip.len()).as_bytes());
    loop {
        let mut line = String::new();
        if socket.read_line(&mut line).await.unwrap() == 0 {
            break;
        }
        let out = socket.get_mut();
        match line.trim_end() {
            "AUTHINFO USER fixture" => {
                out.write_all(b"281 authenticated\r\n").await.unwrap();
                continue;
            }
            "BODY <zip@example.invalid>" => out.write_all(b"222 body\r\n").await.unwrap(),
            "ARTICLE <zip@example.invalid>" => {
                out.write_all(b"220 article\r\nUser-Agent: fixture\r\n\r\n").await.unwrap()
            }
            other => panic!("unexpected command {other}"),
        }
        out.write_all(&wire).await.unwrap();
    }
}

fn check_posted_zip(ctx: &mut StepCtx<'_>) {
    let list = ListStep { limits: Mutex::new(ArchiveConfig::default()), next_probe: Mutex::new(None) };
    let probe = crate::probe::ProbeStep::default();
    for online in [true, false] {
        ctx.lane_can_fetch = online;
        let before = ctx.used_bodies;
        let listed = list.run(ctx).unwrap();
        assert!(listed.matched);
        assert!(listed.writes.iter().any(|w| matches!(w.mutation(),
            StepMutation::KeepArchiveFile { source: SOURCE_ZIP, file, .. } if file.name == "Feature.mkv")));
        let probed = probe.run(ctx).unwrap();
        assert!(probed.matched);
        let info = probed
            .writes
            .iter()
            .find_map(|w| match w.mutation() {
                StepMutation::KeepProbe { json, .. } => {
                    Some(serde_json::from_str::<crate::probe::ProbeInfo>(json).unwrap())
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(info.file.as_deref(), Some("Fixture.zip"));
        assert_eq!(info.health.get("first"), Some(&true));
        let head = info.archive.unwrap();
        assert_eq!(head.name.as_deref(), Some("Feature.mkv"));
        assert_eq!(head.unpacked, Some(7));
        if online {
            assert!(ctx.used_bodies >= 2);
        } else {
            assert_eq!(ctx.used_bodies, before);
        }
    }
}

pub(crate) fn run_listing(native: &crate::pg::indexer_runtime::Runtime, posted: bool) {
    let (message, part, total) =
        if posted { ("<zip@example.invalid>", 1, 1) } else { ("<middle@example.invalid>", 2, 3) };
    let group = "alt.binaries.fixture";
    let id = native
        .owner
        .with(|client| {
            crate::pg::release_writer::save(
                client,
                &[crate::parser::Release {
                    name: "Fixture".into(),
                    group: group.into(),
                    articles: vec![crate::parser::Article {
                        filename: Some("Fixture.zip".into()),
                        message_id: message.into(),
                        part: Some(part),
                        total_parts: Some(total),
                        file_total: Some(1),
                        bytes: 100,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                1,
            )?;
            Ok(client.query_one("select id from releases", &[])?.get::<_, i64>(0))
        })
        .unwrap();
    let reads = crate::pg::stage_reads::StepReads::for_owner(&native.owner).unwrap();
    // BodyFetcher uses Handle::block_on, so the provider needs an independent I/O driver.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let mut servers = Vec::new();
    if posted {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut server =
            crate::config::UsenetServer::new("127.0.0.1", "fixture", "fixture", listener.local_addr().unwrap().port());
        server.connections = Some(1);
        server.ssl = Some(false);
        server.compress = Some(false);
        servers.push(server);
        runtime.spawn(serve_zip(listener));
    }
    let pool = Arc::new(crate::nntp::Pool::new(&servers).with_body_tries(Duration::from_secs(3), 0));
    let bodies = crate::postprocess::bodies::BodyFetcher::new(
        pool.clone(),
        runtime.handle().clone(),
        Arc::new(AtomicBool::new(false)),
        crate::config::PostprocessConfig { body_min_size_bytes: 0, ..Default::default() },
        Default::default(),
    );
    let mut ctx = StepCtx {
        release: ReleaseInfo { id, group: group.into(), name: "Fixture".into(), ..Default::default() },
        data: crate::postprocess::data::StepData::Native(&reads),
        facts: Vec::new(),
        bodies: &bodies,
        used_bodies: 0,
        deadline: Instant::now() + Duration::from_secs(5),
        lane_can_fetch: false,
        crcs: Vec::new(),
        pictures: false,
    };
    if posted {
        return check_posted_zip(&mut ctx);
    }
    let files = ctx.files().unwrap();
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert_eq!((file.filename.as_str(), file.expected, file.parts_seen), ("Fixture.zip", Some(3), 1));
    assert!(first_article(&ctx, file).unwrap().is_none());
    assert!(tail_articles(&ctx, file).unwrap().is_empty());
    for budget in [2, 3] {
        let mut left = budget;
        assert!(whole_file_within(&mut ctx, file, &mut left, 1024).unwrap().is_none());
        assert_eq!(left, budget);
    }
    check_archive_writes(&ctx);
    check_cached_extraction(&mut ctx);
    check_nested_zip(&mut ctx, files);
    check_restored_par2(&ctx);
    assert_eq!(ctx.used_bodies, 0);
    assert!(!pool.is_connected());
}

fn stored_zip(name: &[u8], payload: &[u8]) -> Vec<u8> {
    let (local, directory) = crate::archive::tests::zip_with(name, payload, 0, 0, &[], 20);
    let mut body = local.clone();
    body.extend_from_slice(&directory);
    body.extend_from_slice(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
    body.extend_from_slice(&(directory.len() as u32).to_le_bytes());
    body.extend_from_slice(&(local.len() as u32).to_le_bytes());
    body.extend_from_slice(&[0, 0]);

    body
}

fn check_nested_zip(ctx: &mut StepCtx<'_>, mut files: Vec<FileInfo>) {
    let payload = b"<nzb></nzb>";
    let body = stored_zip(b"inside.nzb", payload);
    files[0].expected = Some(1);
    let file = &files[0];
    let mut kept = Vec::new();
    let mut requests = 0;
    for probe in [true, false] {
        let head = Head { file, tail: file, probe };
        let (listing, mut posted) = zip_list(ctx, &head, &body, &mut requests, &mut kept).unwrap();
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[0].name, "inside.nzb");
        assert_eq!(posted.is_some(), !probe);
        for bytes in [payload.len() as u64 - 1, payload.len() as u64] {
            let mut left = follow::Budget { bytes, articles: 0 };
            let result = zip_nzb(ctx, &files, &listing, file, posted.as_mut(), &mut left, &mut kept).unwrap();
            if !probe && bytes == payload.len() as u64 {
                assert_eq!(result.as_deref(), Some(payload.as_slice()));
                assert_eq!(left.bytes, 0);
            } else {
                assert!(result.is_none());
                assert_eq!(left.bytes, bytes);
            }
        }
    }
    assert!(kept.is_empty());
}

fn check_restored_par2(ctx: &StepCtx<'_>) {
    use crate::raw_store::{SavedArchiveFile, SavedPar2};

    for (name, complete) in [("Feature.mkv", false), ("Feature.mkv", true), ("Feature.rar", true)] {
        let file = SavedArchiveFile {
            seq: 0,
            name: name.into(),
            size: Some(4096),
            source: SOURCE_PAR2,
            crc32: None,
            mtime: None,
            host_os: None,
        };
        let meta = SavedPar2 {
            covers_all: complete,
            posted: complete.then(|| vec![7; 32]),
            sizes: Some((1024, 4)),
            content_fp: Some(vec![9; 32]),
            inventory: None,
        };
        let outcome = restore_par2(ctx, vec![file], Some(meta), &ArchiveConfig::default()).unwrap();
        let writes = || outcome.writes.iter().map(|w| w.mutation());
        assert!(writes().any(|m| matches!(m, StepMutation::SetPar2Sizes { block: 1024, blocks: 4 })));
        assert_eq!(writes().any(|m| matches!(m, StepMutation::ClearPostedFingerprint)), !complete);
        assert_eq!(
            writes().any(|m| matches!(m, StepMutation::SetPostedFingerprint { posted } if posted == &[7; 32])),
            complete
        );
        // Even a complete inventory of volumes cannot identify the extracted content.
        assert_eq!(
            writes().any(|m| matches!(m, StepMutation::SetContentFingerprint { .. })),
            complete && name == "Feature.mkv"
        );
    }
}

fn check_cached_extraction(ctx: &mut StepCtx<'_>) {
    let limits = ArchiveConfig::default();
    let step = ListStep { limits: Mutex::new(limits.clone()), next_probe: Mutex::new(None) };
    // Missing volume one and no cache must not invent an archive listing.
    let cold = step.run(ctx).unwrap();
    assert!(!cold.matched && cold.writes.is_empty());
    let wrapper = finish(ctx, SOURCE_ZIP, listing("inside.nzb"), &limits).unwrap();
    let nested = Some((listing("Feature.mkv"), Some("fixture-key".into())));
    let fresh = with_nzb(ctx, wrapper, nested, false, true, false, &limits).unwrap();
    let restored = step.run(ctx).unwrap();
    for outcome in [fresh, restored] {
        assert!(outcome.matched);
        assert_eq!(outcome.rerun, RERUN_ON_INNER_FILES);
        for (source, name) in [(SOURCE_ZIP, "inside.nzb"), (SOURCE_NZB, "Feature.mkv")] {
            assert!(outcome.writes.iter().any(|w| matches!(w.mutation(),
                StepMutation::KeepArchiveFile { source: actual, file, .. } if *actual == source && file.name == name)));
        }
        assert!(outcome.writes.iter().any(|w| matches!(w.mutation(),
            StepMutation::SetNfoPassword { password } if password == "fixture-key")));
    }
}

#[test]
fn opaque_volume_reads_past_a_recovery_slice() {
    use md5::{Digest, Md5};
    let mut body = vec![0; PROBE_PREFIX + 64];
    let len = body.len() as u64;
    body[..8].copy_from_slice(b"PAR2\0PKT");
    body[8..16].copy_from_slice(&len.to_le_bytes());
    body[32..48].fill(1);
    body[48..64].copy_from_slice(b"PAR 2.0\0RecvSlic");
    let digest = Md5::digest(&body[32..]);
    body[16..32].copy_from_slice(&digest);
    body.extend(par2::file_desc_packet("feature.mkv", 10_595_000_000));
    let prefix = &body[..PROBE_PREFIX];
    assert!(matches!(identify(prefix), Format::Par2));
    assert!(par2::inventory(prefix).files.is_empty());
    let got = probe_inventory(prefix, || Ok(Some(par2::inventory(&body)))).unwrap();
    assert_eq!(got.files.len(), 1);
    assert_eq!(got.files[0].name, "feature.mkv");
}

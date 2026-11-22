//! Archive inspection through the stage, on the mock server. Every body count is exact.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use atlas::archive::Password;
use atlas::archive::steps::next_probe_slot;
use atlas::archive::store::{InnerFileRow, inner_files, password};
use atlas::archive::testkit::*;
use atlas::config::{ArchiveConfig, CategoryConfig, Config, MediaConfig, NamingConfig, PostprocessConfig};
use atlas::indexer::shared_db;
use atlas::nntp::Pool;
use atlas::parser::{Article, Release};
use atlas::postprocess::step::{Needs, Step, StepId, mask};
use atlas::postprocess::{Stage, StageParams, steps};
use atlas::{db, store};
use common::stage::*;
use common::{Post, Server, mock, par2_file_desc, post, spawn_server, yenc_body, yenc_lined};

const ARTICLE: i64 = 700_000;
const PAR2_DONE: i64 = mask(StepId(1));
const LIST_DONE: i64 = mask(StepId(2));
const NFO_DONE: i64 = mask(StepId(9));

/// A release and what the server holds for it, numbered in the order they're added.
#[derive(Default)]
struct Shape {
    articles: Vec<Article>,
    posts: Vec<Post>,
    name: String,
    obfuscated: bool,
    display_name: Option<String>,
}

fn shape(name: &str) -> Shape {
    Shape { name: name.into(), ..Default::default() }
}

impl Shape {
    fn obfuscated(mut self) -> Self {
        self.obfuscated = true;
        self
    }

    fn named(mut self, display_name: &str) -> Self {
        self.display_name = Some(display_name.into());
        self
    }

    fn sized(mut self, file: &str, part: i64, parts: i64, bytes: i64, body: Vec<Vec<u8>>) -> Self {
        let number = self.posts.len() as u64 + 1;
        let id = format!("<msg{number}@mock>");
        self.articles.push(Article { bytes, ..article(file, part, parts, &id) });
        self.posts.push(post(number, &format!("\"{file}\" yEnc ({part}/{parts})"), bytes as u64, body));
        self
    }

    fn add(self, file: &str, part: i64, parts: i64, body: Vec<Vec<u8>>) -> Self {
        self.sized(file, part, parts, ARTICLE, body)
    }

    /// one article, whose body the test means to read
    fn one(self, file: &str, data: &[u8]) -> Self {
        self.add(file, 1, 1, yenc_body(file, data))
    }

    /// an article nothing should fetch: as an empty body it would list nothing
    fn dark(self, file: &str, part: i64, parts: i64) -> Self {
        self.add(file, part, parts, vec![])
    }

    fn release(&self) -> Release {
        Release {
            name: self.name.clone(),
            group: STAGE_GROUP.into(),
            articles: self.articles.clone(),
            size: self.articles.iter().map(|a| a.bytes).sum(),
            is_obfuscated: self.obfuscated,
            display_name: self.display_name.clone(),
            complete: false,
            ..Default::default()
        }
    }
}

fn config() -> Config {
    Config {
        postprocess: PostprocessConfig {
            body_min_size_bytes: 0,
            body_fetches_per_minute: 60_000,
            // posts stand for their sets here: a 900 part file with one article is enough
            min_completion_percent: 0,
            ..quick_config()
        },
        // the fixtures' names are for these steps to judge, see tests/naming_stage.rs
        naming: NamingConfig { enabled: false, ..Default::default() },
        category: CategoryConfig { enabled: false, ..Default::default() },
        media: MediaConfig { parse: false, ..Default::default() },
        ..Config::default()
    }
}

fn start_with(h: &mut Harness, port: u16, config: Config, steps: Vec<Arc<dyn Step>>) {
    let pool = Arc::new(Pool::new(&[mock(port, "secret", 4, 1)]));
    let conn = db::open_at(&h.main).unwrap();
    h.stage = Some(Stage::start(StageParams {
        main: h.main.clone(),
        db: shared_db(conn),
        pool,
        config,
        steps,
        handle: h.runtime.handle().clone(),
    }));
}

/// the release saved and the stage started on it, with the server holding its posts
fn serve(h: &mut Harness, shape: &Shape, config: Config) -> Arc<Server> {
    h.save(&[shape.release()]);
    let state = Server::new(shape.posts.clone());
    let port = spawn_server(state.clone());
    start_with(h, port, config, steps::all());
    state
}

/// through the stage: its queue row gone, and nothing it waits on the network for
fn settled(h: &Harness, name: &str) {
    let id = h.id_of(name);
    wait_for("the release to settle", || {
        let conn = h.shard();
        let queued: i64 =
            conn.query_row("select count(*) from pp_queue where release_id = ?", [id], |r| r.get(0)).unwrap();
        let waiting = h.bits(name).is_some_and(|(_, _, net)| net == Some(1));
        queued == 0 && !waiting
    });
}

fn bodies(state: &Server) -> usize {
    state.bodies_sent.load(Ordering::SeqCst)
}

fn rows(h: &Harness, name: &str) -> Vec<InnerFileRow> {
    inner_files(&h.shard(), h.id_of(name)).unwrap()
}

fn names(h: &Harness, name: &str) -> Vec<String> {
    rows(h, name).into_iter().map(|r| r.name).collect()
}

fn pass(h: &Harness, name: &str) -> Option<Password> {
    password(&h.shard(), h.id_of(name)).unwrap()
}

fn naming(h: &Harness, name: &str) -> (Option<String>, Option<i64>) {
    h.shard()
        .query_row("select display_name, name_source from releases where name = ?", [name], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap()
}

fn a_rar5(name: &str) -> Vec<u8> {
    rar5(&[r5_main(), r5_file(2, 4, name.as_bytes(), &[], b"hello"), r5_end()])
}

fn a_rar4(name: &str) -> Vec<u8> {
    rar4(&[r4_main(0), r4_file(0, name.as_bytes(), b"hello"), r4_end()])
}

/// a 7z of `payload` zeros, cut after its start header
fn a_7z(payload: usize) -> (Vec<u8>, Vec<u8>) {
    let whole = sz_encoded(&vec![0u8; payload], &["Inner.Movie.2024.mkv", "Inner.Movie.2024.nfo"]);
    let (head, tail) = whole.split_at(40);
    (head.to_vec(), tail.to_vec())
}

fn par2_of(names: &[&str]) -> Vec<u8> {
    names.iter().flat_map(|n| par2_file_desc(n, 1000)).collect()
}

/// a whole set's list of one file: its Main packet and the file's, as `par2_file_desc` writes it
fn whole_set_of(name: &str) -> Vec<u8> {
    let mut main = b"PAR2\0PKT".to_vec();
    main.extend_from_slice(&(64u64 + 12 + 16).to_le_bytes());
    main.extend_from_slice(&[0u8; 32]);
    main.extend_from_slice(b"PAR 2.0\0Main\0\0\0\0");
    main.extend_from_slice(&1000u64.to_le_bytes());
    main.extend_from_slice(&1u32.to_le_bytes());
    main.extend_from_slice(&[7u8; 16]);
    [main, par2_file_desc(name, 1000)].concat()
}

#[test]
fn a_named_rar_set_reads_only_the_first_article_of_the_first_volume() {
    let mut h = fresh();
    let s = shape("x")
        .dark("x.part03.rar", 1, 3)
        .dark("x.part03.rar", 2, 3)
        .dark("x.part03.rar", 3, 3)
        .add("x.part01.rar", 1, 3, yenc_body("x.part01.rar", &a_rar5("Inner.mkv")))
        .dark("x.part01.rar", 2, 3)
        .dark("x.part01.rar", 3, 3)
        .dark("x.part02.rar", 1, 3)
        .dark("x.part02.rar", 2, 3)
        .dark("x.part02.rar", 3, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    let found = rows(&h, "x");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].source, 2);
    assert_eq!(pass(&h, "x"), Some(Password::No));
}

#[test]
fn rar4_records_its_source() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar4("Inner.mkv")).dark("x.r00", 1, 2);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(rows(&h, "x")[0].source, 2);
}

#[test]
fn a_zip_reads_its_head_and_last_article() {
    let mut h = fresh();
    let whole = zip_of(&[("Inner.nfo", b"note"), ("Inner.mkv", b"hello world")]);
    let (head, tail) = whole.split_at(40);
    let s = shape("x").add("x.zip", 1, 2, yenc_body("x.zip", head)).add("x.zip", 2, 2, yenc_body("x.zip", tail));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2);
    let found = rows(&h, "x");
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|r| r.source == 4));
}

#[test]
fn a_one_article_zip_is_one_body() {
    let mut h = fresh();
    let whole = zip_of(&[("Inner.nfo", b"note"), ("Inner.mkv", b"hello world")]);
    let s = shape("x").one("x.zip", &whole);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(rows(&h, "x").len(), 2);
}

/// a ZIP posted as one file in articles of `piece` bytes, each its own yEnc part
fn posted_in_pieces(mut s: Shape, file: &str, data: &[u8], piece: usize) -> Shape {
    let pieces = data.len().div_ceil(piece) as i64;
    for (i, chunk) in data.chunks(piece).enumerate() {
        s = s.add(file, i as i64 + 1, pieces, yenc_body(file, chunk));
    }
    s
}

/// a ZIP of a 300 KB sample and 2,000 episodes: its directory is about 140 KB, longer than one article
fn a_zip_of_many() -> Vec<u8> {
    let names: Vec<String> =
        (0..2_000).map(|i| format!("Some.Show.S{:02}E{:03}.1080p.WEB.mkv", i / 100, i % 100)).collect();
    let sample = vec![9u8; 300_000];
    let mut files: Vec<(&str, &[u8])> = vec![("Some.Show.Sample.mkv", &sample)];
    files.extend(names.iter().map(|n| (n.as_str(), &b"x"[..])));
    zip_of(&files)
}

#[cfg(feature = "zip")]
#[test]
fn a_zip_directory_longer_than_its_last_article_is_read_from_the_articles_it_spans() {
    const PIECE: usize = 64 << 10;
    let whole = a_zip_of_many();
    let mut h = fresh();
    let s = shape("x").one("x.zip", &whole);
    serve(&mut h, &s, config());
    settled(&h, "x");
    let all = rows(&h, "x");
    // the directory's first entry, which the last article alone doesn't hold
    assert!(all.iter().any(|r| r.name == "Some.Show.S00E000.1080p.WEB.mkv"), "{all:?}");

    let mut h = fresh();
    let s = posted_in_pieces(shape("x"), "x.zip", &whole, PIECE);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(rows(&h, "x"), all);
    // the first and last articles, then the ones from where the directory (or zipview's read of the end) starts up
    // to the last; none holding only the files before it
    let directory = whole.len() - 22 - whole.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    let from = (whole.len() - (directory + 22).max(65_557 + 76)) / PIECE + 1;
    let pieces = whole.len().div_ceil(PIECE);
    assert!(from > 4, "{from}");
    assert_eq!(bodies(&state), 2 + (pieces - from), "{pieces} articles, from {from}");
}

#[test]
fn an_nzb_in_a_small_zip_is_read_by_range_as_it_reads_whole() {
    const PIECE: usize = 64 << 10;
    let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let whole = zip_of(&[("big.bin", &big), ("Pointed.At.nzb", &an_nzb(POINTED_AT))]);
    let mut h = fresh();
    serve(&mut h, &shape("x").one("x.zip", &whole), config());
    settled(&h, "x");
    let read_whole = rows(&h, "x");
    assert!(read_whole.iter().any(|r| r.source == 5), "{read_whole:?}");

    let mut h = fresh();
    let state = serve(&mut h, &posted_in_pieces(shape("x"), "x.zip", &whole, PIECE), config());
    settled(&h, "x");
    assert_eq!(rows(&h, "x"), read_whole);
    // the first and last, and the last but one that zipview's read of the end reaches: none of big.bin's others
    assert_eq!(bodies(&state), 3, "of {}", whole.len().div_ceil(PIECE));
}

#[test]
fn a_zip_whose_ranged_read_fails_is_read_whole_without_fetching_an_article_twice() {
    const PIECE: usize = 64 << 10;
    let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let whole = zip_of(&[("big.bin", &big), ("Pointed.At.nzb", &an_nzb(POINTED_AT))]);
    let mut h = fresh();
    serve(&mut h, &shape("x").one("x.zip", &whole), config());
    settled(&h, "x");
    let read_whole = rows(&h, "x");
    assert!(read_whole.iter().any(|r| r.source == 5), "{read_whole:?}");

    // the last but one shorter than the others: the first and last say a length the file isn't, and the range read
    // of the end stops on that piece
    let front = whole.len() / PIECE - 1;
    let remaining = whole.len() - front * PIECE;
    let last = remaining / 2;
    let short = remaining - last;
    assert!(short < PIECE && last < short, "{short} {last}");
    let n = front as i64 + 2;
    let mut s = shape("x");
    for (i, chunk) in whole[..front * PIECE].chunks(PIECE).enumerate() {
        s = s.add("x.zip", i as i64 + 1, n, yenc_body("x.zip", chunk));
    }
    let (second_last, tail) = whole[front * PIECE..].split_at(short);
    s = s.add("x.zip", n - 1, n, yenc_body("x.zip", second_last)).add("x.zip", n, n, yenc_body("x.zip", tail));
    let mut h = fresh();
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(rows(&h, "x"), read_whole);
    // each article once: the last but one the range read fetched is the whole read's, not fetched again
    assert_eq!(bodies(&state), n as usize);
}

#[test]
fn an_encoded_7z_reads_its_head_and_tail() {
    let mut h = fresh();
    let (head, tail) = a_7z(1_000);
    let s = shape("x").add("x.7z", 1, 2, yenc_body("x.7z", &head)).add("x.7z", 2, 2, yenc_body("x.7z", &tail));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2);
    let found = rows(&h, "x");
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|r| r.source == 3));
}

#[test]
fn encrypted_headers_are_passworded_not_failed() {
    let packed = vec![0xaa; 64];
    let sz = sz_wrap(&packed, &sz_encrypted_header(0, packed.len() as u64));
    let rar4_locked = [rar4(&[r4_main(0x0080)]), vec![0xaa; 64]].concat();
    let rar5_locked = [rar5(&[r5_crypt_header()]), vec![0xaa; 64]].concat();
    for (file, body) in [("x.rar", rar5_locked), ("x.rar", rar4_locked), ("x.7z", sz)] {
        let mut h = fresh();
        let s = shape("x").one(file, &body);
        serve(&mut h, &s, config());
        settled(&h, "x");
        assert_eq!(pass(&h, "x"), Some(Password::Yes), "{file}");
        assert!(rows(&h, "x").is_empty());
        let (done, failed, _) = h.bits("x").unwrap();
        assert_ne!(done & LIST_DONE, 0);
        assert_eq!(failed, 0);
        assert_eq!(h.field("x", "net_attempts"), 0);
    }
}

#[test]
fn a_missing_first_article_moves_to_the_next_rar_volume() {
    let mut h = fresh();
    let s = shape("x")
        .dark("x.part01.rar", 2, 3)
        .dark("x.part01.rar", 3, 3)
        .add("x.part02.rar", 1, 3, yenc_body("x.part02.rar", &a_rar5("Inner.mkv")))
        .dark("x.part02.rar", 2, 3)
        .dark("x.part02.rar", 3, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(rows(&h, "x").len(), 1);
}

#[test]
fn a_7z_header_split_across_two_articles_takes_a_second_tail() {
    let mut h = fresh();
    let (head, tail) = a_7z(1_000);
    let (second, last) = tail.split_at(tail.len() - 20);
    let s = shape("x").add("x.7z", 1, 3, yenc_body("x.7z", &head)).add("x.7z", 2, 3, yenc_body("x.7z", second)).add(
        "x.7z",
        3,
        3,
        yenc_body("x.7z", last),
    );
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 3);
    assert_eq!(rows(&h, "x").len(), 2);
}

#[test]
fn a_7z_whose_last_article_isnt_indexed_is_maybe() {
    let mut h = fresh();
    let (head, tail) = a_7z(1_000);
    let s = shape("x").add("x.7z", 1, 3, yenc_body("x.7z", &head)).add("x.7z", 2, 3, yenc_body("x.7z", &tail));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(pass(&h, "x"), Some(Password::Maybe));
    assert!(rows(&h, "x").is_empty());
}

#[test]
fn a_random_named_set_is_probed_by_magic() {
    let mut h = fresh();
    let big = rar5(&[r5_main(), r5_file(2, 4, b"Real.Movie.2024.mkv", &[], &vec![7u8; 1 << 20]), r5_end()]);
    let s = shape("a1B2c3D4e5F6g7H8i9J0").obfuscated().add("a1B2c3D4e5F6g7H8i9J0", 1, 900, yenc_lined("x", &big)).dark(
        "k9L8m7N6o5P4q3R2s1T0",
        1,
        500,
    );
    let state = serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 1);
    let found = rows(&h, &s.name);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].source, 2);
    assert_eq!(found[0].name, "Real.Movie.2024.mkv");
    assert_eq!(naming(&h, &s.name), (Some("Real.Movie.2024.mkv".into()), Some(15)));
    assert!(state.accepted.load(Ordering::SeqCst) >= 1);
}

#[test]
fn probing_stops_at_its_cap() {
    let mut h = fresh();
    let mut s = shape("a1B2c3D4e5F6g7H8i9J0");
    for i in 0..5 {
        s = s.add(&format!("r{i}a8Z3q9W7"), 1, 900 - i, yenc_lined("x", b"no magic here"));
    }
    let mut two = config();
    two.archive.probe_files = 2;
    let state = serve(&mut h, &s, two);
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 2);
    assert!(rows(&h, &s.name).is_empty());
    assert_ne!(h.bits(&s.name).unwrap().0 & LIST_DONE, 0);
}

#[test]
fn probe_slots_are_spaced() {
    let now = Instant::now();
    let gap = Duration::from_secs(1);
    let mut next = None;
    assert_eq!(next_probe_slot(&mut next, now, gap), now);
    assert_eq!(next, Some(now + gap));
    assert_eq!(next_probe_slot(&mut next, now, gap), now + gap);
    let later = now + Duration::from_secs(60);
    assert_eq!(next_probe_slot(&mut next, later, gap), later);
}

#[test]
fn a_7z_found_by_a_probe_gets_its_own_tail() {
    let mut h = fresh();
    let (head, tail) = a_7z(1_000);
    let s = shape("a1B2c3D4e5F6g7H8i9J0")
        .add("a1B2c3D4e5F6g7H8i9J0", 1, 3, yenc_lined("x", &head))
        .dark("a1B2c3D4e5F6g7H8i9J0", 2, 3)
        .add("a1B2c3D4e5F6g7H8i9J0", 3, 3, yenc_body("x", &tail));
    let state = serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 2);
    assert_eq!(rows(&h, &s.name).len(), 2);
}

#[test]
fn a_probed_7z_longer_than_its_file_doesnt_fetch_a_tail() {
    let mut h = fresh();
    let (head, _) = a_7z(100_000);
    let s = shape("a1B2c3D4e5F6g7H8i9J0").sized("a1B2c3D4e5F6g7H8i9J0", 1, 3, 100, yenc_lined("x", &head)).sized(
        "a1B2c3D4e5F6g7H8i9J0",
        3,
        3,
        100,
        vec![],
    );
    let state = serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 1);
    assert_eq!(pass(&h, &s.name), Some(Password::Maybe));
}

#[test]
fn an_image_found_by_a_probe_stops_the_release() {
    let mut h = fresh();
    let jpeg = [&[0xff, 0xd8, 0xff, 0xe0][..], &vec![1u8; 1 << 20]].concat();
    let s = shape("a1B2c3D4e5F6g7H8i9J0").add("a1B2c3D4e5F6g7H8i9J0", 1, 900, yenc_lined("x", &jpeg)).add(
        "k9L8m7N6o5P4q3R2s1T0",
        1,
        500,
        yenc_lined("x", &a_rar5("Inner.mkv")),
    );
    let state = serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 1);
    assert!(rows(&h, &s.name).is_empty());
}

#[test]
fn random_named_single_articles_are_never_probed() {
    for parts in [1, 2] {
        let mut h = fresh();
        let s =
            shape("a1B2c3D4e5F6g7H8i9J0").add("a1B2c3D4e5F6g7H8i9J0", 1, parts, yenc_lined("x", &a_rar5("Inner.mkv")));
        let state = serve(&mut h, &s, config());
        settled(&h, &s.name);
        assert_eq!(bodies(&state), 0, "{parts}");
        assert!(rows(&h, &s.name).is_empty());
    }
}

#[test]
fn image_named_files_are_never_fetched() {
    for mkv in [true, false] {
        let mut h = fresh();
        let mut s = shape("x").add("x.jpg", 1, 3, yenc_lined("x", &a_rar5("Inner.mkv")));
        if mkv {
            s = s.dark("x.mkv", 1, 3);
        }
        let state = serve(&mut h, &s, config());
        settled(&h, "x");
        assert_eq!(bodies(&state), 0);
    }
}

#[test]
fn a_release_named_as_an_image_runs_no_step() {
    let mut h = fresh();
    let s = shape("IMG_0001.jpg").add("a1B2c3D4e5F6g7H8i9J0", 1, 500, yenc_lined("x", &a_rar5("Inner.mkv"))).dark(
        "a1B2c3D4e5F6g7H8i9J0",
        2,
        500,
    );
    let state = serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 0);
    // no step applies, soo it may have no row at all
    let (done, net) = h.bits(&s.name).map_or((0, None), |(done, _, net)| (done, net));
    assert_eq!(net, None);
    assert_eq!(done & (PAR2_DONE | LIST_DONE | NFO_DONE), 0);
}

#[test]
fn a_release_under_the_body_minimum_gets_no_body() {
    let mut h = fresh();
    let mut under = config();
    under.postprocess.body_min_size_bytes = 1 << 20;
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    let state = serve(&mut h, &s, under);
    settled(&h, "x");
    assert_eq!(bodies(&state), 0);
    assert!(rows(&h, "x").is_empty());
}

#[test]
fn a_named_rar_that_is_really_7z_goes_by_its_bytes() {
    let mut h = fresh();
    let (head, tail) = a_7z(10);
    let s = shape("x").one("x.rar", &[head, tail].concat());
    serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(rows(&h, "x")[0].source, 3);
}

#[test]
fn a_named_rar_with_junk_records_nothing() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", b"nothing a parser knows");
    serve(&mut h, &s, config());
    settled(&h, "x");
    assert!(rows(&h, "x").is_empty());
    assert_eq!(pass(&h, "x"), None);
}

#[test]
fn a_par2_set_is_listed_and_named() {
    let mut h = fresh();
    let body =
        par2_of(&["Real.Show.part01.rar", "Real.Show.part02.rar", "Real.Show.part03.rar", "Real.Show.S01E01.mkv"]);
    let s = shape("x").one("x.par2", &body).dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    let found = rows(&h, "x");
    assert_eq!(found.len(), 2, "volumes collapse: {found:?}");
    assert!(found.iter().all(|r| r.source == 1));
    let (display, source) = naming(&h, "x");
    assert!(display.is_some());
    assert_eq!(source, Some(20));
    assert_eq!(pass(&h, "x"), None, "a PAR2 says nothing about passwords");
}

#[test]
fn a_set_with_only_volumes_reads_first_and_last() {
    let mut h = fresh();
    let s = shape("x")
        .add("x.vol000+01.par2", 1, 3, yenc_body("x", &[9u8; 64]))
        .dark("x.vol000+01.par2", 2, 3)
        .add("x.vol000+01.par2", 3, 3, yenc_body("x", &par2_of(&["Real.Show.S01E01.mkv"])))
        .dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2);
    assert_eq!(names(&h, "x"), ["Real.Show.S01E01.mkv"]);
}

#[test]
fn a_volume_whose_first_article_isnt_indexed_is_read_from_its_last() {
    let mut h = fresh();
    let s = shape("x")
        .dark("x.vol000+01.par2", 2, 3)
        .add("x.vol000+01.par2", 3, 3, yenc_body("x", &whole_set_of("Real.Show.S01E01.mkv")))
        .dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(names(&h, "x"), ["Real.Show.S01E01.mkv"]);
}

#[test]
fn a_volume_that_gives_no_list_moves_to_the_next() {
    let mut h = fresh();
    let s = shape("x")
        .dark("x.vol000+01.par2", 1, 1)
        .one("x.vol001+02.par2", &whole_set_of("Real.Show.S01E01.mkv"))
        .dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2);
    assert_eq!(names(&h, "x"), ["Real.Show.S01E01.mkv"]);
}

#[test]
fn the_releases_own_set_is_read_before_its_samples() {
    let mut h = fresh();
    let s = shape("x")
        .one("x-sample.vol0+1.par2", &whole_set_of("x-sample.mkv"))
        .one("x.vol00+01.par2", &whole_set_of("Real.Show.S01E01.mkv"))
        .dark("x.vol01+02.par2", 1, 1)
        .dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(names(&h, "x"), ["Real.Show.S01E01.mkv"]);
}

#[test]
fn part_of_the_releases_own_list_beats_a_whole_sample_set() {
    let mut h = fresh();
    let s = shape("x")
        .one("x.par2", &par2_of(&["Real.Show.S01E01.mkv"]))
        .dark("x.vol00+01.par2", 1, 1)
        .one("x-sample.vol0+1.par2", &whole_set_of("x-sample.mkv"))
        .dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2, "the sample's set isn't read");
    assert_eq!(names(&h, "x"), ["Real.Show.S01E01.mkv"]);
}

#[test]
fn an_existing_name_is_left_alone() {
    let mut h = fresh();
    let s = shape("x").named("Keep.Me").one("x.par2", &par2_of(&["Real.Show.S01E01.mkv"])).dark("x.mkv", 1, 3);
    serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(rows(&h, "x").len(), 1);
    assert_eq!(naming(&h, "x"), (Some("Keep.Me".into()), None));
}

#[test]
fn inner_names_only_replace_junk() {
    let mut h = fresh();
    let s = shape("Good.Release.Name.2024").one("x.rar", &a_rar5("Inner.Movie.2024.mkv"));
    serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(rows(&h, &s.name).len(), 1);
    assert_eq!(naming(&h, &s.name), (None, None));

    let mut h = fresh();
    let s = shape("Xk3Mz9PqL").obfuscated().one("x.rar", &a_rar5("Inner.Movie.2024.mkv"));
    serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(naming(&h, &s.name), (Some("Inner.Movie.2024.mkv".into()), Some(15)));
}

#[test]
fn an_nfo_names_a_release_nothing_else_named() {
    let mut h = fresh();
    let s = shape("x").one("x.nfo", b"Release Name: Real Name 2024\n").dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(naming(&h, "x"), (Some("Real Name 2024".into()), Some(10)));
    // the probe, first by rank, read the NFO (an ARTICLE): the name step uses its copy, no BODY of its own
    assert_eq!(bodies(&state), 0);
    assert_eq!(state.articles_sent.load(Ordering::SeqCst), 2, "the NFO once, and the video's first article");
}

#[test]
fn an_nfo_is_skipped_once_named() {
    let mut h = fresh();
    let s = shape("x")
        .one("x.par2", &par2_of(&["Real.Show.S01E01.mkv"]))
        .one("x.nfo", b"Release Name: Real Name 2024\n")
        .dark("x.mkv", 1, 3);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(naming(&h, "x").1, Some(20));
}

fn runs_with_naming(body: &[u8]) -> usize {
    let log = Log::default();
    let mut h = fresh();
    let s = shape("x").one("x.rar", body);
    h.save(&[s.release()]);
    let state = Server::new(s.posts.clone());
    let port = spawn_server(state);
    let naming = TestStep::new(8, "naming", 200, Needs::Database, &log).arc();
    let mut steps = steps::all();
    steps.push(naming);
    start_with(&mut h, port, config(), steps);
    settled(&h, "x");
    wait_for("the naming step", || runs_of(&log, "naming") >= 1);
    std::thread::sleep(Duration::from_millis(300));
    settled(&h, "x");
    runs_of(&log, "naming")
}

#[test]
fn inner_files_rerun_naming() {
    assert_eq!(runs_with_naming(&a_rar5("Inner.mkv")), 2);
    assert_eq!(runs_with_naming(b"nothing a parser knows"), 1);
}

#[test]
fn a_late_article_lists_again() {
    let mut h = fresh();
    let s = shape("x").dark("x.rar", 2, 3).dark("x.rar", 3, 3);
    let mut state = Server::new(
        s.posts
            .iter()
            .cloned()
            .chain([Post {
                message_id: "<late@mock>".into(),
                ..post(3, "\"x.rar\" yEnc (1/3)", 10, yenc_body("x.rar", &a_rar5("Inner.mkv")))
            }])
            .collect(),
    );
    Arc::get_mut(&mut state).unwrap();
    h.save(&[s.release()]);
    let port = spawn_server(state);
    start_with(&mut h, port, config(), steps::all());
    settled(&h, "x");
    assert!(rows(&h, "x").is_empty());
    let late = Release { articles: vec![article("x.rar", 1, 3, "<late@mock>")], ..s.release() };
    h.save(&[late]);
    wait_for("the rows", || !rows(&h, "x").is_empty());
}

#[test]
fn a_rerun_replaces_rows_without_duplicates() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    let before = rows(&h, "x");
    assert_eq!(before.len(), 1);
    let id = h.id_of("x");
    h.stage.as_ref().unwrap().rerun(id, LIST_DONE).unwrap();
    wait_for("a second read", || bodies(&state) == 2);
    settled(&h, "x");
    assert_eq!(rows(&h, "x"), before);
}

#[test]
fn an_outage_costs_no_attempt() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    h.save(&[s.release()]);
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    start_with(&mut h, dead, config(), steps::all());
    // a run counts an attempt ahead of itself, and the outage gives it back with the pause: read them together
    wait_for("it moved on with no attempt used", || {
        h.bits("x").is_some()
            && h.field("x", "net_next_at") > chrono::Utc::now().timestamp()
            && h.field("x", "net_attempts") == 0
    });
    assert_eq!(h.bits("x").unwrap().0 & LIST_DONE, 0, "it isnt done");
    assert!(rows(&h, "x").is_empty());
}

#[test]
fn limits_follow_the_config() {
    let mut h = fresh();
    let mut s = shape("a1B2c3D4e5F6g7H8i9J0");
    for i in 0..3 {
        s = s.add(&format!("r{i}a8Z3q9W7"), 1, 900 - i, yenc_lined("x", b"no magic here"));
    }
    let mut limited = config();
    limited.archive = ArchiveConfig { max_bodies_per_release: 1, ..Default::default() };
    let state = serve(&mut h, &s, limited);
    settled(&h, &s.name);
    assert_eq!(bodies(&state), 1);
}

#[test]
fn no_budget_no_bodies() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    let mut default = config();
    default.postprocess.body_fetches_per_minute = 0;
    let state = serve(&mut h, &s, default);
    settled(&h, "x");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(bodies(&state), 0);
    assert!(rows(&h, "x").is_empty());
}

fn long_names() -> Vec<u8> {
    let mut blocks = vec![r5_main()];
    for i in 0..64 {
        blocks.push(r5_file(2, 4, format!("{i:03}{}.mkv", "n".repeat(505)).as_bytes(), &[], b"x"));
    }
    blocks.push(r5_end());
    rar5(&blocks)
}

fn meta(h: &Harness, key: &str) -> Option<i64> {
    store::get_meta(&h.shard(), key).unwrap()
}

#[test]
fn past_the_quota_no_names_are_stored() {
    let mut h = fresh();
    h.shard().execute("insert into meta (key, value) values ('archive_name_bytes', 99000000)", []).unwrap();
    let mut small = config();
    small.archive.max_names_mb = 64;
    let s = shape("x").one("x.rar", &long_names());
    serve(&mut h, &s, small);
    settled(&h, "x");
    assert!(rows(&h, "x").is_empty());
    assert_eq!(pass(&h, "x"), Some(Password::No));
    assert_eq!(meta(&h, "archive_names_over_quota"), Some(1));
    assert_eq!(meta(&h, "archive_name_bytes"), Some(99_000_000));
}

#[test]
fn under_the_quota_the_total_grows_by_what_was_stored() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(meta(&h, "archive_name_bytes"), Some("Inner.mkv".len() as i64 + 32));
    assert_eq!(meta(&h, "archive_names_over_quota"), None);
}

#[test]
fn a_rerun_doesnt_spend_the_quota() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    let before = meta(&h, "archive_name_bytes");
    assert!(before.is_some());
    let id = h.id_of("x");
    h.stage.as_ref().unwrap().rerun(id, LIST_DONE).unwrap();
    wait_for("a second read", || bodies(&state) == 2);
    settled(&h, "x");
    assert_eq!(meta(&h, "archive_name_bytes"), before);
}

#[test]
fn a_rerun_past_the_quota_keeps_what_was_stored() {
    let mut h = fresh();
    let mut small = config();
    small.archive.max_names_mb = 64;
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv"));
    let state = serve(&mut h, &s, small);
    settled(&h, "x");
    let before = rows(&h, "x");
    assert_eq!(before.len(), 1);
    h.shard().execute("update meta set value = 99000000 where key = 'archive_name_bytes'", []).unwrap();
    let id = h.id_of("x");
    h.stage.as_ref().unwrap().rerun(id, LIST_DONE).unwrap();
    wait_for("a second read", || bodies(&state) == 2);
    settled(&h, "x");
    assert_eq!(rows(&h, "x"), before);
    assert_eq!(meta(&h, "archive_names_over_quota"), Some(1));
}

/// an NZB of `files`, each `(subject, [segment bytes])`
fn an_nzb(files: &[(&str, &[u64])]) -> Vec<u8> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n",
    );
    for (subject, segments) in files {
        out.push_str(&format!(
            "<file poster=\"p\" date=\"1\" subject=\"{subject}\"><groups><group>a.b</group></groups><segments>"
        ));
        for (i, bytes) in segments.iter().enumerate() {
            out.push_str(&format!("<segment bytes=\"{bytes}\" number=\"{}\">{i}@x</segment>", i + 1));
        }
        out.push_str("</segments></file>\n");
    }
    out.push_str("</nzb>\n");
    out.into_bytes()
}

const POINTED_AT: &[(&str, &[u64])] = &[
    ("Pointed.At.2016.2160p-GRP.part1.rar (1/2)", &[640_000, 640_000]),
    ("Pointed.At.2016.2160p-GRP.part2.rar (1/1)", &[1_000]),
    ("Pointed.At.2016.2160p-GRP.par2 (1/1)", &[8_600]),
];

#[test]
fn a_posted_nzb_lists_the_files_it_points_to() {
    let mut h = fresh();
    let s = shape("x").one("x.nzb", &an_nzb(POINTED_AT));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    let found: Vec<(String, Option<i64>, i64)> =
        rows(&h, "x").into_iter().map(|r| (r.name, r.size, r.source)).collect();
    // one row a set, as every listing keeps them: its volumes and PAR2 files summed
    assert_eq!(found, [("Pointed.At.2016.2160p-GRP.part1.rar".to_string(), Some(1_289_600), 5)]);
    // not an archive: no password to tell, and not what this post holds
    assert_eq!(pass(&h, "x"), None);
    let content: Option<Vec<u8>> = h
        .shard()
        .query_row("select content from release_fingerprint where release_id = ?", [h.id_of("x")], |r| r.get(0))
        .unwrap_or(None);
    assert_eq!(content, None);
}

#[test]
fn a_posted_nzb_of_two_articles_is_read_whole() {
    let mut h = fresh();
    let whole = an_nzb(POINTED_AT);
    let (head, tail) = whole.split_at(whole.len() / 2);
    let s = shape("x").add("x.nzb", 1, 2, yenc_body("x.nzb", head)).add("x.nzb", 2, 2, yenc_body("x.nzb", tail));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2);
    assert_eq!(rows(&h, "x").len(), 1);
}

#[test]
fn a_posted_nzb_missing_an_article_is_not_read() {
    let mut h = fresh();
    let whole = an_nzb(POINTED_AT);
    let s = shape("x").add("x.nzb", 1, 2, yenc_body("x.nzb", &whole));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 0);
    assert!(rows(&h, "x").is_empty());
}

#[test]
fn an_obfuscated_post_of_an_nzb_is_named_after_what_it_points_to() {
    let mut h = fresh();
    let s = shape("Xk3Mz9PqL").obfuscated().one("Xk3Mz9PqL.nzb", &an_nzb(POINTED_AT));
    serve(&mut h, &s, config());
    settled(&h, &s.name);
    assert_eq!(naming(&h, &s.name), (Some("Pointed.At.2016.2160p-GRP".into()), Some(15)));
}

#[test]
fn an_archive_is_read_before_a_posted_nzb() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv")).dark("x.nzb", 1, 1);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    assert_eq!(rows(&h, "x")[0].source, 2);
}

#[test]
fn a_posted_nzb_with_a_reposted_part_is_read_from_the_part_it_needs() {
    let mut h = fresh();
    let whole = an_nzb(POINTED_AT);
    let (head, tail) = whole.split_at(whole.len() / 2);
    // part 1 twice: the repost sorts before part 2 by message-id, and must not stand in for it
    let s = shape("x").add("x.nzb", 1, 2, yenc_body("x.nzb", head)).add("x.nzb", 1, 2, yenc_body("x.nzb", head)).add(
        "x.nzb",
        2,
        2,
        yenc_body("x.nzb", tail),
    );
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 2);
    assert_eq!(rows(&h, "x").len(), 1);
}

#[test]
fn a_posted_nzbs_list_comes_back_from_the_raw_store_once_its_articles_are_gone() {
    let mut h = fresh();
    let s = shape("x").one("x.nzb", &an_nzb(POINTED_AT));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    let before = rows(&h, "x");
    assert_eq!(before.len(), 1);
    let id = h.id_of("x");
    h.shard().execute("delete from archive_inner_files where release_id = ?", [id]).unwrap();
    state.posts.lock().unwrap().clear();
    h.stage.as_ref().unwrap().rerun(id, LIST_DONE).unwrap();
    wait_for("the list back", || rows(&h, "x") == before);
    assert_eq!(bodies(&state), 1);
}

#[test]
fn an_archive_restored_from_the_raw_store_leaves_a_posted_nzbs_list_out() {
    let mut h = fresh();
    let s = shape("x").one("x.rar", &a_rar5("Inner.mkv")).one("x.nzb", &an_nzb(POINTED_AT));
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(rows(&h, "x")[0].source, 2);
    // the NZB's list kept in the raw store beside the archive's, as a read with the archive missing would leave it
    let id = h.id_of("x");
    h.stage.as_ref().unwrap().rerun(id, LIST_DONE).unwrap();
    state.posts.lock().unwrap().retain(|p| !p.subject.contains("x.rar"));
    wait_for("the NZB read", || rows(&h, "x").iter().any(|r| r.source == 5));
    settled(&h, "x");
    h.shard().execute("delete from archive_inner_files where release_id = ?", [id]).unwrap();
    h.shard().execute("delete from pp_state where release_id = ?", [id]).unwrap();
    h.shard().execute("insert into pp_queue (release_id, due_at) values (?, 0)", [id]).unwrap();
    wait_for("a restore", || !rows(&h, "x").is_empty());
    settled(&h, "x");
    assert!(rows(&h, "x").iter().all(|r| r.source == 5 || r.name != "Pointed.At.2016.2160p-GRP.part1.rar"));
}

#[test]
fn an_nzb_stored_in_a_rar_lists_what_it_points_to_beside_the_rar() {
    let mut h = fresh();
    let nzb = an_nzb(POINTED_AT);
    // the whole archive in one article; its NZB cut short, as a first article of many would have it
    let cut = &nzb[..nzb.len() * 2 / 3];
    let rar = rar4(&[r4_main(0), r4_file(0, b"Pointed.At-{{s3cret}}.nzb", cut)]);
    let s = shape("x").one("x.rar", &rar);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(bodies(&state), 1);
    let found: Vec<(String, i64)> = rows(&h, "x").into_iter().map(|r| (r.name, r.source)).collect();
    assert_eq!(
        found,
        [("Pointed.At-{{s3cret}}.nzb".to_string(), 2), ("Pointed.At.2016.2160p-GRP.part1.rar".to_string(), 5)]
    );
    assert_eq!(pass(&h, "x"), Some(Password::No));
}

#[test]
fn an_encrypted_nzb_in_a_rar_lists_nothing_beside_it() {
    let mut h = fresh();
    let rar = rar4(&[r4_main(0), r4_file(0x0004, b"Pointed.At.nzb", &an_nzb(POINTED_AT)), r4_end()]);
    let s = shape("x").one("x.rar", &rar);
    serve(&mut h, &s, config());
    settled(&h, "x");
    assert!(rows(&h, "x").iter().all(|r| r.source != 5), "{:?}", rows(&h, "x"));
}

#[test]
fn an_nzb_in_a_rar_comes_back_with_the_rar_from_the_raw_store() {
    let mut h = fresh();
    let rar = rar4(&[r4_main(0), r4_file(0, b"Pointed.At.nzb", &an_nzb(POINTED_AT)), r4_end()]);
    let s = shape("x").one("x.rar", &rar);
    let state = serve(&mut h, &s, config());
    settled(&h, "x");
    let before = rows(&h, "x");
    assert_eq!(before.iter().map(|r| r.source).collect::<Vec<_>>(), [2, 5]);
    let id = h.id_of("x");
    h.shard().execute("delete from archive_inner_files where release_id = ?", [id]).unwrap();
    h.shard().execute("delete from pp_state where release_id = ?", [id]).unwrap();
    h.shard().execute("insert into pp_queue (release_id, due_at) values (?, 0)", [id]).unwrap();
    wait_for("both lists back", || rows(&h, "x") == before);
    assert_eq!(bodies(&state), 1);
}

#[test]
fn what_a_read_nzb_points_to_is_marked_and_ranked_up() {
    let mut h = fresh();
    let post = shape("x").one("x.nzb", &an_nzb(POINTED_AT));
    let target = shape("Pointed.At.2016.2160p-GRP").dark("Pointed.At.2016.2160p-GRP.part1.rar", 1, 2);
    h.save(&[post.release(), target.release()]);
    let state = Server::new(post.posts.clone());
    start_with(&mut h, spawn_server(state.clone()), config(), steps::all());
    settled(&h, "x");
    let pointed: Vec<i64> = h
        .shard()
        .prepare("select release_id from nzb_pointed")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(pointed, [h.id_of("Pointed.At.2016.2160p-GRP")]);
    // its rank, worked out again by a visit, holds
    let id = h.id_of("Pointed.At.2016.2160p-GRP");
    let rank: Option<i64> = h
        .shard()
        .query_row(
            &format!("select {}", atlas::postprocess::schema::NET_RANK.replace("?1", &id.to_string())),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rank, Some(3));
}

/// an NZB of `files`, each `(subject, [(segment bytes, message-id)])`
fn an_nzb_of(files: &[(&str, &[(u64, &str)])]) -> Vec<u8> {
    let mut out = String::from("<?xml version=\"1.0\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\">\n");
    for (subject, segments) in files {
        out.push_str(&format!(
            "<file poster=\"p\" date=\"1\" subject=\"{subject}\"><groups><group>alt.binaries.test</group></groups><segments>"
        ));
        for (i, (bytes, id)) in segments.iter().enumerate() {
            out.push_str(&format!("<segment bytes=\"{bytes}\" number=\"{}\">{id}</segment>", i + 1));
        }
        out.push_str("</segments></file>\n");
    }
    out.push_str("</nzb>\n");
    out.into_bytes()
}

/// a post on the server under its own message-id, outside any release
fn loose(number: u64, id: &str, file: &str, data: &[u8]) -> Post {
    Post {
        message_id: format!("<{id}>"),
        ..post(number, &format!("\"{file}\" yEnc (1/1)"), 700_000, yenc_body(file, data))
    }
}

#[test]
fn a_posted_nzb_is_followed_through_a_small_post_whose_rar_holds_the_next_nzb() {
    let mut h = fresh();
    // the last hop: a big upload, listed and not read
    let last =
        an_nzb_of(&[("Final.Movie.2024.2160p-GRP.part01.rar (1/2)", &[(700_000_000, "f1@x"), (700_000_000, "f2@x")])]);
    let rar = rar4(&[r4_main(0), r4_file(0, b"Final-{{s3cret}}.nzb", &last), r4_end()]);
    // the first: a small post of that RAR, read whole
    let first = an_nzb_of(&[("Hop.Post.rar (1/1)", &[(rar.len() as u64, "hop1@x")])]);
    let s = shape("x").one("x.nzb", &first);
    h.save(&[s.release()]);
    let mut posts = s.posts.clone();
    posts.push(loose(90, "hop1@x", "Hop.Post.rar", &rar));
    let state = Server::new(posts);
    // the listing step alone: the probe reads articles with their headers too
    start_with(
        &mut h,
        spawn_server(state.clone()),
        config(),
        vec![Arc::new(atlas::archive::steps::ListStep::default())],
    );
    settled(&h, "x");
    assert_eq!(
        (bodies(&state), state.heads_sent.load(Ordering::SeqCst)),
        (2, 1),
        "the NZB, then the hop's one article after its headers, not the big upload"
    );
    let found: Vec<(String, i64)> = rows(&h, "x").into_iter().map(|r| (r.name, r.source)).collect();
    assert_eq!(
        found,
        [
            ("Final-{{s3cret}}.nzb".to_string(), 5),
            ("Final.Movie.2024.2160p-GRP.part01.rar".to_string(), 5),
            ("Hop.Post.rar".to_string(), 5)
        ]
    );
}

#[test]
fn a_small_rars_nzb_is_read_whole_not_only_its_first_article() {
    let mut h = fresh();
    let mut files: Vec<(&str, &[u64])> = POINTED_AT.to_vec();
    files.push(("Other.Thing.2024.mkv (1/1)", &[5_000]));
    let rar = rar4(&[r4_main(0), r4_file(0, b"Pointed.At.nzb", &an_nzb(&files)), r4_end()]);
    let (head, tail) = rar.split_at(rar.len() / 2);
    let s = shape("x").add("x.rar", 1, 2, yenc_body("x.rar", head)).add("x.rar", 2, 2, yenc_body("x.rar", tail));
    h.save(&[s.release()]);
    let state = Server::new(s.posts.clone());
    start_with(
        &mut h,
        spawn_server(state.clone()),
        config(),
        vec![Arc::new(atlas::archive::steps::ListStep::default())],
    );
    settled(&h, "x");
    assert_eq!(
        (bodies(&state), state.heads_sent.load(Ordering::SeqCst)),
        (2, 0),
        "the head, then the article after it: the release's own, no headers asked for"
    );
    let nzb_rows: Vec<String> = rows(&h, "x").into_iter().filter(|r| r.source == 5).map(|r| r.name).collect();
    assert!(nzb_rows.contains(&"Other.Thing.2024.mkv".to_string()), "{nzb_rows:?}");
}

/// a posted NZB of `hop`'s files, each `(file, data)` posted under `<hopN@x>`; the server holds them all
fn follow_through(hop: &[(&str, Vec<u8>)]) -> (Harness, Arc<Server>) {
    let mut h = fresh();
    let listed: Vec<(String, u64, String)> = hop
        .iter()
        .enumerate()
        .map(|(i, (file, data))| (format!("{file} (1/1)"), data.len() as u64, format!("hop{i}@x")))
        .collect();
    let files: Vec<(&str, Vec<(u64, &str)>)> =
        listed.iter().map(|(s, b, id)| (s.as_str(), vec![(*b, id.as_str())])).collect();
    let files: Vec<(&str, &[(u64, &str)])> = files.iter().map(|(s, segs)| (*s, segs.as_slice())).collect();
    let s = shape("x").one("x.nzb", &an_nzb_of(&files));
    h.save(&[s.release()]);
    let mut posts = s.posts.clone();
    for (i, (file, data)) in hop.iter().enumerate() {
        posts.push(loose(90 + i as u64, &format!("hop{i}@x"), file, data));
    }
    let state = Server::new(posts);
    start_with(&mut h, spawn_server(state.clone()), config(), steps::all());
    settled(&h, "x");
    (h, state)
}

fn last_hop() -> Vec<u8> {
    an_nzb_of(&[("Final.Movie.2024.2160p-GRP.part01.rar (1/2)", &[(700_000_000, "f1@x"), (700_000_000, "f2@x")])])
}

fn names_of(h: &Harness) -> Vec<String> {
    rows(h, "x").into_iter().map(|r| r.name).collect()
}

#[test]
fn a_split_7z_is_joined_before_it_is_unwrapped() {
    let sz = sz_wrap(&last_hop(), &[0u8; 8]);
    let (head, tail) = sz.split_at(sz.len() / 2);
    let (h, _) = follow_through(&[("Hop.7z.001", head.to_vec()), ("Hop.7z.002", tail.to_vec())]);
    assert!(names_of(&h).contains(&"Final.Movie.2024.2160p-GRP.part01.rar".to_string()), "{:?}", names_of(&h));
}

#[test]
fn an_nzb_beside_a_bigger_file_in_an_archive_is_the_one_followed() {
    let zip = zip_of(&[("big.bin", &vec![7u8; 50_000]), ("Next-{{pw}}.nzb", &last_hop())]);
    let (h, _) = follow_through(&[("Hop.zip", zip)]);
    let names = names_of(&h);
    assert!(names.contains(&"Final.Movie.2024.2160p-GRP.part01.rar".to_string()), "{names:?}");
    assert!(names.contains(&"Next-{{pw}}.nzb".to_string()), "{names:?}");
}

#[test]
fn a_small_release_whose_archive_has_no_name_to_go_by_is_read_whole() {
    let mut h = fresh();
    let mut files: Vec<(&str, &[u64])> = POINTED_AT.to_vec();
    files.push(("Other.Thing.2024.mkv (1/1)", &[5_000]));
    let rar = rar4(&[r4_main(0), r4_file(0, b"Pointed.At.nzb", &an_nzb(&files)), r4_end()]);
    let third = rar.len().div_ceil(3);
    let mut s = shape("a3f9c2d1e4b5f6a7c8d9");
    for (i, chunk) in rar.chunks(third).enumerate() {
        s = s.add("a3f9c2d1e4b5f6a7c8d9", i as i64 + 1, 3, yenc_body("a3f9c2d1e4b5f6a7c8d9", chunk));
    }
    serve(&mut h, &s, config());
    settled(&h, &s.name);
    let nzb_rows: Vec<String> = rows(&h, &s.name).into_iter().filter(|r| r.source == 5).map(|r| r.name).collect();
    assert!(nzb_rows.contains(&"Other.Thing.2024.mkv".to_string()), "{nzb_rows:?}");
}

#[test]
fn a_next_nzb_posted_as_plain_text_is_followed() {
    let mut h = fresh();
    let first = an_nzb_of(&[("Next.nzb (1/1)", &[(2_000, "plain1@x")])]);
    let s = shape("x").one("x.nzb", &first);
    h.save(&[s.release()]);
    let mut posts = s.posts.clone();
    let lines: Vec<Vec<u8>> = last_hop().split(|b| *b == b'\n').map(<[u8]>::to_vec).collect();
    posts.push(Post { message_id: "<plain1@x>".into(), ..post(91, "\"Next.nzb\" (1/1)", 2_000, lines) });
    let state = Server::new(posts);
    start_with(
        &mut h,
        spawn_server(state.clone()),
        config(),
        vec![Arc::new(atlas::archive::steps::ListStep::default())],
    );
    settled(&h, "x");
    assert!(names_of(&h).contains(&"Final.Movie.2024.2160p-GRP.part01.rar".to_string()), "{:?}", names_of(&h));
}

#[test]
fn following_stops_before_the_runs_body_cap_and_asks_for_nothing_past_it() {
    let mut h = fresh();
    let rar = rar4(&[r4_main(0), r4_file(0, b"Next.nzb", &last_hop()), r4_end()]);
    let first = an_nzb_of(&[("Hop.Post.rar (1/1)", &[(rar.len() as u64, "cap1@x")])]);
    let s = shape("x").one("x.nzb", &first);
    h.save(&[s.release()]);
    let mut posts = s.posts.clone();
    posts.push(loose(92, "cap1@x", "Hop.Post.rar", &rar));
    let state = Server::new(posts);
    let mut tight = config();
    // the NZB itself, then one request left: not enough for a hop's headers and body
    tight.postprocess.bodies_per_release = 2;
    start_with(&mut h, spawn_server(state.clone()), tight, vec![Arc::new(atlas::archive::steps::ListStep::default())]);
    settled(&h, "x");
    assert_eq!((bodies(&state), state.heads_sent.load(Ordering::SeqCst)), (1, 0));
    assert_eq!(names_of(&h), ["Hop.Post.rar"]);
}

fn sidecar(h: &Harness, name: &str) -> Option<(String, Option<String>, Option<String>, bool)> {
    h.shard()
        .query_row(
            "select kind, release_name, segment_uid, text is not null from sidecars where release_id = ?1",
            [h.id_of(name)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok()
}

#[test]
fn a_sidecar_posts_text_is_read_and_kept_with_what_it_names() {
    let mut h = fresh();
    let info = b"General\nUnique ID : 114273598891547003088333253660066868446 (0x55F84B6AA194D59703CCAB394DA26CDE)\nComplete name : Some.Film.2024.1080p.BluRay.x264-GRP.mkv\nFormat : Matroska\n";
    let s = shape("mediainfo").one("mediainfo.txt", info);
    serve(&mut h, &s, config());
    settled(&h, "mediainfo");
    assert_eq!(
        sidecar(&h, "mediainfo"),
        Some((
            "mediainfo".into(),
            Some("Some.Film.2024.1080p.BluRay.x264-GRP".into()),
            Some("55f84b6aa194d59703ccab394da26cde".into()),
            true
        ))
    );
}

#[test]
fn a_release_that_carries_data_is_no_sidecar() {
    let mut h = fresh();
    let s = shape("x").one("x.nfo", b"Release Name: Real Name 2024\n").dark("x.mkv", 1, 3);
    serve(&mut h, &s, config());
    settled(&h, "x");
    assert_eq!(sidecar(&h, "x"), None);
}

#[test]
fn a_lone_cover_post_is_kept_as_a_sidecar_named_after_its_release_with_nothing_read() {
    let mut h = fresh();
    let name = "Some.Film.2024.1080p.WEB.H264-GRP-cover.jpg";
    let s = shape(name).one(name, b"\xff\xd8\xff\xe0 a jpeg");
    let state = serve(&mut h, &s, config());
    settled(&h, name);
    assert_eq!(bodies(&state), 0, "an image's body is never read");
    assert_eq!(
        sidecar(&h, name),
        Some(("image".into(), Some("Some.Film.2024.1080p.WEB.H264-GRP".into()), None, false))
    );
}

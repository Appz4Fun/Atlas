//! Reading an article's start, and hanging up on the rest.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use atlas::archive::PROBE_PREFIX;
use atlas::nntp::{BackgroundBody, BackgroundRead, Pool};
use common::{Server, mock, post, spawn_server, yenc_lined};

const MIB: usize = 1 << 20;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn data(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn serving(body: Vec<Vec<u8>>) -> (Arc<Server>, Arc<Pool>) {
    // a second post, for "the next request" on the connection
    let state = Server::new(vec![
        post(1, r#""a.bin" yEnc (1/1)"#, 10, body),
        post(2, r#""b.bin" yEnc (1/1)"#, 10, yenc_lined("b.bin", b"next")),
    ]);
    let port = spawn_server(state.clone());
    (state, Arc::new(Pool::new(&[mock(port, "secret", 4, 1)])))
}

#[test]
fn a_long_body_is_cut_and_its_connection_goes() {
    let rt = runtime();
    let whole = data(MIB);
    let (state, pool) = serving(yenc_lined("a.bin", &whole));
    let got = rt.block_on(pool.background_prefix("<msg1@mock>", PROBE_PREFIX)).unwrap();
    let BackgroundBody::Body(b) = got else { panic!("{got:?}") };
    assert!(!b.is_empty() && b.len() <= PROBE_PREFIX, "{}", b.len());
    assert_eq!(b, whole[..b.len()]);

    let before = state.accepted.load(Ordering::SeqCst);
    let next = rt.block_on(pool.background_prefix("<msg2@mock>", PROBE_PREFIX)).unwrap();
    assert_eq!(next, BackgroundBody::Body(b"next".to_vec()));
    assert_eq!(state.accepted.load(Ordering::SeqCst), before + 1, "the cut connection was thrown away");
}

#[test]
fn a_short_body_comes_back_whole_and_the_connection_stays() {
    let rt = runtime();
    let whole = data(10_000);
    let (state, pool) = serving(yenc_lined("a.bin", &whole));
    let got = rt.block_on(pool.background_prefix("<msg1@mock>", PROBE_PREFIX)).unwrap();
    assert_eq!(got, BackgroundBody::Body(whole));
    let before = state.accepted.load(Ordering::SeqCst);
    let next = rt.block_on(pool.background_prefix("<msg2@mock>", PROBE_PREFIX)).unwrap();
    assert_eq!(next, BackgroundBody::Body(b"next".to_vec()));
    assert_eq!(state.accepted.load(Ordering::SeqCst), before, "it kept its connection");
}

#[test]
fn an_article_too_big_to_read_whole_gives_its_start_with_its_headers() {
    let rt = runtime();
    let whole = data(MIB);
    let (state, pool) = serving(yenc_lined("a.bin", &whole));
    let raw = |id: &str, read| rt.block_on(pool.background_read(id, PROBE_PREFIX, read)).unwrap();
    assert_eq!(raw("<msg1@mock>", BackgroundRead::Raw), BackgroundBody::TooBig, "the whole read gives up");
    let BackgroundBody::Body(cut) = raw("<msg1@mock>", BackgroundRead::RawPrefix) else { panic!() };
    // whole lines only, and none past the limit
    assert!(cut.len() <= PROBE_PREFIX && cut.len() > PROBE_PREFIX - 1024, "{}", cut.len());
    let article = atlas::probe::yenc::split_article(&cut);
    assert!(!article.headers.is_empty(), "the headers come first");
    let body = atlas::nntp::yenc_decode(&article.lines).unwrap();
    assert!(body.len() > PROBE_PREFIX / 2 && whole.starts_with(&body), "{}", body.len());

    let before = state.accepted.load(Ordering::SeqCst);
    let BackgroundBody::Body(next) = raw("<msg2@mock>", BackgroundRead::RawPrefix) else { panic!() };
    let next = atlas::probe::yenc::split_article(&next);
    assert_eq!(atlas::nntp::yenc_decode(&next.lines).unwrap(), b"next", "read whole");
    assert_eq!(state.accepted.load(Ordering::SeqCst), before + 1, "the cut connection was thrown away");
    let after = state.accepted.load(Ordering::SeqCst);
    raw("<msg2@mock>", BackgroundRead::RawPrefix);
    assert_eq!(state.accepted.load(Ordering::SeqCst), after, "a whole one keeps its connection");
}

#[test]
fn many_empty_lines_stop_a_prefix() {
    let rt = runtime();
    let (state, pool) = serving(vec![Vec::new(); 1_000_000]);
    let got = rt.block_on(pool.background_prefix("<msg1@mock>", 64 * 1024)).unwrap();
    let BackgroundBody::Body(b) = got else { panic!("{got:?}") };
    assert!(b.len() < 32_768, "{}", b.len());
    let before = state.accepted.load(Ordering::SeqCst);
    rt.block_on(pool.background_prefix("<msg2@mock>", 64 * 1024)).unwrap();
    assert_eq!(state.accepted.load(Ordering::SeqCst), before + 1, "the cut connection was thrown away");
}

#[test]
fn every_server_saying_no_is_missing() {
    let rt = runtime();
    let mut state = Server::new(vec![post(1, r#""a.bin" yEnc (1/1)"#, 10, yenc_lined("a.bin", b"x"))]);
    Arc::get_mut(&mut state).unwrap().bodies = false;
    let port = spawn_server(state);
    let pool = Pool::new(&[mock(port, "secret", 2, 1)]);
    assert_eq!(rt.block_on(pool.background_prefix("<msg1@mock>", PROBE_PREFIX)).unwrap(), BackgroundBody::Missing);
}

#[test]
fn a_server_that_cant_be_reached_is_an_error_not_missing() {
    let rt = runtime();
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let pool = Pool::new(&[mock(dead, "secret", 2, 1)]);
    assert!(rt.block_on(pool.background_prefix("<msg1@mock>", PROBE_PREFIX)).is_err());
}

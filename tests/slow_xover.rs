//! A server that takes longer than the read timeout to answer a wide XOVER: the range is asked for in halves.

use atlas as atlas_api;
#[path = "common/nntp.rs"]
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use atlas::nntp::{BlockingPool, Pool};
use common::{GROUP, Server, mock, post, spawn_server};

/// On prod news.newshosting.com took 11 to 105 s to start answering each 100,000 number XOVER of
/// alt.binaries.mom, past the 30 s read timeout, and the same day chunk timed out on every try.
#[test]
fn a_range_too_wide_to_answer_in_time_is_asked_for_in_halves() {
    let posts: Vec<_> = (1..=2000).map(|n| post(n, &format!(r#""thing{n}.bin" yEnc (1/1)"#), 10, vec![])).collect();
    let mut state = Server::new(posts);
    Arc::get_mut(&mut state).unwrap().slow_over = Some((600, Duration::from_secs(3)));
    let port = spawn_server(state.clone());
    let pool = BlockingPool::from_pool(Pool::new(&[mock(port, "secret", 2, 1)]).with_timeout(Duration::from_secs(1)));
    pool.connect().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let (rows, errors) = pool.block_on(async {
        let mut rx =
            pool.pool.stream_headers(GROUP, 0, vec![(1, 2000)], atlas::nntp::STREAM_SLICES, false, stop.clone());
        let (mut rows, mut errors) = (0, Vec::new());
        while let Some(slice) = rx.recv().await {
            match slice.result {
                Ok(h) => rows += h.len(),
                Err(e) => errors.push(e.to_string()),
            }
        }
        (rows, errors)
    });
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(rows, 2000);
    // 2000 and 1000 time out, the 500s answer: 1 + 2 + 4
    assert_eq!(state.xovers.load(Ordering::SeqCst), 7);
}

/// A server that answers no range in time still fails the slice, after halving down to the smallest one.
#[test]
fn a_server_that_never_answers_still_fails() {
    let posts: Vec<_> = (1..=2000).map(|n| post(n, &format!(r#""thing{n}.bin" yEnc (1/1)"#), 10, vec![])).collect();
    let mut state = Server::new(posts);
    Arc::get_mut(&mut state).unwrap().slow_over = Some((0, Duration::from_secs(3)));
    let port = spawn_server(state.clone());
    let pool = BlockingPool::from_pool(Pool::new(&[mock(port, "secret", 2, 1)]).with_timeout(Duration::from_secs(1)));
    pool.connect().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let failed = pool.block_on(async {
        let mut rx =
            pool.pool.stream_headers(GROUP, 0, vec![(1, 2000)], atlas::nntp::STREAM_SLICES, false, stop.clone());
        let mut failed = 0;
        while let Some(slice) = rx.recv().await {
            failed += slice.result.is_err() as usize;
        }
        failed
    });
    assert_eq!(failed, 1);
    // 2000, 1000, 500 and 250 numbers, the left half each time, then it gives up
    assert_eq!(state.xovers.load(Ordering::SeqCst), 4);
}

#[test]
fn mock_server_enables_tcp_nodelay_and_serves_xover() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    for buffer_listing in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut server = Server::new(vec![post(1, r#""thing1.bin" yEnc (1/1)"#, 10, vec![])]);
        Arc::get_mut(&mut server).unwrap().buffer_listing = buffer_listing;

        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let probe = server_stream.try_clone().unwrap();
        let server_thread = std::thread::spawn(move || common::serve(server_stream, &server, false));

        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;
        let mut read_line = || {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            line
        };

        assert_eq!(read_line(), "200 mock news server ready\r\n");
        assert!(probe.nodelay().unwrap(), "expected TCP_NODELAY on accepted mock socket");

        writer.write_all(b"GROUP alt.binaries.test\r\n").unwrap();
        assert!(read_line().starts_with("211 "));

        writer.write_all(b"XOVER 1-1\r\n").unwrap();
        assert_eq!(read_line(), "224 overview follows\r\n");
        assert!(read_line().starts_with("1\t"));
        assert_eq!(read_line(), ".\r\n");

        writer.write_all(b"XOVER 2-2\r\n").unwrap();
        assert!(read_line().starts_with("423 "));

        writer.write_all(b"QUIT\r\n").unwrap();
        assert!(read_line().starts_with("205 "));

        drop(writer);
        drop(reader);
        server_thread.join().unwrap();
    }
}

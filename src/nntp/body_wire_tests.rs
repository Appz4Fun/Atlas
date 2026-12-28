//! Owned-loopback transport boundaries; no configured provider participates.
use super::*;
use tokio::net::TcpListener;

async fn response(wire: Vec<u8>) -> (Conn, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut command = String::new();
        socket.read_line(&mut command).await.unwrap();
        assert!(command.starts_with("BODY ") || command.starts_with("ARTICLE ") || command.starts_with("HEAD "));
        let _ = tokio::time::timeout(Duration::from_secs(15), socket.get_mut().write_all(&wire)).await;
    });
    let socket = TcpStream::connect(address).await.unwrap();
    (Conn::over(Box::new(socket), Duration::from_secs(15)), server)
}
fn run(future: impl Future<Output = ()>) {
    Runtime::new().unwrap().block_on(future);
}

#[test]
fn fragmented_and_buffered_lines_charge_only_the_current_reply() {
    run(async {
        let reply = b"220 article\r\n..dot\r\n\nfoo\r\r\n.\r\n";
        for capacity in 1..=reply.len() + 12 {
            let (client, mut peer) = tokio::io::duplex(256);
            peer.write_all(reply).await.unwrap();
            peer.write_all(b"223 next\r\n").await.unwrap();
            let mut conn = Conn::over(Box::new(client), Duration::from_secs(1));
            conn.io = BufReader::with_capacity(capacity, conn.io.into_inner());
            let raw = conn.article_raw("<owned@test>", 11).await.unwrap().unwrap();
            assert_eq!(raw, b".dot\n\nfoo\r\n");
            assert_eq!((conn.wire, conn.text), (reply.len() as u64, reply.len() as u64));
            assert!(!conn.poisoned);
            assert_eq!(conn.read_line_capped(16).await.unwrap().unwrap(), b"223 next");
        }
    });
}

#[test]
fn capped_body_admits_joined_output_before_return_and_poisons_overflow() {
    run(async {
        let (mut conn, server) = response(b"222 body\r\nabcdefghijklmnop\r\nqrstuvwxyzABCDEF\r\n.\r\n".to_vec()).await;
        assert_eq!(conn.body_capped("<owned@test>", 32).await.unwrap(), None);
        assert!(conn.poisoned, "an over-budget multiline response cannot reenter the pool");
        drop(conn);
        server.await.unwrap();
    });
}
#[test]
fn body_and_article_prefixes_do_not_return_an_over_budget_whole_line() {
    run(async {
        let (mut body, server) = response(b"222 body\r\nabc\r\ndefghij\r\n.\r\n".to_vec()).await;
        let (bytes, whole) = body.body_prefix("<owned@test>", 8).await.unwrap();
        assert_eq!(bytes, b"abc");
        assert!(!whole);
        assert!(body.poisoned);
        drop(body);
        server.await.unwrap();
        let (mut article, server) = response(b"220 article\r\nabc\r\ndefghij\r\n.\r\n".to_vec()).await;
        let (bytes, whole) = article.article_raw_prefix("<owned@test>", 8).await.unwrap();
        assert_eq!(bytes, b"abc\n");
        assert!(!whole);
        assert!(article.poisoned);
        drop(article);
        server.await.unwrap();
    });
}
#[test]
fn exact_body_and_raw_boundaries_preserve_dot_stuffing_and_whole_state() {
    run(async {
        let (mut body, server) = response(b"222 body\r\n..abcdef\r\n.\r\n".to_vec()).await;
        assert_eq!(body.body_capped("<owned@test>", 7).await.unwrap(), Some(b".abcdef".to_vec()));
        assert!(!body.poisoned);
        drop(body);
        server.await.unwrap();
        let (mut article, server) = response(b"220 article\r\n..abcdef\r\n.\r\n".to_vec()).await;
        assert_eq!(article.article_raw("<owned@test>", 8).await.unwrap(), Some(b".abcdef\n".to_vec()));
        assert!(!article.poisoned);
        drop(article);
        server.await.unwrap();
    });
}
#[test]
fn head_aggregate_overflow_is_not_a_reusable_response() {
    run(async {
        let (mut conn, server) = response(b"221 head\r\n12345678\r\n.\r\n".to_vec()).await;
        assert_eq!(conn.head("<owned@test>", 8).await.unwrap(), None);
        assert!(conn.poisoned);
        drop(conn);
        server.await.unwrap();
    });
}
#[test]
fn full_body_refuses_oversized_plain_line_and_multiline_aggregate() {
    run(async {
        let limit = crate::config::PostprocessConfig::default().body_max_bytes as usize;
        let mut row = vec![b'x'; 4096];
        row.extend(b"\r\n");
        for chunk in [vec![b'x'; limit + 1], row.repeat(limit / 4096 + 1)] {
            let mut wire = b"222 body\r\n".to_vec();
            wire.extend(chunk);
            wire.extend(b"\r\n.\r\n");
            let (mut conn, server) = response(wire).await;
            assert!(matches!(conn.body("<owned@test>").await, Err(NntpError::Protocol(_))));
            assert!(conn.poisoned);
            drop(conn);
            server.await.unwrap();
        }
    });
}
#[test]
fn full_body_bounds_compressed_expansion_before_retaining_it() {
    use std::io::Write;
    run(async {
        let limit = crate::config::PostprocessConfig::default().body_max_bytes as usize;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        for _ in 0..=limit / 4096 {
            encoder.write_all(&[b'x'; 4096]).unwrap();
        }
        encoder.write_all(b"\r\n.\r\n").unwrap();
        let mut wire = b"222 [COMPRESS=GZIP]\r\n".to_vec();
        wire.extend(encoder.finish().unwrap());
        let (mut conn, server) = response(wire).await;
        assert!(conn.body("<owned@test>").await.is_err());
        assert!(conn.poisoned);
        drop(conn);
        server.await.unwrap();
    });
}
#[test]
fn forged_yenc_declared_size_never_controls_output_capacity() {
    run(async {
        let lines = [
            b"ignored preamble".to_vec(),
            b"=ybegin line=128 size=18446744073709551615 name=x".to_vec(),
            b"=ypart begin=1 end=18446744073709551615".to_vec(),
            b"klm=".to_vec(),
            b"=yend size=18446744073709551615".to_vec(),
            b"ignored suffix".to_vec(),
        ];
        let expected = yenc_decode(&lines).unwrap();
        let mut wire = b"222 body\r\n".to_vec();
        for line in &lines {
            wire.extend(line);
            wire.extend(b"\r\n");
        }
        wire.extend(b".\r\n");
        let (mut conn, server) = response(wire).await;
        let actual = conn.body("<owned@test>").await.unwrap();
        assert_eq!(actual, expected);
        assert!(actual.capacity() < 4096);
        assert!(!conn.poisoned);
        drop(conn);
        server.await.unwrap();
    });
}

#[test]
fn small_multiline_raw_response_and_yenc_partial_grammar_remain_exact() {
    run(async {
        let (mut conn, server) = response(b"221 head\r\nA\r\nB\r\n.\r\n".to_vec()).await;
        assert_eq!(conn.head("<owned@test>", 4).await.unwrap(), Some(b"A\nB\n".to_vec()));
        assert!(!conn.poisoned);
        drop(conn);
        server.await.unwrap();
        for encoded in [b"abc=".as_slice(), b"ab==".as_slice(), b"a=\r=b\n===".as_slice()] {
            let lines = [b"=ybegin size=9999999999999 name=x".to_vec(), encoded.to_vec()];
            let mut decoder = super::body_wire::Decoder::new(128);
            for line in &lines {
                assert!(decoder.line(line));
            }
            assert_eq!(decoder.finish(), yenc_decode(&lines).unwrap());
        }
    });
}

async fn name_pool(reply: Vec<u8>) -> (Arc<Pool>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        socket.get_mut().write_all(b"200 owned fixture\r\n").await.unwrap();
        let mut command = String::new();
        socket.read_line(&mut command).await.unwrap();
        assert!(command.starts_with("BODY "));
        let _ = tokio::time::timeout(Duration::from_secs(15), socket.get_mut().write_all(&reply)).await;
    });
    let mut cfg = UsenetServer::new("127.0.0.1", "", "", address.port());
    cfg.ssl = Some(false);
    cfg.compress = Some(false);
    cfg.connections = Some(1);
    (Arc::new(Pool::new(&[cfg])), task)
}
fn extract_owned_name(body: &[u8]) -> Option<String> {
    std::str::from_utf8(body).ok().map(str::to_owned)
}
#[test]
fn checked_name_lookup_distinguishes_missing_from_unavailable_and_too_big() {
    run(async {
        for (reply, expected) in [
            (b"222 body\r\nRelease.Name\r\n.\r\n".to_vec(), Some("Release.Name")),
            (b"430 no such article\r\n".to_vec(), None),
        ] {
            let (pool, server) = name_pool(reply).await;
            assert_eq!(
                first_names(pool, vec![vec![("<name@test>".into(), extract_owned_name as Extract)]]).await.unwrap(),
                vec![expected.map(str::to_owned)]
            );
            server.await.unwrap();
        }
        let mut oversized = b"222 body\r\n".to_vec();
        oversized.resize(oversized.len() + crate::archive::ARTICLE_CAP + 1, b'x');
        oversized.extend(b"\r\n.\r\n");
        for reply in [b"503 temporarily unavailable\r\n".to_vec(), oversized] {
            let (pool, server) = name_pool(reply).await;
            assert!(
                first_names(pool, vec![vec![("<name@test>".into(), extract_owned_name as Extract)]]).await.is_err(),
                "unavailable/budget failure cannot be a successful empty name batch"
            );
            server.await.unwrap();
        }
    });
}
#[test]
fn name_job_aggregate_is_admitted_before_task_fanout() {
    run(async {
        let jobs = vec![Vec::new(); super::body_wire::default_limit() / 2048 + 1];
        assert!(first_names(Arc::new(Pool::new(&[])), jobs).await.is_err());
    });
}

#[test]
fn prefix_keeps_a_fitting_final_whole_line_without_claiming_completion() {
    run(async {
        let (mut conn, server) = response(b"222 body\r\n1234567\r\n.\r\n".to_vec()).await;
        assert_eq!(conn.body_prefix("<owned@test>", 8).await.unwrap(), (b"1234567".to_vec(), false));
        assert!(conn.poisoned);
        drop(conn);
        server.await.unwrap();
    });
}

#[test]
fn compressed_raw_reader_uses_the_same_before_growth_line_boundary() {
    use std::io::Write;
    run(async {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
        encoder.write_all(&[b'x'; 80]).unwrap();
        encoder.write_all(b"\r\n.\r\n").unwrap();
        let mut wire = b"221 [COMPRESS=GZIP]\r\n".to_vec();
        wire.extend(encoder.finish().unwrap());
        let (mut conn, server) = response(wire).await;
        assert_eq!(conn.head("<owned@test>", 32).await.unwrap(), None);
        assert!(conn.poisoned);
        drop(conn);
        server.await.unwrap();
    });
}

/// Time the complete request over a warm loopback connection, including
/// framing and allocation. ARTICLE also splits headers and checks part CRC.
/// cargo test --release --lib yenc_loopback_speed -- --ignored --nocapture
#[test]
#[ignore = "loopback benchmark"]
fn yenc_loopback_speed() {
    run(async {
        let mut plain = Vec::new();
        let mut data = Vec::new();
        let mut state = 0x3977u32;
        for row in 0..8192 {
            let mut line = Vec::new();
            while line.len() < 128 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let mut b = if row % 101 == 0 && line.is_empty() { b'.' } else { state as u8 };
                if matches!(b, 0 | 9 | 10 | 13 | 61) {
                    if line.len() == 127 {
                        continue;
                    }
                    line.push(b'=');
                    b = b.wrapping_add(64);
                    plain.push(b.wrapping_sub(106));
                } else {
                    plain.push(b.wrapping_sub(42));
                }
                line.push(b);
            }
            if line[0] == b'.' {
                data.push(b'.');
            }
            data.extend(line);
            data.extend(b"\r\n");
        }
        let size = plain.len();
        let crc = crate::archive::crc32(&plain);
        let mut wire =
            format!("=ybegin part=1 total=2 line=128 size={} name=test.bin\r\n=ypart begin=1 end={size}\r\n", size * 2)
                .into_bytes();
        wire.extend(data);
        wire.extend(format!("=yend size={size} part=1 pcrc32={crc:08x}\r\n.\r\n").bytes());
        use std::io::Write;
        let mut enc=flate2::write::ZlibEncoder::new(Vec::new(),flate2::Compression::fast());
        enc.write_all(&wire).unwrap();
        let compressed=enc.finish().unwrap();
        for zipped in [true,false]{
        let wire=if zipped{compressed.clone()}else{wire.clone()};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        socket.set_nodelay(true).unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        peer.set_nodelay(true).unwrap();
        let server = tokio::spawn(async move {
            let mut peer = BufReader::new(peer);
            let mut line = String::new();
            while peer.read_line(&mut line).await.unwrap() != 0 {
                let reply: &[u8] = if line.starts_with("BODY ") {
                    if zipped {b"222 [COMPRESS=GZIP]\r\n"}else{b"222 body\r\n"}
                } else {
                    assert!(line.starts_with("ARTICLE "));
                    b"220 article\r\nSubject: test\r\n\r\n"
                };
                peer.get_mut().write_all(reply).await.unwrap();
                peer.get_mut().write_all(&wire).await.unwrap();
                line.clear();
            }
        });
        let mut conn = Conn::over(Box::new(socket), Duration::from_secs(15));
        for t in 0..64{
 let old=matches!(t%4,0|3);
 PAIR_OLD.store(old,std::sync::atomic::Ordering::Relaxed);
 let mut nanos=0;
 for _ in 0..12{
 let start=std::time::Instant::now();
 let bytes=conn.body("<owned@test>").await.unwrap();
 nanos+=start.elapsed().as_nanos();
 assert_eq!(bytes,plain);
 }
 println!("ATPAIR {zipped} {t} {old} {size} {nanos}");
 }
        drop(conn);
        server.await.unwrap();
        }
    });
}

#[test]
fn yenc_wire_keeps_line_boundaries_and_the_next_reply() {
    run(async {
        let mut wire = b"222 body\r\n=ybegin line=128 size=999 name=x\r\n=ypart begin=1 end=999\r\n".to_vec();
        wire.extend([b'k'; 63]);
        wire.extend(b"===X=\r\n..\r\n=yend size=66\r\nignored\r\n.\r\n223 next\r\n");
        let (mut conn, server) = response(wire).await;
        let mut expected = vec![b'A'; 63];
        expected.extend([0xd3, b'X'.wrapping_sub(106), b'.' - 42]);
        assert_eq!(conn.body("<owned@test>").await.unwrap(), expected);
        assert_eq!(conn.read_status().await.unwrap(), (223, "next".to_string()));
        assert!(!conn.poisoned);
        drop(conn);
        server.await.unwrap();
    });
}

#[allow(unused)]
#[test]
#[ignore]
fn timed_live_sample(){run(async {
 let read=|s:&str| std::fs::read_to_string(s).unwrap();
 let ids:Vec<String>=read("ids").lines().map(str::to_owned).collect();
 let cfg=read("conf");
 let old=std::path::Path::new("old").exists();
 let now=std::time::Instant::now();
 let mut buf=Vec::<u8>::new();
 let mut extra=0u128;
 let mut secondary=0usize;
 let mut zipped=0usize;

 let v:std::collections::HashMap<_,_>=cfg.lines().filter_map(|l|l.split_once('=')).collect();
 let port=v["Server1.Port"].parse::<u16>().unwrap();
 let host=v["Server1.Host"];
 let user=v["Server1.Username"];
 let pass=v["Server1.Password"];
 let n=v["Server1.Connections"].parse::<usize>().unwrap();

 PAIR_OLD.store(old,std::sync::atomic::Ordering::Relaxed);
 let mut srv=UsenetServer::new(host,user,pass,port);
 srv.ssl=Some(true);
 let mut tasks=Vec::new();
 for i in 0..n{
 let mut srv=UsenetServer::new(&srv.host,&srv.username,&srv.password,port);srv.ssl=Some(true);
 let batch=ids.iter().skip(i).step_by(n).cloned().collect::<Vec<_>>();
 tasks.push(tokio::spawn(async move{
 let mut conn=Conn::open(&srv,Duration::from_secs(15),true).await.unwrap();
 let mut parts=Vec::new();
 for id in batch{parts.push(conn.body(&format!("<{id}>")).await.unwrap());}
 parts
 }));
 }
 let mut rows=Vec::new();
 for task in tasks{rows.push(task.await.unwrap());}
 for i in 0..ids.len(){buf.extend(&rows[i%n][i/n]);}
 zipped=super::PAIR_ZIP.load(std::sync::atomic::Ordering::Relaxed);
 let elapsed=now.elapsed().as_nanos();

 std::fs::write("result",format!("{} {} {} {} {}",buf.len(),elapsed,extra,secondary,zipped)).unwrap();
 std::fs::write("decoded",buf).unwrap();
});}

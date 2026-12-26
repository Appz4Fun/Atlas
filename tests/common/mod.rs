//! Mock usenet server shared by the integration tests.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use atlas::config::UsenetServer;
use atlas::indexer::Indexer;

pub mod http;

pub const GROUP: &str = "alt.binaries.test";

#[derive(Clone)]
pub struct Post {
    pub number: u64,
    pub subject: String,
    pub message_id: String,
    pub bytes: u64,
    pub body: Vec<Vec<u8>>,
    /// the Date header, rfc 2822
    pub date: String,
    pub author: String,
}

pub struct Server {
    /// Optional deterministic audit before greeting an accepted test connection.
    pub before_connection: Option<Arc<dyn Fn() + Send + Sync>>,
    pub posts: Mutex<Vec<Post>>,
    pub password: &'static str,
    /// false = BODY always 430s, like a provider missing the article
    pub bodies: bool,
    /// BODY answers 502, like a provider in trouble
    pub body_trouble: bool,
    /// BODY requests answered "502 try later" before the server answers them as usual
    pub body_troubles_left: AtomicUsize,
    /// BODY answers "430 Failed forwarding.", like a reseller whose backend didnt answer
    pub forwarding_fails: bool,
    pub xover_delay: Duration,
    /// Optional fixture coordination before an overview response; no posts lock is held.
    pub before_xover: Option<Arc<dyn Fn() + Send + Sync>>,
    /// an XOVER over more than this many numbers waits this long before answering, like a server that scans the
    /// whole range first
    pub slow_over: Option<(u64, Duration)>,
    /// answer XFEATURE COMPRESS GZIP and send zlib compressed XOVER
    pub compress: bool,
    /// says yes to compression but sends junk
    pub compress_broken: bool,
    /// sends junk only for compressed XOVERs starting in this range, like a server whose compressor breaks on some
    /// articles of a group and not others
    pub compress_broken_at: Option<std::ops::RangeInclusive<u64>>,
    pub compressed_sent: AtomicUsize,
    pub open: AtomicUsize,
    pub peak: AtomicUsize,
    /// serve the same posts for any alt.binaries.* group, not just GROUP
    pub any_group: bool,
    /// XOVERs answered, and the most answered at the same moment
    pub xovers: AtomicUsize,
    pub xovers_in_flight: AtomicUsize,
    pub xover_peak: AtomicUsize,
    /// groups that saw at least one XOVER
    pub groups_seen: Mutex<std::collections::BTreeSet<String>>,
    /// refuse logins past this many open connections (0 = no limit)
    pub max_conns: usize,
    pub refused: AtomicUsize,
    /// answer GROUP with 501, like an article only (fill / bonus) server
    pub no_group: bool,
    /// the next `stalls_left` XOVERs sit on their reply for `stall`, like a
    /// provider that stops answering mid request; `stalled` counts the ones waiting
    pub stall: Duration,
    pub stalls_left: AtomicUsize,
    pub stalled: AtomicUsize,
    /// connections ever accepted
    pub accepted: AtomicUsize,
    /// BODYs answered with the article, and how long each takes
    pub bodies_sent: AtomicUsize,
    /// ARTICLEs answered with the article
    pub articles_sent: AtomicUsize,
    /// HEADs answered
    pub heads_sent: AtomicUsize,
    pub body_delay: Duration,
    /// answer an empty XOVER range with 420 (some providers) instead of 423
    pub empty_is_420: bool,
    /// GROUP reports this as the low water mark instead of the first post's
    /// number, like a provider whose low mark lags behind its retention
    pub reported_low: Option<u64>,
    /// once set, GROUP answers 411, like a provider that dropped the group
    pub dropped: std::sync::atomic::AtomicBool,
    /// the first XOVER starting at this number closes the connection instead
    /// of answering, like a provider dropping a request
    pub drop_xover_at: Mutex<Option<u64>>,
    /// build each uncompressed listing before sending it, soo the posts
    /// arent locked while a slow client reads (benchmarks with many connections)
    pub buffer_listing: bool,
    /// replies the next GROUPs get instead of the usual one, like a provider
    /// answering `430 Failed forwarding` for a while
    pub group_replies: Mutex<std::collections::VecDeque<String>>,
    /// the next `.1` XOVERs over a range holding article `.0` answer 503,
    /// like a provider whose overview is in trouble for a while
    pub refuse_xover: Mutex<Option<(u64, usize)>>,
    /// the first XOVER starting at this number sits on its reply for `stall`
    pub stall_at: Mutex<Option<u64>>,
    /// this many logins are answered "481 Authentication failed" first, the right password or not
    pub reject_logins: AtomicUsize,
    /// XFEATURE COMPRESS GZIP asked for
    pub compress_asked: AtomicUsize,
}

impl Server {
    pub fn new(posts: Vec<Post>) -> Arc<Server> {
        Arc::new(Server {
            before_connection: None,
            posts: Mutex::new(posts),
            password: "secret",
            bodies: true,
            body_trouble: false,
            body_troubles_left: AtomicUsize::new(0),
            forwarding_fails: false,
            xover_delay: Duration::ZERO,
            before_xover: None,
            slow_over: None,
            compress: false,
            compress_broken: false,
            compress_broken_at: None,
            compressed_sent: AtomicUsize::new(0),
            open: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            any_group: false,
            xovers: AtomicUsize::new(0),
            xovers_in_flight: AtomicUsize::new(0),
            xover_peak: AtomicUsize::new(0),
            groups_seen: Mutex::new(Default::default()),
            max_conns: 0,
            refused: AtomicUsize::new(0),
            no_group: false,
            stall: Duration::ZERO,
            stalls_left: AtomicUsize::new(0),
            stalled: AtomicUsize::new(0),
            accepted: AtomicUsize::new(0),
            bodies_sent: AtomicUsize::new(0),
            articles_sent: AtomicUsize::new(0),
            heads_sent: AtomicUsize::new(0),
            body_delay: Duration::ZERO,
            empty_is_420: false,
            reported_low: None,
            dropped: Default::default(),
            drop_xover_at: Mutex::new(None),
            buffer_listing: false,
            group_replies: Mutex::new(Default::default()),
            refuse_xover: Mutex::new(None),
            stall_at: Mutex::new(None),
            reject_logins: AtomicUsize::new(0),
            compress_asked: AtomicUsize::new(0),
        })
    }
}

pub fn mock(host_port: u16, password: &str, connections: u32, priority: i64) -> UsenetServer {
    let mut s = UsenetServer::new("127.0.0.1", "bob", password, host_port);
    s.connections = Some(connections);
    s.priority = priority;
    s
}

pub fn yenc_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in data {
        let e = b.wrapping_add(42);
        if matches!(e, 0 | b'\n' | b'\r' | b'=') {
            out.push(b'=');
            out.push(e.wrapping_add(64));
        } else {
            out.push(e);
        }
    }
    out
}

pub fn yenc_body(name: &str, data: &[u8]) -> Vec<Vec<u8>> {
    vec![
        format!("=ybegin line=128 size={} name={name}", data.len()).into_bytes(),
        yenc_encode(data),
        format!("=yend size={}", data.len()).into_bytes(),
    ]
}

/// `yenc_body` as real posts send it: each 100 bytes its own line
pub fn yenc_lined(name: &str, data: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = vec![format!("=ybegin line=128 size={} name={name}", data.len()).into_bytes()];
    lines.extend(data.chunks(100).map(yenc_encode));
    lines.push(format!("=yend size={}", data.len()).into_bytes());
    lines
}

pub fn par2_file_desc(name: &str, size: u64) -> Vec<u8> {
    let mut name_bytes = name.as_bytes().to_vec();
    while !name_bytes.len().is_multiple_of(4) {
        name_bytes.push(0);
    }
    let len = (64 + 56 + name_bytes.len()) as u64;
    let mut p = b"PAR2\0PKT".to_vec();
    p.extend_from_slice(&len.to_le_bytes());
    p.extend_from_slice(&[0u8; 32]);
    p.extend_from_slice(b"PAR 2.0\0FileDesc");
    p.extend_from_slice(&[7u8; 48]);
    p.extend_from_slice(&size.to_le_bytes());
    p.extend_from_slice(&name_bytes);
    p
}

pub fn post(number: u64, subject: &str, bytes: u64, body: Vec<Vec<u8>>) -> Post {
    Post {
        number,
        subject: subject.into(),
        message_id: format!("<msg{number}@mock>"),
        bytes,
        body,
        date: "Fri, 02 Oct 2026 10:11:12 +0000".into(),
        author: "poster <p@mock>".into(),
    }
}

/// A post with its own date (rfc 2822), for date based tests.
pub fn post_at(number: u64, subject: &str, date: &str) -> Post {
    Post { date: date.into(), ..post(number, subject, 10, vec![]) }
}

pub fn handle(stream: TcpStream, state: Arc<Server>) {
    if let Some(before) = &state.before_connection {
        before();
    }
    state.accepted.fetch_add(1, Ordering::SeqCst);
    let now_open = state.open.fetch_add(1, Ordering::SeqCst) + 1;
    state.peak.fetch_max(now_open, Ordering::SeqCst);

    let over_limit = state.max_conns > 0 && now_open > state.max_conns;
    serve(stream, &state, over_limit);

    state.open.fetch_sub(1, Ordering::SeqCst);
}

pub fn serve(stream: TcpStream, state: &Server, over_limit: bool) {
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    let mut line_buf = Vec::with_capacity(256);
    let mut send = |out: &mut TcpStream, s: &[u8]| {
        line_buf.clear();
        line_buf.extend_from_slice(s);
        line_buf.extend_from_slice(b"\r\n");
        let _ = out.write_all(&line_buf);
        if line_buf.capacity() > 4096 {
            line_buf.clear();
            line_buf.shrink_to(256);
        }
    };

    send(&mut out, b"200 mock news server ready");

    let mut selected: Option<String> = None;
    let mut compressed = false;
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let cmd = line.trim_end().to_string();
        line.clear();
        let (verb, arg) = cmd.split_once(' ').unwrap_or((&cmd, ""));
        let posts_lock = || state.posts.lock().unwrap();

        match verb.to_uppercase().as_str() {
            "AUTHINFO" if arg.starts_with("USER") => send(&mut out, b"381 more"),
            "AUTHINFO" if over_limit => {
                state.refused.fetch_add(1, Ordering::SeqCst);
                send(&mut out, b"502 Too many connections.");
                return;
            }
            "AUTHINFO"
                if state.reject_logins.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() =>
            {
                send(&mut out, b"481 Authentication failed");
                return;
            }
            "AUTHINFO" => {
                let ok = arg == format!("PASS {}", state.password);
                send(&mut out, if ok { b"281 ok".as_slice() } else { b"481 nope" })
            }
            "GROUP" if let Some(reply) = state.group_replies.lock().unwrap().pop_front() => {
                selected = None;
                send(&mut out, reply.as_bytes())
            }
            "GROUP" if state.no_group => send(&mut out, b"501 GROUP command error"),
            "GROUP" if state.dropped.load(Ordering::SeqCst) => send(&mut out, b"411 no such group"),
            "GROUP" if arg == GROUP || (state.any_group && arg.starts_with("alt.binaries.")) => {
                selected = Some(arg.to_string());
                let posts = posts_lock();
                let first = state.reported_low.unwrap_or_else(|| posts.iter().map(|p| p.number).min().unwrap_or(0));
                let last = posts.iter().map(|p| p.number).max().unwrap_or(0);
                send(&mut out, format!("211 {} {first} {last} {arg}", posts.len()).as_bytes());
            }
            "GROUP" => send(&mut out, b"411 no such group"),
            "LIST" => {
                send(&mut out, b"215 list follows");
                let last = posts_lock().iter().map(|p| p.number).max().unwrap_or(0);
                send(&mut out, format!("{GROUP} {last} 1 y").as_bytes());
                send(&mut out, b"alt.binaries.empty 5 5 y");
                send(&mut out, b"comp.lang.rust 900 1 y");
                send(&mut out, b".");
            }
            "XFEATURE" if state.compress && arg.eq_ignore_ascii_case("COMPRESS GZIP") => {
                state.compress_asked.fetch_add(1, Ordering::SeqCst);
                compressed = true;
                send(&mut out, b"290 feature enabled");
            }
            "XOVER" if selected.is_none() => send(&mut out, b"412 no newsgroup selected"),
            "XOVER" => {
                let now = state.xovers_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                state.xover_peak.fetch_max(now, Ordering::SeqCst);
                state.xovers.fetch_add(1, Ordering::SeqCst);
                state.groups_seen.lock().unwrap().insert(selected.clone().unwrap_or_default());
                if let Some(before) = &state.before_xover {
                    before();
                }
                thread::sleep(state.xover_delay);
                if state.stalls_left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                    state.stalled.fetch_add(1, Ordering::SeqCst);
                    thread::sleep(state.stall);
                    state.stalled.fetch_sub(1, Ordering::SeqCst);
                }
                let (a, b) = arg.split_once('-').unwrap();
                let (a, b): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap());
                let stall_here = {
                    let mut at = state.stall_at.lock().unwrap();
                    *at == Some(a) && at.take().is_some()
                };
                if let Some((wider, wait)) = state.slow_over
                    && b - a + 1 > wider
                {
                    thread::sleep(wait);
                }
                if stall_here {
                    state.stalled.fetch_add(1, Ordering::SeqCst);
                    thread::sleep(state.stall);
                    state.stalled.fetch_sub(1, Ordering::SeqCst);
                }
                state.xovers_in_flight.fetch_sub(1, Ordering::SeqCst);
                {
                    let mut refuse = state.refuse_xover.lock().unwrap();
                    if let Some((at, left)) = *refuse
                        && (a..=b).contains(&at)
                    {
                        *refuse = left.checked_sub(1).filter(|n| *n > 0).map(|n| (at, n));
                        send(&mut out, b"503 overview database trouble");
                        continue;
                    }
                }
                {
                    let mut drop_at = state.drop_xover_at.lock().unwrap();
                    if *drop_at == Some(a) {
                        *drop_at = None;
                        return;
                    }
                }
                let posts = posts_lock();
                let lo = posts.partition_point(|p| p.number < a);
                let hits = || posts[lo..].iter().take_while(|p| p.number <= b);
                let row = |p: &Post| {
                    format!(
                        "{}\t{}\t{}\t{}\t{}\t\t{}\t10\r\n",
                        p.number, p.subject, p.author, p.date, p.message_id, p.bytes
                    )
                };
                if hits().next().is_none() && state.empty_is_420 {
                    send(&mut out, b"420 No Articles Selected");
                    continue;
                }
                if hits().next().is_none() {
                    send(&mut out, b"423 no articles in that range");
                    continue;
                }

                let broken = state.compress_broken || state.compress_broken_at.as_ref().is_some_and(|r| r.contains(&a));
                if compressed && broken {
                    send(&mut out, b"224 overview follows [COMPRESS=GZIP]");
                    let _ = out.write_all(&[0x78, 0x9c, 0xde, 0xad, 0xbe, 0xef, 0x00, 0x00]);
                    // and hang up, like a confused server would
                    return;
                } else if compressed {
                    let mut listing = Vec::new();
                    for p in hits() {
                        listing.extend_from_slice(row(p).as_bytes());
                    }
                    listing.extend_from_slice(b".\r\n");
                    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                    z.write_all(&listing).unwrap();
                    send(&mut out, b"224 overview follows [COMPRESS=GZIP]");
                    let _ = out.write_all(&z.finish().unwrap());
                    state.compressed_sent.fetch_add(1, Ordering::SeqCst);
                } else if state.buffer_listing {
                    let mut listing = b"224 overview follows\r\n".to_vec();
                    for p in hits() {
                        listing.extend_from_slice(row(p).as_bytes());
                    }
                    listing.extend_from_slice(b".\r\n");
                    drop(posts);
                    if out.write_all(&listing).is_err() {
                        return;
                    }
                } else {
                    // row by row, soo a huge listing isnt built in memory first
                    // (a client that hangs up part way just stops it)
                    let mut w = std::io::BufWriter::new(&mut out);
                    let sent = w
                        .write_all(b"224 overview follows\r\n")
                        .and_then(|_| hits().try_for_each(|p| w.write_all(row(p).as_bytes())))
                        .and_then(|_| w.write_all(b".\r\n"));
                    if sent.and_then(|_| w.flush()).is_err() {
                        return;
                    }
                }
            }
            "STAT" => {
                let there = posts_lock().iter().any(|p| p.message_id == arg);
                send(&mut out, if there { &b"223 0 there"[..] } else { &b"430 no such article"[..] });
            }
            "HEAD" => match posts_lock().iter().find(|p| p.message_id == arg) {
                Some(_) => {
                    state.heads_sent.fetch_add(1, Ordering::SeqCst);
                    send(&mut out, b"221 0 head");
                    send(&mut out, b"From: tester@example.org");
                    send(&mut out, b"Newsgroups: alt.binaries.test");
                    send(&mut out, b"Xref: news alt.binaries.test:1 alt.binaries.other:2");
                    // as a Highwinds-family server stamps what was posted through it
                    send(&mut out, b"X-Received-Body-CRC: 3735928559");
                    send(&mut out, b".");
                }
                None => send(&mut out, b"430 no such article"),
            },
            "ARTICLE" => match posts_lock().iter().find(|p| p.message_id == arg).filter(|_| state.bodies) {
                Some(post) => {
                    state.articles_sent.fetch_add(1, Ordering::SeqCst);
                    send(&mut out, b"220 0 article");
                    send(&mut out, b"From: tester@example.org");
                    send(&mut out, b"User-Agent: Nyuu/0.4.2");
                    send(&mut out, b"Path: news.example!not-for-mail");
                    send(&mut out, b"Xref: news alt.binaries.test:1 alt.binaries.other:2");
                    send(&mut out, b"");
                    for line in &post.body {
                        let mut line = line.clone();
                        if line.first() == Some(&b'.') {
                            line.insert(0, b'.');
                        }
                        send(&mut out, &line);
                    }
                    send(&mut out, b".");
                }
                None => send(&mut out, b"430 no such article"),
            },
            "BODY"
                if state.body_trouble
                    || state
                        .body_troubles_left
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                        .is_ok() =>
            {
                send(&mut out, b"502 try later")
            }
            "BODY" if state.forwarding_fails => send(&mut out, b"430 Failed forwarding."),
            "BODY" => {
                // the lock goes before the reply, not at the end of the match
                let found =
                    posts_lock().iter().find(|p| p.message_id == arg).filter(|_| state.bodies).map(|p| p.body.clone());
                match found {
                    Some(body) => {
                        thread::sleep(state.body_delay);
                        state.bodies_sent.fetch_add(1, Ordering::SeqCst);
                        send(&mut out, format!("222 0 {arg}").as_bytes());
                        for l in &body {
                            // dot stuffing
                            let mut l = l.clone();
                            if l.first() == Some(&b'.') {
                                l.insert(0, b'.');
                            }
                            send(&mut out, &l);
                        }
                        send(&mut out, b".");
                    }
                    None => send(&mut out, b"430 no such article"),
                }
            }
            "QUIT" => {
                send(&mut out, b"205 bye");
                return;
            }
            _ => send(&mut out, b"500 what"),
        }
    }
}

/// The mock listens on 127.0.0.1 and, where the machine has IPv6, on ::1 at
/// the same port: "localhost" is ::1 first on Windows and macOS, and a
/// refused ::1 costs Windows about 2s per connection before it tries 127.0.0.1.
pub fn spawn_server(state: Arc<Server>) -> u16 {
    let (v4, v6) = loopback_listeners();
    let port = v4.local_addr().unwrap().port();
    for listener in std::iter::once(v4).chain(v6) {
        let state = state.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = state.clone();
                thread::spawn(move || handle(stream, state));
            }
        });
    }
    port
}

/// a port free on 127.0.0.1, and on ::1 too unless the machine has no IPv6
fn loopback_listeners() -> (TcpListener, Option<TcpListener>) {
    for _ in 0..20 {
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        if !has_ipv6_loopback() {
            return (v4, None);
        }
        // the port can be taken on ::1 by something else: try another
        if let Ok(v6) = TcpListener::bind(("::1", v4.local_addr().unwrap().port())) {
            return (v4, Some(v6));
        }
    }
    panic!("no port free on both 127.0.0.1 and ::1");
}

/// ::1 can be listened on (some containers have no IPv6)
pub fn has_ipv6_loopback() -> bool {
    TcpListener::bind("[::1]:0").is_ok()
}

pub fn index_until_idle(indexer: &mut Indexer) {
    for _ in 0..20 {
        indexer.index_group(GROUP).unwrap();
        if indexer.is_idle(GROUP) {
            return;
        }
    }
    panic!("indexer never went idle");
}

/// A process `procs::indexer_alive` takes for the indexer, with bg_indexer.pid written.
/// Killed when dropped.
#[cfg(unix)]
pub struct FakeIndexer(std::process::Child);

#[cfg(unix)]
impl Drop for FakeIndexer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `sysinfo` must see `--bg-indexer` in its arguments. `sleep 60; true`, because
/// `sh -c 'sleep 60'` execs straight into sleep and loses it.
#[cfg(unix)]
pub fn fake_indexer(home: &std::path::Path) -> FakeIndexer {
    let child = std::process::Command::new("sh").args(["-c", "sleep 60; true", "--bg-indexer"]).spawn().unwrap();
    std::fs::write(home.join("bg_indexer.pid"), child.id().to_string()).unwrap();
    FakeIndexer(child)
}

/// Until `done`, failing at 20 s.
pub fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A `Fetch` that opens no socket: replies are queued per URL, every URL is recorded, and a URL with no reply left is an `Err`.
pub struct Scripted {
    pub urls: Mutex<Vec<String>>,
    replies: Mutex<std::collections::HashMap<String, std::collections::VecDeque<atlas::predb::poll::HttpReply>>>,
    /// when every other URL has run out, answered to every request
    pub always: Mutex<Option<String>>,
}

impl Scripted {
    pub fn new() -> Arc<Scripted> {
        Arc::new(Scripted { urls: Mutex::default(), replies: Mutex::default(), always: Mutex::default() })
    }

    pub fn reply(&self, url: &str, status: u16, body: &str) {
        self.reply_with(
            url,
            atlas::predb::poll::HttpReply { status, retry_after: None, rate_reset: None, body: body.to_string() },
        );
    }

    pub fn reply_with(&self, url: &str, reply: atlas::predb::poll::HttpReply) {
        self.replies.lock().unwrap().entry(url.to_string()).or_default().push_back(reply);
    }
}

impl atlas::predb::poll::Fetch for Scripted {
    fn get(&self, url: &str) -> Result<atlas::predb::poll::HttpReply, String> {
        self.urls.lock().unwrap().push(url.to_string());
        if let Some(reply) = self.replies.lock().unwrap().get_mut(url).and_then(|q| q.pop_front()) {
            return Ok(reply);
        }
        match &*self.always.lock().unwrap() {
            Some(body) => Ok(atlas::predb::poll::HttpReply {
                status: 200,
                retry_after: None,
                rate_reset: None,
                body: body.clone(),
            }),
            None => Err(format!("no reply scripted for {url}")),
        }
    }
}

//! Finding the article posted at a given time by binary search over one
//! article XOVERs, with gaps in the numbering and slightly out of order dates.

mod common;

use atlas::nntp::BlockingPool;
use common::{GROUP, Server, mock, post_at, spawn_server};

/// posts 1..=1000, one per hour from 2026-01-01 00:00 UTC, with every 10th
/// number missing and number 500 dated an hour too early
fn hourly() -> Vec<common::Post> {
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap();
    (1..=1000u64)
        .filter(|n| n % 10 != 0)
        .map(|n| {
            let hours = if n == 500 { n as i64 - 2 } else { n as i64 - 1 };
            let when = start + chrono::Duration::hours(hours);
            post_at(n, &format!(r#""p{n}.bin" yEnc (1/1)"#), &when.to_rfc2822())
        })
        .collect()
}

#[test]
fn finds_the_first_article_at_or_after_a_time() {
    let port = spawn_server(Server::new(hourly()));
    let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
    pool.connect().unwrap();
    let at = |rfc3339: &str| {
        let t = chrono::DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp();
        pool.block_on(pool.pool.article_at(0, GROUP, 1, 1000, t)).unwrap()
    };

    assert_eq!(at("2025-12-01T00:00:00+00:00"), 1, "before everything: the first article");
    assert_eq!(at("2026-01-01T04:00:00+00:00"), 5, "exactly on an article");
    assert_eq!(at("2026-01-01T08:30:00+00:00"), 11, "number 10 is missing, 11 is next");
    assert_eq!(at("2026-03-01T00:00:00+00:00"), 1001, "after everything: high + 1");
}

/// posts `low..=high`, number n posted n - 1 hours after 2026-01-01 00:00 UTC,
/// minus the numbers in `gap`
fn with_gap(low: u64, high: u64, gap: std::ops::RangeInclusive<u64>) -> Vec<common::Post> {
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap();
    (low..=high)
        .filter(|n| !gap.contains(n))
        .map(|n| {
            let when = start + chrono::Duration::hours(n as i64 - 1);
            post_at(n, &format!(r#""p{n}.bin" yEnc (1/1)"#), &when.to_rfc2822())
        })
        .collect()
}

/// unix seconds of the hour number `n` is posted at in `with_gap`
fn hour_of(n: u64) -> i64 {
    chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap().timestamp() + (n as i64 - 1) * 3600
}

fn search(posts: Vec<common::Post>, low: u64, high: u64, when: i64) -> u64 {
    let port = spawn_server(Server::new(posts));
    let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
    pool.connect().unwrap();
    pool.block_on(pool.pool.article_at(0, GROUP, low, high, when)).unwrap()
}

#[test]
fn a_long_gap_at_the_midpoint_is_skipped_forward() {
    // 1..=2000 with 900..=1199 missing: the first probe (1000) lands in the gap
    let posts = || with_gap(1, 2000, 900..=1199);
    assert_eq!(search(posts(), 1, 2000, hour_of(1500)), 1500, "after the gap");
    assert_eq!(search(posts(), 1, 2000, hour_of(1200)), 1200, "the first article after the gap");
    assert_eq!(search(posts(), 1, 2000, hour_of(1000)), 1200, "inside the gap: the next article");
    assert_eq!(search(posts(), 1, 2000, hour_of(800)), 800, "before the gap");
}

#[test]
fn a_long_gap_at_the_start_settles_on_the_first_article() {
    // 1..=300 missing, the group's low says 1
    let posts = || with_gap(1, 1300, 1..=300);
    assert_eq!(search(posts(), 1, 1300, hour_of(1) - 86_400), 301, "before everything: the first article");
    assert_eq!(search(posts(), 1, 1300, hour_of(700)), 700);
}

#[test]
fn a_long_gap_at_the_end_is_high_plus_one() {
    // the group's high says 2000, nothing after 1699 exists
    let posts = || with_gap(1, 1699, 0..=0);
    assert_eq!(search(posts(), 1, 2000, hour_of(1800)), 2001, "after everything: high + 1");
    assert_eq!(search(posts(), 1, 2000, hour_of(1650)), 1650);
}

/// one post a minute: 1..=50 from 2026-01-01 00:00 UTC, nothing from 51 to
/// 3,000,000, then 3,000,001..=3,100,000 from 2026-01-03 00:00
fn holed() -> Vec<common::Post> {
    let at = |rfc3339: &str| chrono::DateTime::parse_from_rfc3339(rfc3339).unwrap();
    let (before, after) = (at("2026-01-01T00:00:00+00:00"), at("2026-01-03T00:00:00+00:00"));
    let post = |n: u64, when: chrono::DateTime<chrono::FixedOffset>| {
        post_at(n, &format!(r#""p{n}.bin" yEnc (1/1)"#), &when.to_rfc2822())
    };
    let early = (1..=50u64).map(|n| post(n, before + chrono::Duration::minutes(n as i64 - 1)));
    let late = (3_000_001..=3_100_000u64).map(|n| post(n, after + chrono::Duration::minutes((n - 3_000_001) as i64)));
    early.chain(late).collect()
}

/// unix seconds article `n` of `holed` is posted at
fn minute_of(n: u64) -> i64 {
    let at = |rfc3339: &str| chrono::DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp();
    if n <= 50 {
        at("2026-01-01T00:00:00+00:00") + (n as i64 - 1) * 60
    } else {
        at("2026-01-03T00:00:00+00:00") + (n - 3_000_001) as i64 * 60
    }
}

#[test]
fn a_hole_of_millions_is_crossed_to_its_first_article_in_few_requests() {
    let server = Server::new(holed());
    let port = spawn_server(server.clone());
    let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
    pool.connect().unwrap();
    let xovers = || server.xovers.load(std::sync::atomic::Ordering::SeqCst);
    let at = |low: u64, when: i64| {
        let before = xovers();
        let n = pool.block_on(pool.pool.article_at(0, GROUP, low, 3_100_000, when)).unwrap();
        let used = xovers() - before;
        assert!(used <= 150, "{used} requests to find {n}");
        n
    };
    let in_the_hole = minute_of(50) + 86_400;

    assert_eq!(at(1, minute_of(40)), 40);
    assert_eq!(at(1, in_the_hole), 3_000_001, "inside the hole: the first article after it");
    assert_eq!(at(1, minute_of(3_000_001)), 3_000_001, "the first article after the hole");
    assert_eq!(at(1, minute_of(3_000_002)), 3_000_002);
    assert_eq!(at(1, minute_of(3_050_000)), 3_050_000);
    assert_eq!(at(1, minute_of(3_100_000) + 60), 3_100_001, "after everything: high + 1");

    // a low watermark that still says 1,500,000 though nothing is there
    assert_eq!(at(1_500_000, minute_of(40)), 3_000_001, "everything from low on is newer");
    assert_eq!(at(1_500_000, in_the_hole), 3_000_001);
    assert_eq!(at(1_500_000, minute_of(3_000_001)), 3_000_001);
}

/// one post a minute from `when` on, numbered `numbers`
fn minutely(numbers: std::ops::RangeInclusive<u64>, when: &str) -> Vec<common::Post> {
    let start = chrono::DateTime::parse_from_rfc3339(when).unwrap();
    let first = *numbers.start();
    numbers
        .map(|n| {
            let at = start + chrono::Duration::minutes((n - first) as i64);
            post_at(n, &format!(r#""p{n}.bin" yEnc (1/1)"#), &at.to_rfc2822())
        })
        .collect()
}

fn unix(rfc3339: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(rfc3339).unwrap().timestamp()
}

/// A few articles in the numbers the spread out windows step over, before
/// the articles they land on: going forward, they are still the first.
#[test]
fn a_small_cluster_between_spread_out_windows_is_found_going_forward() {
    // nothing below 40,000, five posts there, nothing again till 100,000
    let mut posts = minutely(40_000..=40_004, "2026-01-01T00:00:00+00:00");
    posts.extend(minutely(100_000..=103_000, "2026-01-03T00:00:00+00:00"));
    let port = spawn_server(Server::new(posts));
    let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
    pool.connect().unwrap();

    let first = pool.block_on(pool.pool.first_post(0, GROUP, 1, 103_000)).unwrap();
    assert_eq!(first, Some(unix("2026-01-01T00:00:00+00:00")), "the cluster's first post");
    let at = |when: &str| pool.block_on(pool.pool.article_at(0, GROUP, 1, 103_000, unix(when))).unwrap();
    assert_eq!(at("2025-12-31T00:00:00+00:00"), 40_000);
    assert_eq!(at("2026-01-01T00:02:00+00:00"), 40_002);
    assert_eq!(at("2026-01-02T00:00:00+00:00"), 100_000);
}

/// Articles only in numbers the spread out windows step over, none where
/// any window lands: the search finds them instead of taking the range for
/// empty (a server whose history is all there would look like it has none).
#[test]
fn articles_only_between_spread_out_windows_are_found() {
    // five posts at 20,000, then nothing till a run at 190,000
    let mut posts = minutely(20_000..=20_004, "2026-01-02T00:00:00+00:00");
    posts.extend(minutely(190_000..=190_100, "2026-01-03T00:00:00+00:00"));
    let port = spawn_server(Server::new(posts));
    let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
    pool.connect().unwrap();

    // going forward: every window in 1..=100,000 is empty
    let first = pool.block_on(pool.pool.first_post(0, GROUP, 1, 100_000)).unwrap();
    assert_eq!(first, Some(unix("2026-01-02T00:00:00+00:00")), "the cluster's first post");
    // going backward from the middle (a hole up to the run): the cluster is
    // the last article before it, every window short of it is empty
    let at = |when: &str| pool.block_on(pool.pool.article_at(0, GROUP, 1, 190_100, unix(when))).unwrap();
    assert_eq!(at("2026-01-01T00:00:00+00:00"), 20_000);
    assert_eq!(at("2026-01-02T00:03:00+00:00"), 20_003);
    assert_eq!(at("2026-01-02T12:00:00+00:00"), 190_000);
}

/// The same going backwards: a few articles in the numbers the spread out
/// windows step over, after the articles they land on, are still the last
/// before the hole.
#[test]
fn a_small_cluster_between_spread_out_windows_is_found_going_backward() {
    // 1..=600 (ten hours), five posts at 25,000, nothing again till 90,000
    let mut posts = minutely(1..=600, "2026-01-01T00:00:00+00:00");
    posts.extend(minutely(25_000..=25_004, "2026-01-02T00:00:00+00:00"));
    posts.extend(minutely(90_000..=93_000, "2026-01-03T00:00:00+00:00"));
    let port = spawn_server(Server::new(posts));
    let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
    pool.connect().unwrap();

    let at = |when: &str| pool.block_on(pool.pool.article_at(0, GROUP, 1, 93_000, unix(when))).unwrap();
    assert_eq!(at("2026-01-02T00:00:00+00:00"), 25_000);
    assert_eq!(at("2026-01-01T12:00:00+00:00"), 25_000, "between the first run and the cluster");
    assert_eq!(at("2026-01-02T12:00:00+00:00"), 90_000);
}

/// (number, unix seconds) of a post
type Slot = (u64, i64);

fn jan_1() -> i64 {
    chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap().timestamp()
}

fn slot_posts(list: &[Slot]) -> Vec<common::Post> {
    list.iter()
        .map(|&(n, t)| {
            let when = chrono::DateTime::from_timestamp(t, 0).unwrap();
            post_at(n, &format!(r#""p{n}.bin" yEnc (1/1)"#), &when.to_rfc2822())
        })
        .collect()
}

/// `count` posts a minute apart from `(n, t)` on, `step` numbers apart
fn run(list: &mut Vec<Slot>, (mut n, mut t): Slot, count: usize, mut step: impl FnMut() -> u64) -> Slot {
    for _ in 0..count {
        list.push((n, t));
        n += step();
        t += 60;
    }
    (n, t)
}

/// One article above the first midpoint dated far too early (a forged Date)
/// doesnt move the search past the articles below it.
#[test]
fn a_forged_early_date_at_a_midpoint_doesnt_skip_the_articles_below_it() {
    // the search for hour 700 probes 501 (older), then 751: forged to the start
    let posts: Vec<common::Post> = with_gap(1, 1000, 0..=0)
        .into_iter()
        .map(|mut p| {
            if p.number == 751 {
                p.date = "Thu, 01 Jan 2026 00:00:00 +0000".into();
            }
            p
        })
        .collect();
    assert_eq!(search(posts, 1, 1000, hour_of(700)), 700);
}

/// Over posts with runs of forged Dates at random (earlier, later, and
/// future), the ranges of a split's day chunks leave no number from the
/// low mark to the high mark out.
#[test]
fn day_chunk_ranges_cover_every_number_whatever_the_forged_runs() {
    let mut seed = 0x5eed_u64;
    let mut next = |below: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % below
    };
    for case in 0..60 {
        // six days of posts 20 minutes apart, numbers 1 to 3 apart
        let mut list: Vec<Slot> = Vec::new();
        let (mut n, mut t) = (1 + next(50), jan_1());
        while t < jan_1() + 6 * 86_400 {
            list.push((n, t));
            n += 1 + next(3);
            t += 1200;
        }
        let (oldest_day, newest_day) = (atlas::chunks::unix_day(list[0].1), atlas::chunks::unix_day(t - 1));
        // up to four runs of forged Dates, up to 1,500 posts long
        for _ in 0..=next(4) {
            let (at, len) = (next(list.len() as u64) as usize, 1 + next(1500) as usize);
            let forged = match next(3) {
                0 => unix("2025-03-01T00:00:00+00:00"),
                1 => jan_1() + next(6 * 86_400) as i64,
                _ => unix("2035-01-01T00:00:00+00:00"),
            };
            for slot in list.iter_mut().skip(at).take(len) {
                slot.1 = forged;
            }
        }

        let port = spawn_server(Server::new(slot_posts(&list)));
        let pool = BlockingPool::new(&[mock(port, "secret", 2, 1)]);
        pool.connect().unwrap();
        let (low, high) = (list[0].0, list.last().unwrap().0);
        let mut ranges: Vec<(u64, u64)> = (oldest_day..=newest_day)
            .map(|day| {
                let range = atlas::indexer::chunk_range(
                    &pool.pool,
                    0,
                    GROUP,
                    (low, high),
                    day,
                    (oldest_day, newest_day),
                    (high, 0),
                    false,
                );
                pool.block_on(range).unwrap()
            })
            .filter(|(start, end)| start <= end)
            .collect();
        ranges.sort();
        let mut covered = low - 1;
        for (start, end) in ranges {
            assert!(start <= covered + 1, "case {case}: {} to {} in no chunk", covered + 1, start - 1);
            covered = covered.max(end);
        }
        assert_eq!(covered, high, "case {case}: the chunks stop short of the high mark");
    }
}

/// Adjacent day chunks done on two servers whose numbering differs (one has
/// a hole near the day boundary) with a run of forged Dates across the
/// boundary: every article between them is in one or the other.
#[test]
fn adjacent_days_on_two_servers_leave_no_article_between_them() {
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap();
    // a post a minute for three days; a run before the day 1 / day 2
    // boundary dated a day after the last
    let boundary = 2 * 1440u64;
    let forged = (boundary - 400)..(boundary - 250);
    let date = |i: u64| {
        let when = if forged.contains(&i) {
            start + chrono::Duration::hours(3 * 24 + 12)
        } else {
            start + chrono::Duration::minutes(i as i64)
        };
        when.to_rfc2822()
    };
    // "127.0.0.1" numbers them from 1, "localhost" from 50_001 with a hole
    // of a billion numbers before the run
    let number_b = |i: u64| if i < boundary - 500 { 50_001 + i } else { 1_000_050_001 + i };
    let posts = |number: &dyn Fn(u64) -> u64| -> Vec<common::Post> {
        (0..3 * 1440u64)
            .map(|i| {
                let mut p = post_at(number(i), &format!(r#""p{i}.bin" yEnc (1/1)"#), &date(i));
                p.message_id = format!("<m{i}@x>");
                p
            })
            .collect()
    };
    let (pa, pb) = (spawn_server(Server::new(posts(&|i| i + 1))), spawn_server(Server::new(posts(&number_b))));
    let mut b = mock(pb, "secret", 2, 2);
    b.host = "localhost".into();
    let pool = BlockingPool::new(&[mock(pa, "secret", 2, 1), b]);
    pool.connect().unwrap();

    let day0 = atlas::chunks::unix_day(start.timestamp());
    let days = (day0, day0 + 2);
    let (a_marks, b_marks) = ((1, 3 * 1440), (50_001, number_b(3 * 1440 - 1)));
    let range = |server: usize, marks: (u64, u64), day: i64, safety: u64| {
        pool.block_on(atlas::indexer::chunk_range(
            &pool.pool,
            server,
            GROUP,
            marks,
            day,
            days,
            (marks.1, safety),
            false,
        ))
        .unwrap()
    };
    // day 1 on "localhost", day 2 on "127.0.0.1"
    let lost = |safety: u64| -> Vec<u64> {
        let (b_start, b_end) = range(1, b_marks, day0 + 1, safety);
        let (a_start, a_end) = range(0, a_marks, day0 + 2, safety);
        (1440 + 120..3 * 1440)
            .filter(|&i| !(b_start..=b_end).contains(&number_b(i)) && !(a_start..=a_end).contains(&(i + 1)))
            .collect()
    };
    // the date searches alone leave a gap: the forged run moves them differently
    assert!(!lost(0).is_empty());
    let lost = lost(atlas::indexer::CHUNK_SAFETY);
    assert!(lost.is_empty(), "{} lost, from {:?}", lost.len(), lost.first());
}

#[test]
fn mock_server_enables_tcp_nodelay_and_serves_xover() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::time::Duration;

    for buffer_listing in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut server = Server::new(vec![common::post(1, r#""p1.bin" yEnc (1/1)"#, 10, vec![])]);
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

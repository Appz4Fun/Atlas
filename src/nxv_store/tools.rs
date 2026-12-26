//! `atlas --header-store`: tools that read a copy of the store (the indexer holds its own store's lock while it runs,
//! soo these refuse it rather than replay and append to the same files).
//!
//! - `link --store DIR --from UNIX --to UNIX`: one pass over the store's obfuscated rows posted in that span (with two
//!   hours either side), grouped by poster and chained into uploads by the linker's own rule (`xref::chain`), and what
//!   it found.
//! - `link-day --store DIR --day YYYY-MM-DD`: the store's own linker (`nxv_store::linker`) over one wall-clock day,
//!   every hour of it taken as ready and every other hour as linked already, its state in a scratch folder beside the
//!   store; reports the releases it would save (nothing is saved) and how long the day took.
//! - `stats --store DIR`: segments, blocks, rows and bytes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use nntp_xover_engine::container::NxvBlockView;
use nntp_xover_engine::streamer::{NxvRangeCursor, XoverStreamScratch};

use super::store::{DAY, KeepSet, Store, StoreConfig};

fn arg<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

pub fn run_cli(args: &[String]) -> i32 {
    let rest: Vec<String> = args.iter().skip_while(|a| *a != "--header-store").skip(1).cloned().collect();
    let r = match rest.first().map(String::as_str) {
        Some("link") => link(&rest),
        Some("link-day") => link_day(&rest),
        Some("stats") => stats(&rest),
        _ => {
            println!(
                "usage: atlas --header-store link --store DIR --from UNIX --to UNIX | link-day --store DIR --day YYYY-MM-DD [--from UNIX --to UNIX] | stats --store DIR"
            );
            return 1;
        }
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            println!("header store: {e:#}");
            1
        }
    }
}

fn keep_all() -> KeepSet {
    KeepSet { live_from: i64::MIN / 2, ..KeepSet::default() }
}

fn dir_bytes(dir: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                n += dir_bytes(&p);
            } else {
                n += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    n
}

fn stats(args: &[String]) -> Result<()> {
    let dir = PathBuf::from(arg(args, "--store").context("--store DIR")?);
    let (store, opened) = Store::open(StoreConfig::new(&dir), keep_all())?;
    let bucket_segs = store.bucket_segments();
    let subday = bucket_segs.iter().filter(|(_, _, span, _)| *span < DAY).count();
    let legacy = bucket_segs.len() - subday;
    println!(
        "{}: {} groups, {} segments ({subday} sub-day, {legacy} day), {} blocks, {:.2} GB",
        dir.display(),
        store.group_names().len(),
        opened.segments,
        opened.blocks,
        dir_bytes(&dir) as f64 / 1e9
    );
    let mut rows = 0u64;
    let mut sizes: Vec<u32> = Vec::new();
    for g in store.group_names() {
        for (_, e) in store.blocks(&g, i64::MIN / 4, i64::MAX / 4) {
            rows += e.rows as u64;
            sizes.push(e.rows);
        }
    }
    sizes.sort_unstable();
    if !sizes.is_empty() {
        println!(
            "rows {rows}; rows per block median {}, p10 {}, p90 {}",
            sizes[sizes.len() / 2],
            sizes[sizes.len() / 10],
            sizes[sizes.len() * 9 / 10]
        );
    }
    store.close()
}

/// One article the linker considers.
struct Art {
    poster: String,
    posted: i64,
    group: i64,
    bytes: i64,
}

fn link(args: &[String]) -> Result<()> {
    let dir = PathBuf::from(arg(args, "--store").context("--store DIR")?);
    let from: i64 = arg(args, "--from").context("--from UNIX")?.parse()?;
    let to: i64 = arg(args, "--to").context("--to UNIX")?.parse()?;
    let (store, _) = Store::open(StoreConfig::new(&dir), keep_all())?;
    let t = Instant::now();
    let (lo, hi) = (from - 2 * 3600, to + 2 * 3600);
    let mut group_ids: HashMap<String, i64> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut arts: Vec<Art> = Vec::new();
    let (mut blocks, mut rows, mut dup) = (0u64, 0u64, 0u64);
    let mut scratch = XoverStreamScratch::new();
    for g in store.group_names() {
        let gid = {
            let n = group_ids.len() as i64;
            *group_ids.entry(g.clone()).or_insert(n)
        };
        // block ranges are UTC and the linker's times the poster's wall clock: a margin for any time zone
        for (map, e) in store.blocks(&g, lo - 14 * 3600, hi + 14 * 3600) {
            blocks += 1;
            let view = NxvBlockView::from_mmap_slice(&map[e.offset as usize..])?;
            let mut cur = NxvRangeCursor::new_for_art_range(view, 0, u64::MAX)?;
            loop {
                scratch.wire_buf.clear();
                if !cur.format_next_row(&mut scratch) {
                    break;
                }
                rows += 1;
                let n = scratch.wire_buf.len().saturating_sub(2);
                let Some(ov) = crate::nntp::overview_of(&scratch.wire_buf[..n]) else { continue };
                let a = ov.into_article();
                if !crate::xref::keeps(&a) {
                    continue;
                }
                // the poster's wall clock, as the linker reads it
                let Some(posted) = crate::dates::naive_timestamp(&a.date) else { continue };
                if posted < lo || posted > hi {
                    continue;
                }
                if !seen.insert(a.message_id.clone()) {
                    dup += 1;
                    continue;
                }
                arts.push(Art { poster: a.author, posted, group: gid, bytes: a.bytes });
            }
        }
    }
    let read = t.elapsed();
    let mine = chain_summary(&arts, from, to);
    let total = t.elapsed();
    println!(
        "store pass over {}..{} (±2h): {blocks} blocks, {rows} rows read in {:.1}s; {} obfuscated articles kept ({dup} repeats dropped), {} files",
        crate::xref::iso_pub(from),
        crate::xref::iso_pub(to),
        read.as_secs_f64(),
        arts.len(),
        mine.files
    );
    println!("  {}; pass took {:.1}s", mine.line(), total.as_secs_f64());
    store.close()
}

/// What one linker pass over a set of articles makes of the span `from..=to`.
struct Summary {
    files: usize,
    uploads: u64,
    cross: u64,
    up_files: u64,
    articles: i64,
    bytes: i64,
    noise: u64,
}

impl Summary {
    fn line(&self) -> String {
        format!(
            "uploads starting in the span: {} ({} across groups), {} files, {} articles, {:.1} GB; {} too small",
            self.uploads,
            self.cross,
            self.up_files,
            self.articles,
            self.bytes as f64 / 1e9,
            self.noise
        )
    }
}

/// Articles grouped into files by poster and the files chained into uploads by the linker's rule (`xref::chain`);
/// the uploads whose first article falls in the span are counted.
fn chain_summary(arts: &[Art], from: i64, to: i64) -> Summary {
    let mut by_poster: BTreeMap<&str, crate::xref::FileSum> = BTreeMap::new();
    let mut bytes_by_poster: HashMap<&str, i64> = HashMap::new();
    for a in arts {
        let f = by_poster.entry(a.poster.as_str()).or_insert_with(|| crate::xref::FileSum {
            poster: a.poster.clone(),
            n: 0,
            first: i64::MAX,
            last: i64::MIN,
            added: 0,
            groups: BTreeSet::new(),
        });
        f.n += 1;
        f.first = f.first.min(a.posted);
        f.last = f.last.max(a.posted);
        f.groups.insert(a.group);
        *bytes_by_poster.entry(a.poster.as_str()).or_default() += a.bytes.max(0);
    }
    let files: Vec<crate::xref::FileSum> = by_poster.into_values().collect();
    let chains = crate::xref::chain(&files, &[]);
    let mut s = Summary { files: files.len(), uploads: 0, cross: 0, up_files: 0, articles: 0, bytes: 0, noise: 0 };
    for (_, members) in &chains {
        let articles: i64 = members.iter().map(|&i| files[i].n).sum();
        let first = members.iter().map(|&i| files[i].first).min().unwrap_or(0);
        if first < from || first > to {
            continue;
        }
        if articles < crate::xref::MIN_UPLOAD_ARTICLES {
            s.noise += 1;
            continue;
        }
        s.uploads += 1;
        s.up_files += members.len() as u64;
        s.articles += articles;
        s.bytes +=
            members.iter().map(|&i| bytes_by_poster.get(files[i].poster.as_str()).copied().unwrap_or(0)).sum::<i64>();
        let groups: BTreeSet<i64> = members.iter().flat_map(|&i| files[i].groups.iter().copied()).collect();
        if groups.len() > 1 {
            s.cross += 1;
        }
    }
    s
}

fn link_day(args: &[String]) -> Result<()> {
    use super::linker::{Linker, State};
    let dir = PathBuf::from(arg(args, "--store").context("--store DIR")?);
    let day_name = arg(args, "--day").context("--day YYYY-MM-DD")?;
    let day = super::segment::parse_day_name(day_name).context("--day YYYY-MM-DD")?;
    // only these hours of it, when given (wall clock, unix seconds)
    let from: i64 = arg(args, "--from").map_or(Ok(day * DAY), str::parse)?;
    let to: i64 = arg(args, "--to").map_or(Ok(day * DAY + DAY - 1), str::parse)?;
    let (first_hour, last_hour) = (from.div_euclid(3600), to.div_euclid(3600));
    let (store, _) = Store::open(StoreConfig::new(&dir), keep_all())?;
    let state_dir = dir.parent().unwrap_or(Path::new(".")).join(format!("linkstate-{day_name}"));
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir)?;
    // every hour but the day's linked already, every block read already: the passes take that day alone
    let now = (day + 40) * DAY;
    let mut state = State::default();
    let segs = store.bucket_segments();
    let first_day = segs.iter().map(|s| s.1.div_euclid(DAY)).min().unwrap_or(day);
    let last_day = segs.iter().map(|s| (s.1 + s.2 - 1).div_euclid(DAY)).max().unwrap_or(day);
    for h in (first_day - 2) * 24..(last_day + 3) * 24 {
        if h < first_hour || h > last_hour {
            state.linked.insert(h);
        }
    }
    for (g, start_ts, span_secs, n) in &segs {
        state.counts.insert((g.clone(), (*start_ts, *span_secs)), *n as u32);
        let first = start_ts.div_euclid(DAY);
        let last = start_ts.saturating_add(span_secs.max(&1) - 1).div_euclid(DAY);
        for d in first..=last {
            state.seen.insert(d, now - 2 * DAY);
        }
    }
    state.save(&state_dir)?;
    let mut linker = Linker::open_in(&state_dir, now)?;
    let t = Instant::now();
    let (mut releases, mut uploads, mut late, mut articles, mut files, mut blocks, mut rows, mut kept, mut read) =
        (0usize, 0u64, 0u64, 0usize, 0usize, 0u64, 0u64, 0u64, 0f64);
    let mut bytes = 0i64;
    let mut cross = 0usize;
    let mut passes = 0;
    // the uploads whose first article falls in the hours asked for, as `link` counts them
    let (mut in_span, mut in_span_files, mut in_span_articles) = (0usize, 0usize, 0usize);
    while let Some(found) = linker.pass(&store, now, &HashSet::new(), &|| false)? {
        passes += 1;
        let st = found.stats.clone();
        println!(
            "  pass {passes}: hours {}..{}: {} blocks, {} rows in {:.1}s read, {:.1}s in all; {} kept, {} uploads, {} late files",
            crate::xref::iso_pub(found.hours.first().copied().unwrap_or(0) * 3600),
            crate::xref::iso_pub(found.hours.last().copied().unwrap_or(0) * 3600 + 3599),
            st.blocks,
            st.rows,
            st.read_secs,
            st.secs,
            st.kept,
            st.uploads,
            st.late_files
        );
        releases += found.releases.len();
        uploads += st.uploads;
        late += st.late_files;
        blocks += st.blocks;
        rows += st.rows;
        kept += st.kept;
        read += st.read_secs;
        for r in &found.releases {
            articles += r.articles.len();
            bytes += r.size;
            let f: HashSet<&str> = r.articles.iter().filter_map(|a| a.filename.as_deref()).collect();
            files += f.len();
            let first = r.articles.iter().filter_map(|a| crate::dates::naive_timestamp(&a.date)).min();
            if first.is_some_and(|t| t >= from && t <= to) {
                in_span += 1;
                in_span_files += f.len();
                in_span_articles += r.articles.len();
            }
        }
        let groups: HashSet<String> = found.releases.iter().map(|r| r.group.clone()).collect();
        cross += groups.len();
        linker.ack(found)?;
    }
    let _ = cross;
    println!(
        "{day_name}: {passes} passes in {:.1}s ({blocks} blocks, {rows} rows, {:.1}s reading, {kept} obfuscated articles kept)",
        t.elapsed().as_secs_f64(),
        read
    );
    println!(
        "  releases {releases} ({uploads} uploads, {late} late files), {files} files, {articles} articles, {:.1} GB",
        bytes as f64 / 1e9
    );
    println!(
        "  of them starting in {}..{}: {in_span} uploads, {in_span_files} files, {in_span_articles} articles",
        crate::xref::iso_pub(from),
        crate::xref::iso_pub(to)
    );
    store.close()
}

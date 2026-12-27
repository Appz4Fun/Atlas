//! The files of one upload, linked back together. A fully obfuscated upload posts every file under its own random
//! subject and poster, soo each file is a release row of its own: the recovery volumes get the release's name from their
//! PAR2 set, and the files they repair sit in rows with no name at all. The set lists each file it repairs with its exact
//! size and the MD5 of its first 16 KiB, which a file's first article shows too. A row whose file matches is that file,
//! and it leads the upload: the volume rows link to it, and it takes their name.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use md5::{Digest, Md5};

use crate::catalog_facts::{FileInfo, SegmentPick, SegmentRef};
use crate::config::{ArchiveConfig, Config};
use crate::par2::{self, Par2File};
use crate::postprocess::bodies::PAST_BUDGET;
use crate::postprocess::step::{
    BodyRequest, Got, Needs, Outcome, ReleaseInfo, Reruns, Step, StepCtx, StepError, StepId, StepMask, StepMutation,
    StepWrite, mask,
};

use super::names::best_name;
use super::steps::{fetch_one, first_article};
use super::store::SOURCE_PAR2;
use super::{ARTICLE_CAP, NAME_SOURCE_PAR2, select};

pub const LINK_STEP: StepId = StepId(7);

/// Files smaller than this aren't looked for: an NFO or a sample says too little, and costs a fetch all the same.
const MIN_LINKED: u64 = 1 << 20;
/// Without the first 16 KiB, a file is known by its exact size alone, which only a big one makes safe.
const MIN_SIZE_ONLY: u64 = 64 << 20;
/// How far apart, in ids of this shard, an upload's rows can be: they're read from one run of articles, but other
/// groups' saves come in between, and an upload cut across groups lands in each group's own run.
pub(crate) const ID_WINDOW: i64 = 2_000_000;

/// How far apart, in seconds, a small file posted beside a release can say it was posted: an upload's files go up
/// within a minute or two of each other, and this allows a slow one.
pub(crate) const BESIDE_SECS: i64 = 30 * 60;
/// Rows checked, at most, for the small files one release's set names.
pub(crate) const BESIDE_CHECKS: usize = 8;
/// Names looked up, at most, for one release's small files.
const BESIDE_LOOKUPS: usize = 32;
/// How far apart in days an upload's files can say they were posted. Real ones are an hour or two; a slow or resumed
/// upload a day or two.
pub(crate) const DAY_WINDOW: f64 = 3.0;
/// Rows looked at, at most, and articles fetched to check them, per run.
pub(crate) const MAX_CANDIDATES: usize = 20_000;
const MAX_CHECKS: usize = 64;
/// A volume whose files haven't turned up looks again this often, while it's this new.
const LOOK_AGAIN_SECS: i64 = 3 * 3600;
const LOOK_AGAIN_FOR_DAYS: f64 = 14.0;
/// A volume that ran out of articles to fetch before it ran out of rows to check goes on this soon, until it has
/// checked this many.
pub(super) const RESUME_SECS: i64 = 300;
const MAX_TRIED: i64 = 2_000;
/// How long after one file's last article the next file of the same upload may start, for the end-to-start join that
/// puts a set's rows ahead of the rest. Tools post files in series, and on real uploads nearly every gap is under two
/// seconds; this allows a connection that stalled.
const JOIN_GAP_SECS: f64 = 60.0;

/// The steps a rename runs again, database ones and network ones.
static ON_RENAME: LazyLock<(StepMask, StepMask)> = LazyLock::new(|| {
    // The native registry's rename policy, without constructing service-backed steps.
    crate::postprocess::steps::catalog()
        .iter()
        .filter(|s| {
            matches!(
                s.name,
                "upload_link"
                    | "predb_match"
                    | "category"
                    | "media_parse"
                    | "opensubtitles_imdb"
                    | "media_lookup"
                    | "media_nfo"
            )
        })
        .fold(
            (0, 0),
            |(db, net), s| {
                if s.needs == Needs::Database { (db | mask(s.id), net) } else { (db, net | mask(s.id)) }
            },
        )
});

fn is_par2_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".par2")
}

/// The files of a set worth looking for: big enough, each told apart from the rest by its size and first 16 KiB, and
/// each bound to its file id. Two the same would be a guess; one not bound could claim any size under any id.
pub fn wanted(files: &[Par2File]) -> Vec<&Par2File> {
    let mut seen: HashMap<(u64, [u8; 16]), usize> = HashMap::new();
    for f in files {
        *seen.entry((f.size, f.md5_16k)).or_default() += 1;
    }
    files.iter().filter(|f| f.bound && f.size >= MIN_LINKED && seen[&(f.size, f.md5_16k)] == 1).collect()
}

/// Whether a file of `expected` articles can be one of `size` bytes, from what its articles weigh on the wire: `bytes`
/// over `parts`, which counts a header and yEnc's few percent on top of what each holds.
pub fn parts_fit(size: u64, expected: i64, bytes: i64, parts: i64) -> bool {
    if expected <= 0 || bytes <= 0 || parts <= 0 {
        return false;
    }
    let on_wire = bytes as f64 / parts as f64;
    // what an article holds, at most and at least, for that much on the wire
    let (most, least) = (on_wire / 1.005, on_wire / 1.08);
    let size = size as f64;
    let (fewest, most_parts) = ((size / most).ceil() as i64, (size / least).ceil() as i64);
    (fewest - 1..=most_parts + 1).contains(&expected)
}

/// What a file's article says of the whole file: its size, and the MD5 of its first 16 KiB when it's the first article.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub size: Option<u64>,
    pub md5_16k: Option<[u8; 16]>,
}

impl Seen {
    pub fn of_article(raw: &[u8]) -> Seen {
        let article = crate::probe::yenc::split_article(raw);
        let Some(y) = crate::probe::yenc::parse(&article.lines) else { return Seen::default() };
        let first = y.begin.is_none_or(|b| b <= 1) && y.part.is_none_or(|p| p <= 1);
        let md5_16k = first.then(|| crate::nntp::yenc_decode(&article.lines)).flatten().and_then(|body| {
            let want = y.file_size.map_or(16_384, |size| size.min(16_384)) as usize;
            body.get(..want).map(|head| Md5::digest(head).into())
        });
        Seen { size: y.file_size, md5_16k }
    }

    fn unique_match(&self, missing: &[&Par2File], opaque: bool, id: i64, tried: &mut Vec<i64>) -> Option<usize> {
        let mut matches = missing.iter().enumerate().filter(|(_, file)| self.matches_volume(file, opaque));
        match (matches.next(), matches.next()) {
            (Some((at, _)), None) => Some(at),
            (None, _) => {
                tried.push(id);
                None
            }
            // Ambiguous size matches may become unique with first bytes.
            _ => None,
        }
    }

    fn matches_volume(&self, file: &Par2File, opaque: bool) -> bool {
        (!opaque || self.md5_16k.is_some()) && self.is(file)
    }

    /// Whether this is the set's file: the same size to the byte, and the same first 16 KiB when that's known.
    pub fn is(&self, file: &Par2File) -> bool {
        self.size == Some(file.size)
            && match self.md5_16k {
                Some(md5) => md5 == file.md5_16k,
                None => file.size >= MIN_SIZE_ONLY,
            }
    }
}

/// When a file's articles were posted, by the best clock its headers had: the posting tool's own milliseconds or the
/// server's, as `file_timing` keeps them, or else the poster's Date header. Seconds since the epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Clock {
    pub start: f64,
    pub end: f64,
}

impl Clock {
    /// `clock_first`/`clock_last` are milliseconds, `first_date`/`last_date` seconds.
    pub fn of(first_date: Option<i64>, last_date: Option<i64>, first: Option<i64>, last: Option<i64>) -> Option<Clock> {
        match (first, last) {
            (Some(first), Some(last)) if first > 0 && last >= first => {
                Some(Clock { start: first as f64 / 1000.0, end: last as f64 / 1000.0 })
            }
            _ => match (first_date, last_date) {
                (Some(first), Some(last)) if first > 0 && last >= first => {
                    Some(Clock { start: first as f64, end: last as f64 })
                }
                _ => None,
            },
        }
    }

    /// How many seconds apart two files were posted, end to start either way: 0 when they overlap.
    pub fn gap(&self, other: &Clock) -> f64 {
        if self.end <= other.start {
            other.start - self.end
        } else if other.end <= self.start {
            self.start - other.end
        } else {
            0.0
        }
    }

    /// Whether `other` is a file of the same run of posting as this one: the one before or after it, within
    /// `JOIN_GAP_SECS`, by `merging`'s end-to-start window.
    pub fn joins(&self, other: &Clock) -> bool {
        use crate::merging::{CandidateFileRun, JoinOptions, ReleaseAssembler};
        let run = |name: &str, clock: &Clock| CandidateFileRun {
            filename: name.to_string(),
            group: String::new(),
            poster: String::new(),
            size: 0,
            yenc_total: None,
            yenc_part_size: None,
            file_index: None,
            rar_volume_idx: None,
            archive_format: None,
            member_id: None,
            byte_offset: 0,
            t_start: clock.start,
            t_end: clock.end,
            file_crc: None,
            md5_16k: None,
            full_md5: None,
            unpacked_crc32: None,
            creation_salt: None,
            is_obfuscated: false,
        };
        let options = JoinOptions { max_gap_seconds: JOIN_GAP_SECS, ..JoinOptions::default() };
        let joined = ReleaseAssembler::join_runs(&[run("a", self), run("b", other)], Some(&options));
        joined.len() == 1
    }
}

/// A row that may hold one of the set's files.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    id: i64,
    bytes: i64,
    parts: i64,
    file: FileInfo,
    /// days from the volume's own date
    apart: f64,
    clock: Option<Clock>,
}

impl Candidate {
    /// Checked storage adapters supply read facts, never mutation authority.
    pub(crate) fn from_read(id: i64, bytes: i64, parts: i64, file: FileInfo, apart: f64, clock: Option<Clock>) -> Self {
        Self { id, bytes, parts, file, apart, clock }
    }
}

/// A file's clock, from its timing row.
fn clock_of(ctx: &StepCtx<'_>, file_id: i64) -> Result<Option<Clock>, StepError> {
    ctx.data().file_clock(file_id)
}

#[derive(Default)]
pub struct LinkStep {
    limits: std::sync::Mutex<ArchiveConfig>,
}

impl LinkStep {
    /// The set's file, when the row is nothing but PAR2: files all named .par2, or one file whose set was read from it.
    fn par2_file(&self, ctx: &StepCtx<'_>, files: &[FileInfo]) -> Result<Option<FileInfo>, StepError> {
        if files.iter().all(|f| is_par2_name(&f.filename)) {
            return Ok(select::par2_source(files).cloned());
        }
        if files.len() != 1 {
            return Ok(None);
        }
        let listed = ctx.data().archive_source_exists(ctx.release().id, SOURCE_PAR2)?;
        Ok(listed.then(|| files[0].clone()))
    }

    /// The small files a release's own PAR2 set names that aren't among its files: a thumbnail posted beside it under
    /// a subject without the release's name, which no name or poster joins, soo it's a row of its own. The
    /// set gives each file's exact size and the MD5 of its first 16 KiB, and a small file is one article: a row
    /// posted near this one, holding one file of that name, is fetched once and checked against both. One that
    /// matches is kept as found beside the release (`BESIDE_FILES`), and its post takes it in.
    fn small_beside(&self, ctx: &mut StepCtx<'_>, files: &[FileInfo]) -> Result<Outcome, StepError> {
        let me = ctx.release().clone();
        if files.iter().all(|f| is_par2_name(&f.filename)) {
            return Ok(Outcome::default());
        }
        // the PAR2 step reads no set of a release named as a picture: nothing would ever be kept to look by
        if select::par2_source(files).is_none() || select::classify(&me.name) == select::Kind::Image {
            return Ok(Outcome::default());
        }
        // a row of an upload linked by its set is that upload's to look after
        let lead = ctx.data().upload_lead(me.id)?;
        if lead.is_some() {
            return Ok(Outcome::default());
        }
        // only a set the PAR2 step read and kept: nothing is fetched to find out whether there's anything to look for.
        // In the visit that reads it, its writes aren't in yet: this looks again once they are, while the PAR2 step
        // hasn't finished with the release
        let Some(inventory) = ctx.data().par2_inventory(me.id)? else {
            let par2_done = ctx.data().finished_step_bits(me.id, mask(super::steps::PAR2_STEP))?;
            // the PAR2 step finishes or gives up on every release it applies to; one it passes over isn't waited on
            let wait_until = (par2_done == 0).then(|| chrono::Utc::now().timestamp() + RESUME_SECS);
            return Ok(Outcome { wait_until, ..Default::default() });
        };
        let own: HashSet<String> = files.iter().map(|f| f.filename.to_ascii_lowercase()).collect();
        // posted names that aren't the set's (an obfuscated post) say nothing of which small files are missing
        let named = inventory
            .files
            .iter()
            .filter(|f| f.size >= MIN_LINKED && !is_par2_name(&f.name))
            .all(|f| own.contains(&f.name.to_ascii_lowercase()));
        let outside = if named { beside_wanted(&inventory.files, &own) } else { Vec::new() };
        if outside.is_empty() {
            return Ok(Outcome::default());
        }
        let have = ctx.data().beside_par2_files(me.id)?;
        let mut missing: Vec<&Par2File> = outside.iter().copied().filter(|f| !have.contains(&f.file_id[..])).collect();
        let mut found: Vec<(i64, [u8; 16])> = Vec::new();
        let mut tried: Vec<i64> = Vec::new();
        let mut checks = 0;
        let mut out_of_bodies = false;
        // a small file the set names is a picture, often: the fetcher lets this step read one
        ctx.allow_pictures();
        let posted = me.posted_date.clone().unwrap_or_default();
        if let Some((from, to)) = beside_window(&posted, BESIDE_SECS) {
            // pictures first, then the set's order; a name with no row of its name costs a lookup and no check, and
            // the lookups stop at `BESIDE_LOOKUPS` soo a set of hundreds of small files costs no more
            let mut order = missing.clone();
            order.sort_by_key(|f| !crate::images::is_image_name(&f.name));
            'files: for want in order.into_iter().take(BESIDE_LOOKUPS) {
                for candidate in ctx.data().link_beside_candidates(me.id, &want.name, (&from, &to, &posted))? {
                    if checks >= BESIDE_CHECKS {
                        break 'files;
                    }
                    checks += 1;
                    let seen = match self.check(ctx, &candidate, true) {
                        Ok(Some(seen)) => seen,
                        // a run that finished no check at all goes on later only when one may: a budget too small
                        // for a single check would look again for ever
                        Ok(None) => {
                            out_of_bodies = checks > 1;
                            break 'files;
                        }
                        // what this run found is kept; the rest waits for a later one
                        Err(StepError::Transient(_) | StepError::OutOfBudget)
                            if !found.is_empty() || !tried.is_empty() =>
                        {
                            out_of_bodies = true;
                            break 'files;
                        }
                        Err(e) => return Err(e),
                    };
                    if seen.md5_16k.is_some() && seen.is(want) {
                        found.push((candidate.id, want.file_id));
                        missing.retain(|f| f.file_id != want.file_id);
                        break;
                    }
                    // another upload's file of the same name: not fetched again
                    tried.push(candidate.id);
                }
            }
        }
        let now = chrono::Utc::now().timestamp();
        // only a run cut short by the body budget goes on soon. Nothing waits for a file not saved yet: a wait holds
        // back the release's later steps, and a row of a post cut across groups misses its siblings' small files for
        // good. A release that grows is looked at again
        let wait_until = (out_of_bodies && found.is_empty() && !missing.is_empty()).then_some(now + RESUME_SECS);
        let mut writes: Vec<StepWrite> = tried
            .iter()
            .map(|other| StepWrite::for_mutation(me.id, StepMutation::RememberUploadCandidate { candidate_id: *other }))
            .collect();
        if found.is_empty() {
            let matched = !have.is_empty();
            return Ok(Outcome { matched, writes, wait_until, ..Default::default() });
        }
        for (row, file_id) in &found {
            writes.push(StepWrite::for_mutation(
                me.id,
                StepMutation::PlaceBesideFile { row_id: *row, owner_id: me.id, par2_file: Some(file_id.to_vec()) },
            ));
        }
        // the pictures step reads what's linked in: run again, now there's more
        let rerun = mask(crate::images::step::IMAGES_STEP);
        Ok(Outcome { matched: true, writes, rerun, wait_until, ..Default::default() })
    }

    /// The set's list of files: as the PAR2 step kept it, when it read the whole set, or else from the volume's first
    /// article and, when that doesn't hold all of it or can't be read, its last: a set repeats its descriptions there.
    /// With it, the writes that keep what was read, soo the next run reads nothing.
    fn inventory(
        &self,
        ctx: &mut StepCtx<'_>,
        file: &FileInfo,
    ) -> Result<(par2::Inventory, Vec<StepWrite>), StepError> {
        let id = ctx.release().id;
        if let Some(kept) = ctx.data().par2_inventory(id)? {
            return Ok((kept, Vec::new()));
        }
        let mut body = Vec::new();
        let first = first_article(ctx, file)?;
        if let Some(seg) = &first
            && let Some(got) = fetch_one(ctx, seg, &file.filename)?
        {
            body = got;
        }
        let scan = if is_par2_name(&file.filename) { par2::inventory } else { par2::sampled_inventory };
        let mut inventory = scan(&body);
        if !inventory.complete {
            let last =
                ctx.segments(file.id, &SegmentPick::Last(1)).map_err(StepError::from_inventory)?.into_iter().last();
            if let Some(last) = last.filter(|s| first.as_ref().is_none_or(|f| s.message_id != f.message_id))
                && let Some(more) = fetch_one(ctx, &last, &file.filename)?
            {
                body.extend(more);
                inventory = scan(&body);
            }
        }
        let kept = if inventory.files.is_empty() { Vec::new() } else { super::store::par2_file_writes(id, &inventory) };
        Ok((inventory, kept))
    }

    /// The article a file is checked by: its first, or any it has when that's missing.
    fn article_of(&self, ctx: &StepCtx<'_>, file: &FileInfo) -> Result<Option<SegmentRef>, StepError> {
        if let Some(first) = first_article(ctx, file)? {
            return Ok(Some(first));
        }
        Ok(ctx.segments(file.id, &SegmentPick::First(1)).map_err(StepError::from_inventory)?.into_iter().next())
    }

    /// What a candidate's article says, or None when this run may fetch no more.
    fn check(
        &self,
        ctx: &mut StepCtx<'_>,
        candidate: &Candidate,
        allow_size_only: bool,
    ) -> Result<Option<Seen>, StepError> {
        let Some(seg) = self.article_of(ctx, &candidate.file)? else { return Ok(Some(Seen::default())) };
        let wanted = BodyRequest {
            message_id: seg.message_id.clone(),
            file: candidate.file.filename.clone(),
            max_bytes: Some(ARTICLE_CAP),
        };
        let got = match ctx.fetch_article(&wanted)?.got {
            // the first is gone from the server: its last says the size, which is enough for a big file
            Got::Missing if allow_size_only => match self.last_article(ctx, &candidate.file, &seg.message_id)? {
                Some(last) => ctx.fetch_article(&BodyRequest { message_id: last.message_id, ..wanted })?.got,
                None => Got::Missing,
            },
            got => got,
        };
        Ok(match got {
            Got::Body(raw) => Some(Seen::of_article(&raw)),
            Got::Refused(why) if why == PAST_BUDGET => None,
            Got::Missing | Got::TooBig | Got::Refused(_) => Some(Seen::default()),
        })
    }

    /// A file's last article, unless that's the one already tried.
    fn last_article(&self, ctx: &StepCtx<'_>, file: &FileInfo, tried: &str) -> Result<Option<SegmentRef>, StepError> {
        let last = ctx.segments(file.id, &SegmentPick::Last(1)).map_err(StepError::from_inventory)?.into_iter().last();
        Ok(last.filter(|s| s.message_id != tried))
    }

    /// How many rows this volume has checked and found none of its files in, over its earlier runs.
    fn tried(&self, ctx: &StepCtx<'_>, id: i64) -> Result<i64, StepError> {
        ctx.data().upload_tried_count(id)
    }

    /// The lead's name, if it has none: the volume's own, or the set's best.
    fn lead_writes(&self, ctx: &StepCtx<'_>, lead: i64, files: &[Par2File]) -> Result<Vec<StepWrite>, StepError> {
        let named = ctx.data().release_name_marker(lead)?;
        let Some(None) = named else { return Ok(Vec::new()) };
        let me = ctx.release();
        let name = me.display_name.clone().or_else(|| best_name(files.iter().map(|f| (f.name.as_str(), f.size))));
        let Some(name) = name else { return Ok(Vec::new()) };
        let (db, net) = *ON_RENAME;
        let now = chrono::Utc::now().timestamp();
        Ok(vec![
            StepWrite::for_mutation(
                me.id,
                StepMutation::NameUploadLead { lead_id: lead, name, source: NAME_SOURCE_PAR2 },
            ),
            StepWrite::for_mutation(me.id, StepMutation::RerunUploadLead { lead_id: lead, clear: db | net, net }),
            StepWrite::for_mutation(me.id, StepMutation::QueueUploadLead { lead_id: lead, due_at: now }),
        ])
    }
}

/// Days since a `posted_date`, by SQLite's reading of it.
fn age_days(ctx: &StepCtx<'_>, release: &ReleaseInfo) -> Result<Option<f64>, StepError> {
    let Some(posted) = release.posted_date.as_deref() else { return Ok(None) };
    ctx.data().posted_age_days(posted)
}

impl Step for LinkStep {
    fn id(&self) -> StepId {
        LINK_STEP
    }
    fn name(&self) -> &'static str {
        "upload_link"
    }
    fn rank(&self) -> u16 {
        150
    }
    fn needs(&self) -> Needs {
        Needs::Bodies
    }
    fn enabled(&self, cfg: &Config) -> bool {
        *self.limits.lock().unwrap() = cfg.archive.clone();
        cfg.archive.enabled
    }
    /// Any row: `run` goes on only for a row of PAR2 files, whether or not its set gave it a name. A set whose names
    /// looked random named nothing, and its volumes link all the same.
    fn applies(&self, release: &ReleaseInfo) -> bool {
        let _ = release;
        true
    }
    /// A volume gets its name in the same run, from an earlier step, soo the name is what brings this back.
    fn reruns(&self) -> Reruns {
        Reruns { on_rename: true, on_growth: true }
    }
    fn run(&self, ctx: &mut StepCtx<'_>) -> Result<Outcome, StepError> {
        let id = ctx.release().id;
        let files = ctx.files().map_err(StepError::from_inventory)?;
        let Some(par2_file) = self.par2_file(ctx, &files)? else {
            // small files its set names, then the ones it doesn't: an NFO posted on its own, a counted thumbnail
            let by_set = self.small_beside(ctx, &files)?;
            let picture_found = by_set.rerun & mask(crate::images::step::IMAGES_STEP) != 0;
            let by_name = match super::beside::by_name(ctx, &files, picture_found) {
                Ok(found) => found,
                // what the set found is kept; the rest waits for a later run
                Err(StepError::OutOfBudget | StepError::Transient(_)) if !by_set.writes.is_empty() => {
                    Outcome { wait_until: Some(chrono::Utc::now().timestamp() + RESUME_SECS), ..Default::default() }
                }
                Err(e) => return Err(e),
            };
            return Ok(merged(by_set, by_name));
        };
        // the upload this row is in already, and which of its set's files that has
        let mine = ctx.data().upload_lead(id)?;
        let mut members = HashSet::new();
        let mut have: HashSet<Vec<u8>> = HashSet::new();
        if let Some(lead) = mine {
            for (member, file) in ctx.data().upload_members(lead)? {
                members.insert(member);
                have.extend(file);
            }
        }
        let (inventory, kept) = self.inventory(ctx, &par2_file)?;
        let young = age_days(ctx, ctx.release())?.is_some_and(|days| days < LOOK_AGAIN_FOR_DAYS);
        let now = chrono::Utc::now().timestamp();
        let wanted = wanted(&inventory.files);
        let opaque = !is_par2_name(&par2_file.filename);
        let set = sealed_set(&inventory, &wanted);
        if wanted.is_empty() || (opaque && set.is_none()) {
            // a set that couldn't be read at all may be readable later
            let wait_until = ((inventory.files.is_empty() || (opaque && !inventory.complete)) && young)
                .then_some(now + LOOK_AGAIN_SECS);
            return Ok(Outcome { matched: mine.is_some(), wait_until, writes: kept, ..Default::default() });
        }
        // a set read only in part may have more files than it shows: the link can't call itself whole, and it looks
        // again for the rest of the list
        let unknown = i64::from(!inventory.complete);
        let mut missing: Vec<&Par2File> = wanted.iter().copied().filter(|f| !have.contains(&f.file_id[..])).collect();
        let (mut found, mut tried, mut more) = (Vec::new(), Vec::new(), false);
        if !missing.is_empty() {
            let sizes = missing.iter().fold((u64::MAX, 0), |(least, most), f| (least.min(f.size), most.max(f.size)));
            let mut candidates = ctx.data().link_candidates(ctx.release(), sizes, set, opaque)?;
            candidates.retain(|c| {
                !members.contains(&c.id)
                    && c.file.expected.is_some_and(|expected| {
                        missing.iter().any(|want| parts_fit(want.size, expected, c.bytes, c.parts))
                    })
            });
            // rows whose first article is indexed go first: those can tell apart files of the same size, where a later
            // article only gives the size. Among those, the files posted right before or after this volume, by the
            // best clock there is: an upload's files go up one after the other
            let my_clock = clock_of(ctx, par2_file.id)?;
            let mut ordered = Vec::with_capacity(candidates.len());
            for candidate in candidates {
                let later = first_article(ctx, &candidate.file)?.is_none();
                if opaque && later {
                    continue;
                }
                let (joined, gap) = match (my_clock, candidate.clock) {
                    (Some(mine), Some(theirs)) => (mine.joins(&theirs), mine.gap(&theirs)),
                    _ => (false, candidate.apart * 86_400.0),
                };
                ordered.push((later, !joined, gap, candidate));
            }
            ordered.sort_by(|(a_later, a_apart, a_gap, _), (b_later, b_apart, b_gap, _)| {
                a_later.cmp(b_later).then(a_apart.cmp(b_apart)).then(a_gap.total_cmp(b_gap))
            });
            let mut checks = 0;
            for (_, _, _, candidate) in ordered {
                if missing.is_empty() {
                    break;
                }
                let fits = candidate.file.expected.is_some_and(|expected| {
                    missing.iter().any(|want| parts_fit(want.size, expected, candidate.bytes, candidate.parts))
                });
                if !fits {
                    continue;
                }
                if checks >= MAX_CHECKS {
                    more = true;
                    break;
                }
                checks += 1;
                let seen = match self.check(ctx, &candidate, !opaque) {
                    Ok(Some(seen)) => seen,
                    // out of bodies for now: what was learned so far is kept, and the rest waits for a later run
                    Ok(None) => {
                        more = true;
                        break;
                    }
                    Err(StepError::OutOfBudget) if !found.is_empty() || !tried.is_empty() => {
                        more = true;
                        break;
                    }
                    Err(e) => return Err(e),
                };
                if let Some(at) = seen.unique_match(&missing, opaque, candidate.id, &mut tried) {
                    found.push((candidate, missing.remove(at)));
                }
            }
        }
        let wait_until = if more && !missing.is_empty() && self.tried(ctx, id)? + (tried.len() as i64) < MAX_TRIED {
            Some(now + RESUME_SECS)
        } else if (!missing.is_empty() || unknown != 0) && young {
            Some(now + LOOK_AGAIN_SECS)
        } else {
            None
        };
        let mut writes = kept;
        writes.extend(candidate_progress(id, &tried, opaque, more, unknown == 0));
        // every file of the set, the ones too small or too alike to look for too: the upload isn't whole without them
        let looks_for = inventory.files.len() as i64 + unknown;
        if found.is_empty() {
            // what it looks for may be known better now
            if let Some(lead) = mine {
                writes.push(StepWrite::for_mutation(
                    id,
                    StepMutation::LinkUploadRecovery { lead_id: lead, wanted: looks_for, set_id: set },
                ));
            }
            return Ok(Outcome { matched: mine.is_some(), writes, wait_until, ..Default::default() });
        }
        // the uploads this joins: its own, and any a file it found leads. The biggest file leads them all
        let mut uploads: Vec<(i64, i64)> = Vec::new();
        if let Some(lead) = mine {
            uploads.push((lead, ctx.data().release_size(lead)?.unwrap_or(0)));
        }
        for (candidate, _) in &found {
            let leads = ctx.data().upload_is_lead(candidate.id)?;
            if leads {
                uploads.push((candidate.id, candidate.bytes));
            }
        }
        let lead = found
            .iter()
            .map(|(c, _)| (c.id, c.bytes))
            .chain(uploads.iter().copied())
            .max_by_key(|&(_, bytes)| bytes)
            .map_or(id, |(lead, _)| lead);
        for (old, _) in uploads.iter().filter(|(old, _)| *old != lead) {
            // Settlement locks every member of an upload it moves. Reading them here counts them among this visit's
            // participants, soo an upload too big to move fails this step for the release (`OverAdmission`) instead
            // of the settlement, which on a big enough upload ended the owner session on every start.
            ctx.data().upload_members(*old)?;
            writes.push(StepWrite::for_mutation(id, StepMutation::MoveUpload { from_id: *old, to_id: lead }));
        }
        for (candidate, file) in &found {
            writes.push(StepWrite::for_mutation(
                id,
                StepMutation::LinkUploadData { member_id: candidate.id, lead_id: lead, par2_file: file.file_id },
            ));
        }
        writes.push(StepWrite::for_mutation(
            id,
            StepMutation::LinkUploadRecovery { lead_id: lead, wanted: looks_for, set_id: set },
        ));
        writes.push(StepWrite::for_mutation(id, StepMutation::ClearContentFingerprint));
        writes.extend(self.lead_writes(ctx, lead, &inventory.files)?);
        Ok(Outcome { matched: true, writes, wait_until, ..Default::default() })
    }
}

/// The files of a release's set to look for beside it: small ones (an upload's big files are its own rows' to find),
/// bound to their ids, told apart from the rest, not PAR2, and not among the release's own files (lowercased names).
fn beside_wanted<'a>(files: &'a [Par2File], own: &HashSet<String>) -> Vec<&'a Par2File> {
    let mut seen: HashMap<(u64, [u8; 16]), usize> = HashMap::new();
    for f in files {
        *seen.entry((f.size, f.md5_16k)).or_default() += 1;
    }
    files
        .iter()
        .filter(|f| f.bound && f.size > 0 && f.size < MIN_LINKED && seen[&(f.size, f.md5_16k)] == 1)
        .filter(|f| !is_par2_name(&f.name) && !own.contains(&f.name.to_ascii_lowercase()))
        .collect()
}

/// `posted` (as releases keep it, `YYYY-MM-DD HH:MM:SS`) less and plus `secs`, in the same form.
pub(crate) fn beside_window(posted: &str, secs: i64) -> Option<(String, String)> {
    let at = chrono::NaiveDateTime::parse_from_str(posted.get(..19)?, "%Y-%m-%d %H:%M:%S").ok()?;
    let shift = chrono::Duration::seconds(secs);
    let form = |t: chrono::NaiveDateTime| t.format("%Y-%m-%d %H:%M:%S").to_string();
    Some((form(at - shift), form(at + shift)))
}

/// The set the files looked for all belong to, when its own id seals its list of them. Only a volume of that set can
/// join an upload already linked: anyone can post a set that lists a file of someone else's upload, but not one with
/// that upload's set id and a file of their own.
fn sealed_set(inventory: &par2::Inventory, wanted: &[&Par2File]) -> Option<[u8; 16]> {
    let set = wanted.first()?.set_id;
    wanted.iter().all(|f| f.set_id == set && inventory.sealed.contains(&(set, f.file_id))).then_some(set)
}

/// Two outcomes of one run as one: both's writes, either's match and reruns, and the sooner of their waits.
fn merged(mut a: Outcome, b: Outcome) -> Outcome {
    a.matched |= b.matched;
    a.writes.extend(b.writes);
    a.rerun |= b.rerun;
    a.wait_until = match (a.wait_until, b.wait_until) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    };
    a
}

// Opaque candidates need first bytes. Page past unavailable articles, then
// let a future pass retry them once the search reaches the end.
fn candidate_progress(id: i64, tried: &[i64], opaque: bool, more: bool, complete: bool) -> Vec<StepWrite> {
    if opaque && !more {
        return vec![StepWrite::for_mutation(id, StepMutation::ClearUploadCandidates)];
    }
    // A partial named inventory may still gain files that match these rows.
    if !opaque && !complete {
        return Vec::new();
    }
    tried
        .iter()
        .map(|&candidate_id| StepWrite::for_mutation(id, StepMutation::RememberUploadCandidate { candidate_id }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_volume_pages_past_unavailable_articles_then_retries() {
        let ids: Vec<_> = (1..=MAX_CHECKS as i64 + 1).collect();
        let payload = file(10_595_000_000, 3);
        let mut tried = Vec::new();
        for &id in &ids[..MAX_CHECKS] {
            assert_eq!(Seen::default().unique_match(&[&payload], true, id, &mut tried), None);
        }
        let progress = candidate_progress(0, &tried, true, true, false);
        let remaining: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| {
                !progress.iter().any(
                    |w| matches!(w.mutation(), StepMutation::RememberUploadCandidate{candidate_id} if candidate_id==id),
                )
            })
            .collect();
        assert_eq!(remaining, [MAX_CHECKS as i64 + 1]);
        let seen = Seen { size: Some(payload.size), md5_16k: Some(payload.md5_16k) };
        let mut next = Vec::new();
        assert_eq!(seen.unique_match(&[&payload], true, remaining[0], &mut next), Some(0));
        let end = candidate_progress(0, &next, true, false, false);
        assert_eq!(end.len(), 1);
        assert!(matches!(end[0].mutation(), StepMutation::ClearUploadCandidates));
        assert!(candidate_progress(0, &remaining, false, true, false).is_empty());
    }

    #[test]
    fn opaque_volume_needs_one_sealed_set() {
        let payload = file(10_595_000_000, 3);
        let mut inventory = par2::Inventory { files: vec![payload.clone()], ..Default::default() };
        let check = |inv: &par2::Inventory| sealed_set(inv, &wanted(&inv.files));
        assert_eq!(check(&inventory), None);
        inventory.sealed.push(([1; 16], payload.file_id));
        assert_eq!(check(&inventory), None);
        inventory.sealed.push((payload.set_id, payload.file_id));
        assert_eq!(check(&inventory), Some(payload.set_id));
        inventory.files.push(Par2File { set_id: [1; 16], ..file(2 << 20, 4) });
        inventory.sealed.push(([1; 16], [4; 16]));
        assert_eq!(check(&inventory), None);
    }

    #[test]
    fn opaque_volume_requires_payload_bytes_even_for_large_files() {
        let payload = file(10_595_000_000, 3);
        assert!(parts_fit(payload.size, 13473, 799069, 1));
        let mut seen = Seen { size: Some(payload.size), md5_16k: None };
        assert!(!seen.matches_volume(&payload, true));
        seen.md5_16k = Some([2; 16]);
        assert!(!seen.matches_volume(&payload, true));
        seen.md5_16k = Some(payload.md5_16k);
        assert!(seen.matches_volume(&payload, true));
        seen.size = Some(payload.size + 1);
        assert!(!seen.matches_volume(&payload, true));
    }

    fn file(size: u64, md5: u8) -> Par2File {
        Par2File {
            set_id: [0; 16],
            file_id: [md5; 16],
            md5: [md5; 16],
            md5_16k: [md5; 16],
            size,
            name: "x".into(),
            bound: true,
            crc32: None,
        }
    }

    #[test]
    fn only_big_files_told_apart_are_looked_for() {
        let files = [file(10, 1), file(2 << 20, 2), file(3 << 20, 3), file(3 << 20, 3)];
        let wanted = wanted(&files);
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted[0].size, 2 << 20);
    }

    #[test]
    fn parts_fit_what_the_articles_weigh() {
        // the 52.6 GB file of a real upload: 68,456 articles of 768,000 bytes, 792,884 bytes each on the wire
        assert!(parts_fit(52_573_940_439, 68_456, 54_465_670_492, 68_693));
        // the same, from only the end of it
        assert!(parts_fit(16_543_239_368, 21_541, 2_240_463_185, 2_826));
        assert!(!parts_fit(52_573_940_439, 2_190, 54_465_670_492, 68_693));
        assert!(!parts_fit(52_573_940_439, 60_000, 54_465_670_492, 68_693));
        assert!(!parts_fit(1, 0, 10, 1));
    }

    fn article(lines: &[&[u8]]) -> Vec<u8> {
        let mut raw = b"Subject: x\nMessage-ID: <a@b>\n\n".to_vec();
        for line in lines {
            raw.extend_from_slice(line);
            raw.push(b'\n');
        }
        raw
    }

    /// yEnc for bytes that need no escaping
    fn encode(data: &[u8]) -> Vec<u8> {
        data.iter().map(|b| b.wrapping_add(42)).collect()
    }

    #[test]
    fn a_first_article_shows_size_and_first_bytes() {
        let data = vec![b'a'; 100];
        let raw = article(&[
            b"=ybegin part=1 total=1 line=128 size=100 name=x",
            b"=ypart begin=1 end=100",
            &encode(&data),
            b"=yend size=100 part=1",
        ]);
        let seen = Seen::of_article(&raw);
        let md5: [u8; 16] = Md5::digest(&data).into();
        assert_eq!(seen, Seen { size: Some(100), md5_16k: Some(md5) });
        let mut want = file(100, 0);
        want.md5_16k = md5;
        assert!(seen.is(&want));
        want.md5_16k = [9; 16];
        assert!(!seen.is(&want), "first bytes that differ");
        want.md5_16k = md5;
        want.size = 101;
        assert!(!seen.is(&want), "a size that differs");
    }

    #[test]
    fn a_later_article_shows_only_the_size_which_is_enough_for_a_big_file() {
        let raw = article(&[
            b"=ybegin part=9 total=99 line=128 size=104857600 name=x",
            b"=ypart begin=8388609 end=9437184",
            b"abc",
            b"=yend size=1048576 part=9",
        ]);
        let seen = Seen::of_article(&raw);
        assert_eq!(seen, Seen { size: Some(104_857_600), md5_16k: None });
        assert!(seen.is(&file(104_857_600, 3)));
        let small = Seen { size: Some(2 << 20), md5_16k: None };
        assert!(!small.is(&file(2 << 20, 3)), "too small to go by size alone");
    }

    #[test]
    fn small_files_a_releases_set_names_are_looked_for_beside_it() {
        let mut thumb = file(148_562, 7);
        thumb.name = "00-thumbnail.jpg".into();
        let mut video = file(3_741_842_775, 8);
        video.name = "Some.Film.2160p.mp4".into();
        let mut nfo = file(2_000, 9);
        nfo.name = "Some.Film.2160p.nfo".into();
        let mut index = file(3_000, 10);
        index.name = "Some.Film.2160p.par2".into();
        let set = [thumb.clone(), video.clone(), nfo.clone(), index];
        let own: HashSet<String> =
            ["some.film.2160p.mp4", "some.film.2160p.nfo"].iter().map(|n| n.to_string()).collect();
        let names: Vec<&str> = beside_wanted(&set, &own).iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["00-thumbnail.jpg"], "the big file is its own row's to find; the NFO is here");
        let mut twin = thumb.clone();
        twin.name = "01-thumbnail.jpg".into();
        assert!(beside_wanted(&[thumb, twin], &HashSet::new()).is_empty(), "two alike are a guess");
        assert_eq!(
            beside_window("2026-10-10 00:01:39", 1_800),
            Some(("2026-10-09 23:31:39".into(), "2026-10-10 00:31:39".into()))
        );
        assert_eq!(beside_window("not a date", 1_800), None);
    }

    #[test]
    fn files_posted_one_after_another_join_by_the_clock() {
        let a = Clock { start: 1_000.0, end: 1_600.0 };
        let next = Clock { start: 1_601.5, end: 2_200.0 };
        let later = Clock { start: 1_600.0 + JOIN_GAP_SECS + 5.0, end: 3_000.0 };
        assert!(a.joins(&next));
        assert!(next.joins(&a), "either way round");
        assert!(!a.joins(&later));
        assert_eq!(a.gap(&next), 1.5);
        assert_eq!(a.gap(&Clock { start: 1_200.0, end: 1_300.0 }), 0.0, "overlapping");
        assert_eq!(Clock::of(Some(10), Some(20), Some(5_000), Some(9_000)), Some(Clock { start: 5.0, end: 9.0 }));
        assert_eq!(Clock::of(Some(10), Some(20), None, None), Some(Clock { start: 10.0, end: 20.0 }));
        assert_eq!(Clock::of(None, Some(20), None, None), None);
    }

    #[test]
    fn a_rename_reruns_some_steps() {
        let (db, net) = *ON_RENAME;
        assert_ne!(db | net, 0);
        assert_eq!(db & net, 0);
    }
}

#[cfg(test)]
#[path = "native_shipping_tests.rs"]
mod native_shipping_tests;

//! Which articles belong to one post, whatever its files are called: the
//! collection a subject belongs to, from per group regexes with a generic
//! fallback. Ported from newznab-tmux (`CollectionsCleaningService`,
//! `CollectionHandler`, `RegexService`, the `collection_regexes` seed), GPLv3.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use indexmap::IndexMap;
use regex::{Regex, RegexBuilder};

use crate::filters::COUNTER_RE;
use crate::parser::{Article, ParsedSubject, Release, group_articles_by};

/// a post claiming more files than this isnt merged: its files stay releases of
/// their own, as a forged counter cant make one release of a million files
pub const MAX_COLLECTION_FILES: i64 = 10_000;

/// letters and digits a cleaned name needs to tell a post by itself; under
/// this the poster and the day have to help (`IMG_`, `DSC`)
const STRONG_NAME: usize = 16;

const IMAGE_EXT: [&str; 8] = ["jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff"];
const AUDIO_EXT: [&str; 9] = ["mp3", "flac", "m4a", "ogg", "wav", "wma", "ape", "aac", "opus"];

/// id, ordinal, group_regex, flags, pattern, in the order they are tried. Made by
/// scripts/collection_regexes_to_tsv.py.
const TABLE: &str = include_str!("../data/collection_regexes.tsv");

struct Row {
    /// its line in the table: upstream's order, over every group_regex that matches
    order: usize,
    id: i32,
    case_insensitive: bool,
    regex: &'static str,
}

/// each distinct group_regex with the rows under it
static BY_GROUP_REGEX: LazyLock<Vec<(Regex, Vec<Row>)>> = LazyLock::new(|| {
    let mut by: IndexMap<&str, Vec<Row>> = IndexMap::new();
    for (order, line) in TABLE.lines().filter(|l| !l.starts_with('#')).enumerate() {
        let mut cols = line.split('\t');
        let (Some(id), Some(_ordinal), Some(group), Some(flags), Some(regex)) =
            (cols.next(), cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let row = Row { order, id: id.parse().unwrap_or(0), case_insensitive: flags.contains('i'), regex };
        by.entry(group).or_default().push(row);
    }
    by.into_iter().filter_map(|(group, rows)| Some((Regex::new(group).ok()?, rows))).collect()
});

/// One group's regexes in upstream's order, compiled the first time it comes up.
type Compiled = Arc<Vec<Regex>>;
static COMPILED: LazyLock<Mutex<HashMap<String, Compiled>>> = LazyLock::new(Default::default);

fn compiled(group: &str) -> Compiled {
    if let Some(found) = COMPILED.lock().unwrap().get(group) {
        return found.clone();
    }
    let mut rows: Vec<&Row> =
        BY_GROUP_REGEX.iter().filter(|(g, _)| g.is_match(group)).flat_map(|(_, rows)| rows).collect();
    rows.sort_by_key(|r| r.order);
    // outside the lock: two threads compiling one group at once is only waste
    let regexes = rows.iter().filter_map(|row| {
        let built = RegexBuilder::new(row.regex).case_insensitive(row.case_insensitive).build();
        built.inspect_err(|e| println!("collection regex {} doesnt compile: {e}", row.id)).ok()
    });
    let list: Compiled = Arc::new(regexes.collect());
    COMPILED.lock().unwrap().insert(group.to_string(), list.clone());
    list
}

/// `<base> (12/45)`
static BASE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(.+)\s+\(\d+\s*/\s*\d+\)").unwrap());
static BRACKET_COUNTER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(\d{1,5})\s*(?:/|of|-)\s*(\d{1,5})\]").unwrap());

/// What upstream's regexes run on: the subject up to its part counter, with a
/// ` yEnc` when the subject has none. A subject with no part counter is its own base.
pub fn subject_base(subject: &str) -> Cow<'_, str> {
    let base = BASE_RE.captures(subject).and_then(|c| c.get(1)).map_or(subject.trim(), |m| m.as_str());
    if subject.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"yenc")) {
        // A yEnc byte count describes one file, not the collection.
        static BYTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)( yenc)\s+[0-9]+$").unwrap());
        if base.as_bytes().last().is_some_and(u8::is_ascii_digit) {
            BYTES.replace(base, "$1")
        } else {
            Cow::Borrowed(base)
        }
    } else {
        Cow::Owned(format!("{base} yEnc"))
    }
}

/// (file number, files) of a base's counter
fn file_counter(base: &str) -> Option<(i64, i64)> {
    let c = BRACKET_COUNTER_RE.captures(base).or_else(|| COUNTER_RE.captures(base))?;
    Some((c[1].parse().ok()?, c[2].parse().ok()?))
}

const FILE_SIZES: &str = r#"\d{1,3}([,.\/])\d{1,3}\s([kmg])b|(])?\s\d+KB\s(yENC)?|"?\s\d+\sbytes?|[- ]?\d+([.,])?\d+\s([gkm])?B\s-?(\s?yenc)?|\s\(d{1,3},\d{1,3}\s\{K,M,G\}B\)\s|yEnc \d+k$|\{\d+ yEnc bytes\}|yEnc \d+ |\(\d+ ?([kmg])?b(ytes)?\) yEnc$"#;
const MUSIC_FILE_SIZES: &str = r#"\d{1,3}([,.\/])\d{1,3}\s([kmg])b|(])?\s\d+KB\s(yENC)?|"?\s\d+\sbytes?|[- ]?\d+[.,]?\d+\s([gkm])?B\s-?(\s?yenc)?|\s\(d{1,3},\d{1,3}\s\{K,M,G\}B\)\s|yEnc \d+k$|\{\d+ yEnc bytes\}|yEnc \d+ |\(\d+ ?([kmg])?b(ytes)?\) yEnc$"#;
const MARKERS: &str =
    r#"AutoRarPar\d{1,5}|\(\d+\)\s?yEnc|\d+(Amateur|Classic)| \d{4,}[a-z]{4,} |\.(vol|iby)\d+[+-]\d+|\.(part|cneg)\d+"#;
const NUMBERING: &str = r#"((( \(\d\d\) -|(\d\d)? - \d\d\.|\d{4} \d\d -) | - \d\d-| \d\d\. [a-z]).+| \d\d of \d\d| \dof\d)\.mp3"?|([)(\[\s])\d{1,5}(\/|([\s_])of([\s_])|-)\d{1,5}([)\]\s$:])|\(\d{1,3}\|\d{1,3}\)|[^\d]{4}-\d{1,3}-\d{1,3}\.|\s\d{1,3}\sof\s\d{1,3}\.|\s\d{1,3}\/\d{1,3}|\d{1,3}of\d{1,3}\.|^\d{1,3}\/\d{1,3}\s|\d{1,3} - of \d{1,3}"#;
const MUSIC_NUMBERING: &str = r#"((( \(\d\d\) -|(\d\d)? - \d\d\.|\d{4} \d\d -) | - \d\d-| \d\d\. [a-z]).+| \d\d of \d\d| \dof\d)\.mp3"?|([(\[\s])\d{1,4}(\/|([\s_])of([\s_])|-)\d{1,4}([)\]\s$:])|\(\d{1,3}\|\d{1,3}\)|-\d{1,3}-\d{1,3}\.|\s\d{1,3}\sof\s\d{1,3}\.|\s\d{1,3}\/\d{1,3}|\d{1,3}of\d{1,3}\.|^\d{1,3}\/\d{1,3}\s|\d{1,3} - of \d{1,3}"#;
// upstream has `\d{3}(?=([\s"]))` where this has `\d{3}[\s"]`: the character
// it now takes is a quote or a space, and what is taken becomes a space
const EXTENSIONS: &str = r#"(-? [a-z0-9]+-?|\(?\d{4}\)?([_-])[a-z0-9]+)\.jpg"?| [a-z0-9]+\.mu3"?|((\d{1,3})?\.(part|cneg)(\d{1,5})?\s*|\d{1,5} ?|sample|- Partie \d+)?\.(7z|\d{3}[\s"]|avi|diz|docx?|epub|idx|iso|jpg|m3u|m4a|mds|mkv|mobi|mp4|nfo|nzb|par(\s?[23]|")|cne[27]|ene|pdf|rar|rev|rtf|r\d\d|sfv|srs|srr|sub|txt|(vol|iby).+(par[23]|cne[27])|xls|zip|z{2,3})"?|(\s|(\d{2,3})?-)\d{2,3}\.mp3|\d{2,3}\.pdf|\.(part|cneg)\d{1,4}\."#;
// EXTENSIONS without what takes the digits before an extension: `\d{1,5} ?`,
// `(\d{1,3})?` before `.part`, and the `.mp3` and `.pdf` ones. Upstream's row
// is gone within hours, Atlas's stays: `Name.2019` and `Name.2021` must stay two posts
const EXTENSIONS_KEEPING_DIGITS: &str = r#"(-? [a-z0-9]+-?|\(?\d{4}\)?([_-])[a-z0-9]+)\.jpg"?| [a-z0-9]+\.mu3"?|(\.(part|cneg)(\d{1,5})?\s*|sample|- Partie \d+)?\.(7z|\d{3}[\s"]|avi|diz|docx?|epub|idx|iso|jpg|m3u|m4a|mds|mkv|mobi|mp4|nfo|nzb|par(\s?[23]|")|cne[27]|ene|pdf|rar|rev|rtf|r\d\d|sfv|srs|srr|sub|txt|(vol|iby).+(par[23]|cne[27])|xls|zip|z{2,3})"?|\.(part|cneg)\d{1,4}\."#;
const LEFTOVER_EXTENSION: &str = r#"([\-_](proof|sample|thumbs?))*(\.(part|cneg)\d*(\.(rar|ene))?|\.(rar|ene)|\.7z|\.(par[23]|cne[27]))?(\d{1,3}\.rev"|\.(vol|iby)\d+[+-]\d+.+?"|\.[A-Za-z0-9]{2,4}"|")"#;

fn insensitive(p: &str) -> Regex {
    RegexBuilder::new(p).case_insensitive(true).build().unwrap()
}

/// `EXTENSIONS` takes a number off a `.jpg` only: a file numbered within a post
/// can be any image `numbered` goes by
const NUMBERED_IMAGE: &str = r#"\d{1,5} ?\.(?:jpeg|png|gif|bmp|webp|tiff?)"?"#;

/// upstream's generic cleaner, for files numbered within a post (`numbered`)
static GENERIC_NUMBERED: LazyLock<[Regex; 6]> =
    LazyLock::new(|| [FILE_SIZES, MARKERS, NUMBERING, EXTENSIONS, NUMBERED_IMAGE, LEFTOVER_EXTENSION].map(insensitive));
/// the same with a post's own digits left in
static GENERIC: LazyLock<[Regex; 5]> =
    LazyLock::new(|| [FILE_SIZES, MARKERS, NUMBERING, EXTENSIONS_KEEPING_DIGITS, LEFTOVER_EXTENSION].map(insensitive));
static MUSIC: LazyLock<[Regex; 5]> =
    LazyLock::new(|| [MUSIC_NUMBERING, r#"".+""#, EXTENSIONS, MUSIC_FILE_SIZES, MARKERS].map(insensitive));
static MUSIC_GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.(flac|lossless|mp3|music|sounds)").unwrap());
static MUSIC_SUBJECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^(\w{10,}-[a-zA-Z0-9]+ ")\d\d-.+?" yEnc$"#).unwrap());
static SHORT_MUSIC: LazyLock<Regex> = LazyLock::new(|| insensitive(r"^[\-a-z0-9$ ]{1,7}yEnc$"));
static FIRST_QUOTED_WORD: LazyLock<Regex> = LazyLock::new(|| insensitive(r#".*("[A-Z0-9]+).*?""#));
static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"".+?""#).unwrap());
static LETTERS_OR_EXTENSION: LazyLock<Regex> = LazyLock::new(|| insensitive(&format!("[a-z0-9]|{LEFTOVER_EXTENSION}")));
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s\s+").unwrap());

fn normalize(s: &str) -> String {
    SPACES.replace_all(s, " ").trim().to_string()
}

fn replace_each(patterns: &[Regex], base: &str) -> String {
    let mut out = Cow::Borrowed(base);
    for p in patterns {
        if let Cow::Owned(s) = p.replace_all(&out, " ") {
            out = Cow::Owned(s);
        }
    }
    normalize(&out)
}

/// the extension of a parsed name, lowercase. `RELEASE_SUFFIX_RE` already took
/// `.rar`, `.par2`, `.nfo` and the like off, and a year or `S01E01` isnt one.
fn extension(release_name: &str) -> Option<(&str, String)> {
    let (stem, ext) = release_name.rsplit_once('.')?;
    let fits = (2..=4).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic());
    fits.then(|| (stem, ext.to_ascii_lowercase()))
}

fn is_audio(release_name: &str) -> bool {
    extension(release_name).is_some_and(|(_, ext)| AUDIO_EXT.contains(&ext.as_str()))
}

/// The digits before a file's extension number the files of a post, rather than
/// tell the post: `IMG_0007.jpg`. An image always. Another file only as the
/// `n`th of 3 or more with `n` as its number: `[7/10] Show.S01E07.mkv`, since
/// `[1/2] Show.S01E02.mkv` and `[1/9] Show.S01E02.mkv` are one episode's
/// post. A subject alone cant say more: `[1/9] Show.S01E01.mkv` is the same
/// text in a pack and in a post with 8 par2 files.
fn numbered(release_name: &str, file: i64, files: i64) -> bool {
    let Some((stem, ext)) = extension(release_name) else { return false };
    let digits = stem.len() - stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 || digits > 5 || AUDIO_EXT.contains(&ext.as_str()) {
        return false;
    }
    if IMAGE_EXT.contains(&ext.as_str()) {
        return files >= 2;
    }
    files >= 3 && stem[stem.len() - digits..].parse() == Ok(file)
}

/// `CollectionsCleaningService::generic()`, no regex of the group matched: the
/// music cleaner in a music group or for an audio file, which leaves what is
/// in quotes out, otherwise the generic one
fn clean_generic(base: &str, group: &str, release_name: &str) -> String {
    if !MUSIC_GROUP.is_match(group) && !is_audio(release_name) {
        return replace_each(&*GENERIC, base);
    }
    if let Some(c) = MUSIC_SUBJECT.captures(base) {
        return c[1].to_string();
    }
    let clean = replace_each(&*MUSIC, base);
    if clean.len() > 10 && !SHORT_MUSIC.is_match(&clean) {
        return clean;
    }
    // too little left: what is outside the quotes, and the first word inside
    let mut extra = FIRST_QUOTED_WORD.captures(base).map_or(String::new(), |c| c[1].to_string());
    extra.extend(base.chars().filter(|c| !c.is_ascii_alphanumeric()).take(3));
    let rest = QUOTED.replace_all(base, "");
    let rest = LETTERS_OR_EXTENSION.replace_all(&rest, "");
    format!("{clean}{rest}{extra}")
}

/// `RegexService::_matchRegex`: the named groups in name order, without reqid
/// and parts ones. None when nothing, or `0`, comes of it (upstream's falsy).
fn from_regex(re: &Regex, base: &str) -> Option<String> {
    let c = re.captures(base)?;
    let mut names: Vec<&str> =
        re.capture_names().flatten().filter(|n| !n.to_ascii_lowercase().contains("reqid")).collect();
    names.retain(|n| !n.to_ascii_lowercase().contains("parts"));
    names.sort_unstable();
    let out: String = names.iter().filter_map(|n| c.name(n)).map(|m| m.as_str()).collect();
    (!out.is_empty() && out != "0").then_some(out)
}

/// `CollectionsCleaningService::collectionsCleaner`: what stays the same over a
/// post's articles, and whether a regex of the group said it
fn clean(base: &str, group: &str, release_name: &str, regexes: &[Regex]) -> (String, bool) {
    match regexes.iter().find_map(|r| from_regex(r, base)) {
        // some of upstream's regexes take a recovery volume's tag into the name: `\.vol\d+\+\d+\.par2"` then
        // another quote never matches, and the lazy name runs on to `.vol015+016`. Every volume would be a post
        // of its own, apart from the files it repairs
        Some(name) => match VOLUME_TAIL.replace(&name, "") {
            cut if !cut.is_empty() => (cut.into_owned(), true),
            _ => (name, true),
        },
        None => (clean_generic(base, group, release_name), false),
    }
}

/// a PAR2 recovery volume's tag at the end of what a group regex took: `.vol015+016` (a `+`, not a range like
/// `Series.Vol1-3`)
static VOLUME_TAIL: LazyLock<Regex> = LazyLock::new(|| insensitive(r"\.vol\d+\+\d+$"));

/// letters and digits in a cleaned name, a `yEnc` left in it not counted
fn name_strength(clean: &str) -> usize {
    let lower = clean.to_ascii_lowercase();
    lower.replace("yenc", "").bytes().filter(u8::is_ascii_alphanumeric).count()
}

/// Only drop the video extension when an independent title confirms the
/// stem. This keeps the existing filename keys for NFO, SRR and SFV files.
pub(crate) fn repeated_video_stem(subject: &str, release_name: &str) -> Option<usize> {
    let (stem, extension) = release_name.rsplit_once('.')?;
    if !extension.eq_ignore_ascii_case("mkv") {
        return None;
    }
    let (title, _) = subject.split_once('"')?;
    (title.trim().eq_ignore_ascii_case(stem) && name_strength(stem) >= STRONG_NAME).then_some(stem.len())
}

/// One slice's cleaned names: a post's articles share a base, soo the regexes
/// run once per file.
pub struct Collections<'g> {
    group: &'g str,
    regexes: Compiled,
    memo: HashMap<String, Option<Cleaned>>,
}

#[derive(Clone)]
struct Cleaned {
    /// lowercased: `Name.part1.rar` and `name.nfo` are one post
    name: String,
    files: i64,
    strong: bool,
}

impl<'g> Collections<'g> {
    pub fn new(group: &'g str) -> Self {
        Collections { group, regexes: compiled(group), memo: HashMap::new() }
    }

    /// The collection `article` belongs to, as a string only it and the rest
    /// of its post give. None when it stays a release by its own file name: the
    /// subject doesnt say it's part of a multi-file post, says it's the only
    /// file, or says something a real post cant.
    ///
    /// Like upstream's: the cleaned name and the file total. Article numbers
    /// and anything else a server decides are not in it, soo every server
    /// and every slice gets the same one. The group is, a collection doesnt
    /// cross groups here. A name that doesnt tell a post by itself, short or
    /// with its digits gone, has the poster and the day in it too.
    pub fn of(&mut self, article: &Article, parsed: &ParsedSubject) -> Option<String> {
        // Use the shared archive stem, even when posters and part totals differ.
        if parsed.token_archive {
            return None;
        }
        let base = subject_base(&article.subject);
        let cleaned = match self.memo.get(base.as_ref()) {
            Some(found) => found.clone(),
            None => {
                let cleaned = self.cleaned(&base, &parsed.release_name);
                self.memo.insert(base.clone().into_owned(), cleaned.clone());
                cleaned
            }
        }?;
        let (group, name, files) = (self.group, &cleaned.name, cleaned.files);
        if cleaned.strong {
            return Some(format!("{group}\0{name}\0{files}"));
        }
        let day = article.date.get(..10).unwrap_or(&article.date);
        Some(format!("{group}\0{name}\0{files}\0{}\0{day}", article.author))
    }

    fn cleaned(&self, base: &str, release_name: &str) -> Option<Cleaned> {
        // Normalize before choosing a group rule. In alt.binaries.cores a quoted
        // .volNN+NN.par2 matches rule 183 while the base PAR2 and RARs reach
        // rule 600. Stripping the volume from the captured name is too late.
        static RECOVERY: LazyLock<Regex> = LazyLock::new(|| insensitive(r#"\.vol(?:-\d+|\d+\+\d+)\.par2(["\s]|$)"#));
        let normalized = RECOVERY.replace(base, ".par2$1");
        // A rule that removes a single extension must see the same filename
        // for the video and its filename.nfo or filename.sfv.
        static COMPOUND: LazyLock<Regex> = LazyLock::new(|| insensitive(r#"\.(mp4|mkv)\.(?:nfo|sfv)" yEnc$"#));
        // Numbered archives can have a video extension in the archive stem.
        let counter = file_counter(&normalized);
        let normalized = if counter.is_none() { COMPOUND.replace(&normalized, r#".$1" yEnc"#) } else { normalized };
        let base = normalized.as_ref();
        let files = counter.map_or(0, |(_, files)| files);
        if counter.is_some_and(|(n, files)| files < 2 || n > files || files > MAX_COLLECTION_FILES) {
            return None;
        }
        if counter.is_some_and(|(n, files)| numbered(release_name, n, files)) {
            let name = replace_each(&*GENERIC_NUMBERED, base);
            return Some(Cleaned { name: name.to_lowercase(), files, strong: false });
        }
        let (name, from_regex) = clean(base, self.group, release_name, &self.regexes);
        // no word of more files and no regex for this shape: its file name is all there is
        if counter.is_none() && !from_regex {
            return None;
        }
        let strong = name_strength(&name) >= STRONG_NAME;
        Some(Cleaned { name: name.to_lowercase(), files, strong })
    }
}

/// A base's file total when its counter isnt the `[n/m]` that `parse_subject` reads.
/// With one that left no total, `remap_bracket_parts` took it for the parts of one file.
pub(crate) fn unread_file_total(base: &str) -> Option<i64> {
    let c = COUNTER_RE.captures(base)?;
    if c.get(0)?.as_str().starts_with('[') {
        return None;
    }
    c[2].parse().ok()
}

pub(crate) fn count_unparsable(group: &str, u: &crate::parser::Unparsable) {
    use crate::metrics::names::{UNPARSABLE_ARTICLES, UNPARSABLE_BYTES};
    for (kind, (n, bytes)) in [("id_subject", u.id_subject), ("token", u.token), ("other", u.other)] {
        if n > 0 {
            let labels = [("group", group), ("subject", kind)];
            UNPARSABLE_ARTICLES.inc(&labels, n);
            UNPARSABLE_BYTES.inc(&labels, bytes as u64);
        }
    }
}

/// Bucket a slice's articles of `group` into releases by their collection,
/// or their parsed name when they have none (`Collections::of`), keeping
/// first-seen order.
pub fn group_articles(group: &str, articles: Vec<Article>) -> IndexMap<String, Release> {
    let mut collections = Collections::new(group);
    let mut unparsable = crate::parser::Unparsable::default();
    let mut releases = group_articles_by(articles, |article, parsed| collections.of(article, parsed), &mut unparsable);
    count_unparsable(group, &unparsable);
    // `parse_subject` reads `[n/m]` only: from a `(1 of 50)` it can't say the post has 50
    // files, and the release would pass for complete with the first one
    for release in releases.values_mut().filter(|r| r.collection.is_some()) {
        for article in &mut release.articles {
            if article.file_total.is_none() {
                article.file_total = unread_file_total(&subject_base(&article.subject));
            }
        }
    }
    releases
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::is_complete;

    #[test]
    fn media_volume_numbers_distinguish_collections() {
        let subjects = [
            r#"[1/2] "Documentary.Collection.vol-01.mkv" yEnc (1/10)"#,
            r#"[1/2] "Documentary.Collection.vol-02.mkv" yEnc (1/10)"#,
        ];
        assert_eq!(names("alt.binaries.test", &subjects).len(), 2);
    }

    #[test]
    fn every_regex_compiles() {
        let mut count = 0;
        for (_, rows) in BY_GROUP_REGEX.iter() {
            for row in rows {
                RegexBuilder::new(row.regex)
                    .case_insensitive(row.case_insensitive)
                    .build()
                    .unwrap_or_else(|e| panic!("regex {}: {e}", row.id));
                assert!(
                    row.regex.contains("(?P<match"),
                    "regex {} has no named group: nothing would come of it",
                    row.id
                );
                count += 1;
            }
        }
        assert_eq!(count, 602);
        assert_eq!(BY_GROUP_REGEX.len(), 101);
    }

    #[test]
    fn group_regexes_run_in_upstreams_order_lazily() {
        assert_eq!(compiled("alt.binaries.teevee").len(), 22);
        assert_eq!(compiled("alt.binaries.boneless").len(), 26);
        assert!(compiled("alt.binaries.no.such").is_empty());
        assert!(Arc::ptr_eq(&compiled("alt.binaries.teevee"), &compiled("alt.binaries.teevee")));
    }

    #[test]
    fn upstreams_order_holds_over_group_regexes() {
        // `alt.binaries.ath` has rows under two group_regexes
        let table: Vec<&str> = TABLE
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|c| c[2] == r"^alt\.binaries\.ath$" || c[2] == r"^alt\.binaries\.(cores|ath)$")
            .map(|c| c[4])
            .collect();
        let got = compiled("alt.binaries.ath");
        assert!(table.len() >= 2);
        assert_eq!(got.iter().map(|r| r.as_str()).collect::<Vec<_>>(), table);
    }

    #[test]
    fn no_group_of_the_seed_is_blocked() {
        let names = BY_GROUP_REGEX.iter().map(|(g, _)| g.as_str().replace('\\', ""));
        let hits: Vec<String> = names.filter(|g| crate::filters::group_blocked(g)).collect();
        assert!(hits.is_empty(), "{hits:?}");
    }

    const G: &str = "alt.binaries.test";

    #[test]
    fn subject_base_is_what_upstream_passes_to_its_regexes() {
        assert_eq!(subject_base(r#"[41/62] "abc" yEnc (316/375)"#), r#"[41/62] "abc" yEnc"#);
        assert_eq!(subject_base(r#"[41/62] "abc" (316/375)"#), r#"[41/62] "abc" yEnc"#);
        assert_eq!(subject_base("[3/7] - file.name.mkv yEnc"), "[3/7] - file.name.mkv yEnc");
        assert_eq!(subject_base(r#"[1/2] "abc def""#), r#"[1/2] "abc def" yEnc"#);
    }

    #[test]
    fn generic_cleaning() {
        let clean = |s: &str, name: &str| clean_generic(&subject_base(s), G, name);
        let first = clean(r#"[1/4] - "Some.Show.S01.1080p-GRP.part1.rar" yEnc (1/2)"#, "Some.Show.S01.1080p-GRP");
        assert_eq!(first, "- Some.Show.S01.1080p-GRP yEnc");
        assert_eq!(clean(r#"[2/4] - "Some.Show.S01.1080p-GRP.part2.rar" yEnc (1/1)"#, ""), first);
        assert_eq!(clean(r#"[3/4] - "Some.Show.S01.1080p-GRP.nfo" yEnc (1/1)"#, ""), first);
        assert_eq!(clean(r#"[4/4] - "Some.Show.S01.1080p-GRP.vol00+1.par2" yEnc (1/1)"#, ""), first);
        assert_eq!(clean(r#"[4/4] - "Some.Show.S01.1080p-GRP.vol001-003.par2" yEnc (1/1)"#, ""), first);
        assert_eq!(clean(r#"[4/4] - "Some.Show.S01.1080p-GRP.part.vol000+001.PAR2" yEnc (1/1)"#, ""), first);
        // a post's own digits stay
        assert_eq!(clean(r#"[1/2] "Name.2019.mkv" yEnc (1/9)"#, ""), "Name.2019 yEnc");
        assert_eq!(clean(r#"[2/2] "Name.2019.nfo" yEnc (1/1)"#, ""), "Name.2019 yEnc");
        assert_eq!(clean(r#"[1/20] "Name.2019.part01.rar" yEnc (1/9)"#, ""), "Name.2019 yEnc");
        assert_eq!(clean(r#"[1/2] "Name 2019.pdf" yEnc (1/9)"#, ""), "Name 2019 yEnc");
    }

    #[test]
    fn what_numbers_a_post() {
        // images, whatever the numbering starts at
        assert!(numbered("IMG_0007.jpg", 7, 50));
        assert!(numbered("DSC4831.JPG", 1, 2));
        // others only as their own position, in 3 or more
        assert!(numbered("Show.S01E07.mkv", 7, 10));
        assert!(!numbered("Show.S01E07.mkv", 1, 10));
        assert!(!numbered("Show.S01E01.mkv", 1, 2));
        assert!(!numbered("Name.2019.mkv", 1, 2));
        // nothing to go on
        assert!(!numbered("Name.mkv", 1, 10));
        assert!(!numbered("Name.2019", 1, 10), "a year isnt an extension");
        assert!(!numbered("Show.S01E01", 1, 10), "what a rar or nfo leaves");
        assert!(!numbered("Album.Track01.mp3", 1, 12), "audio goes by the music cleaner");
    }

    #[test]
    fn music_groups_and_audio_files_clean_their_own_way() {
        let music = "alt.binaries.sounds.mp3";
        let clean = |s: &str, g: &str| clean_generic(&subject_base(s), g, "x.mp3");
        let a = clean(r#"[01/12] "Artist Name - Song One.mp3" yEnc (1/8)"#, music);
        assert_eq!(a, clean(r#"[02/12] "Artist Name - Song Two.mp3" yEnc (1/8)"#, music), "what is in quotes varies");
        assert!(a.contains(r#""Artist"#), "a short result takes the first quoted word");
        assert_eq!(a, clean(r#"[01/12] "Artist Name - Song One.mp3" yEnc (1/8)"#, G), "by extension too");
        let hit = clean(r#"Some_Artist_Name-404 "00-some_artist-unknown-2009.sfv" yEnc"#, music);
        assert_eq!(hit, r#"Some_Artist_Name-404 ""#);
    }

    /// alt.binaries.hdtv.x264's rule 362 asks for a quote after `.vol015+016.par2"`, soo a volume's name ran on to its
    /// tag and each recovery volume was a release of its own (seen 2026-11-07, a 14-volume ngPost post).
    #[test]
    fn a_group_regex_keeps_recovery_volumes_with_their_post() {
        let group = "alt.binaries.hdtv.x264";
        let name = |s: &str| clean(&subject_base(s), group, "", &compiled(group));
        let rar = name(r#"[002/114] "Film 1982 1080p Blu-ray AVC-Grp.part001.rar" (1/512)"#);
        assert!(rar.1, "a group regex takes it");
        assert_eq!(name(r#"[105/114] "Film 1982 1080p Blu-ray AVC-Grp.vol015+016.par2" (1/119)"#), rar);
        assert_eq!(name(r#"[001/114] "Film 1982 1080p Blu-ray AVC-Grp.par2" (1/1)"#), rar);
        assert_eq!(name(r#"[114/114] "Film 1982 1080p Blu-ray AVC-Grp.vol547+007.PAR2" (1/53)"#), rar);
    }

    #[test]
    fn group_regexes_are_used() {
        // rule 6: `^(?P<match1>[a-zA-Z0-9]+)\[\d+\/\d+\] - ".+?" yEnc$` in teevee only. A made up token.
        let subject = r#"t2EI3CdWdF0hi5b8L9tkx[08/52] - "t2EI3CdWdF0hi5b8L9tkx.part07.rar" yEnc (1/3)"#;
        let group = "alt.binaries.teevee";
        let (name, by_regex) = clean(&subject_base(subject), group, "", &compiled(group));
        assert!(by_regex);
        assert_eq!(name, "t2EI3CdWdF0hi5b8L9tkx");
        let (_, by_regex) = clean(&subject_base(subject), G, "", &compiled(G));
        assert!(!by_regex);
    }

    const DAY: &str = "2026-10-02 10:11:12";

    fn art(subject: &str, author: &str) -> Article {
        art_on(subject, author, DAY)
    }

    fn art_on(subject: &str, author: &str, date: &str) -> Article {
        Article {
            subject: subject.into(),
            author: author.into(),
            date: date.into(),
            message_id: format!("<{subject}{author}{date}>"),
            bytes: 10,
            ..Default::default()
        }
    }

    fn names(group: &str, subjects: &[&str]) -> Vec<(String, usize)> {
        group_articles(group, subjects.iter().map(|s| art(s, "p <p@x>")).collect())
            .into_values()
            .map(|r| (r.name, r.articles.len()))
            .collect()
    }

    fn numbered_set(files: i64, subject: impl Fn(i64) -> String) -> Vec<Article> {
        (1..=files).map(|n| art(&subject(n), "p <p@x>")).collect()
    }

    #[test]
    fn assembly_mirrored_archive_parts_are_not_file_numbers() {
        let stem = "0123456789abcdef01234567";
        let mut articles = Vec::new();
        for n in 0..71 {
            let suffix = match n {
                0 => "par2".to_string(),
                1..=62 => format!("part{n:02}.rar"),
                _ => format!("vol{:03}+01.par2", n - 63),
            };
            let total = if n == 0 { 1 } else { 2 + n % 4 };
            for part in 1..=total {
                articles.push(art(
                    &format!(r#"{n:032x} [{part:02}/{total:02}] - "{stem}.{suffix}" yEnc ({part}/{total})"#),
                    &format!("poster{n}"),
                ));
            }
        }
        let group = "alt.binaries.boneless";
        for batch in [&articles[..1], &articles[1..], &articles[..]] {
            let grouped = group_articles(group, batch.to_vec());
            assert_eq!(grouped.len(), 1);
            let release = &grouped[stem];
            assert_eq!(release.articles.len(), batch.len());
            assert!(release.articles.iter().all(|a| a.file_index.is_none() && a.file_total.is_none()));
            assert!(is_complete(&release.articles));
        }
        let real = format!(r#"{:032x} [02/71] - "{stem}.part02.rar" yEnc (1/3)"#, 42);
        let parsed = crate::parser::parse_subject(&real).unwrap();
        assert_eq!((parsed.file_index, parsed.file_total), (Some(2), Some(71)));
    }

    #[test]
    fn assembly_genuine_file_and_segment_totals_can_coincide() {
        let stem = "0123456789abcdef01234567";
        let group = "alt.binaries.boneless";
        let mut articles = Vec::new();
        for file in 1..=3 {
            for part in 1..=3 {
                let subject = format!(r#"{:032x} [{file:02}/03] - "{stem}.part{file:02}.rar" yEnc ({part}/3)"#, 42);
                let article = art(&subject, "poster");
                let batch = group_articles(group, vec![article.clone()]);
                assert_eq!(batch.keys().next().unwrap(), stem);
                articles.push(article);
            }
            let grouped = group_articles(group, articles.clone());
            assert_eq!(grouped.len(), 1);
            let release = &grouped[stem];
            assert_eq!(release.articles.iter().filter_map(|a| a.file_total).max(), Some(3));
            assert_eq!(is_complete(&release.articles), file == 3);
        }
    }

    #[test]
    fn assembly_numbered_archives_keep_their_sidecars() {
        for (group, prefix, stem) in [
            ("alt.binaries.boneless", "0123456789abcdef0123456789abcdef", "0123456789abcdef01234567"),
            ("alt.binaries.hdtv.x264", "Post", "Example Movie 1934 2160p WEB.mkv"),
        ] {
            let mut articles = Vec::new();
            for (i, ext) in ["part01.rar", "part02.rar", "nfo", "sfv", "srr"].iter().enumerate() {
                for part in 1..=2 {
                    let subject = format!(r#"{prefix} [{:02}/05] - "{stem}.{ext}" yEnc ({part}/2)"#, i + 1);
                    articles.push(art(&subject, "poster"));
                }
            }
            let grouped = group_articles(group, articles);
            assert_eq!(grouped.len(), 1, "{group}");
            assert_eq!(grouped[0].articles.len(), 10);
            assert!(is_complete(&grouped[0].articles));
        }
    }

    #[test]
    fn assembly_matching_video_and_sidecars_share_keys_across_batches() {
        for group in ["alt.binaries.cores", "alt.binaries.moovee"] {
            let title = "Example.Movie.2025.2160p.WEB.x265-GROUP";
            let mut keys = Vec::new();
            for ext in ["mkv", "nfo", "srr", "sfv"] {
                let filename = format!("{}.{ext}", title.to_lowercase());
                let subject = format!(r#"{title} "{filename}" yEnc (1/1)"#);
                let grouped = group_articles(group, vec![art(&subject, "poster")]);
                assert_eq!(grouped[0].articles[0].filename.as_ref(), Some(&filename));
                keys.push(grouped.into_keys().next().unwrap());
            }
            assert!(keys.windows(2).all(|pair| pair[0] == pair[1]));
        }
    }

    #[test]
    fn assembly_unconfirmed_video_stems_stay_distinct() {
        for title in ["Unrelated.Long.Movie.Name", "Clip"] {
            let prefix = if title == "Clip" { title } else { "Different.Release" };
            let video = format!(r#"{prefix} "{title}.mkv" yEnc (1/1)"#);
            let nfo = format!(r#"{prefix} "{title}.nfo" yEnc (1/1)"#);
            assert_eq!(names("alt.binaries.cores", &[&video, &nfo]).len(), 2);
        }
    }

    #[test]
    fn assembly_compound_nfo_keeps_video_identity() {
        let subjects = [
            r#"Example_Movie_1934_2160p_WEB "Example Movie 1934 2160p WEB.mp4" yEnc (1/16532)"#,
            r#"Example_Movie_1934_2160p_WEB "Example Movie 1934 2160p WEB.mp4.nfo" yEnc (1/1)"#,
            r#"Example_Movie_1934_2160p_WEB "Example Movie 1934 2160p WEB.mp4" yEnc (2/16532)"#,
        ];
        for group in ["alt.binaries.hdtv.x264", "alt.binaries.movies.mkv"] {
            let grouped = group_articles(group, subjects.iter().map(|s| art(s, "poster")).collect());
            assert_eq!(grouped.len(), 1);
            let files = &grouped[0].articles;
            assert_eq!(files.len(), 3);
            assert_eq!(files[2].part, Some(2));
            assert_eq!(files[2].total_parts, Some(16532));
            assert!(!is_complete(files));
        }
    }

    #[test]
    fn cores_recovery_volumes_follow_the_archive_across_batches() {
        let articles = numbered_set(178, |n| {
            let suffix = match n {
                1 => "par2".to_owned(),
                2..=168 => format!("part{:03}.rar", n - 1),
                _ => format!("vol{:03}+001.par2", n - 169),
            };
            format!(r#"Post - [{n:03}/178] - "ExampleFilename.{suffix}" yEnc (1/1)"#)
        });
        let group = "alt.binaries.cores";
        let archive = group_articles(group, articles[..168].to_vec());
        let recovery = group_articles(group, articles[168..].to_vec());
        assert_eq!(archive.len(), 1);
        assert_eq!(recovery.len(), 1);
        assert_eq!(archive.keys().next(), recovery.keys().next());
        assert!(!is_complete(&archive.values().next().unwrap().articles));
        let all = group_articles(group, articles.clone());
        assert_eq!(all.len(), 1);
        let release = all.values().next().unwrap();
        assert_eq!(release.articles.len(), 178);
        assert!(is_complete(&release.articles));

        let mut reversed = articles;
        reversed.push(art(r#"Post - [000/178] - "ExampleFilename.nzb" yEnc (1/1)"#, "p <p@x>"));
        reversed.reverse();
        let with_nzb = group_articles(group, reversed);
        assert_eq!(with_nzb.len(), 1);
        let release = with_nzb.values().next().unwrap();
        assert_eq!(release.articles.len(), 179);
        assert!(is_complete(&release.articles));
    }

    #[test]
    fn cores_recovery_volumes_keep_short_prefix_poster_boundaries() {
        let subject = r#"Post - [2/2] - "ExampleFilename.vol000+001.PAR2" yEnc (1/1)"#;
        let releases = group_articles("alt.binaries.cores", vec![art(subject, "a"), art(subject, "b")]);
        assert_eq!(releases.len(), 2);
    }

    #[test]
    fn a_multi_file_post_is_one_release() {
        let got = names(
            G,
            &[
                r#"[1/4] - "Some.Show.S01.1080p-GRP.part1.rar" yEnc (1/2)"#,
                r#"[1/4] - "Some.Show.S01.1080p-GRP.part1.rar" yEnc (2/2)"#,
                r#"[2/4] - "Some.Show.S01.1080p-GRP.part2.rar" yEnc (1/1)"#,
                r#"[3/4] - "Some.Show.S01.1080p-GRP.nfo" yEnc (1/1)"#,
                r#"[4/4] - "Some.Show.S01.1080p-GRP.vol00+1.par2" yEnc (1/1)"#,
            ],
        );
        assert_eq!(got, vec![("Some.Show.S01.1080p-GRP".to_string(), 5)]);

        let triumph = names(
            G,
            &[
                r#"[EnJoY] =>A Blast from Usenet Past (2/3)<= [01/48] - "The Triumph of the Nerds S01E01 - 1996 (320x240 DivX).nfo" yEnc (0/1)"#,
                r#"[EnJoY] =>A Blast from Usenet Past (2/3)<= [02/48] - "The Triumph of the Nerds S01E01 - 1996 (320x240 DivX).part.PAR2" yEnc (1/1)"#,
                r#"[EnJoY] =>A Blast from Usenet Past (2/3)<= [03/48] - "The Triumph of the Nerds S01E01 - 1996 (320x240 DivX).part1.rar" yEnc (001/293)"#,
                r#"[EnJoY] =>A Blast from Usenet Past (2/3)<= [08/48] - "The Triumph of the Nerds S01E01 - 1996 (320x240 DivX).part.vol000+001.PAR2" yEnc (1/2)"#,
            ],
        );
        assert_eq!(triumph, vec![("The Triumph of the Nerds S01E01 - 1996 (320x240 DivX)".to_string(), 4)]);

        let rot13 = names(
            G,
            &[
                r#"(zvfgre-z) [01/81] - "tbtbahgf.cneg1.ene" lRap (1/10)"#,
                r#"(zvfgre-z) [58/81] - "tbtbahgf.cneg7.ene" lRap (1/10)"#,
                r#"(zvfgre-z) [75/81] - "tbtbahgf.iby00+01.cne7" lRap (1/2)"#,
            ],
        );
        assert_eq!(rot13, vec![("tbtbahgf".to_string(), 3)]);
    }

    #[test]
    fn different_file_names_of_one_post_are_one_release() {
        let got = names(
            G,
            &[
                r#"[1/3] "Holiday.Film.2019.WEBRip.mkv" yEnc (1/9)"#,
                r#"[2/3] "Holiday.Film.2019.WEBRip.nfo" yEnc (1/1)"#,
                r#"[3/3] "Holiday.Film.2019.WEBRip.par2" yEnc (1/1)"#,
            ],
        );
        assert_eq!(got, vec![("Holiday.Film.2019.WEBRip".to_string(), 3)], "the shortest name, not the first");
    }

    /// the six shapes the key has to get right. A cleaner that drops digits
    /// merges the first two; one that keeps them splits the rest.
    #[test]
    fn uploads_differing_by_a_year_stay_apart_across_posters_and_days() {
        let (p, q) = ("p <p@x>", "q <q@x>");
        let (d1, d2) = ("2026-01-02 10:00:00", "2026-09-30 10:00:00");
        for stem in ["Name", "The.Lion.King.Adventures"] {
            let got = group_articles(
                G,
                vec![
                    art_on(&format!(r#"[1/2] "{stem}.2019.mkv" yEnc (1/1)"#), p, d1),
                    art_on(&format!(r#"[2/2] "{stem}.2019.nfo" yEnc (1/1)"#), p, d1),
                    art_on(&format!(r#"[1/2] "{stem}.2021.mkv" yEnc (1/1)"#), q, d2),
                    art_on(&format!(r#"[2/2] "{stem}.2021.nfo" yEnc (1/1)"#), q, d2),
                ],
            );
            assert_eq!(got.len(), 2, "{stem}: {:?}", got.keys());
            assert!(got.values().all(|r| r.articles.len() == 2));
        }
    }

    #[test]
    fn one_posters_episodes_with_their_own_files_stay_apart() {
        let got = names(
            G,
            &[
                r#"[1/2] "Show.S01E01.mkv" yEnc (1/1)"#,
                r#"[2/2] "Show.S01E01.nfo" yEnc (1/1)"#,
                r#"[1/2] "Show.S01E02.mkv" yEnc (1/1)"#,
                r#"[2/2] "Show.S01E02.nfo" yEnc (1/1)"#,
            ],
        );
        assert_eq!(got, vec![("Show.S01E01".to_string(), 2), ("Show.S01E02".to_string(), 2)]);
    }

    #[test]
    fn a_pack_of_episodes_is_one_release() {
        let got = group_articles(G, numbered_set(10, |n| format!(r#"[{n}/10] "Show.S01E{n:02}.mkv" yEnc (1/1)"#)));
        assert_eq!(got.len(), 1, "{:?}", got.keys());
    }

    #[test]
    fn album_tracks_are_one_release() {
        for group in [G, "alt.binaries.sounds.mp3"] {
            let named = numbered_set(12, |n| format!(r#"[{n:02}/12] "Artist Name - Song {n}.mp3" yEnc (1/8)"#));
            assert_eq!(group_articles(group, named).len(), 1, "{group}: titled tracks");
            let numbered = numbered_set(12, |n| format!(r#"[{n:02}/12] "Album.Name.Track{n:02}.flac" yEnc (1/8)"#));
            assert_eq!(group_articles(group, numbered).len(), 1, "{group}: numbered tracks");
        }
        // two artists, same count, same poster, same day
        let mut two = numbered_set(3, |n| format!(r#"[{n}/3] "Beatles - Song {n}.mp3" yEnc (1/8)"#));
        two.extend(numbered_set(3, |n| format!(r#"[{n}/3] "Queen - Song {n}.mp3" yEnc (1/8)"#)));
        assert_eq!(group_articles(G, two).len(), 2);
    }

    #[test]
    fn numbered_images_are_one_release() {
        let got = names(
            G,
            &(1..=50)
                .map(|i| format!(r#"[{i:02}/50] "IMG_{i:04}.jpg" yEnc (1/1)"#))
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        );
        assert_eq!(got, vec![("IMG_0001.jpg".to_string(), 50)], "first seen on a tie");
        // a camera's own numbering
        let got =
            group_articles(G, numbered_set(50, |n| format!(r#"[{n:02}/50] "IMG_{:04}.jpg" yEnc (1/1)"#, 4830 + n)));
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn rar_volumes_are_one_release() {
        let got = group_articles(G, numbered_set(20, |n| format!(r#"[{n:02}/20] "Name.part{n:02}.rar" yEnc (1/50)"#)));
        assert_eq!(got.len(), 1);
        let got =
            group_articles(G, numbered_set(20, |n| format!(r#"[{n:02}/20] "Name.2019.part{n:02}.rar" yEnc (1/50)"#)));
        assert_eq!(got.len(), 1, "with digits before them");
    }

    /// `Some.Longer...` and the `[01/20]` pair: the rest of the reviewer's probe
    #[test]
    fn nine_articles_from_different_uploads_dont_merge() {
        let (p, q) = ("p", "q");
        let (d1, d2) = ("2026-01-02 10:00:00", "2026-09-30 10:00:00");
        let got = group_articles(
            G,
            vec![
                art_on(r#"[1/2] "The.Lion.King.Adventures.2019.mkv" yEnc (1/1)"#, p, d1),
                art_on(r#"[2/2] "The.Lion.King.Adventures.2019.nfo" yEnc (1/1)"#, p, d1),
                art_on(r#"[1/2] "The.Lion.King.Adventures.2021.mkv" yEnc (1/1)"#, q, d2),
                art_on(r#"[2/2] "The.Lion.King.Adventures.2021.nfo" yEnc (1/1)"#, q, d2),
                art_on(r#"[1/2] "Some.Longer.Show.Name.S01E01.mkv" yEnc (1/1)"#, p, d1),
                art_on(r#"[1/2] "Some.Longer.Show.Name.S01E07.mkv" yEnc (1/1)"#, q, d2),
                art_on(r#"[2/2] "Some.Longer.Show.Name.S01E07.nfo" yEnc (1/1)"#, q, d2),
                art_on(r#"[01/20] "Movie.Name.Of.Some.Length.2019.part01.rar" yEnc (1/50)"#, p, d1),
                art_on(r#"[01/20] "Movie.Name.Of.Some.Length.2021.part01.rar" yEnc (1/50)"#, q, d2),
            ],
        );
        assert_eq!(got.len(), 6, "{:?}", got.keys());
    }

    /// What the subject cant tell, pinned so a change to it is a decision.
    #[test]
    fn what_stays_merged_or_split_on_purpose() {
        // one poster, one day, two sets of one shape and count: one release
        let mut two = numbered_set(5, |n| format!(r#"[{n}/5] "DSC{n:04}.jpg" yEnc (1/1)"#));
        two.extend(numbered_set(5, |n| format!(r#"[{n}/5] "DSC{:04}.jpg" yEnc (1/1)"#, 100 + n)));
        assert_eq!(group_articles(G, two).len(), 1);
        // the same text in a pack and in an episode's post: its first file goes with the pack's
        let got = names(
            G,
            &[
                r#"[1/3] "Show.S01E01.mkv" yEnc (1/1)"#,
                r#"[2/3] "Show.S01E01.nfo" yEnc (1/1)"#,
                r#"[3/3] "Show.S01E01.par2" yEnc (1/1)"#,
                r#"[1/3] "Show.S01E02.mkv" yEnc (1/1)"#,
                r#"[2/3] "Show.S01E02.nfo" yEnc (1/1)"#,
                r#"[3/3] "Show.S01E02.par2" yEnc (1/1)"#,
            ],
        );
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[1], ("Show.S01E01".to_string(), 2));
        assert_eq!(got[2], ("Show.S01E02".to_string(), 3));
        // a pack with its files off by one: no merge, as today
        let off = numbered_set(10, |n| format!(r#"[{}/11] "Show.S01E{n:02}.mkv" yEnc (1/1)"#, n + 1));
        assert_eq!(group_articles(G, off).len(), 10);
        // track numbers first: the first word differs, no merge, as today
        let tracks = numbered_set(12, |n| format!(r#"[{n:02}/12] "{n:02} - Song.mp3" yEnc (1/8)"#));
        assert_eq!(group_articles(G, tracks).len(), 12);
    }

    #[test]
    fn bracket_parts_still_become_parts_inside_a_collection() {
        let got = group_articles(
            G,
            vec![
                art(r#"[1/3] - "same.bin" yEnc (1/1)"#, "p"),
                art(r#"[2/3] - "same.bin" yEnc (1/1)"#, "p"),
                art(r#"[3/3] - "same.bin" yEnc (1/1)"#, "p"),
            ],
        );
        assert_eq!(got.len(), 1);
        let r = got.values().next().unwrap();
        let parts: Vec<_> = r.articles.iter().map(|a| (a.part, a.total_parts, a.file_total)).collect();
        assert_eq!(parts, vec![(Some(1), Some(3), None), (Some(2), Some(3), None), (Some(3), Some(3), None)]);
        assert!(is_complete(&r.articles));
    }

    #[test]
    fn nothing_in_the_subject_says_more_files_no_merge() {
        let got = names(
            G,
            &[
                r#""IMG_0001.jpg" yEnc (1/1)"#,
                r#""IMG_0002.jpg" yEnc (1/1)"#,
                r#"[1/1] "IMG_0003.jpg" yEnc (1/1)"#,
                r#"[1/1] "IMG_0004.jpg" yEnc (1/1)"#,
            ],
        );
        assert_eq!(got.len(), 4, "{got:?}");
        assert_eq!(got[2].0, "IMG_0003.jpg", "the same names as today");
    }

    #[test]
    fn a_forged_counter_doesnt_merge() {
        let subjects = [r#"[1/99999] "a0001.jpg" yEnc (1/1)"#, r#"[2/99999] "a0002.jpg" yEnc (1/1)"#];
        assert_eq!(names(G, &subjects).len(), 2, "past MAX_COLLECTION_FILES");
        let subjects = [r#"[9/5] "b0001.jpg" yEnc (1/1)"#, r#"[8/5] "b0002.jpg" yEnc (1/1)"#];
        assert_eq!(names(G, &subjects).len(), 2, "a number past the total");
    }

    #[test]
    fn unrelated_posters_stay_apart() {
        let mut articles = Vec::new();
        for poster in 0..50 {
            for i in 1..=5 {
                articles
                    .push(art(&format!(r#"[{i}/5] "DSC{i:04}.jpg" yEnc (1/1)"#), &format!("p{poster} <p{poster}@x>")));
            }
        }
        let got = group_articles(G, articles);
        assert_eq!(got.len(), 50);
        assert!(got.values().all(|r| r.articles.len() == 5));
    }

    #[test]
    fn one_posters_two_posts_stay_apart_where_the_subject_tells() {
        let two = |a: &str, b: &str| assert_eq!(names(G, &[a, b]).len(), 2, "{a} {b}");
        two(r#"[1/2] "Other.Good.Release.Name.mkv" yEnc (1/1)"#, r#"[1/2] "First.Good.Release.Name.mkv" yEnc (1/1)"#);
        two(r#"[1/5] "DSC0001.jpg" yEnc (1/1)"#, r#"[1/7] "DSC0101.jpg" yEnc (1/1)"#);
        two(r#"[1/5] "Holiday.Album.Spain.0001.jpg" yEnc (1/1)"#, r#"[1/7] "Holiday.Album.Spain.0001.jpg" yEnc (1/1)"#);
        // another day, for a name that cant tell
        let a = art_on(r#"[1/5] "DSC0001.jpg" yEnc (1/1)"#, "p", "2026-10-02 23:59:59");
        let b = art_on(r#"[2/5] "DSC0002.jpg" yEnc (1/1)"#, "p", "2026-10-09 00:00:01");
        assert_eq!(group_articles(G, vec![a, b]).len(), 2);
        // a long name with its digits gone cant either
        let a = art(r#"[1/5] "Holiday.Album.Spain.0001.jpg" yEnc (1/1)"#, "p");
        let b = art(r#"[2/5] "Holiday.Album.Spain.0002.jpg" yEnc (1/1)"#, "q");
        assert_eq!(group_articles(G, vec![a, b]).len(), 2);
    }

    #[test]
    fn a_long_name_with_a_new_poster_per_article_stays_together() {
        let articles: Vec<Article> = (1..=20)
            .map(|i| art(&format!(r#"[1/2] "Some.Long.Release.Name.2024.bin" yEnc ({i}/20)"#), &format!("{i}@random")))
            .collect();
        let got = group_articles(G, articles);
        assert_eq!(got.len(), 1);
        assert!(!is_complete(&got.values().next().unwrap().articles), "one of two files");
    }

    #[test]
    fn the_key_is_the_same_on_any_server_and_slice() {
        let key = |group: &str, number: u64, poster: &str| {
            let mut a = art(r#"[3/9] "Same.Post.Over.Servers.rar" yEnc (2/9)"#, poster);
            a.number = number;
            let parsed = crate::parser::parse_subject(&a.subject).unwrap();
            Collections::new(group).of(&a, &parsed).unwrap()
        };
        assert_eq!(key(G, 100, "p"), key(G, 99_000_000, "p"), "article numbers arent in it");
        assert_eq!(key(G, 100, "p"), key(G, 100, "q"), "a long name doesnt need the poster");
        assert_ne!(key(G, 100, "p"), key("alt.binaries.other", 100, "p"), "a collection doesnt cross groups");
    }

    #[test]
    fn numbered_images_of_any_kind_are_one_release() {
        for ext in ["jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "PNG"] {
            let got = group_articles(G, numbered_set(50, |n| format!(r#"[{n:02}/50] "IMG_{n:04}.{ext}" yEnc (1/1)"#)));
            assert_eq!(got.len(), 1, "{ext}: {:?}", got.keys());
        }
    }

    #[test]
    fn a_counter_parse_subject_cant_read_still_says_how_many_files() {
        let got = group_articles(G, vec![art(r#"(1 of 50) "IMG_0001.jpg" yEnc (1/1)"#, "p")]);
        let release = got.values().next().unwrap();
        assert_eq!(release.articles[0].file_total, Some(50));
        assert!(!is_complete(&release.articles), "one of 50 files");
        // a counter it can read is unchanged, and so is a post with no collection
        let got = group_articles(G, vec![art(r#"[1/2] "Some.Long.Release.Name.mkv" yEnc (1/1)"#, "p")]);
        assert_eq!(got.values().next().unwrap().articles[0].file_total, Some(2));
        let got = group_articles(G, vec![art(r#""IMG_0001.jpg" yEnc (1/1)"#, "p")]);
        assert_eq!(got.values().next().unwrap().articles[0].file_total, None);
    }
}

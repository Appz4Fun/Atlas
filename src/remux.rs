//! Optional acquisition scope. Keep the same grammar in the parser, the
//! Tantivy tag and PostgreSQL (including names recovered after ingest).
use crate::parser::Release;
use regex::bytes::Regex;
use std::sync::LazyLock;

// TRaSH Guides, docs/json/{radarr,sonarr}/cf/remux-tier-0{1,2}.json.
// TV and movie tiers differ. Only credit a delimited release group suffix.
const MOVIE: &str = "3L|ATELiER|BiZKiT|BLURANiUM|BMF|CiNEPHiLES|FraMeSToR|PiRAMiDHEAD|PmP|WiLDCAT|ZQ|NCmt|playBD|SiCFoI|SURFINBIRD|TEPES";
const TV: &str = "BLURANiUM|BMF|FraMeSToR|PmP|12GaugeShotgun|decibeL|EPSiLON|HiFi|KRaLiMaRKo|playBD|PTer|SiCFoI|TRiToN";
const SERIES: &str =
    "(^|[^a-z0-9])(s[0-9]{1,3}(e[0-9]{1,4})*|[0-9]{1,2}x[0-9]{1,4}|seasons?[ ._-]*[0-9]{1,3})([^a-z0-9]|$)";
const REMUX: &str = "(^|[^a-z0-9])(bd)?remux([^a-z0-9]|$)";
const RESOLUTION: &str = "(^|[^a-z0-9])(1080p|2160p|4k)([^a-z0-9]|$)";
const ENCODE: &str = "(^|[^a-z0-9])(x26[45]|web[ ._-]?(dl|rip)|b[dr]rip|hdtv)([^a-z0-9]|$)";
pub(crate) const TAG: &str = "atlas-remux-tiers-1-2";

fn suffix(groups: &str) -> String {
    format!(
        r"-({groups})([ ._](repack[0-9]*|proper|v[0-9]+|mkv|m2ts|nzb|rar|par2|nfo|part[0-9]+|r[0-9]+))*([ ]*[\[({{].*|[ ]*)$"
    )
}

fn pattern(s: &str) -> Regex {
    Regex::new(&format!("(?i-u){s}")).expect("static release pattern")
}

pub(crate) fn matches(name: &str) -> bool {
    static KIND: LazyLock<Regex> = LazyLock::new(|| pattern(REMUX));
    static QUALITY: LazyLock<Regex> = LazyLock::new(|| pattern(RESOLUTION));
    static OTHER: LazyLock<Regex> = LazyLock::new(|| pattern(ENCODE));
    static EPISODE: LazyLock<Regex> = LazyLock::new(|| pattern(SERIES));
    static FILM: LazyLock<Regex> = LazyLock::new(|| pattern(&suffix(MOVIE)));
    static SHOW: LazyLock<Regex> = LazyLock::new(|| pattern(&suffix(TV)));
    // Match ASCII case folding in PostgreSQL under the C collation.
    let name = name.as_bytes();
    KIND.is_match(name)
        && QUALITY.is_match(name)
        && !OTHER.is_match(name)
        && if EPISODE.is_match(name) { SHOW.is_match(name) } else { FILM.is_match(name) }
}

// In these posts a new random filename appears on each article. A mirrored
// file/part counter cannot describe successive parts of the same file.
fn isolated_bin(r: &Release) -> bool {
    let [article] = r.articles.as_slice() else { return false };
    if !r.is_obfuscated || !article.subject.contains(".bin\"") {
        return false;
    }
    static BIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:\[([0-9]+)/([0-9]+)\] )?"[a-zA-Z0-9]{12,20}\.bin" yEnc \(([0-9]+)/([0-9]+)\)$"#).unwrap()
    });
    let Some(c) = BIN.captures(article.subject.as_bytes()) else { return false };
    match c.get(1) {
        None => &c[3] == b"1" && &c[4] == b"1",
        Some(_) => c[1] == c[3] && c[2] == c[4] && c[2].len() >= 4,
    }
}

// An opaque post can still acquire a name from its PAR2/NFO or the linker.
// A recovered name takes precedence, just as it does on the public read path.
pub(crate) fn retain(releases: &mut Vec<Release>) -> i64 {
    let mut skipped = 0;
    releases.retain_mut(|r| {
        let keep = match &r.display_name {
            Some(name) => matches(name),
            None if matches(&r.name) => true,
            None if isolated_bin(r) => false,
            None if r.collection.is_some() => {
                // A short sample can win the collection's shortest-name rule.
                // Check each distinct parsed filename once, not every segment.
                let mut seen = std::collections::HashSet::new();
                r.display_name = r
                    .articles
                    .iter()
                    .filter_map(|a| a.release_name.as_deref())
                    .find(|&n| n != r.name && seen.insert(n) && matches(n))
                    .map(str::to_owned);
                r.display_name.is_some() || r.is_obfuscated
            }
            None => r.is_obfuscated,
        };
        if !keep {
            skipped += r.articles.len() as i64;
        }
        keep
    });
    skipped
}

/// Only static patterns are interpolated. The caller aliases releases as r.
pub(crate) fn predicate() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let name = r#"coalesce(r.display_name,r.name) collate "C""#;
        format!(
            "({name} ~* '{REMUX}' and {name} ~* '{RESOLUTION}' and {name} !~* '{ENCODE}' and case when {name} ~* '{SERIES}' then {name} ~* '{}' else {name} ~* '{}' end)",
            suffix(TV),
            suffix(MOVIE)
        )
    });
    &SQL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remux_tiers_are_specific_to_the_medium() {
        let schema = crate::pg::testing::Schema::new();
        let mut client = schema.as_ref().map(|s| s.pool.get().unwrap());
        let sql = format!("select {} from (select $1::text as name, null::text as display_name) r", predicate());
        let mut check = |name: &str, expected: bool| {
            assert_eq!(matches(name), expected, "{name}");
            if let Some(c) = client.as_mut() {
                assert_eq!(c.query_one(&sql, &[&name]).unwrap().get::<_, bool>(0), expected, "{name}");
            }
        };
        for name in [
            "Film.2026.2160p.UHD.BluRay.REMUX.HEVC-FraMeSToR",
            "Film.2026.1080p.BDRemux-NCmt.mkv",
            "Show.S01E02.4K.Remux-EPSiLON [repost]",
            "Series.Season.3.2160p.REMUX-12GaugeShotgun",
            "Show.1x09.1080p.REMUX-bluranium",
            "Film.1080p.Remux-TEPES.REPACK",
        ] {
            check(name, true);
        }
        for name in [
            "Film.1080p.BluRay.HEVC-FraMeSToR",
            "Film.REMUX-PmP",
            "Film.720p.REMUX-PmP",
            "Film.1080p60.REMUX-PmP",
            "Film.1080p.REMUX-EPSiLON",
            "Show.S02.1080p.REMUX-TEPES",
            "Film.1080p.REMUX-FraMeSToRX",
            "Film.1080p.REMUX-PmP-other",
            "Film.1080p.REMUX-PmP.OtherGroup",
            "Film.1080p.NotRemux-PmP",
            "Film.1080p.Remux.x265-PmP",
            "Show.S01E02.1080p.WEB-DL.Remux-BMF",
            "Film.1080p.Remux-Unknown",
            "Film.1080p.Remux",
            "Serie.S01.1080p.REMUX-KRaLiMaRKo",
            "Film.1080p.Remux-PmP2",
        ] {
            check(name, false);
        }
    }

    #[test]
    fn remux_collection_checks_more_than_its_shortest_name() {
        use crate::parser::Article;
        let name = "Film.1080p.REMUX-BMF";
        let mut rows = vec![Release {
            collection: Some("post".into()),
            name: "sample".into(),
            articles: vec![Article { release_name: Some(name.into()), ..Default::default() }],
            ..Default::default()
        }];
        assert_eq!(retain(&mut rows), 0);
        assert_eq!(rows[0].display_name.as_deref(), Some(name));
        rows[0].display_name = Some("Other.WEB-DL".into());
        assert_eq!(retain(&mut rows), 1);
        assert!(rows.is_empty());
    }

    #[test]
    fn remux_keeps_opaque_candidates_until_named() {
        let opaque = Release { name: "abc123".into(), is_obfuscated: true, ..Default::default() };
        let mut rows = vec![
            opaque.clone(),
            Release { display_name: Some("Film.1080p.REMUX-PmP".into()), ..opaque.clone() },
            Release { display_name: Some("Film.WEB-DL".into()), ..opaque },
            Release { name: "Film.1080p.REMUX-Other".into(), ..Default::default() },
        ];
        retain(&mut rows);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].display_name.is_none());
        assert!(matches(rows[1].display_name.as_ref().unwrap()));
    }
}

#[cfg(test)]
mod remux_ingest {
    use super::*;
    use crate::parser::{Article, parse_subject};

    fn ingest(subjects: &[&str]) -> Vec<Release> {
        let articles = subjects.iter().map(|s| Article { subject: s.to_string(), ..Default::default() }).collect();
        let mut rows = crate::collections::group_articles("alt.binaries.movies", articles).into_values().collect();
        retain(&mut rows);
        rows
    }

    #[test]
    fn requested_title_keeps_payload_and_tier_checks() {
        let title = "Example.Movie.2025.1080p.BluRay.REMUX-FraMeSToR";
        let post = format!(r#"{title}-AsRequested [1/15] "CNvg.mkv" yEnc (42/17976)"#);
        let rows = ingest(&[&post]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, title);
        let a = &rows[0].articles[0];
        assert_eq!(a.filename.as_deref(), Some("CNvg.mkv"));
        assert_eq!((a.part, a.total_parts), (Some(42), Some(17976)));
        assert!(ingest(&[&post.replace("FraMeSToR", "Other")]).is_empty());
    }

    #[test]
    fn sized_volumes_and_archives_keep_their_positions() {
        assert_eq!(crate::parser::strip_release_suffixes("Series.vol-01.rar"), "Series.vol-01");
        let rows = ingest(&[
            r#"[001/106] - "Film.1080p.REMUX-BMF.vol-01.par2" yEnc  65400 (1/1)"#,
            r#"[002/106] - "Film.1080p.REMUX-BMF.part01.rar" yEnc  95420416 (42/134)"#,
        ]);
        assert_eq!(rows.len(), 1, "{:?}", rows.iter().map(|r| (&r.name, &r.collection)).collect::<Vec<_>>());
        assert_eq!(rows.iter().map(|r| r.articles.len()).sum::<usize>(), 2);
        let part = rows.iter().flat_map(|r| &r.articles).find(|a| a.file_index == Some(2)).unwrap();
        assert_eq!((part.part, part.total_parts), (Some(42), Some(134)));
    }

    #[test]
    fn empty_quotes_keep_distinct_files_and_tier_scope() {
        let rows = ingest(&[
            r#"[Post]-[Film.1080p.REMUX-BMF.mkv]-[1/2] - "" yEnc  14925964644 (1/20824)"#,
            r#"[Post]-[Film.1080p.REMUX-BMF.mkv]-[2/2] - "" yEnc  9925095676 (1/13847)"#,
            r#"[Post]-[Film.1080p.REMUX-Unknown.mkv]-[1/2] - "" yEnc  123 (1/2)"#,
        ]);
        assert_eq!(rows.len(), 1);
        let a = &rows[0].articles;
        assert_eq!(a.len(), 2);
        assert_ne!(a[0].filename, a[1].filename);
        assert_eq!(a[1].total_parts, Some(13847));
        assert!(parse_subject(r#"[Film.1080p.REMUX-BMF.mkv]-[3/2] - "" yEnc 123 (1/2)"#).is_none());
    }

    #[test]
    fn skip_isolated_bins_but_keep_real_multipart_candidates() {
        let rows = ingest(&[
            r#""aZ4tB3nH6sP8kX2r.bin" yEnc (1/1)"#,
            r#"[17/58208] "dR3uF8rE1wZ5jV6x.bin" yEnc (17/58208)"#,
            r#""yB4tC3pH6sQ8kX2r.bin" yEnc (2/42)"#,
        ]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].articles[0].total_parts, Some(42));
    }
}

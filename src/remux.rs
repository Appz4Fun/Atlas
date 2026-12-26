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
    static OTHER: LazyLock<Regex> = LazyLock::new(|| pattern(ENCODE));
    static EPISODE: LazyLock<Regex> = LazyLock::new(|| pattern(SERIES));
    static FILM: LazyLock<Regex> = LazyLock::new(|| pattern(&suffix(MOVIE)));
    static SHOW: LazyLock<Regex> = LazyLock::new(|| pattern(&suffix(TV)));
    // Match ASCII case folding in PostgreSQL under the C collation.
    let name = name.as_bytes();
    KIND.is_match(name)
        && !OTHER.is_match(name)
        && if EPISODE.is_match(name) { SHOW.is_match(name) } else { FILM.is_match(name) }
}

// An opaque post can still acquire a name from its PAR2/NFO or the linker.
// A recovered name takes precedence, just as it does on the public read path.
pub(crate) fn retain(releases: &mut Vec<Release>) -> i64 {
    let mut skipped = 0;
    releases.retain_mut(|r| {
        let keep = match &r.display_name {
            Some(name) => matches(name),
            None if matches(&r.name) => true,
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
            "({name} ~* '{REMUX}' and {name} !~* '{ENCODE}' and case when {name} ~* '{SERIES}' then {name} ~* '{}' else {name} ~* '{}' end)",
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
            "Film.2026.UHD.BluRay.REMUX.HEVC-FraMeSToR",
            "Film.2026.BDRemux-NCmt.mkv",
            "Show.S01E02.Remux-EPSiLON [repost]",
            "Series.Season.3.REMUX-12GaugeShotgun",
            "Show.1x09.REMUX-bluranium",
            "Film.Remux-TEPES.REPACK",
        ] {
            check(name, true);
        }
        for name in [
            "Film.BluRay.HEVC-FraMeSToR",
            "Film.REMUX-EPSiLON",
            "Show.S02.REMUX-TEPES",
            "Film.REMUX-FraMeSToRX",
            "Film.REMUX-PmP-other",
            "Film.REMUX-PmP.OtherGroup",
            "Film.NotRemux-PmP",
            "Film.Remux.x265-PmP",
            "Show.S01E02.WEB-DL.Remux-BMF",
            "Film.Remux-Unknown",
            "Film.Remux",
            "Serie.S01.REMUX-KRaLiMaRKo",
            "Film.Remux-PmP2",
        ] {
            check(name, false);
        }
    }

    #[test]
    fn remux_collection_checks_more_than_its_shortest_name() {
        use crate::parser::Article;
        let name = "Film.REMUX-BMF";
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
            Release { display_name: Some("Film.REMUX-PmP".into()), ..opaque.clone() },
            Release { display_name: Some("Film.WEB-DL".into()), ..opaque },
            Release { name: "Film.REMUX-Other".into(), ..Default::default() },
        ];
        retain(&mut rows);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].display_name.is_none());
        assert!(matches(rows[1].display_name.as_ref().unwrap()));
    }
}

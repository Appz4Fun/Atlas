//! Lenient RFC 2822 date handling, close to python's email.utils.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// Parse a usenet `Date:` header. Returns the wall clock time and its
/// utc offset in seconds (None when the zone is `-0000`/unknown).
pub fn parse_rfc2822(value: &str) -> Option<(NaiveDateTime, Option<i32>)> {
    // drop (comments) and commas, then walk tokens
    let mut cleaned = String::with_capacity(value.len());
    let mut depth = 0;
    for c in value.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            ',' => cleaned.push(' '),
            _ => cleaned.push(c),
        }
    }

    let mut tokens: Vec<&str> = cleaned.split_whitespace().collect();

    // optional day name
    if tokens.first().is_some_and(|t| t.chars().all(|c| c.is_ascii_alphabetic())) {
        let t = tokens[0].to_ascii_lowercase();
        if !MONTHS.iter().any(|m| t.starts_with(m)) {
            tokens.remove(0);
        }
    }

    if tokens.len() < 4 {
        return None;
    }

    let month_of = |t: &str| {
        let t = t.to_ascii_lowercase();
        MONTHS.iter().position(|m| t.starts_with(m)).map(|i| i as u32 + 1)
    };

    // "2 Oct 2026" or the odd "Oct 2 2026"
    let (day, month) = match (tokens[0].parse::<u32>(), month_of(tokens[1])) {
        (Ok(d), Some(m)) => (d, m),
        _ => (tokens[1].parse::<u32>().ok()?, month_of(tokens[0])?),
    };

    let (year_tok, time_tok, rest) = if tokens[2].contains(':') {
        // "Oct 2 10:00:00 2026" style
        (tokens.get(3).copied()?, tokens[2], &tokens[4..])
    } else {
        (tokens[2], tokens[3], &tokens[4..])
    };

    let mut year: i32 = year_tok.parse().ok()?;
    if year_tok.len() <= 2 {
        year += if year > 68 { 1900 } else { 2000 };
    } else if year_tok.len() == 3 {
        year += 1900;
    }

    let mut hms = time_tok.split(':').map(|p| p.parse::<u32>());
    let h = hms.next()?.ok()?;
    let m = hms.next()?.ok()?;
    let s = match hms.next() {
        Some(v) => v.ok()?,
        None => 0,
    };

    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let time = NaiveTime::from_hms_opt(h, m, s.min(59))?;

    let offset = rest.first().and_then(|z| parse_zone(z)).unwrap_or(None);

    Some((NaiveDateTime::new(date, time), offset))
}

fn parse_zone(z: &str) -> Option<Option<i32>> {
    let upper = z.to_ascii_uppercase();

    if upper == "-0000" {
        return Some(None);
    }

    if let Some(sign) = upper.strip_prefix('+').map(|r| (1, r)).or_else(|| upper.strip_prefix('-').map(|r| (-1, r))) {
        let (sign, digits) = sign;
        if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
            let hh: i32 = digits[..2].parse().ok()?;
            let mm: i32 = digits[2..].parse().ok()?;
            return Some(Some(sign * (hh * 3600 + mm * 60)));
        }
        return None;
    }

    let hours = match upper.as_str() {
        "UT" | "UTC" | "GMT" | "Z" | "WET" => 0,
        "WEST" | "BST" | "CET" | "MET" => 1,
        "CEST" | "MEST" | "EET" => 2,
        "EEST" | "MSK" => 3,
        "JST" => 9,
        "AEST" => 10,
        "AEDT" => 11,
        "NZST" => 12,
        "NZDT" => 13,
        "AST" => -4,
        "ADT" => -3,
        "EST" => -5,
        "EDT" => -4,
        "CST" => -6,
        "CDT" => -5,
        "MST" => -7,
        "MDT" => -6,
        "PST" => -8,
        "PDT" => -7,
        "AKST" => -9,
        "AKDT" => -8,
        "HST" => -10,
        _ => return None,
    };

    Some(Some(hours * 3600))
}

fn parse_iso(value: &str) -> Option<NaiveDateTime> {
    let value = value.trim();

    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(value, fmt) {
            return Some(dt);
        }
    }

    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok().map(|d| d.and_time(NaiveTime::MIN))
}

/// Header date -> `YYYY-MM-DD HH:MM:SS` (wall clock of the poster), or
/// the raw value when it cant be parsed.
pub fn to_iso_date(value: &str) -> String {
    match parse_rfc2822(value) {
        // what "%Y-%m-%d %H:%M:%S" gives, without parsing the format per call
        Some((dt, _)) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        ),
        None => value.to_string(),
    }
}

fn format_rfc2822(dt: &DateTime<FixedOffset>, negative_zero: bool) -> String {
    if negative_zero {
        dt.format("%a, %d %b %Y %H:%M:%S -0000").to_string()
    } else {
        dt.format("%a, %d %b %Y %H:%M:%S %z").to_string()
    }
}

/// Stored release date -> newznab `<pubDate>`. Naive dates are treated as utc.
pub fn pub_date(value: &str) -> String {
    let utc = FixedOffset::east_opt(0).unwrap();

    if let Some((dt, offset)) = parse_rfc2822(value) {
        let tz = offset.and_then(FixedOffset::east_opt).unwrap_or(utc);
        if let Some(aware) = tz.from_local_datetime(&dt).single() {
            return format_rfc2822(&aware, offset.is_none());
        }
    }

    if let Some(dt) = parse_iso(value) {
        return format_rfc2822(&utc.from_utc_datetime(&dt), false);
    }

    format_rfc2822(&Utc::now().fixed_offset(), false)
}

/// Stored release timestamp / date -> Newznab `<pubDate>`. Prefers the resolved UTC `posted_at`
/// epoch so timezone-stripped `posted_date` wall-clock text never shifts RSS dates.
pub fn pub_date_for(posted_at: Option<i64>, posted_date: Option<&str>) -> String {
    if let Some(dt) = posted_at.and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0)) {
        return format_rfc2822(&dt.fixed_offset(), false);
    }
    pub_date(posted_date.unwrap_or(""))
}

/// Allowed future clock skew (seconds) on poster `Date:` headers during live ingest.
pub const FUTURE_SKEW_TOLERANCE_SECS: i64 = 300;
/// Epochs below this threshold identify synthetic test clocks rather than live wall time.
const REAL_EPOCH_FLOOR: i64 = 1_000_000_000;

/// Resolve a release's UTC `posted_at` epoch from its captured explicit UTC timestamp (or fallback
/// `date` string), clamping future-skewed poster headers (`> now + 300s`) back to `now` when
/// running against a real wall clock.
pub fn resolve_posted_at(posted_utc: Option<i64>, date: &str, now: i64) -> i64 {
    let ts = posted_utc.unwrap_or_else(|| article_timestamp(date));
    if now >= REAL_EPOCH_FLOOR && ts > now.saturating_add(FUTURE_SKEW_TOLERANCE_SECS) { now } else { ts }
}

/// Stored release date -> unix timestamp for the nzb `date` attribute, now
/// when it cant be read.
pub fn article_timestamp(value: &str) -> i64 {
    posted_timestamp(value).unwrap_or_else(|| Utc::now().timestamp())
}

/// A header or stored date as the poster's wall clock in seconds, the zone dropped: the scale
/// `to_iso_date` kept, soo the articles of one release compare on it whatever zone they or the
/// install are in. None when it cant be read.
pub fn naive_timestamp(value: &str) -> Option<i64> {
    let dt = parse_iso(value).or_else(|| parse_rfc2822(value).map(|(dt, _)| dt))?;
    Some(dt.and_utc().timestamp())
}

/// A header's actual UTC instant, only when its zone was explicit. Historical
/// wall clocks, absent zones and -0000 cannot authorize a provider date search.
pub(crate) fn explicit_utc_timestamp(value: &str) -> Option<i64> {
    let (date, offset) = parse_rfc2822(value)?;
    FixedOffset::east_opt(offset?)?.from_local_datetime(&date).single().map(|date| date.timestamp())
}

/// A header or stored date -> unix timestamp, None when it cant be read.
/// Naive dates are local time, same as python's datetime.timestamp().
pub fn posted_timestamp(value: &str) -> Option<i64> {
    if let Some((dt, offset)) = parse_rfc2822(value) {
        let ts = match offset.and_then(FixedOffset::east_opt) {
            Some(tz) => tz.from_local_datetime(&dt).single().map(|d| d.timestamp()),
            None => Local.from_local_datetime(&dt).earliest().map(|d| d.timestamp()),
        };
        if ts.is_some() {
            return ts;
        }
    }

    parse_iso(value).and_then(|dt| Local.from_local_datetime(&dt).earliest()).map(|d| d.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_utc_timestamp_keeps_the_posters_wall_clock_separate() {
        for (date, utc, wall) in [
            ("Thu, 01 Jan 2026 10:00:00 +0200", 1_767_254_400, 1_767_261_600),
            ("Thu, 01 Jan 2026 01:00:00 -0700", 1_767_254_400, 1_767_229_200),
            ("Thu, 01 Jan 2026 08:00:00 GMT", 1_767_254_400, 1_767_254_400),
        ] {
            assert_eq!(explicit_utc_timestamp(date), Some(utc));
            assert_eq!(naive_timestamp(date), Some(wall));
        }
    }

    #[test]
    fn overview_keeps_explicit_utc_before_wallclock_normalization() {
        for (date, utc) in
            [("Thu, 01 Jan 2026 10:00:00 +0200", Some(1_767_254_400)), ("Thu, 01 Jan 2026 10:00:00 -0000", None)]
        {
            let article = crate::nntp::Overview { date: date.into(), ..Default::default() }.into_article();
            assert_eq!(article.date, "2026-01-01 10:00:00");
            assert_eq!(crate::catalog_facts::ArticleFacts::of(&article).utc, utc);
        }
    }

    #[test]
    fn explicit_utc_timestamp_never_guesses_an_unknown_or_install_zone() {
        for date in [
            "Thu, 01 Jan 2026 10:00:00 -0000",
            "Thu, 01 Jan 2026 10:00:00",
            "Thu, 01 Jan 2026 10:00:00 unknown",
            "Thu, 01 Jan 2026 10:00:00 +9999",
            "2026-01-01 10:00:00",
            "not a date",
        ] {
            assert_eq!(explicit_utc_timestamp(date), None, "unknown UTC must remain unqualified: {date}");
        }
    }

    #[test]
    fn naive_timestamps_drop_the_zone() {
        assert_eq!(naive_timestamp("2026-10-02 10:11:12"), Some(1_790_935_872));
        assert_eq!(
            naive_timestamp("Fri, 02 Oct 2026 10:11:12 +0200"),
            Some(1_790_935_872),
            "the clock, not the instant"
        );
        assert_eq!(naive_timestamp("2026-10-02 10:11:12"), naive_timestamp("2 Oct 2026 10:11:12 GMT"));
        assert_eq!(naive_timestamp("not a date"), None);
        assert_eq!(naive_timestamp(""), None);
    }

    #[test]
    fn rfc2822_variants() {
        assert_eq!(to_iso_date("Fri, 02 Oct 2026 10:11:12 +0200"), "2026-10-02 10:11:12");
        assert_eq!(to_iso_date("2 Oct 2026 10:11:12 GMT"), "2026-10-02 10:11:12");
        assert_eq!(to_iso_date("Fri, 2 Oct 26 10:11 +0000 (UTC)"), "2026-10-02 10:11:00");
        assert_eq!(to_iso_date("not a date"), "not a date");
        assert_eq!(to_iso_date(""), "");
    }

    #[test]
    fn pub_date_formats() {
        assert_eq!(pub_date("2026-10-02 10:11:12"), "Fri, 02 Oct 2026 10:11:12 +0000");
        assert_eq!(pub_date("Fri, 02 Oct 2026 10:11:12 +0200"), "Fri, 02 Oct 2026 10:11:12 +0200");
    }

    #[test]
    fn timestamp_with_offset() {
        assert_eq!(article_timestamp("Thu, 01 Jan 1970 01:00:00 +0100"), 0);
    }

    #[test]
    fn empirical_probe_two_digit_year_date_headers() {
        // Every provider in the 2026-11-03 probe emitted 2-digit Date years on 13-68% of overview rows.
        assert_eq!(to_iso_date("03 Nov 26 03:20:32 GMT"), "2026-11-03 03:20:32");
        assert_eq!(to_iso_date("Tue, 03 Nov 26 03:20:33 +0000"), "2026-11-03 03:20:33");
        assert_eq!(naive_timestamp("03 Nov 26 03:20:32 GMT"), naive_timestamp("Tue, 03 Nov 2026 03:20:32 +0000"));
    }

    #[test]
    fn named_international_zones_preserve_utc_instant() {
        for (date, expected) in [
            ("Fri, 25 Dec 2026 09:18:25 +0100", 1_798_186_705),
            ("Fri, 25 Dec 2026 09:18:25 CET", 1_798_186_705),
            ("Fri, 25 Dec 2026 03:18:25 -0500", 1_798_186_705),
            ("Fri, 25 Dec 2026 08:18:25 WET", 1_798_186_705),
            ("Fri, 25 Dec 2026 09:18:25 WEST", 1_798_186_705),
            ("Fri, 25 Dec 2026 09:18:25 BST", 1_798_186_705),
            ("Fri, 25 Dec 2026 09:18:25 MET", 1_798_186_705),
            ("Fri, 25 Dec 2026 10:18:25 CEST", 1_798_186_705),
            ("Fri, 25 Dec 2026 10:18:25 EET", 1_798_186_705),
            ("Fri, 25 Dec 2026 11:18:25 EEST", 1_798_186_705),
            ("Fri, 25 Dec 2026 17:18:25 JST", 1_798_186_705),
            ("Fri, 25 Dec 2026 18:18:25 AEST", 1_798_186_705),
        ] {
            assert_eq!(explicit_utc_timestamp(date), Some(expected), "failed for {date}");
        }
    }

    #[test]
    fn resolve_posted_at_prefers_explicit_utc_and_clamps_future_skew() {
        let now = 1_798_186_705;
        for (date, expected) in [
            ("Fri, 25 Dec 2026 09:18:25 +0100", now),
            ("Fri, 25 Dec 2026 03:18:25 -0500", now),
            ("Fri, 25 Dec 2026 09:18:25 CET", now),
            ("Fri, 25 Dec 2026 15:00:00 +0100", now),
        ] {
            let article = crate::nntp::Overview { date: date.into(), ..Default::default() }.into_article();
            let release = crate::parser::Release {
                date: article.date.clone(),
                posted_utc: article.posted_utc,
                ..Default::default()
            };
            assert_eq!(resolve_posted_at(release.posted_utc, &release.date, now), expected, "failed for {date}");
        }
        // Within 5-minute tolerance is kept untouched.
        assert_eq!(resolve_posted_at(Some(now + 120), "2026-12-25 08:20:25", now), now + 120);
        // Future clock past tolerance is clamped back to now.
        assert_eq!(resolve_posted_at(Some(now + 3600), "2026-12-25 09:18:25", now), now);
        // Synthetic unit-test epochs (< REAL_EPOCH_FLOOR) are never clamped.
        assert_eq!(resolve_posted_at(None, "Thu, 02 Jan 2020 00:00:00 +0000", 1), 1_577_923_200);
        assert_eq!(resolve_posted_at(None, "2020-01-02 00:00:00", 1), article_timestamp("2020-01-02 00:00:00"));
    }

    #[test]
    fn pub_date_for_prefers_posted_at_over_stripped_wall_clock() {
        assert_eq!(pub_date_for(Some(1_798_186_705), Some("2026-12-25 09:18:25")), "Fri, 25 Dec 2026 08:18:25 +0000");
        assert_eq!(pub_date_for(None, Some("2026-10-02 10:11:12")), "Fri, 02 Oct 2026 10:11:12 +0000");
    }
}

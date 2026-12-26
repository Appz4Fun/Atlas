//! Shared release naming rules. Acquisition policy belongs to callers.
pub mod clean;
pub mod judge;
pub mod obfuscation;

use regex::Regex;
use std::sync::LazyLock;

/// A poster marker after the group can hide a complete title before a random filename.
/// Require the exact counted yEnc form and reject conflicting evidence.
pub fn requested_title(subject: &str) -> Option<&str> {
    if !subject.contains("-AsRequested [") {
        return None;
    }
    static POST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^([\w.()+-]+-[a-zA-Z0-9]+)-AsRequested \[([0-9]+)/([0-9]+)\] "([^"]+)" yEnc (?:[0-9]+ )?\(([0-9]+)/([0-9]+)\)$"#,
        )
        .unwrap()
    });
    let m = POST.captures(subject)?;
    let title = m.get(1)?.as_str();
    for i in [2, 5] {
        if !(1..=m[i + 1].parse::<u32>().ok()?).contains(&m[i].parse().ok()?) {
            return None;
        }
    }
    if judge::judge(title) != judge::Grade::Scene {
        return None;
    }
    let file = &m[4];
    if !file.starts_with(&format!("{title}-AsRequested."))
        && let Some(stem) = clean::clean_candidate(file)
        && judge::judge(&stem) >= judge::Grade::Good
        && stem != title
    {
        return None;
    }
    Some(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_post_only() {
        let title = "Example.Movie.2025.1080p.BluRay.REMUX-FraMeSToR";
        let s = format!(r#"{title}-AsRequested [1/15] "CNvg.mkv" yEnc (1/17976)"#);
        assert_eq!(requested_title(&s), Some(title));
        assert_eq!(requested_title(&s.replace("CNvg", "Other.Movie.2024.720p.WEB-DL-X")), None);
        assert_eq!(requested_title(&s.replace("AsRequested", "Other")), None);
        assert_eq!(requested_title(&s.replace("1/15", "16/15")), None);
    }
}

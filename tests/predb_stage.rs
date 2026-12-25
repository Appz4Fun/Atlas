//! The match step, through the stage.

mod common;

use atlas::postprocess::step::ReleaseInfo;
use atlas::predb::keys::md5_hex;
use atlas::predb::step::worth_looking_up;

const T: &str = "Alpha.Beta.Gamma.2024.1080p.WEB-DL.H.264-TESTGRP";

#[test]
fn worth_looking_up_table() {
    let of = |name: &str, parts: i64| ReleaseInfo { name: name.into(), parts, ..Default::default() };
    let hash = md5_hex(T);
    for r in [
        ReleaseInfo { name_source: Some(100), ..of(T, 5) },
        of("DSC_0001.jpg", 1),
        of("DSC_0001.jpg", 7),
        of("Xk3Mz9PqL", 1),
    ] {
        assert!(!worth_looking_up(&r), "{r:?}");
    }
    for r in [of("Xk3Mz9PqL", 9), of(&hash, 1), of(T, 1)] {
        assert!(worth_looking_up(&r), "{r:?}");
    }
}

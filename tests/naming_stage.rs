//! Naming through the stage: what a run writes, and who it leaves alone.

mod common;

use atlas::postprocess::step::Step;

#[test]
fn an_nfo_never_beats_a_better_source() {
    use atlas::naming::steps::NfoName;
    use atlas::postprocess::step::ReleaseInfo;
    let r = ReleaseInfo {
        name: "x".into(),
        display_name: Some("Some Book Title".into()),
        name_source: Some(20),
        ..Default::default()
    };
    assert!(!NfoName.applies(&r));
    assert_eq!(NfoName.skip_reason(&r), Some("its name came from something surer than an NFO"));
    let good = ReleaseInfo { name: "Real.Movie.2024.1080p.WEB-DL.x264-GRP".into(), ..Default::default() };
    assert!(!NfoName.applies(&good));
    assert_eq!(NfoName.skip_reason(&good), Some("its name is already good: an NFO can't better it"));
    let weak = ReleaseInfo { name: "x".into(), ..Default::default() };
    assert!(NfoName.applies(&weak));
    assert_eq!(NfoName.skip_reason(&weak), None);
}

//! Archive inspection through the stage, on the mock server. Every body count is exact.

mod common;

use std::time::{Duration, Instant};

use atlas::archive::steps::next_probe_slot;

#[test]
fn probe_slots_are_spaced() {
    let now = Instant::now();
    let gap = Duration::from_secs(1);
    let mut next = None;
    assert_eq!(next_probe_slot(&mut next, now, gap), now);
    assert_eq!(next, Some(now + gap));
    assert_eq!(next_probe_slot(&mut next, now, gap), now + gap);
    let later = now + Duration::from_secs(60);
    assert_eq!(next_probe_slot(&mut next, later, gap), later);
}

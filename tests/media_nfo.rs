//! A movie's IMDb id from its NFO, within the body budget.

mod common;

use atlas::config::MediaConfig;
use atlas::media::query;
use atlas::media::steps::{NFO_READ, imdb_in_nfo};

#[test]
fn regex_table() {
    assert_eq!(imdb_in_nfo(b"www.imdb.com/title/tt0133093/"), Some(133093));
    assert_eq!(imdb_in_nfo(b"IMDB: tt12345678 ok"), Some(12345678));
    assert_eq!(imdb_in_nfo(b"attt1234567"), None);
    assert_eq!(imdb_in_nfo(b"tt123456"), None);
}

#[test]
fn the_cap_is_64_kib() {
    assert_eq!(NFO_READ, 65_536);
}

#[test]
fn caps_offers_imdbid_with_a_budget() {
    let mut cfg = MediaConfig::default();
    cfg.tvmaze.enabled = false;
    let on = query::id_params(&cfg, true);
    assert!(on.movie.imdb);
    assert!(!on.tv.imdb);
}

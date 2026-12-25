# Integration tests waiting for a PostgreSQL port

These 69 test files (398 tests) called SQLite functions that the move to PostgreSQL removed (`7bcd6ae`,
`5668da6` and others). They stopped compiling then, and one test file that doesn't compile stops `cargo test` and `cargo clippy` for
the whole crate, so CI couldn't run anything. They were removed to get CI working again.

Removing a file here doesn't retire what it checked. Some of these behaviors have PostgreSQL tests already and some
don't. They haven't been compared yet. To port one, start from its last version:

```sh
git show 4e14e660cf37:tests/NAME.rs
```

Delete a row once its checks have PostgreSQL tests, or once its behavior is gone on purpose. The shared SQLite harness
was `tests/common/stage.rs`. For tests that were retired on purpose, see
[RETIRED_MAINTENANCE_TESTS.md](RETIRED_MAINTENANCE_TESTS.md).

| Test file | Tests | What it covered |
|---|---|---|
| `archive_bg` | 1 | With a body budget, the background indexer's stage names a release. |
| `archive_bg_default` | 1 | No new config keys |
| `archive_inline` | 1 | Name lookups in the save path, and turning them off. |
| `archive_stage` | 66 | Archive inspection through the stage, on the mock server. |
| `background_prefix` | 7 | Reading an article's start, and hanging up on the rest. |
| `bench_harness` | 1 | End to end throughput harness, not part of the normal test run |
| `category_api` | 1 | The `cat` parameter, end to end. |
| `category_stage` | 13 | The category step, through the stage. |
| `chunk_claims` | 1 | Idle workers only take day chunks of groups the indexer still tracks |
| `common_words` | 1 | Searching for a word that matches a lot |
| `crc_donors` | 1 | A posting holding a file of the same size and whole-file CRC32 lends articles, over a real database. |
| `date_search` | 30 | Finding the article posted at a given time by binary search over one article XOVERs, with gaps in the numbering and slightly out of order dates. |
| `duplicates` | 1 | Other copies across shards, over a real database. |
| `e2e` | 1 | Index a fake usenet server end to end |
| `field_search` | 1 | Searching on group, poster, email, size and release group, with and without the indexes. |
| `file_twins` | 1 | A file twin in another shard, over a real database. |
| `grouping_start` | 1 | Where collections start in a shard |
| `keys_stage` | 1 | The keys step, through the stage |
| `media_api` | 1 | ID searches, end to end. |
| `media_bg` | 1 | With providers on, every compaction still rewrites every shard |
| `media_details` | 1 | What the release page shows about a title, from fake TMDB and OMDb servers. |
| `media_nfo` | 15 | A movie's IMDb id from its NFO, within the body budget. |
| `media_no_keys` | 1 | A whole indexer with no provider set |
| `media_query` | 5 | ID searches |
| `media_resolve` | 21 | A title's IDs |
| `media_stage` | 45 | TV and movie IDs, through the stage. |
| `metrics` | 9 | `/metrics` |
| `names_stop` | 2 | A pass stopped while its name lookups wait on a slow body |
| `naming_effects` | 1 | What a rename reaches |
| `naming_stage` | 20 | Naming through the stage |
| `newznab_size_attr` | 1 | Every Newznab item carries `<newznab:attr name="size">` |
| `newznab_total` | 1 | Newznab's `total` is how many match in all, the same on every page |
| `parallel_groups` | 1 | The background indexer running many groups at once on every usenet server |
| `partial_pass` | 1 | A backfill pass with a slice that fails part way |
| `password_carry` | 1 | A password found on one posting, shown on the postings that hold the same bytes, over a real database. |
| `pp_bodies` | 20 | The net lane |
| `pp_stage` | 22 | The database lane and the walks, on a stage with steps these tests write. |
| `predb_bg` | 1 | The feeds and the late path inside the indexer, with compactions going on. |
| `predb_bg_default` | 1 | No `predb` key |
| `predb_late` | 14 | Titles that arrive after their release, through indexes only. |
| `predb_poll` | 30 | Polling, on a `Fetch` that opens no socket. |
| `predb_service` | 4 | The service's threads, on a `Fetch` that opens no socket. |
| `predb_stage` | 15 | The match step, through the stage. |
| `probe_bg` | 1 | The probe step in the background indexer, against a fake server |
| `probe_body_crc` | 1 | The one-off HEAD for probes from before the probe kept the server's body CRC, in the background indexer. |
| `probe_moviehash` | 1 | The probe on a stored RAR set holding a Matroska file whose header runs past the first article |
| `probe_mp4_tail` | 1 | The probe on an MP4 posted whole with its `moov` after its `mdat` |
| `repair` | 1 | A post whose one indexing server's listing left parts out gets them from another server's listing. |
| `save_memory` | 1 | Nothing on the fetch, parse and save path keeps anything per header |
| `set_tie` | 1 | A set's recovery volumes in other shards, tied to their upload at read time, over a real database. |
| `split_backfill` | 1 | A big group's backfill split across two servers that number the same posts differently |
| `split_bogus_days` | 1 | A split group on two servers that reaches back 200 days before either keeps anything, as one made from forged Date headers in a carrier's first windows would |
| `split_forged_2000` | 1 | A split group on two servers, one with its first 300 articles dated in 2000 (forged) |
| `split_forged_daily` | 1 | A split group on two servers, one with an article dated in every day of the six years before its real ones (forged) |
| `split_forged_early` | 1 | A split group on two servers, the one that keeps only the last 10 of 30 days with a forged Date on its first article (days before anything the other keeps) |
| `split_forged_late` | 1 | A split group on two servers, the one that keeps all 30 days with a forged Date on its first article (days later than the truth) |
| `split_forged_sweep` | 1 | A split group on two servers, the one that keeps only the last 20 days with forged Dates from the first of the 30 in each of its first windows |
| `split_homes` | 1 | A split group with a third indexing server that doesnt carry it |
| `split_retention` | 1 | A split group on two servers, one of which only keeps the last 10 of its 30 days |
| `split_shallow_home_sweep` | 1 | A split group on two servers, its home the one that keeps only the last 20 days with forged Dates from the first of the 30 in each of its first windows |
| `split_sweep_own_chunks` | 1 | Two split groups |
| `stand_in_pass` | 3 | A pass standing in for a group's own server while that one is in trouble (`PassSettings::fallback`) |
| `stills_mid_file` | 1 | Stills from the middle of a release |
| `time_cursors` | 5 | Time cursors (`[indexing] time_cursors`) |
| `unsaved_cap` | 3 | The cap on headers fetched but not saved yet, over every pass at once |
| `web_ai` | 1 | Ask AI over a real socket, against a stand-in for Gemini |
| `web_settings` | 1 | The settings pages over a real socket |
| `web_sort_speed` | 1 | Clicking a column heading on a category of many releases, half of them incomplete under one busy poster, which is what made a sort take minutes on a real database. |
| `web_ui` | 1 | The web ui over a real socket |

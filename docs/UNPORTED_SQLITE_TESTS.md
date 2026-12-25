# Integration tests waiting for a PostgreSQL port

These 370 tests in 69 files called SQLite functions, or the shared SQLite harness, that the move to PostgreSQL removed
(`7bcd6ae`, `5668da6` and others). They stopped compiling then, and one test file that doesn't compile stops
`cargo test` and `cargo clippy` for the whole crate, so CI couldn't run anything. They were removed to get CI working
again. Seven of the files still exist with the 28 tests that didn't need SQLite: `archive_stage`, `background_prefix`,
`date_search`, `media_nfo`, `metrics`, `naming_stage` and `predb_stage`. Their rows count only what is missing.

Removing a test here doesn't retire what it checked. Some of these behaviors have PostgreSQL tests already and some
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
| `archive_bg_default` | 1 | No new config keys: a release is named as it always was, and the stage stores nothing. |
| `archive_inline` | 1 | Name lookups in the save path, and turning them off. |
| `archive_stage` | 65 | Archive inspection through the stage, on the mock server. |
| `background_prefix` | 1 | Reading an article's start, and hanging up on the rest. |
| `bench_harness` | 1 | End to end throughput harness, not part of the normal test run: real captured headers (`examples/capture_xover`) served by mock servers with provider like latency, indexed by many backfill passes at once the way the background indexer runs them. |
| `category_api` | 1 | The `cat` parameter, end to end. |
| `category_stage` | 13 | The category step, through the stage. |
| `chunk_claims` | 1 | Idle workers only take day chunks of groups the indexer still tracks: chunks left behind by a group removed from config.json stay pending. |
| `common_words` | 1 | Searching for a word that matches a lot: newest first, without reading every match. |
| `crc_donors` | 1 | A posting holding a file of the same size and whole-file CRC32 lends articles, over a real database. |
| `date_search` | 19 | Finding the article posted at a given time by binary search over one article XOVERs, with gaps in the numbering and slightly out of order dates. |
| `duplicates` | 1 | Other copies across shards, over a real database. |
| `e2e` | 1 | Index a fake usenet server end to end: NNTP -> parser -> sqlite -> search/nzb/api. |
| `field_search` | 1 | Searching on group, poster, email, size and release group, with and without the indexes. |
| `file_twins` | 1 | A file twin in another shard, over a real database. |
| `grouping_start` | 1 | Where collections start in a shard: only an indexer of this build says so. |
| `keys_stage` | 1 | The keys step, through the stage: a probed release gets its `release_keys` row, and releases posted from one account find each other. |
| `media_api` | 1 | ID searches, end to end. |
| `media_bg` | 1 | With providers on, every compaction still rewrites every shard: nothing here outlives the stop. |
| `media_details` | 1 | What the release page shows about a title, from fake TMDB and OMDb servers. |
| `media_nfo` | 12 | A movie's IMDb id from its NFO, within the body budget. |
| `media_no_keys` | 1 | A whole indexer with no provider set: no request, no cache file, and everything else works. |
| `media_query` | 5 | ID searches: the caps on what a query reads, and the indexes it reads them from. |
| `media_resolve` | 21 | A title's IDs: asked once, and what each answer leaves in the cache. |
| `media_stage` | 45 | TV and movie IDs, through the stage. |
| `metrics` | 4 | `/metrics`: what a scrape gets, from the NNTP pool, the catalog walk and the listener. |
| `names_stop` | 2 | A pass stopped while its name lookups wait on a slow body: its cursor doesn't move past them, so the next pass fetches the slice again and the release still gets its name. |
| `naming_effects` | 1 | What a rename reaches: search, listings, the API, and the obfuscated menu. |
| `naming_stage` | 19 | Naming through the stage: what a run writes, and who it leaves alone. |
| `newznab_size_attr` | 1 | Every Newznab item carries `<newznab:attr name="size">`: Sonarr and Radarr read the size from it first. |
| `newznab_total` | 1 | Newznab's `total` is how many match in all, the same on every page: Sonarr and Radarr page by it. |
| `parallel_groups` | 1 | The background indexer running many groups at once on every usenet server: all indexing servers take part whatever their priority, each server stays within its connections, a server with `index: false` is left alone, groups stick to one server, and stopping is clean. |
| `partial_pass` | 1 | A backfill pass with a slice that fails part way: the slices that made it are saved anyway, the cursor moves past the run of them under it, and the next pass picks up at the failed slice instead of fetching the whole batch again. |
| `password_carry` | 1 | A password found on one posting, shown on the postings that hold the same bytes, over a real database. |
| `pp_bodies` | 20 | The net lane: bodies within a budget, and an outage costs no attempts. |
| `pp_stage` | 22 | The database lane and the walks, on a stage with steps these tests write. |
| `predb_bg` | 1 | The feeds and the late path inside the indexer, with compactions going on. |
| `predb_bg_default` | 1 | No `predb` key: no file, no thread, no stats. |
| `predb_late` | 14 | Titles that arrive after their release, through indexes only. |
| `predb_poll` | 30 | Polling, on a `Fetch` that opens no socket. |
| `predb_service` | 4 | The service's threads, on a `Fetch` that opens no socket. |
| `predb_stage` | 14 | The match step, through the stage. |
| `probe_bg` | 1 | The probe step in the background indexer, against a fake server: yEnc lines, headers, tracks and NFO. |
| `probe_body_crc` | 1 | The one-off HEAD for probes from before the probe kept the server's body CRC, in the background indexer. |
| `probe_moviehash` | 1 | The probe on a stored RAR set holding a Matroska file whose header runs past the first article: it reads on until the header is whole, finds the chapters, takes the OpenSubtitles hash from the first and last volumes, and the next step asks a fake OpenSubtitles what that hash is. |
| `probe_mp4_tail` | 1 | The probe on an MP4 posted whole with its `moov` after its `mdat`: the front holds no tracks, so it reads the parts from where the `mdat` ends and finds them there. |
| `repair` | 1 | A post whose one indexing server's listing left parts out gets them from another server's listing. |
| `save_memory` | 1 | Nothing on the fetch, parse and save path keeps anything per header: the heap after indexing more and more headers stays where it was. |
| `set_tie` | 1 | A set's recovery volumes in other shards, tied to their upload at read time, over a real database. |
| `split_backfill` | 1 | A big group's backfill split across two servers that number the same posts differently: both servers index day chunks, every post is saved exactly once, and every chunk ends done. |
| `split_bogus_days` | 1 | A split group on two servers that reaches back 200 days before either keeps anything, as one made from forged Date headers in a carrier's first windows would: once every carrier said it doesn't keep those days they are dropped, so the split completes (its sweeps run) and every post is indexed, instead of the days waiting for a server forever. |
| `split_forged_2000` | 1 | A split group on two servers, one with its first 300 articles dated in 2000 (forged): the split reaches back thousands of days no article is dated in. |
| `split_forged_daily` | 1 | A split group on two servers, one with an article dated in every day of the six years before its real ones (forged): each of those thousands of days looks corroborated by its one article. |
| `split_forged_early` | 1 | A split group on two servers, the one that keeps only the last 10 of 30 days with a forged Date on its first article (days before anything the other keeps): it doesn't pass for going back furthest, finishes no day it doesn't keep, and every day of the other server is indexed. |
| `split_forged_late` | 1 | A split group on two servers, the one that keeps all 30 days with a forged Date on its first article (days later than the truth): it still counts as going back furthest, and every one of its days is indexed. |
| `split_forged_sweep` | 1 | A split group on two servers, the one that keeps only the last 20 days with forged Dates from the first of the 30 in each of its first windows: it looks as deep as the other and its day chunks miss what it doesn't keep (here: every chunk done before indexing starts, as such a server finishes them empty). |
| `split_homes` | 1 | A split group with a third indexing server that doesn't carry it: probing that server for the split and its idle worker trying day chunks must not move the group off its home (one set of cursors), and every chunk is done by the two servers that carry it. |
| `split_retention` | 1 | A split group on two servers, one of which only keeps the last 10 of its 30 days: the days older than that are all done by the other server, with every article, and the short server doesn't keep grabbing them. |
| `split_shallow_home_sweep` | 1 | A split group on two servers, its home the one that keeps only the last 20 days with forged Dates from the first of the 30 in each of its first windows: it looks as deep as the other and its day chunks miss what it doesn't keep (here: every chunk done before indexing starts, as such a server finishes them empty). |
| `split_sweep_own_chunks` | 1 | Two split groups: one whose day chunks are all done (the forged shallow server of split_forged_sweep finished them empty) and another whose chunk is still running on a server not indexing here. |
| `stand_in_pass` | 3 | A pass standing in for a group's own server while that one is in trouble (`PassSettings::fallback`): it reads only from the server it was given, so the group's home stays put, and the first one starts at the newest article. |
| `stills_mid_file` | 1 | Stills from the middle of a release: an HEVC Matroska file posted as itself, and the same file in a stored RAR set, each get a keyframe at a quarter, half and three quarters, read from articles there and decoded by our own decoder into JPEGs. |
| `time_cursors` | 5 | Time cursors (`[indexing] time_cursors`): a group read from a server that hasn't been reading it (a failover, a change of rank, a restart) starts there about an hour before the time it's read through on any server, found by date, instead of at the newest article; and a server whose own cursor fell behind while another read the group moves up to that time instead of reading it all again. |
| `unsaved_cap` | 3 | The cap on headers fetched but not saved yet, over every pass at once: many passes on few connections with a budget of two slices all finish, every article is saved exactly once, the budget is never overrun and nothing of it is left held afterwards. |
| `web_ai` | 1 | Ask AI over a real socket, against a stand-in for Gemini: the key is saved, never shown, and a question becomes the search page's own fields. |
| `web_settings` | 1 | The settings pages over a real socket: sign in, change servers, indexing and the api address, and read what landed in config.toml. |
| `web_sort_speed` | 1 | Clicking a column heading on a category of many releases, half of them incomplete under one busy poster, which is what made a sort take minutes on a real database. |
| `web_ui` | 1 | The web ui over a real socket: sign in, search, filter, download. |

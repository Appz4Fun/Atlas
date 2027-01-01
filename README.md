<div align="center">

# Atlas — Rust Edition

A high-performance, self-hosted Usenet indexer, Web UI, and Newznab server written in Rust

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://appz4fun.github.io/assets/cards/atlas-dark.svg">
  <img src="https://appz4fun.github.io/assets/cards/atlas-light.svg" width="49%" alt="Atlas">
</picture>

[![Rust 1.100.0](https://img.shields.io/badge/Rust-1.100.0-566810?logo=rust&logoColor=white)](https://www.rust-lang.org)
![Edition 2024](https://img.shields.io/badge/edition-2024-566810?logo=rust&logoColor=white)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-566810)](https://www.gnu.org/licenses/gpl-3.0.txt)

[![Support xbmc4lyfe on Patreon](https://img.shields.io/badge/Patreon-Donate%20to%20xbmc4lyfe-566810?style=for-the-badge&logo=patreon&logoColor=white)](https://www.patreon.com/cw/xbmc4lyfe)

[Installation](#installation) · [Configuration](#configure-atlas-configtoml) · [Web UI](#web-ui) · [Newznab API](#newznab-api) · [Metrics](#metrics) · [Development](#development)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/search-dark.png">
  <img src="docs/images/search.png" alt="Atlas search and category filters with the build footer">
</picture>

[Light screenshot](docs/images/search.png) · [Dark screenshot](docs/images/search-dark.png)

</div>

## Features

Atlas reads headers from Usenet providers, groups posts into releases and stores the catalogue in PostgreSQL. Search by title, category or media ID, then download an NZB for your newsreader.

- Set up providers for live indexing, historical backfill or both.
- Inspect file lists, archive contents and media details before downloading.
- Connect Prowlarr, NZBHydra2, Sonarr or Radarr through the Newznab API.
- Track indexing and provider activity in **Stats** or export metrics to Prometheus.

## Support Development

> [!TIP]
> **Donate to my Patreon to help with AI token costs and get prioritized features and personal support:**<br>
> 👉 **[https://www.patreon.com/cw/xbmc4lyfe](https://www.patreon.com/cw/xbmc4lyfe)**<br>
> [![Support xbmc4lyfe on Patreon](https://img.shields.io/badge/Patreon-Support%20Development%20%26%20AI%20Token%20Costs-566810?style=flat-square&logo=patreon&logoColor=white)](https://www.patreon.com/cw/xbmc4lyfe)

---

## Installation

For a source build, install [Rust](https://rustup.rs) with the pinned 1.100.0 toolchain and arrange read access to the Git dependencies listed in [Cargo.toml](Cargo.toml). Atlas uses the `xover-engine` feature of [nntp-rs](https://github.com/Appz4Fun/nntp-rs) for overview storage and replay alongside yEnc decoding. You need PostgreSQL for the catalogue and an NNTP account for indexing.

```bash
git clone https://github.com/Appz4Fun/Atlas
cd Atlas
cargo build --release --locked
export ATLAS_HOME="$HOME/.atlas"
mkdir -p "$ATLAS_HOME"
cp -n config.example.toml "$ATLAS_HOME/config.toml"
```

### External dependency: `filmcraft-ac3`

AC-3 and E-AC-3 audio prints use [`filmcraft-ac3`](https://crates.io/crates/filmcraft-ac3), a pure-Rust decoder (MIT or Apache-2.0) from outside the project. It is on by default through the `ac3` Cargo feature. To build without it, run `just build-no-ac3` or `cargo build --release --no-default-features`; AC-3 and E-AC-3 tracks then get no audio print.

rustup installs the pinned toolchain the first time you build, and the `just` recipes always use it, even when another Rust installation, such as Homebrew's, comes first on your `PATH`.

## Configure Atlas (`config.toml`)

Edit the private copy of [config.example.toml](config.example.toml). Set `url` and `schema` under `[storage]`, choose an `api_key` and enter your provider settings. Keep the file private. Use the same `ATLAS_HOME` for the web service and indexer.

Run `./target/release/atlas` for the web service. Open the configured address in your browser. Run `./target/release/atlas --bg-indexer` in a separate process for indexing. See [startup requirements and commands](docs/POSTGRES_FRONTDOORS.md).

### Top-level keys

| Key | Default | Meaning |
|---|---|---|
| `usenet_servers` | | List of servers. See [Server fields](#server-fields-usenet_servers). |
| `named_yenc_groups` | `[]` | Exact groups for bare hexadecimal subjects in remux mode. |
| `opaque_yenc_groups` | `[]` | Exact group names for [rotating multipart subjects](#rotating-multipart-subjects). |
| `remux_tiers_only` | `false` | [Index tier 1 and 2 remuxes](#tier-1-and-2-remuxes) and limit local storage age. |
| `groups` | `[]` | Newsgroups to index. |
| `index_mode` | `dynamic` | `dynamic` alternates backfill and live passes, `backfill` indexes older posts only, and `live` indexes new posts only. |
| `batch_size` | `500000` | Article numbers per indexing pass over a group. The cursor moves only after a whole pass finishes. |
| `request_size` | `10000` | Article numbers per header request, which is one connection's slice of a pass. Providers spend most of a request's time on their side, so on old articles 10,000 per request is 3–6 times faster per connection than 1,000. |
| `parallel_groups` | 1 per 5 connections | Total groups indexed at the same time, shared between servers by their `connections`. Every server gets at least one. |
| `api_host` | `127.0.0.1` | Address the Newznab API listens on. Use `0.0.0.0` to reach it from other machines. |
| `api_port` | `9090` | Newznab API port. |
| `api_key` | generated | Newznab API key. Atlas creates it on first start and stores it here. |
| `split_min_backlog` | `10000000` | Article numbers of backfill left before a group's backfill is split into day chunks that every server carrying the group can take. |
| `postprocess` | see below | The stage releases go through after saving. See [Post-processing keys](#post-processing-keys). |
| `archive` | see below | Reading archives, PAR2 sets, and NFOs inside releases. |
| `naming` | see below | Giving releases with junk names better ones. |
| `predb` | see below | A catalogue of scene and P2P titles, off by default. |
| `spots` | see below | Spotnet spots of movies and TV, saved as releases tagged "spot". |
| `category` | see below | How releases get a category. See [Categories](#categories). |
| `media` | see below | TV and movie IDs, with every provider off. See [TV and movie IDs](#tv-and-movie-ids). |
| `metrics` | see below | Prometheus metrics, off by default. See [Metrics](#metrics). |
| `max_unsaved_headers` | `500000` | Headers the indexer fetches ahead of saving them, over all groups at once. This bounds its memory: 500,000 headers take about 0.3 GB. A header request waits for room before it goes out, and its room comes back once its slice is saved. One group holds room for at most 8 requests at a time, so a single group can't take the whole budget. Raise it if the Bottleneck page shows it full while the database writers and connections have time to spare. Set below `request_size`, header requests are cut down to it, which makes them small and slow. |

Atlas keeps any other keys you add to the file when it saves it.

### Rotating multipart subjects

For uploads that change the quoted token and poster on each segment, set
`opaque_yenc_groups = ["alt.binaries.example"]` at the top of the configuration
and restart the indexer. This affects future ingestion only. Each matching
multipart subject requires a BODY read (up to 4 MiB per article), outside the
post-processing budget. This can cost as much traffic as downloading the files
and slow indexing. Transient read failures stop the slice for retry.

Atlas matches the group, opaque yEnc filename, file size, segment count and byte
layout. It keeps files separate until post-processing verifies PAR2 membership.
Missing or unsupported headers use ordinary subject handling.

For bare 32-digit hexadecimal subjects without part counters, set
`named_yenc_groups = ["alt.binaries.example"]` with `remux_tiers_only = true`
and restart. This separate opt-in has the same BODY cost for every matching
subject, including unrelated posts. Atlas takes part numbers from validated
yEnc byte ranges and requires a stable qualifying MKV filename within one
group. It cannot join rotating filenames by size alone. Neither setting
adds groups or replays past articles.

### Tier 1 and 2 remuxes

The standalone `release-name` crate in `src/release-name` cleans filenames, detects obfuscation and recovers scene titles from counted `-AsRequested` posts. Atlas keeps the quoted payload filename and checks the recovered title against the same tier rules.

**Destructive testing mode.** Set the indexer environment variable `ATLAS_DISPOSABLE_REPLAY` to the exact PostgreSQL schema name only for a disposable catalogue. Every indexer relaunch clears published releases (including historical and assisted results) and its owned `replay-cache` directory. A web restart does not reset anything. Use `remux_tiers_only = true`, an enabled header store and a catalogue with `[article_store] enabled = false` and no local article binding. Published maps then live in PostgreSQL. The Docker image includes the Python SQLite helper. Native installations need Python 3 with SQLite and both `scripts/window_stage.py` and `scripts/overview_recover.py` in `/usr/local/lib/atlas/`.

Replay starts 30 days behind UTC. It reads the monitored groups in five-minute slices and advances a shared cursor only after the entire slice is processed. Busy groups can fetch two overview pages concurrently in article order. Quiet groups reuse the five boundary dates after checking the provider range. Six slices of NXV evidence fit in the rolling window. A failed group discards its partial capture and retries on the next indexing provider by date. The shared cursor waits for all groups. SQLite stages tier-matching MKV parts from quoted and unquoted subjects, including yEnc byte counts. For opaque subjects, each group attempt samples up to four articles of at least 256,000 bytes per slice. Each lookup drains a bounded body and retains only multipart control lines. Validated tier filenames can enter assembly. Anonymous layouts stay in a separate SQLite probes table and never prove identity or completeness. Probes and deduplication keys expire after 30 minutes of replay. Sampling can miss posts and cannot reconstruct large hidden files by itself. Only complete tier matches reach PostgreSQL. This test path replaces normal workers and does not resolve rotating filenames or import assisted maps. Unset the variable to resume the regular scheduler.

Set `remux_tiers_only = true` at the top of `config.toml`, before the first table. Restart the indexer and web/API processes with the same configuration. Atlas adds [82 newsgroups](src/remux_groups.txt) to your configured groups for as long as the option is on. It skips blocked groups and duplicates. The preset includes groups that frequently carry separate files of the same upload. It does not rewrite your group list.

In tier mode, `alt.binaries.misc`, `alt.binaries.boneless` and `alt.binaries.bloaf` get first access to existing media-priority slots so split uploads can arrive together. Ordinary group rotation keeps its reserved capacity.

The header linker scans up to 16,384 headers per transaction in all modes. It also stops at an estimated 1 MiB of retained data or 512 retained rows, whichever comes first. Slow writes reduce the retained row limit for subsequent pages of that block, down to 64. Each transaction saves its position so a restart can resume within a block. Headers that expire before staging still need a backfill.

For independent cross-group recovery, run `python3 scripts/par2_recover.py WINDOW SCHEMA OUTPUT` on a private, immutable provider capture. Use one provider per window. Under `WINDOW/<group>/` put raw tab-separated XOVER rows in `overview` and the corresponding dot-unstuffed CRLF BODY replies in files named by decimal article number, without status or terminator. Include both index and video articles. Keep this offline job separate from live indexing. It takes no NZB input and does not fetch missing articles.

The worker joins PAR2 Main, FileDesc and IFSC packets by set and file ID. It checks yEnc CRCs, slice MD5 and CRC32 including final padding, first 16 KiB and whole-file MD5. It skips missing or ambiguous slices. For split packets it follows consecutive yEnc part numbers and byte ranges with matching file sizes and compatible totals across groups. Only complete packets with valid MD5 are accepted. Split recovery stops the job above 128 MiB of retained prefixes, 512 continuation reads or 256 MiB of assembly work per prefix, or 8 GiB of continuation work per window. Limit each capture to 300,000 bodies of at most 4 MiB each. It stops on oversized packet inventories and skips slices exceeding 512 candidate reads or 256 MiB of assembly work. Run `python3 scripts/test_par2_recover.py` for synthetic mixed uploads.

Use an empty private output directory. Each digest-named file is a candidate map for the trusted inbox below, with a sixth header field `par2-v1`. Submit one at a time using the same atomic rename protocol. Atlas still enforces the tier, schema and first article's group at ingestion. It records `PAR2-recovered` separately from assisted maps. The marker declares the trusted worker's source. The indexer does not repeat the body checks. Never mix assisted maps into the capture or count a generated map as a successful download.

For historical posts with readable subjects, run `python3 scripts/overview_recover.py WINDOW/<group>/overview SCHEMA OUTPUT` with an empty private output directory. Capture a single provider and group as above. No bodies or reference NZBs are needed. The offline worker accepts quoted MKV filenames followed by `yEnc (part/total)`, requires a consistent prefix, poster and total, and checks for unique IDs and every part within three hours. Limit the window to 300,000 rows, 128 MiB total and 16 KiB per row. Use a fresh window for another posting of the same filename.

Submit only new qualifying candidates through the trusted inbox below. The `xover-v1` marker records `XOVER-recovered` provenance. Atlas checks tier eligibility at ingestion. Complete headers do not guarantee body availability or integrity. Recovery does not extend the rolling retention window.

When posters and subjects rotate on every segment, a trusted operator can supply an ordered segment map from an existing NZB. Tier mode checks the private `ATLAS_HOME/remux-maps/` directory every ten seconds. Use one writer, one indexer and an empty directory accessible only to the indexer account. Write a temporary file there and atomically rename it to `ready`. Never accept untrusted uploads. The checksum detects corruption and does not authenticate the source.

Use LF lines and tab-separated fields. Line one is the lowercase SHA-256 hex digest of all subsequent bytes. Line two contains the catalogue schema, ASCII MKV filename matching the tiers, enabled newsgroup, Unix posting time in seconds and segment count. Each subsequent row contains the consecutive part number starting at 1, byte count and unique bare message ID. Limits are 16 MiB per map, 150,000 segments and 16 MiB per segment.

The indexer resumes `active` after interruption. Remove the `saved` or `rejected` receipt before submitting another map. Both contain private message IDs. A save acknowledges native ingestion with poster `NZB-assisted`. Normal settlement and expiry still apply. This recovers the mapped video only and makes no provider availability guarantee.

In this mode, one in four database postprocessing turns first looks for newly due, complete obfuscated releases of at least 4 GiB without a display name. This gives PAR2, archive and NFO recovery a chance to run before local articles expire. If none are ready, Atlas uses the usual newest work. The oldest backlog still gets every fourth turn. Size only affects scheduling. The same tier checks apply before publication.

One in four network turns first looks for complete, unnamed obfuscated uploads in the 4 to under 15 GiB rank awaiting a first PAR2 or archive listing attempt. This lets smaller uploads progress while larger ones are queued. If none qualify, normal ranking applies. The newest and oldest turns stay unchanged.

Atlas skips named releases outside the selected tiers before saving. It still reads headers and keeps obfuscated candidates for name recovery. To keep the recovery queue manageable, tier mode skips isolated obfuscated alphanumeric `.bin` posts with 12–20 character stems and either a lone `(1/1)` or a large file counter repeated as the part counter. This heuristic can miss an upload that uses the same format. Search, browsing and NZB downloads require a matching name, including for existing releases. A name must have a 1080p, 2160p or 4K resolution marker, a REMUX or BDRemux marker, and a recognized release group suffix. Season and episode markers select the TV list. The [built-in lists](src/remux.rs) follow TRaSH Guides for [movies](https://github.com/TRaSH-Guides/Guides/tree/master/docs/json/radarr/cf) and [TV](https://github.com/TRaSH-Guides/Guides/tree/master/docs/json/sonarr/cf). This checks naming conventions only. Unmarked or misnamed releases can be missed.

Atlas reads multipart positions after optional yEnc byte counts. For posts with an empty quoted filename and a bracketed title followed by `[file/total]`, it uses the file number to distinguish files and preserves the original subject. These changes apply to newly indexed headers. They do not backfill older posts.

> [!WARNING]
> Local articles and headers default to **eight hours** in this mode, including when set to unlimited. Set `[article_store].retention_hours` to a positive value up to 48 to keep NZBs downloadable longer. Values above 48 are capped at 48. Headers remain capped at eight hours. Budget disk space for the longer article window before upgrading. Newznab searches skip releases without article inventory before pagination. Totals are lower bounds until the scan reaches the end. Segments span at most one hour and are reclaimed by the background sweeps, so actual disk use depends on traffic and sweep timing. Expired data cannot be recovered by disabling the option. PostgreSQL catalogue cleanup remains controlled separately by `[retention]`.

This upgrade rebuilds the word index once, even with the option off. Switching the option later reuses the index. During a rebuild, recent results remain available but keyword searches return HTTP 503 until the indexer publishes the complete index. The initial build uses a 15-minute snapshot budget with a two-minute limit per statement.

### Post-processing keys

All of these go in a `postprocess` object, and each has a default. See [Post-processing](#post-processing).

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Run the stage. It uses no network on its own. While it's off, saves still queue releases for it. |
| `workers` | `2` | Threads for database steps. With more than one worker, allow up to eight additional PostgreSQL sessions for results. |
| `settle_secs` | `7200` | Quiet time before an incomplete release is looked at. |
| `complete_settle_secs` | `900` | The same for a complete release. |
| `min_size_bytes` | `0` | Reject anything smaller. `0` is off. |
| `min_files` | `1` | Reject anything with fewer files. |
| `reject_par2_only` | `false` | Reject a post whose files are all par2. Off, so a recovery volume posted on its own gets read and linked to the files it repairs. |
| `group_rules` | `{}` | `{"group": {"min_size_bytes": n, "min_files": n}}`. The larger of a group's value and the global one counts. |
| `backlog_per_second` | `2000` | Existing releases looked at. `0` stops it. |
| `body_fetches_per_minute` | `3000` | Body budget. At `0`, nothing fetches bodies. |
| `body_connections` | `4` | Bodies in flight at once. |
| `body_min_size_bytes` | `0` | A smaller release gets no body. `0` is no floor. |
| `body_max_size_bytes` | `0` | A larger release gets no body. `0` is no limit. |
| `body_max_bytes` | `16777216` | Largest article read. |
| `bodies_per_release` | `64` | Bodies per run of a step. |
| `min_completion_percent` | `0` | Below this a release gets no body, and `--purge --dead` can take it. At `0` every release, however incomplete, is read, so a post cut across groups or an upload whose files were posted one by one gets its names, hashes and links before the rest of it arrives. |
| `dead_after_secs` | `172800` | Quiet time before purge may delete anything but a blocked group's rows. |
| `max_attempts` | `5` | Failed attempts before a step gives up on a release. |
| `body_timeout_secs` | `60` | Time limit for one article on one server. Each server asked gets its own limit, so asking eight servers can take eight of these. A step's two-minute run deadline only stops new articles from starting. It doesn't cut off an article that's still working through the servers. Read at startup. |
| `body_retries` | `2` | How many more times an article is asked of a server that timed out or failed on it, after the other servers have been tried. A server that says it doesn't have the article isn't asked again, and neither is one resting after a failed connection. Read at startup. |

### Archive inspection (`[archive]`)

Atlas uses the body fetch budget to inspect releases.

| Key | Default | What it does |
|---|---|---|
| `enabled` | `true` | Inspect archives, PAR2 sets and NFO files. |
| `max_bodies_per_release` | `16` | Read 1 to 16 article bodies per release. |
| `probe_files` | `8` | Probe up to this many randomly named files per release (0 to 8). |
| `probes_per_minute` | `600` | Limit probes to 12–600 per minute. |
| `max_names_mb` | `16384` | Set the storage budget for file names in MiB (minimum 64). |

### Server fields (`usenet_servers`)

| Field | Default | Meaning |
|---|---|---|
| `host` | | The provider's NNTP server, domain only. |
| `username`, `password` | | Login. With the old single-server layout, Atlas stores the password in the OS keyring when possible. In `usenet_servers`, a password already in the file stays there. |
| `port` | `563` | `563` is SSL and `119` is plain text. |
| `ssl` | from the port | Forces SSL on or off. |
| `connections` | `10` | Requests Atlas keeps in flight on this server at once. Set it to what your plan allows. |
| `priority` | `99` | Order of the servers for failover and for par2 and nfo lookups among equally busy servers. Lower values come first. Servers with equal priority keep their order in the file. |
| `index` | `true` | Whether the server takes part in indexing. `false` keeps it for article lookups only, for example a block account whose data you don't want to spend on headers. |
| `compress` | `true` | Requests gzip-compressed header listings. Servers without compression get plain requests, and Atlas turns compression off for a server that sends unreadable data. |
| `fallback` | `false` | Marks a server of poor uptime that you keep for the articles it alone sometimes has. Atlas asks it for an article after every other server, doesn't wait for it while it rests after a failure, and treats an article that every other server says it doesn't have as missing even when this server can't be reached. |
| `key` | | Sets the server apart in Atlas's stored progress (cursors, day chunks, sweeps). Atlas names a server by its host, plus `:port` when the port isn't the default for its SSL setting, and adds `#key` when this is set. Adding or removing other servers never changes the name. Set it only for a second account on the same host and port whose provider numbers articles differently; otherwise both share one progress. |

The old single-server layout, with `host`, `username`, `password`, and `port` at the top level, still works and becomes a one-server list.

### How Atlas uses the servers

- **Indexing uses every server at once, whatever its priority.** Atlas spreads groups over the indexing servers in proportion to their `connections`, and each server runs its own groups, so all connections stay busy. Each group stays on one server, because article numbers, and therefore the indexing cursors, differ between providers. A server that stops answering hands only its own groups to the others for a while.
- **A group that a server doesn't carry:** Atlas looks it up on the other servers.
- **par2, nfo and other articles the processing steps read:** Atlas asks the indexing servers in order of how busy they are and how well they have served lately, so lookups don't all queue on one server. If one doesn't have the article, Atlas asks the next, then the remaining servers, such as those with `index: false`, and `fallback` servers last.
- **Server health:** each server keeps a score from 0 to 1 (`atlas_nntp_server_health`). Every answer moves it a tenth of the way toward 1, whether that's the article or a plain "no such article". Every timeout, failed connection or broken connection moves it a tenth of the way toward 0. Between answers it drifts back toward 0.5, about two-thirds of the way in 30 minutes, so it reflects the last little while. A server whose score falls is asked later, and one on a good run moves up.
- **A server that can't connect:** Atlas skips it for a minute and moves its groups to the other servers. When a group moves, its cursor on the new server starts from the top. Atlas re-scans those articles but de-duplicates them, so it doesn't store anything twice.

Atlas also handles these provider quirks on its own:

- **Fill and bonus servers** that only serve articles answer `GROUP` with an error. Atlas detects them and uses them for article lookups only. Setting `"index": false` does the same up front.
- **Connection limits:** if a provider refuses another connection while Atlas already has some open to it, Atlas lowers that server's connection count by one and waits for a free connection instead of failing requests. The cause is usually your plan's limit or another app on the same account. Atlas logs this once per server.
- **Wrong username or password:** a rejected login takes that server out of use for 30 minutes and logs one clear message, instead of retrying every minute.

## Storage and backups

Back up PostgreSQL and the Atlas data directory together with indexing stopped. Keep `header-store/` and `article-store/` with the catalogue. They hold pending headers and article records that the database alone cannot restore. Protect backups of configuration files as you would the original credentials.

## Web UI

Open `http://HOST:PORT/` in a browser to search and browse releases, filter by category, see a release's details and the files inside it, and download NZB files. It's served on the API port, by the same process, with nothing extra to install.

Sign in with the `api_key` from `config.toml`. The browser keeps a cookie for 30 days, derived from the key rather than the key itself, and changing the key signs everyone out. Traffic is plain HTTP, like the API, so keep it on a network you trust.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/sign-in-dark.png">
  <img src="docs/images/sign-in.png" alt="Atlas sign-in and Newznab setup with the build footer">
</picture>

[Light screenshot](docs/images/sign-in.png) · [Dark screenshot](docs/images/sign-in-dark.png)

A release's page lists its other copies, once Atlas has read both: a **twin** is the same posting, with the same files, PAR2 set, recovery volumes and article counts, and an **alt** holds files of the same exact sizes packed differently, such as RAR5 and 7z. A release needs its archive or PAR2 set read to take part. A **file twin** is another posting, by anyone, under any names, whose PAR2 set describes one or more of this release's files the same way (the same size, first-16-KiB MD5 and whole-file MD5): it counts as a twin on the page, file by file. Every NZB Atlas serves, from the API's `t=get` and the web UI alike, has its gaps filled from its twins and file twins where their articles fit (the same part count, and the same size for every part both have), under this release's own names, so a download of an incomplete posting borrows what another posting of the same bytes still has. A twin lends every file; a file twin lends only the files its set vouches for, so two postings that share an NFO never swap archive parts. A part both postings have, that a step has read on both sides (`segment_crc`), has to hold the same bytes, or the other posting lends nothing of that file. Check such a download with its PAR2 set.

Duplicates, at the top of each page, lists every set of copies at once. Each copy shows its poster, email, PAR2 files, repair, health, encryption, password, tags, scores and links, so you can choose between them. The scores and posters are the ones already fetched, when someone opened the title.

A quick filter also finds the other ways its word is written, such as `4k` and `UHD` for 2160p, or `DoVi` for DV.

Below a release's facts, six panels show everything else Atlas knows about it, from what it already stored: **Names** (the subject as posted, decoded and as a template, whether the subject, yEnc and archive names agree, what was obfuscated and where the real name came from, REPACK and PROPER tells, subjects posted with RFC 2047 words, the NFO's links, fields, shape and pasted reports, the PreDB match), **Where and when** (the Date header's form, the weekday and hour in the poster's zone, clock skews between the date headers, the time a message-id carries, and, for releases indexed from now on, the first and last article by the poster's clock, the posting rate, whether the files went up one after another or interleaved and in how many sessions, the article numbers read and whether they were adjacent, threaded replies, crossposts by Xref, whether the From changed between articles, the posting tool the message-ids name, the ids' own clock in milliseconds where the tool or the server wrote one, and the Highwinds session the articles came through), **Posted by** (the From header's shape, the injecting host and its backbone, which Injection-Info parts are present, the message-id grammar, the posting tool against its defaults; a **Headers** fold-out lists the kept headers), **Inside** (the type mix and volume sizes, the volume scheme, what it unpacks to, the packed ratio, packer tells, where the inner names came from, the PAR2 slice and repair capacity), **Health** (the yEnc control lines, subject and yEnc numbering, the last arrival, lines an article and the articles that came after a file sealed; a **Parts** fold-out maps every file's parts with its first and last ids and article sizes) and **Keys** (keys over the first message-id, the collection key, the twin and alt fingerprints, a structural key over the tracks, the archive's password check, a clickable NZBLNK as <https://nzblnk.info/> specifies it (the name as `t`, the main file's subject as `h`, the group as `g`, and a `{{password}}` the name or subject carries as `p`; pasted into the search box or an API `q=`, an NZBLNK searches for its `h`), a key over the per-file line counts; a **Hashes** fold-out digests the segment set). Posting accounts and hosts are never printed: they appear as salted keys only, so two posts from one account can be lined up without reading it. Beside the account, host, structural and line-count keys, and the PAR2 set and OpenSubtitles hash when another release shares them, the panel says how many other releases share the key and links to a list of them (`/ui/same`). The `keys` step keeps those four keys in a small `release_keys` table, one row a release that has any, refreshed after each probe and as a release grows; on the first start after an upgrade it walks every release once to fill the table. A key shared is a lead for a reader, never a merge: nothing groups, links or completes releases by it. Every result row has a **+** that opens a drawer with ten of these facts, without leaving the list, and so has every copy on the duplicates page and under a release's other copies, cards and links alike.

The search box's More fields searches on Usenet group, poster, email, size (`1234567890`, or `1.5 GB` as the pages write it, which finds every size written that way), release group, CRC32 and posting tool. Clicking any of those on a release's page does the same, and the results show a total. Each column heading sorts, both ways, instantly from an in-memory window of the first 2,000 results kept warm in the background.

With a Google Gemini API key configured in **Settings** (or via `GEMINI_API_KEY`), the **Ask AI** search bar translates natural-language queries (for example, `4K Dolby Vision remuxes of Dune, biggest first`) into search terms, categories, quality filters, and sort order. Nothing from your index is sent to Google—only your question and the list of available categories and filter names. If the configured Gemini model is busy (`503`/`429`), Atlas retries and automatically falls back across Gemini Flash models.

### Settings in the browser

**Settings**, in the masthead, lets you manage the Usenet servers (add, change, remove; host, login, port, SSL, connections, priority, and whether a server indexes or only serves downloads), the indexer mode, groups indexed at once and the header cap, the groups to index (including provider search and add/remove), the API address, and the metadata provider keys. It writes `config.toml` the way the terminal does (the file is replaced whole, never half written) and the indexer picks the change up within a few seconds, as above. A password or key is write-only: the page says whether one is saved, never what it is, and an empty field keeps it. Every form carries a token tied to your sign in, so a page on another site can't change your settings with your browser's cookie; a form kept open across a restart of Atlas says so and has to be sent again.

Where something outside Atlas owns a setting, the page shows it read-only instead of taking a change the next start would undo: the servers and the API address when `ATLAS_NNTP_*` is set, the mode when `ATLAS_INDEX_MODE` is, and any `config.toml` key named in `ATLAS_MANAGED_KEYS` (for example `ATLAS_MANAGED_KEYS=api_key,groups,parallel_groups` for a container whose start script writes those).

Every page in the Web UI includes a persistent footer displaying the compile-time build metadata (`Atlas - Rust Edition`, authors, latest tag/version, git commit link, copyright year, GPL v3.0 license link, compiled Rust version, UTC compilation timestamp, and Patreon support link).

[htmx](https://htmx.org) (0BSD) is built into the binary from `assets/`, so the page needs no internet access. The look is [Oxide](https://appz4fun.github.io/design-system.html), the design system of RustyGet, in light and dark.

## Newznab API

Atlas provides a Newznab-compatible API, the protocol that Prowlarr, NZBHydra2, Sonarr, and Radarr use. Any compatible client can search releases and download NZB files.

- **Endpoint:** `http://HOST:PORT/api`, port `9090` by default. `http://HOST:PORT/` is the [web UI](#web-ui), and shows the settings to use before you sign in.
- **Binding:** `127.0.0.1` by default. To reach the API from other machines, set `api_host = "0.0.0.0"` in `config.toml` and restart Atlas. With a provider supplied through all three environment variables (`ATLAS_NNTP_HOST`, `ATLAS_NNTP_USER`, `ATLAS_NNTP_PASS`), use `ATLAS_API_HOST` instead.
- **Authentication:** `t=caps` works without a key. Every other call needs `apikey`. A wrong key returns a `401` Newznab error.

### Operations

| `t=` | Meaning | Key needed |
|---|---|---|
| `caps` | Capabilities: server info, supported search types and parameters, and categories. | No |
| `search` | Release search. `q` is optional, and an empty query returns recent releases. | Yes |
| `tvsearch` | TV search. Atlas adds `season` and `ep` to the query as `S01E02`. It takes IDs when a provider is on. | Yes |
| `movie` | Movie search by `q`. It takes IDs when a provider is on. | Yes |
| `music`, `audio` | Music search by `q`. | Yes |
| `book` | Book search by `q`. | Yes |
| `get` | The NZB for a release, by `id`. Add `file=N` for one of its files alone, counting from 1 in the order the whole NZB lists them. Or `name=` with a file's name, as the release page links each file. | Yes |
| `files` | Not in the Newznab spec. The files a release's NZB lists, by `id`: `<file n="N" name="..." size="..." articles="..."/>` each, where `n` is the `file=N` that `get` takes. A file whose articles carry no name has no `name`. Frozen releases have no list. | Yes |

A search by an ID that's on (see [TV and movie IDs](#tv-and-movie-ids)) returns the releases with that ID, and when it finds nothing a `q` next to it searches by name. An ID that's off counts as not given: alone it returns an empty result rather than an error, and next to `q` it searches by `q`.

### Parameters

| Parameter | Applies to | Description |
|---|---|---|
| `apikey` | all except `caps` | Your API key. |
| `q` | searches | Words matched against posted and real release names. |
| `season`, `ep` | `tvsearch` | Season and episode, matched as `S01E02`. A daily show is `season=2025&ep=11/10`, the year and `MM/DD`. |
| `tvdbid`, `imdbid`, `rid`, `tvmazeid`, `tmdbid`, `traktid` | `tvsearch` | IDs, when on. `imdbid` takes `tt0100001` or `0100001`, and `tvrageid` is read as `rid`. Several IDs mean any of them. |
| `imdbid`, `tmdbid`, `traktid` | `movie` | IDs, when on. |
| `cat` | searches | A comma list of categories. A parent includes its subs, so `5000` includes `5040`. `-1` or text that isn't a number means no filter, and an id that doesn't exist matches nothing. See [Categories](#categories). |
| `limit` | searches | Maximum results. The default and the maximum are both `100`. |
| `offset` | searches | Result offset for paging. |
| `incomplete` | searches | Not in the Newznab spec. Searches list only complete releases (every file the post names, each with all its parts), as the web UI's "Hide incomplete" does, and read on past incomplete ones to fill a page (up to 10 pages' worth, so a page can come out short when more follow). `incomplete=1` lists the others too, each with `<newznab:attr name="complete" value="0"/>`. |
| `id` | `get` | Release ID from a result's `<guid>`. |

### Examples

```bash
# capabilities (no key)
curl "http://localhost:9090/api?t=caps"

# search, key required
KEY=$(sed -n 's/^api_key = "\(.*\)"/\1/p' "$ATLAS_HOME/config.toml")
curl "http://localhost:9090/api?t=search&apikey=$KEY&q=matrix&limit=25"
curl "http://localhost:9090/api?t=tvsearch&apikey=$KEY&q=Some+Show&season=1&ep=2"

# download an NZB
curl -OJ "http://localhost:9090/api?t=get&id=1234&apikey=$KEY"
```

### Add Atlas to Prowlarr or NZBHydra2

- **Type:** Newznab (generic)
- **URL:** `http://ATLAS_HOST:9090`
- **API path:** `/api`
- **API key:** `api_key` from `config.toml`
- **Categories:** the ones you want, for example `TV (5000)`, `Movies (2000)`, and `Other (8000)` to see everything else.

### Categories

Each settled release gets a real Newznab category from its final name, its group, and its poster. It re-runs when the name improves. No network, and no article bodies.

| Root | Sub-categories |
|---|---|
| 1000 Console | 1010 NDS, 1020 PSP, 1030 Wii, 1040 Xbox, 1050 Xbox 360, 1060 WiiWare VC, 1070 Xbox 360 DLC, 1080 PS3, 1110 3DS, 1120 PS Vita, 1130 WiiU, 1140 Xbox One, 1180 PS4, 1999 Other |
| 2000 Movies | 2010 Foreign, 2030 SD, 2040 HD, 2045 UHD, 2050 3D, 2060 BluRay, 2070 DVD, 2080 WEBDL, 2090 X265, 2999 Other |
| 3000 Audio | 3010 MP3, 3020 Video, 3030 Audiobook, 3040 Lossless, 3050 Podcast, 3060 Foreign, 3999 Other |
| 4000 PC | 4010 0day, 4020 ISO, 4030 Mac, 4040 Phone-Other, 4050 Games, 4060 Phone-IOS, 4070 Phone-Android |
| 5000 TV | 5010 WEB-DL, 5020 Foreign, 5030 SD, 5040 HD, 5045 UHD, 5060 Sport, 5070 Anime, 5080 Documentary, 5090 X265, 5999 Other |
| 6000 XXX | 6010 DVD, 6020 WMV, 6030 XviD, 6040 x264, 6041 HD Clips, 6042 SD Clips, 6045 UHD, 6046 VR, 6047 OnlyFans, 6050 Packs, 6060 Imageset, 6080 SD, 6090 WEBDL, 6999 Other |
| 7000 Books | 7010 Magazines, 7020 Ebook, 7030 Comics, 7040 Technical, 7060 Foreign, 7999 Other |
| 8000 Other | 8010 Misc, 8020 Hashed |

A category arrives after a release settles: 15 minutes if it's complete, 2 hours otherwise. Your existing releases get theirs on the walk, newest first.

A release with no stored category reports `8000` and matches `cat=8000`. That covers everything not reached yet, rejected, unrecognized, or hidden. `cat=8020` holds only visible names with a hash in them, because other hashed names are hidden or stay under `8000`.

**`7000` is Books, not Other as Atlas reported it before.** If a client has Other (`7000`) saved, change it to `8000`.

These go in a `category` object:

| Key | Default | What it does |
|---|---|---|
| `enabled` | `true` | Run the step. Off: no new categories, and existing ones are still served. |
| `foreign` | `true` | Foreign rules on. |
| `web_dl` | `false` | WEB-DL goes to 5010 and 2080. Off: 5040 and 2040, the HD categories clients search by default. |

`foreign` and `web_dl` change only what's processed next.

### TV and movie IDs

Atlas stores the title, season, episode, air date, and year of every release whose name gives a TV or movie category, with no network. A group's name alone isn't enough for that. With nothing else set, results have `season` and `episode`, and no ID search is offered.

Turn a provider on to fill in IDs, with no restart. Each title is asked once, however many releases it has, and every release of the title gets its IDs. A new provider starts one walk of your releases, which asks that provider for each title.

| Provider | How to turn it on | Fills | `tv-search` parameters | `movie-search` parameters |
|---|---|---|---|---|
| TVMaze | On by default, as it needs no key. `media.tvmaze.enabled: false` turns it off. TV only. | TVMaze, TVDB, TVRage, IMDb | `tvdbid`, `imdbid`, `rid`, `tvmazeid` | none |
| TMDB | `media.tmdb.api_key`, from your account's API settings on themoviedb.org. | TMDB, TVDB, TVRage, IMDb | `tvdbid`, `imdbid`, `rid`, `tmdbid` | `imdbid`, `tmdbid` |
| Trakt | `media.trakt.client_id`, from an API app you create on trakt.tv. | Trakt, TVDB, TVRage, TMDB, IMDb | `tvdbid`, `imdbid`, `rid`, `tmdbid`, `traktid` | `imdbid`, `tmdbid`, `traktid` |
| TheTVDB | `media.tvdb.api_key`, from your account on thetvdb.com, and `media.tvdb.pin` for a user-supported key. TV only. | TVDB, IMDb, TMDB, TVMaze | `tvdbid`, `imdbid`, `tvmazeid`, `tmdbid` | none |

Search results in the [web UI](#web-ui) have quick filters for resolution, HDR and source, and tags for copies and any score already fetched. In the API, each item also carries `poster`, `group`, `resolution`, `video`, `audio`, `hdr`, `source`, `language` and `team` attributes read from its name, and `twins` and `alts` when it has copies.

Opening a release in the [web UI](#web-ui) also shows its overview, cast, dates and poster from TMDB, its ratings from OMDb when `media.omdb.api_key` is set (a free key from omdbapi.com), and its Trakt rating when Trakt is on. These are fetched when the page opens, and the indexer also fetches them in the background for every title with an id, at `media.details_per_minute` titles a minute (120 by default, 0 turns it off). So results show thumbnails and scores without anyone opening a release. They're kept for 30 days in PostgreSQL, with posters in `posters/`, at most 4 GB. A show TMDB has no record of comes from TheTVDB when `media.tvdb.api_key` is set, and the page has a backdrop where TMDB has one. With neither key, the page leaves all this out. In results, Best rated sorts by the scores already kept, with the rest last. The Rated 6+, 7+ and 8+ chips keep only releases whose title has a kept score that high (IMDb, else TMDB, else Trakt, out of 10), leaving unrated ones out; the count above the results then reads "Up to". With a sort, they filter the sorted window of 2,000. Any provider's `requests_per_minute` can be `-1` for no limit, for a plan that has none.

**AlloCiné numbers are read as titles.** French groups (FRQC, GL0P, SUPPLY, BYOR and others) name a release after its AlloCiné page, as in `AC31594.2024.S02E05.Love.and.Be.Loved.MULTi…-BYOR` for series 31594, Dark Matter, or `AC317772.2026.MULTi.VFF…-FRQC` for film 317772, Matchbox: The Movie. A name with an episode is a series, and one without is a film: AlloCiné numbers the two apart. Atlas asks Wikidata, which lists most AlloCiné numbers beside their IMDb, TMDB and TVDB IDs, and those IDs go on the release with no search. Where Wikidata has no entry, the AlloCiné page gives the title (the original one where it shows it) and the year. Either way the providers are then asked by that title, never by the number. `media.allocine.enabled: false` turns it off. Each number is asked once, like any title.

**An NFO needs no provider.** With a body budget, `media.nfo` reads a movie's IMDb ID from its NFO: one body of at most 64 KiB, and only for a movie with no IMDb ID yet. That also adds `imdbid` to `movie-search`.

**Sonarr and Radarr cache `caps` for 7 days**, so press Test on the indexer after turning a provider on.

```toml
[media]

[media.tvmaze]
enabled = true

[media.tmdb]
api_key = "your-key"

[media.trakt]
client_id = "your-id"
```

| Key | Default | Meaning |
|---|---|---|
| `parse` | `true` | Store titles, seasons, and episodes. Off: no rows and no IDs. |
| `nfo` | `true` | Read a movie's IMDb ID from its NFO, once a body budget is set. |
| `negative_ttl_days` | `30` | How long a title with no match isn't asked again. It doubles each time, up to 180 days. |
| `max_titles` | `10000000` | No new title is looked up past this many, about 300 MB of memory and 1.3 GB of disk. At least 1,000. |
| `tvmaze.requests_per_minute` | `90` | At most 120. |
| `tmdb.requests_per_minute` | `240` | At most 3,000. |
| `trakt.requests_per_minute` | `120` | At most 200. |
| `tvdb.requests_per_minute` | `120` | At most 600. |
| `allocine.requests_per_minute` | `30` | For Wikidata and for allocine.fr, each. At most 120. |

Atlas caches provider responses in PostgreSQL. If a provider is unavailable or reaches its limit, other providers can continue working.

These are estimates for 1M distinct titles, 300,000 TV and 700,000 movie, 60% found. They scale with the number of titles.

| Providers on | Requests | At the defaults |
|---|---:|---:|
| TVMaze | 420,000 | 3.2 days |
| TMDB | 1.6M | 4.6 days |
| Trakt | 1M | 5.8 days |
| TVMaze and TMDB | 2.02M | 4.6 days |
| All three | 3.02M | 5.8 days |

After that, a new release of a known title makes no request. Above about 8 requests a second in total, raise `postprocess.body_connections`.

### Search results

Each `<item>` contains:

- `<title>`: the release name.
- `<guid>`: the release ID for `t=get`.
- `<link>` and `<enclosure>`: the NZB URL.
- `<size>`: the size in bytes.
- `<pubDate>`: the post date in RFC 2822 format.
- `<newznab:attr name="category" value="5040"/>`: its category, or `8000` when it has none yet.
- `<newznab:attr name="password" value="N"/>`: 0 no, 1 yes, 2 maybe. It's left out when nothing is known.
- `season`, `episode`, `year`, and `tvairdate` attributes, when the name gives them.
- `tvdbid`, `tvmazeid`, `traktid`, `tmdbid`, `rageid`, `tvrageid`, `imdb`, and `imdbid` attributes, when the release has that ID and its parameter is on. IMDb IDs have at least 7 digits, with no `tt`.

`t=get` answers with `application/x-nzb` and a `Content-Disposition` attachment that holds a valid NZB 1.1 file built from the indexed articles, so a downloader can fetch it directly from the URL.

### Post-processing

The indexer takes every saved release through a stage that survives restarts. Upgrading doesn't change network use: with an existing `config.toml` the stage fetches nothing.

- A release is **settled** when no article has arrived for `settle_secs` (2 hours), or `complete_settle_secs` (15 minutes) if it's complete. Native writers use the settings from indexer startup. Each new accepted article resets the wait according to the resulting completion state. Replaying an existing article or restarting with new settings leaves previously scheduled times unchanged.
- It's **rejected** when no step can help it: a fragment of an upload obfuscated per article, a blocked group, an empty row, or a post of only par2 files. A rejection writes nothing, and a late article judges it again.
- It's **done** when it's settled, passed, and every step that applies has finished or given up. A new article brings it back.

Size, file type, and completeness never reject a release. They only decide whether it gets article bodies fetched, and by default nothing is kept out: every release gets its bodies read, down to a lone recovery volume, so the links below have everything to work with.

Every article body a step reads whole leaves its CRC32 and decoded length in `segment_crc`, keyed by message-id, and every PAR2 set a step reads leaves each file's size, whole-file MD5, first-16-KiB MD5, name and CRC32 in `par2_files`, with whether its descriptor hashed to its file id (one that didn't is kept, but names nothing and matches nothing). The link step and the twin fill below read those back instead of fetching the set again.

Steps run in two lanes. Database steps never wait on the network. Body and outside steps run within a budget. After a quick read-only miss a worker can continue to another step, up to five on a fresh claim. [Network post-processing](docs/network-postprocessing.md) explains the limits and when a worker can reuse a complete BODY reply. Bodies are on by default, and `postprocess.body_fetches_per_minute = 0` turns them off. Your existing releases enter newest first at `backlog_per_second`, and the Post-processing page of the stats dashboard shows how far along that is.

Database workers claim up to eight ready releases at a time. Each worker reads a release from a consistent snapshot when reader sessions are available and commits each result separately. The reader checks indexer ownership before and after processing a release, so the worker can check for a stop between steps without waiting for indexing writes. If a new article arrives during processing, Atlas checks the release revision before saving the result. An interrupted batch becomes available again after a clean stop or when the next indexer takes ownership. See [measuring database post-processing](docs/postprocessing-benchmark.md) for a reproducible load test.

### Article probes

Each release gets a look at a few of its articles, without being downloaded: `ARTICLE` on the first and last article of its main file, `STAT` on the middle one, and the first article of up to three NFO, SFV or text files. All of it counts against the body budget, and `archive.enabled = false` turns it off. The release page shows:

- **yEnc:** the real file name and size, parts, line length, article size and the file's CRC32, from the `=ybegin`, `=ypart` and `=yend` lines.
- **Checks:** whether the parts cover every byte, whether the first part's size and checksum are right, the share of overhead, and whether a server still has the first, middle and last articles.
- **What's in it:** MKV and MP4 tracks, with resolution, display aspect ratio, codecs, bit depth, HDR summary (`SDR`, `HDR10`, `HLG`, `DV P5`, `DV P7 + HDR10`, `DV P8`), Dolby Vision profile/level/enhancement layer, colour primaries (`BT.709`, `BT.2020`, `DCI-P3`, `Display P3`), `x264`/`x265` encoder settings, `SegmentUID`, editions, Atmos, languages, default/commentary/SDH subtitle flags, chapters, attached cover art, attachments, and OpenSubtitles moviehash matches. Archives are followed up to 10 nested layers deep across uncompressed and compressed RAR5, RAR4 (RAR 2.9 with bytecode filters and PPMd, RAR 2.0, RAR 1.5), 7z LZMA2 (with xz Delta and BCJ branch filters), ZIP (Deflate, Deflate64, PPMd method 98, bzip2, lz4), and LZW `compress`.
- **How it was posted:** the posting tool, dates, path, organization, injection info and crossposted groups, from the article's headers.
- **NFO and SFV:** the NFO's text, IMDb ids and any password in it, and the SFV's checksums.

CRC32 and posting tool can be clicked or searched on, under More fields.

### Archive inspection

Once Atlas may fetch bodies, it reads the releases it can afford to, one at a time and within the budget. It reads a release's PAR2 set, one article of its first archive volume (about 740 KB), plus the last article of a 7z or ZIP, and an NFO if nothing else named it. It doesn't unpack anything. It stores:

- The files inside: their names and unpacked sizes, with the volumes of a set collapsed into one row.
- Whether the archive is passworded: yes when the bytes prove it, maybe when an archive was found but its contents couldn't be seen, and no when names were read with no encryption flag.
- A real name, when the release has none. A name from inside an archive replaces only an obfuscated or random-looking one.

It runs on the body budget, `postprocess.body_fetches_per_minute`. All of these go in an `archive` object, and each has a default:

| Key | Default | What it does |
|---|---|---|
| `enabled` | `true` | Read archives, PAR2 sets, and NFOs. It does nothing until there's a body budget. |
| `max_bodies_per_release` | `16` | Articles the archive step may read per release, from 1 to 16. |
| `probe_files` | `8` | Random-named files to probe per release, from 0 to 8. |
| `probes_per_minute` | `600` | Probes per minute, from 12 to 600. |

With a budget set and `archive.enabled` on, names stop being looked up while a release saves, so saving no longer waits on article bodies. A new release has no real name until its step runs, which takes 15 minutes to 2 hours of settling plus the queue. Until then, search hides it if it's obfuscated. A release outside `body_min_size_bytes` and `body_max_size_bytes` gets no body, so it gets no name from these steps, where the lookup while saving would have named it. If you take the budget away, or turn `archive.enabled` off, the lookups come back.

A file with no extension Atlas knows gets probed, if it has at least 3 parts. A probe reads the article's first 64 KiB and hangs up. That's also what it reads of an image it couldn't recognize by name, and an image ends the release. Each hang-up means a new login for the next request, and a provider that refuses a burst of logins rests that server for 30 minutes, indexing included, so probes are spaced by `probes_per_minute`. Lower it if that happens.

These are estimates, not measurements. A release typically costs 1 to 3 bodies, and at most 8. About 15 million of 118 million releases pass the body gates, which comes to about 78 days at 300 bodies a minute, or about 4 days at 6,000, and about 14 TB of traffic in all. Inner files add about 1% to the database. New posts go ahead of the backlog.

### Name fixing

A release whose posted name is junk gets a release-like name from what Atlas already knows. It looks at evidence in this order, and stops at a name in full scene form:

1. The file names in the release's PAR2 set.
2. The file names inside its RAR, 7z, and ZIP archives. From a passworded archive, only a good name counts, because that's where fakes live.
3. Naming regexes, 1,154 of them per group, over up to 4 of its subjects. Failing that, a name in full scene form that those subjects state outright and agree on.
4. Its posted file names.

If the release has an NFO and still no good name, a separate step reads the NFO.

A good name looks like a release: words and a marker such as a year, an episode, a resolution, or a group. Numbers, sample files, installers, random strings, and bare words such as `Inception` don't count. Regexes and posted files need a good name. File names from inside the post may be plainer, because a book title has no marker. A name in full scene form has at least 4 words, a group, and a technical token.

Names only improve. A name replaces another only if its source is at least as good and its grade is strictly better, so a well-named post keeps its name and a second run changes nothing. A season pack is never renamed to one of its episodes.

All of this is database work with no network, apart from the NFO step, which needs `postprocess.body_fetches_per_minute`.


These go in a `naming` object:

| Key | Default | What it does |
|---|---|---|
| `enabled` | `true` | Run the naming step. Set it to `false` before restarting to hold back the walk. |
| `nfo_step` | `true` | Read NFOs, while `archive.enabled` is also on. It fetches nothing without a body budget. |


### PreDB

NZB Explorer owns feed ingestion and indexing. Atlas reads its PostgreSQL title
and key tables only while matching a release. It does no feed polling, history
import or late-match scan. Existing source and polling settings are ignored.

Atlas tries the cleaned release name first. If removing file suffixes such as
`.mkv` leaves no match, Atlas also checks whether Explorer lists the full
filename. That check requires an exact match ignoring case.

In the Atlas catalogue schema, have a database administrator expose these
views. Replace `atlas`, `explorer` and `atlas_reader` with the catalogue schema,
Explorer schema and Atlas runtime role. Grant only SELECT on the views.

```sql
CREATE VIEW atlas.explorer_predb_titles AS
  SELECT id, title, category, size_bytes, pre_at, nuked FROM explorer.predb_titles;
CREATE VIEW atlas.explorer_predb_title_keys AS
  SELECT key, title_id FROM explorer.predb_title_keys;
GRANT SELECT ON atlas.explorer_predb_titles, atlas.explorer_predb_title_keys TO atlas_reader;
```

For separate databases, first set up a PostgreSQL `postgres_fdw` server and
user mapping with read-only access to those two Explorer tables. Import them
into a separate schema before creating the views above. For example, with
server `explorer_server` and remote schema `public` run
`IMPORT FOREIGN SCHEMA public LIMIT TO (predb_titles, predb_title_keys) FROM SERVER explorer_server INTO explorer;`
as the view owner. Keep credentials in PostgreSQL.

Then set `enabled = true` under `[predb]` in config.toml. Missing views leave
matching pending. A miss is reconsidered on normal release reprocessing.
Atlas retains match results and ignores historical local feed tables for lookups.

### Spots

Spotnet "spots" are signed posts in `free.pt` that describe a release (title, category, size, an IMDb link) and point to a compressed NZB posted in `alt.binaries.ftd`. While the indexer runs, it reads the spots in `free.pt` every `poll_minutes` and keeps only the signed movie and TV ones. Spots with an erotic genre are left out. Each kept spot is fetched whole, and its NZB is saved as a release under the spot's title, the way indexing would have saved the post. Search, the API, NZB downloads and post-processing then treat it like any other release. If the indexer already saved that post under the same name and group, the spot's articles go into that release instead of a second one. An edited or reposted spot with the same NZB tags the release it already made.


Atlas also keeps the spot's XML whole, so the release page can show everything the spot says, the way Spotweb's spot page does: type, format, source, language and genre by name, when it was posted, size, sender and spotter id, tag, website, IMDb link, cover image, newsreader and the full description. A password the poster wrote in the description shows as written. Atlas never guesses or checks passwords.

With `comments` on, a task of its own reads the comments in `free.usenet` and the spam reports in `free.willey` every `poll_minutes`, beside the spot passes, so a long spot pass (an hour with a backlog) doesn't hold them back. A comment's message-id starts with its spot's and may carry a 1 to 10 rating. A report names its spot in its subject. Every comment and report header goes in the main database (`spot_comments`, `spot_reports`), with a cursor per group and server, whether or not its spot is noted yet. Articles don't reach a server in the order they were posted. A comment's text is one small BODY, read once its spot is kept, at a quarter of `concurrency` and for one poll at most per pass. When a pass runs out of time with texts left, the next pass starts at once, without waiting `poll_minutes`, until the backlog is read. A body over 10 KB is no comment, usually an NZB posted by mistake, and is left out. Comments and reports whose spot isn't kept a week after they were noted are pruned. Saved spots stay in `spots_seen` for good, so comments on them keep coming. The first pass reads `comment_days` back. `free.usenet` gets about 1,600 comments a day across all spots (141,694 in the 90 days before 2026-11-07), so 60 days is about 95,000 overview lines, read once. The release page lists the comments oldest first, with who wrote each, when, and its rating. It also shows the mean rating and the number of spam reports.

```toml
[spots]
enabled = true
```

| Key | Default | What it does |
|---|---|---|
| `enabled` | `true` | Read spots while indexing. |
| `poll_minutes` | `15` | Minutes between passes. |
| `first_articles` | `20000` | How far back the first pass reads, in `free.pt` articles. That group gets about 340 a day, so the default covers about two months. |
| `per_pass` | `200` | Spots fetched whole in one pass at most. The rest wait for the next pass, newest first. |
| `concurrency` | `16` | Spots fetched at once. Comment texts are read at a quarter of this. Each request queues for a connection behind indexing, so on a busy indexer one at a time takes minutes a spot. |
| `comments` | `true` | Read the comments and spam reports on the spots kept. |
| `comment_days` | `60` | How far back the first pass reads comments and reports, in days. The default matches how far back `first_articles` reads spots, so the comments read are on spots that can be kept. |
| `comments_per_pass` | `2000` | Comments whose text is read in one pass at most. The rest wait for the next pass, those on saved spots first, newest first. |


## Metrics

Atlas can serve Prometheus metrics. It's off by default. To turn it on:

```toml
[metrics]
enabled = true
host = "0.0.0.0"
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | Serve `/metrics` and `/healthz`, and walk the catalog. |
| `host` | `127.0.0.1` | Address to listen on. The metrics have no login, and they name your groups and servers, so keep them off the internet. They never hold a password or API key. |
| `indexer_port` | `9092` | Port of the background indexer's numbers. |
| `api_port` | `9093` | Metrics port for the web service. |
| `catalog_every_secs` | `1800` | Seconds between walks over every release, at least 60. A walk reads every release off the disk, so the rest after one is also at least 4 times as long as it took. |

The indexer and the web service are separate processes, so each has its own port. A process's counters start over when it does, which Prometheus rate functions expect. If its port is still held when it starts, for example by the old process on its way out, it keeps trying every 5 seconds and indexing goes on meanwhile.

Totals about what is stored, such as categories, sizes, groups, release groups, and PreDB matches, take a walk over every release. The walk runs in short reads that hold no WAL. Its last result is saved in `metrics_catalog.json` and read back at a start, so a restart doesnt blank them, and the next walk waits out the rest of its interval. Blocked groups are left out of every metric.

`deploy/victoriametrics/atlas-scrape.yml` is the scrape config. `deploy/grafana/dashboards.py` holds seven Grafana dashboards as code. To put them in an Atlas folder:

```sh
python3 deploy/grafana/dashboards.py build
GRAFANA_USER=admin GRAFANA_PASSWORD=... python3 deploy/grafana/dashboards.py push http://grafana:3000
```

You can also import them by hand from [`grafana/`](grafana/); `python3 deploy/grafana/dashboards.py export` writes those copies again after a change. The [dashboards page](https://appz4fun.github.io/Atlas/) shows six of them.

The screenshots come from a real instance, with its address, host name and news server names replaced by placeholders.

**Overview**

![Grafana overview dashboard](grafana/screenshots/atlas-overview.png)

<details>
<summary>Database and process</summary>

![Grafana database and process dashboard](grafana/screenshots/atlas-system.png)

</details>

<details>
<summary>Functions</summary>

![Grafana functions dashboard](grafana/screenshots/atlas-functions.png)

</details>

<details>
<summary>NNTP servers</summary>

![Grafana NNTP servers dashboard](grafana/screenshots/atlas-nntp.png)

</details>

<details>
<summary>Pipeline</summary>

![Grafana pipeline dashboard](grafana/screenshots/atlas-pipeline.png)

</details>

<details>
<summary>Releases and content</summary>

![Grafana releases and content dashboard](grafana/screenshots/atlas-content.png)

</details>

## Environment variables

| Variable | Description |
|---|---|
| `ATLAS_HOME` | Directory for configuration, local stores and logs. Set it explicitly to use the same directory across processes. |
| `ATLAS_NNTP_HOST`, `ATLAS_NNTP_PORT`, `ATLAS_NNTP_USER`, `ATLAS_NNTP_PASS` | One server from the environment. It goes first, ahead of `usenet_servers`. Atlas still saves groups and the API key in `config.toml`, but never writes these credentials to it. |
| `ATLAS_NNTP_CONNECTIONS` | Connections for that server. Default: `10`. |
| `ATLAS_INDEX_MODE` | With an environment provider only. `dynamic`, `live`, or `backfill`. |
| `ATLAS_API_HOST` | With an environment provider only. Overrides `api_host` and defaults to loopback. |
| `ATLAS_API_PORT` | With an environment provider only. Overrides `api_port`. |
| `OLLAMA_HOST` | Ollama server for AI search. Default: `127.0.0.1:11434`. |
| `ATLAS_AI_MODEL` | Ollama model for AI search. Default: `qwen3:4b`. |
| `GEMINI_API_KEY` | Google Gemini API key for **Ask AI** in the Web UI (can also be saved in **Settings** in the Web UI). |
| `ATLAS_NO_KEYRING` | Skips the OS keyring and keeps passwords in `config.toml`. |
| `ATLAS_MANAGED_KEYS` | Comma-separated `config.toml` keys something outside Atlas writes (a container's start script, say), such as `api_key,groups,parallel_groups`. The Web UI's Settings page shows them read-only. |
| `ATLAS_PROFILE` | Set to `1` to log a timing breakdown of the indexer every 30 seconds. |
| `ATLAS_SAB_HOST`, `ATLAS_SAB_PORT` | Address of a running SABnzbd instance for the library’s `download_release` function. Atlas and SABnzbd must share the configuration and watched folder. |
| `ATLAS_SAB_DIR`, `ATLAS_PYTHON` | To let Atlas launch a separate SABnzbd installation, set `ATLAS_SAB_DIR` to the directory containing `SABnzbd.py`. Set `ATLAS_PYTHON` to override the Python interpreter. |

## Development

See the [contributor guide](AGENTS.md) for toolchain setup, test databases and CI checks.

## Limitations

- An upload obfuscated per article is recognized only with 16 of its middle parts in one slice, so files under 18 parts and stragglers at a slice's edge become releases as before.
- Files merge into one release only when a counter, a collection regex of the group, or a PAR2 set says they belong together.
- Two same-day posts by one poster with the same shape and file count merge, and that release stays incomplete.
- A pack merges only when each file's `[n/m]` equals its own number, so a pack with an nfo first stays by file.
- Album tracks named with the track number first stay by file.
- Deobfuscation works only when a release has a usable name in a par2 file, an nfo file, or the first article of an archive. A 7z or a ZIP needs its last article too.
- Searches by ID need a provider, or a body budget for a movie's IMDb ID. A title no provider knows has no IDs.

## Credits

- **Upstream Ports & Libraries:** The rule for articles obfuscated per article, collection regexes and cleaner, release rules, naming regexes and name fixing, PreDB matching rules, category rules, title parsing, candidate scoring, and ID provider ordering are ported/shared from [newznab-tmux](https://github.com/xbmc4lyfe/newznab-tmux) / [NNTmux](https://github.com/NNTmux/newznab-tmux), GPLv3. 7z headers are decoded with [lzma-rs](https://github.com/gendx/lzma-rs), MIT.
- **Media Metadata:** This product uses the TMDB API but is not endorsed or certified by TMDB. TV data comes from [TVMaze](https://www.tvmaze.com) (CC BY-SA), [Wikidata](https://www.wikidata.org) (CC0), [AlloCiné](https://www.allocine.fr), [Trakt](https://trakt.tv), and [TheTVDB](https://thetvdb.com) (please consider adding missing information or subscribing).

## License

[GNU General Public License v3.0](https://www.gnu.org/licenses/gpl-3.0.txt) ([local copy](LICENSE)).

---

<div align="center">

**Atlas - Rust Edition.** Authored by: [Eraxty](https://github.com/Eraxty) and [xbmc4lyfe](https://github.com/xbmc4lyfe)<br>
© 2026 · License: [GPL v3 (GNU General Public License v3.0)](https://www.gnu.org/licenses/gpl-3.0.txt)<br>
Each Web UI footer shows the version (the Rust tag or `v0.0.0.1` for an untagged build), links the source commit, and reports the Rust toolchain and UTC compilation date for that build.<br>
Documentation capture example: `v0.0.0.1` · base revision [`85f1c23`](https://github.com/Appz4Fun/Atlas/commit/85f1c23eafb64b836d49e5ab64f1b114885821fd) · Rust `1.100.0` · reproducible timestamp `2026-12-26 09:28:14 UTC`.<br>
Donate to my Patreon to help with AI token cost and get prioritized features and personal support:<br>
[![Patreon - xbmc4lyfe](https://img.shields.io/badge/Patreon-xbmc4lyfe-566810?style=for-the-badge&logo=patreon&logoColor=white)](https://www.patreon.com/cw/xbmc4lyfe)<br>
**[https://www.patreon.com/cw/xbmc4lyfe](https://www.patreon.com/cw/xbmc4lyfe)**

</div>

### Recent overview lookup

Set `ATLAS_OVERVIEW_SOURCES` to a JSON object such as `{"server-a":"source1","server-b":null}` before indexing. Keys are header-store server names. Omitted servers are excluded. A null value permits metadata with redacted provenance. Use unique opaque aliases of 1–64 ASCII letters, digits, underscores or hyphens. The endpoint requires the enabled header store, unrestricted catalogue mode and a nonempty API key. Use HTTPS.

Send `POST /api/v1/overviews` with `Authorization: Bearer <api-key>` and JSON `{"ids":["<a@b>"]}`. Supply 1–24 exact bracketed Message-IDs up to 254 bytes each in at most 8192 bytes. The response is at most 512 KiB. The `results` array preserves order and duplicates. Each entry includes `id`, `status` and `observations`. An observation has `subject`, `poster`, original posting `date`, optional overview `bytes`, `source` and block publication time `at` in Unix seconds. Null means unknown or withheld.

The selected catalogue keeps eight rotating pointers to newly published blocks. Reads inspect at most eight hot blocks of up to 4 MiB each and never contact a provider. Coverage can rotate away in seconds. The age limit is the shorter of configured retention and eight hours. Treat `unknown` (no match) and `incomplete` (some data unreadable) as inconclusive. An `observed` header cannot establish body availability. Only use explicitly mapped, fresh, timestamped sightings as weak hints. Keep STAT and BODY measurements separate and retain every eligible fallback.

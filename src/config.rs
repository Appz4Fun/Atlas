use std::collections::HashMap;
use std::env;
use std::fs;
use std::io;

use serde_json::{Map, Value, json};

use crate::atomic::write_atomic;
use crate::paths::config_file;
use std::path::{Path, PathBuf};

pub const SERVICE: &str = "atlas";
pub const DEFAULT_API_PORT: u16 = 9090;
pub const DEFAULT_API_HOST: &str = "127.0.0.1";
/// requests in flight per server (indexer and sabnzbd) when config.json doesnt say
pub const DEFAULT_CONNECTIONS: u32 = 10;
/// servers without a priority go after the ones that have one
pub const DEFAULT_PRIORITY: i64 = 99;
/// article numbers the indexer takes on per pass over a group (50 requests)
pub const DEFAULT_BATCH_SIZE: u64 = 500_000;
/// with `parallel_groups` unset, one group runs per this many connections: one each, soo no connection waits for a
/// group to give it work
pub const CONNECTIONS_PER_GROUP: usize = 1;
/// sanity cap on groups indexed at once (above any real connection count)
pub const MAX_PARALLEL_GROUPS: usize = 4096;
/// What `index_mode` can be: new headers only, old ones only, or both.
pub const INDEX_MODES: [&str; 3] = ["dynamic", "live", "backfill"];
/// Names of config.toml keys something outside atlas writes (a container's init script, say), comma separated in
/// `ATLAS_MANAGED_KEYS`. The settings pages show them read-only: a change there would be undone on the next start.
pub const MANAGED_KEYS_ENV: &str = "ATLAS_MANAGED_KEYS";

pub fn valid_index_mode(mode: &str) -> bool {
    INDEX_MODES.contains(&mode)
}

/// The keys `ATLAS_MANAGED_KEYS` names, trimmed and lowercased.
pub fn managed_keys() -> Vec<String> {
    managed_keys_of(env::var(MANAGED_KEYS_ENV).ok().as_deref())
}

fn managed_keys_of(value: Option<&str>) -> Vec<String> {
    value.unwrap_or_default().split(',').map(|k| k.trim().to_ascii_lowercase()).filter(|k| !k.is_empty()).collect()
}

/// Whether something outside atlas owns this config.toml key, see `MANAGED_KEYS_ENV`.
pub fn is_managed(key: &str) -> bool {
    managed_keys().iter().any(|k| k == key)
}
/// article numbers per XOVER request (one connection's slice of a batch).
/// providers spend most of a request's time on their side, not the network:
/// measured on old articles, 10k per request got 3-6x the headers/s of 1k on
/// one connection, and 50k was no better on most servers and erratic
pub const DEFAULT_REQUEST_SIZE: u64 = 10_000;
/// headers fetched and not saved yet, over every group at once, when
/// config.json doesnt say (about 0.3GB of headers)
pub const DEFAULT_MAX_UNSAVED_HEADERS: u64 = 500_000;
/// article numbers of backfill left on a group's home server before its
/// backfill is split into day chunks over every server that carries it
pub const SPLIT_MIN_BACKLOG: i64 = 10_000_000;

/// One usenet provider. Lower `priority` is tried first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsenetServer {
    pub host: String,
    pub username: String,
    pub password: String,
    pub port: u16,
    /// None = guess from the port (563 ssl, 119 plain)
    pub ssl: Option<bool>,
    pub connections: Option<u32>,
    pub priority: i64,
    /// ask for gzip compressed header listings, default on
    pub compress: Option<bool>,
    /// take part in indexing (header downloads), default on. off keeps e.g. a
    /// block account for downloads and article lookups only
    pub index: Option<bool>,
    /// set apart in stored state (cursors, chunk claims, sweeps) from other
    /// accounts on the same host and port, see `nntp::server_keys`. Only
    /// for a second account on a provider that numbers articles differently
    pub key: Option<String>,
    /// a server of poor uptime kept for the articles it alone sometimes has: a background body asks it last, and its
    /// being down or failing never stops an article the others don't have from being missing. Default off
    pub fallback: Option<bool>,
}

impl UsenetServer {
    pub fn new(host: &str, username: &str, password: &str, port: u16) -> Self {
        UsenetServer {
            host: host.trim().to_string(),
            username: username.to_string(),
            password: password.to_string(),
            port,
            ssl: None,
            connections: None,
            priority: 1,
            compress: None,
            index: None,
            key: None,
            fallback: None,
        }
    }

    pub fn use_ssl(&self) -> bool {
        self.ssl.unwrap_or_else(|| crate::nntp::detect_use_ssl(&self.host, self.port))
    }

    pub fn connections(&self) -> u32 {
        self.connections.unwrap_or(DEFAULT_CONNECTIONS)
    }

    pub fn indexes(&self) -> bool {
        self.index.unwrap_or(true)
    }

    pub fn is_fallback(&self) -> bool {
        self.fallback.unwrap_or(false)
    }

    fn from_value(v: &Value) -> Option<UsenetServer> {
        let s = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let host = s("host").trim().to_string();

        if host.is_empty() {
            return None;
        }

        Some(UsenetServer {
            host,
            username: s("username"),
            password: s("password"),
            port: v.get("port").and_then(as_port).unwrap_or(563),
            ssl: v.get("ssl").and_then(as_bool),
            connections: v.get("connections").and_then(as_int).and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0),
            priority: v.get("priority").and_then(as_int).unwrap_or(DEFAULT_PRIORITY),
            compress: v.get("compress").and_then(as_bool),
            index: v.get("index").and_then(as_bool),
            key: v.get("key").and_then(Value::as_str).map(str::trim).filter(|k| !k.is_empty()).map(String::from),
            fallback: v.get("fallback").and_then(as_bool),
        })
    }

    fn to_value(&self, password: bool) -> Value {
        let mut m = Map::new();
        m.insert("host".into(), json!(self.host));
        m.insert("username".into(), json!(self.username));
        m.insert("password".into(), json!(if password { self.password.as_str() } else { "" }));
        m.insert("port".into(), json!(self.port));
        if let Some(ssl) = self.ssl {
            m.insert("ssl".into(), json!(ssl));
        }
        if let Some(c) = self.connections {
            m.insert("connections".into(), json!(c));
        }
        m.insert("priority".into(), json!(self.priority));
        if let Some(c) = self.compress {
            m.insert("compress".into(), json!(c));
        }
        if let Some(i) = self.index {
            m.insert("index".into(), json!(i));
        }
        if let Some(k) = &self.key {
            m.insert("key".into(), json!(k));
        }
        if let Some(f) = self.fallback {
            m.insert("fallback".into(), json!(f));
        }
        Value::Object(m)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// sorted by priority, first one is tried first
    pub servers: Vec<UsenetServer>,
    pub group: String,
    pub groups: Vec<String>,
    pub remux_tiers_only: bool,
    pub index_mode: String,
    pub api_port: Option<u16>,
    pub api_host: String,
    pub api_key: Option<String>,
    pub batch_size: Option<u64>,
    pub request_size: Option<u64>,
    /// None = SPLIT_MIN_BACKLOG
    pub split_min_backlog: Option<i64>,
    /// backfill forward from this many days back (`chunks::FORWARD_START_DAY`); None = newest day first
    pub backfill_start_days_back: Option<i64>,
    /// days a group's backfill may run ahead of the slowest (`chunks::lockstep_days`); None = `chunks::LOCKSTEP_DAYS`
    pub backfill_lockstep_days: Option<i64>,
    /// PostgreSQL sessions that save releases beside the indexer's owner session (`pg::ingest::Helpers`); None or 0 =
    /// every save goes through the owner
    pub native_helper_writers: Option<usize>,
    /// read-only PostgreSQL sessions beside the owner session for the repair scan and post-processing step reads
    /// (`pg::indexer_runtime::Owner::read_only`); None = `READER_SESSIONS`, 0 = every read through the owner
    pub native_reader_sessions: Option<usize>,
    /// groups indexed at the same time, None = worked out from the connections
    pub parallel_groups: Option<usize>,
    /// compact the database every 24 hours from the indexer
    pub auto_run_compact: bool,
    /// ask every server for the parts a file's own ids name when no listing showed them (`inferred`); on unless off
    pub inferred_parts: bool,
    /// None = DEFAULT_MAX_UNSAVED_HEADERS
    pub max_unsaved_headers: Option<u64>,
    pub postprocess: PostprocessConfig,
    pub archive: ArchiveConfig,
    pub naming: NamingConfig,
    pub predb: PredbConfig,
    pub spots: SpotsConfig,
    pub category: CategoryConfig,
    pub media: MediaConfig,
    pub metrics: MetricsConfig,
    pub sealed_log: SealedLogConfig,
    pub overview_archive: OverviewArchiveConfig,
    pub freeze: FreezeConfig,
    pub shared_catalog: SharedCatalogConfig,
    pub retention: RetentionConfig,
    /// Explicit asset selection; physical verification, not configuration, grants reuse.
    pub native_assets: Option<NativeAssetsConfig>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct NativeAssetsConfig {
    pub root: String,
    pub manifest: String,
    pub whole_sha256: String,
}
impl std::fmt::Debug for NativeAssetsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeAssetsConfig { selected: true }")
    }
}
impl NativeAssetsConfig {
    fn from_value(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        Self { root: text("root"), manifest: text("manifest"), whole_sha256: text("whole_sha256") }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TvmazeConfig {
    pub enabled: bool,
    pub requests_per_minute: i64,
    pub base_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TvdbConfig {
    pub api_key: String,
    /// a subscriber's, for a user-supported key
    pub pin: String,
    pub requests_per_minute: i64,
    pub base_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmdbConfig {
    pub api_key: String,
    pub requests_per_minute: i64,
    pub base_url: Option<String>,
    pub image_base_url: Option<String>,
}

/// Ratings for the release page. Only asked when someone opens a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmdbConfig {
    pub api_key: String,
    pub requests_per_minute: i64,
    pub base_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraktConfig {
    pub client_id: String,
    pub requests_per_minute: i64,
    pub base_url: Option<String>,
}

/// The `media` object of config.toml, see the README. Every provider is off until set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaConfig {
    pub parse: bool,
    pub nfo: bool,
    pub negative_ttl_days: u32,
    pub max_titles: i64,
    /// titles a minute to fetch posters and ratings for in the background. 0: only when a release is opened
    pub details_per_minute: i64,
    pub tvmaze: TvmazeConfig,
    pub tmdb: TmdbConfig,
    pub omdb: OmdbConfig,
    pub trakt: TraktConfig,
    pub tvdb: TvdbConfig,
    pub opensubtitles: OpenSubtitlesConfig,
    pub allocine: AllocineConfig,
}

/// French groups name a release `AC<id>` after its AlloCiné page: Wikidata, then that page, say what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllocineConfig {
    pub enabled: bool,
    pub requests_per_minute: i64,
    /// Wikidata's SPARQL endpoint
    pub wikidata_url: Option<String>,
    /// allocine.fr
    pub base_url: Option<String>,
}

/// What a probed video's hash matches: opensubtitles.com's REST API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSubtitlesConfig {
    pub api_key: String,
    pub requests_per_minute: i64,
    pub base_url: Option<String>,
}

impl Default for MediaConfig {
    fn default() -> Self {
        MediaConfig {
            parse: true,
            nfo: true,
            negative_ttl_days: 30,
            max_titles: 10_000_000,
            details_per_minute: 120,
            tvmaze: TvmazeConfig { enabled: true, requests_per_minute: 90, base_url: None },
            tmdb: TmdbConfig { api_key: String::new(), requests_per_minute: 240, base_url: None, image_base_url: None },
            omdb: OmdbConfig { api_key: String::new(), requests_per_minute: 30, base_url: None },
            trakt: TraktConfig { client_id: String::new(), requests_per_minute: 120, base_url: None },
            tvdb: TvdbConfig { api_key: String::new(), pin: String::new(), requests_per_minute: 120, base_url: None },
            opensubtitles: OpenSubtitlesConfig { api_key: String::new(), requests_per_minute: 60, base_url: None },
            allocine: AllocineConfig { enabled: true, requests_per_minute: 30, wikidata_url: None, base_url: None },
        }
    }
}

impl MediaConfig {
    pub fn any_provider(&self) -> bool {
        self.tvmaze.enabled
            || !self.tmdb.api_key.is_empty()
            || !self.trakt.client_id.is_empty()
            || !self.tvdb.api_key.is_empty()
    }

    pub fn from_value(v: Option<&Value>) -> MediaConfig {
        let mut c = MediaConfig::default();
        let Some(v) = v else { return c };
        let flag = |key: &str, slot: &mut bool| {
            if let Some(b) = v.get(key).and_then(as_bool) {
                *slot = b;
            }
        };
        flag("parse", &mut c.parse);
        flag("nfo", &mut c.nfo);
        if let Some(n) = v.get("negative_ttl_days").and_then(as_int) {
            c.negative_ttl_days = n.clamp(1, 180) as u32;
        }
        if let Some(n) = v.get("max_titles").and_then(as_int) {
            c.max_titles = n.max(1_000);
        }
        if let Some(n) = v.get("details_per_minute").and_then(as_int) {
            c.details_per_minute = n.clamp(0, 600);
        }
        let rate = |o: Option<&Value>, max: i64, slot: &mut i64| {
            if let Some(n) = o.and_then(|o| o.get("requests_per_minute")).and_then(as_int) {
                // -1 is no limit, for a plan that has none
                *slot = if n == -1 { -1 } else { n.clamp(1, max) };
            }
        };
        let text = |o: Option<&Value>, key: &str| {
            o.and_then(|o| o.get(key)).and_then(Value::as_str).map(str::trim).map(String::from)
        };
        let tvmaze = v.get("tvmaze");
        if let Some(b) = tvmaze.and_then(|o| o.get("enabled")).and_then(as_bool) {
            c.tvmaze.enabled = b;
        }
        rate(tvmaze, 120, &mut c.tvmaze.requests_per_minute);
        c.tvmaze.base_url = text(tvmaze, "base_url").filter(|u| !u.is_empty());
        let tmdb = v.get("tmdb");
        c.tmdb.api_key = text(tmdb, "api_key").unwrap_or_default();
        rate(tmdb, 3_000, &mut c.tmdb.requests_per_minute);
        c.tmdb.base_url = text(tmdb, "base_url").filter(|u| !u.is_empty());
        c.tmdb.image_base_url = text(tmdb, "image_base_url").filter(|u| !u.is_empty());
        let omdb = v.get("omdb");
        c.omdb.api_key = text(omdb, "api_key").unwrap_or_default();
        rate(omdb, 600, &mut c.omdb.requests_per_minute);
        c.omdb.base_url = text(omdb, "base_url").filter(|u| !u.is_empty());
        let trakt = v.get("trakt");
        c.trakt.client_id = text(trakt, "client_id").unwrap_or_default();
        rate(trakt, 200, &mut c.trakt.requests_per_minute);
        c.trakt.base_url = text(trakt, "base_url").filter(|u| !u.is_empty());
        let tvdb = v.get("tvdb");
        c.tvdb.api_key = text(tvdb, "api_key").unwrap_or_default();
        c.tvdb.pin = text(tvdb, "pin").unwrap_or_default();
        rate(tvdb, 600, &mut c.tvdb.requests_per_minute);
        c.tvdb.base_url = text(tvdb, "base_url").filter(|u| !u.is_empty());
        let opensubtitles = v.get("opensubtitles");
        c.opensubtitles.api_key = text(opensubtitles, "api_key").unwrap_or_default();
        // their published limit is 40 in 10 s
        rate(opensubtitles, 240, &mut c.opensubtitles.requests_per_minute);
        c.opensubtitles.base_url = text(opensubtitles, "base_url").filter(|u| !u.is_empty());
        let allocine = v.get("allocine");
        if let Some(b) = allocine.and_then(|o| o.get("enabled")).and_then(as_bool) {
            c.allocine.enabled = b;
        }
        rate(allocine, 120, &mut c.allocine.requests_per_minute);
        c.allocine.wikidata_url = text(allocine, "wikidata_url").filter(|u| !u.is_empty());
        c.allocine.base_url = text(allocine, "base_url").filter(|u| !u.is_empty());
        c
    }
}

/// The file's `media` object, for the API: no keyring.
pub fn media_config() -> MediaConfig {
    read_file().map_or_else(MediaConfig::default, |v| MediaConfig::from_value(v.get("media")))
}

/// Whether the file sets a body budget, for the API: no keyring.
pub fn body_budget_set() -> bool {
    read_file().is_some_and(|v| PostprocessConfig::from_value(v.get("postprocess")).body_fetches_per_minute > 0)
}

/// The `category` object of config.json, see the README.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryConfig {
    pub enabled: bool,
    pub foreign: bool,
    pub web_dl: bool,
}

impl Default for CategoryConfig {
    fn default() -> Self {
        CategoryConfig { enabled: true, foreign: true, web_dl: false }
    }
}

impl CategoryConfig {
    fn from_value(v: Option<&Value>) -> CategoryConfig {
        let mut c = CategoryConfig::default();
        let Some(v) = v else { return c };
        let flag = |key: &str, slot: &mut bool| {
            if let Some(b) = v.get(key).and_then(as_bool) {
                *slot = b;
            }
        };
        flag("enabled", &mut c.enabled);
        flag("foreign", &mut c.foreign);
        flag("web_dl", &mut c.web_dl);
        c
    }

    pub fn options(&self) -> crate::category::Options {
        crate::category::Options { foreign: self.foreign, web_dl: self.web_dl }
    }
}

/// The `freeze` object of the config, see `frozen`: which releases move out of the shards into their frozen files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreezeConfig {
    pub enabled: bool,
    /// a complete release under this many bytes freezes; 0 turns the rule off
    pub small_bytes: i64,
    /// the small rule leaves movies and TV alone
    pub small_keeps_tv_movies: bool,
    /// a release categorized outside Movies, TV and Other freezes, complete or not
    pub not_tv_movies: bool,
    /// a post of only an NFO, mediainfo or other text, SFV or SRR files freezes: not a release of its own
    pub sidecar: bool,
    /// releases a shard's writer moves at most a tick (a second)
    pub per_tick: i64,
    /// releases the backlog walk looks at a tick, 0 turns it off
    pub backlog_per_tick: i64,
    /// how long a tick may hold the writer, milliseconds
    pub tick_ms: i64,
    /// how long a tick may take while the writer has nothing waiting, milliseconds; 0 for no such ticks
    pub idle_tick_ms: i64,
    /// below this much free disk nothing is moved, GB
    pub min_free_gb: i64,
    /// how long a release waits queued and untouched before it moves, hours
    pub wait_hours: i64,
}

impl Default for FreezeConfig {
    fn default() -> Self {
        FreezeConfig {
            enabled: true,
            small_bytes: 1 << 30,
            small_keeps_tv_movies: false,
            not_tv_movies: true,
            sidecar: true,
            per_tick: 200,
            backlog_per_tick: 2_000,
            tick_ms: 50,
            idle_tick_ms: 200,
            min_free_gb: 100,
            wait_hours: 12,
        }
    }
}

impl FreezeConfig {
    fn from_value(v: Option<&Value>) -> FreezeConfig {
        let mut c = FreezeConfig::default();
        let Some(v) = v else { return c };
        let int = |key: &str, slot: &mut i64, min: i64| {
            if let Some(n) = v.get(key).and_then(as_int).filter(|n| *n >= min) {
                *slot = n;
            }
        };
        int("small_bytes", &mut c.small_bytes, 0);
        int("per_tick", &mut c.per_tick, 1);
        int("backlog_per_tick", &mut c.backlog_per_tick, 0);
        int("tick_ms", &mut c.tick_ms, 1);
        int("idle_tick_ms", &mut c.idle_tick_ms, 0);
        int("min_free_gb", &mut c.min_free_gb, 0);
        int("wait_hours", &mut c.wait_hours, 0);
        let flag = |key: &str, slot: &mut bool| {
            if let Some(b) = v.get(key).and_then(as_bool) {
                *slot = b;
            }
        };
        flag("enabled", &mut c.enabled);
        flag("small_keeps_tv_movies", &mut c.small_keeps_tv_movies);
        flag("not_tv_movies", &mut c.not_tv_movies);
        flag("sidecar", &mut c.sidecar);
        c
    }
}

/// The `predb` object of config.json, see the README.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredbConfig {
    pub enabled: bool,
    pub sources: Vec<String>,
    pub poll_minutes: u32,
    pub page_size: u32,
    pub max_pages_per_poll: u32,
    pub max_db_mb: i64,
    pub request_delay_ms: u64,
    pub timeout_secs: u64,
    pub history_pages: u32,
    pub late_per_second: i64,
}

impl Default for PredbConfig {
    fn default() -> Self {
        PredbConfig {
            enabled: false,
            sources: Vec::new(),
            poll_minutes: 5,
            page_size: 100,
            max_pages_per_poll: 3,
            max_db_mb: 8192,
            request_delay_ms: 1000,
            timeout_secs: 15,
            history_pages: 0,
            late_per_second: 1,
        }
    }
}

impl PredbConfig {
    fn from_value(v: Option<&Value>) -> PredbConfig {
        let mut c = PredbConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(list) = v.get("sources").and_then(Value::as_array) {
            c.sources = list.iter().filter_map(Value::as_str).map(String::from).collect();
        }
        let int = |key: &str, min: i64, max: i64| v.get(key).and_then(as_int).map(|n| n.clamp(min, max));
        if let Some(n) = int("poll_minutes", 1, 1_440) {
            c.poll_minutes = n as u32;
        }
        if let Some(n) = int("page_size", 1, 100) {
            c.page_size = n as u32;
        }
        if let Some(n) = int("max_pages_per_poll", 1, 20) {
            c.max_pages_per_poll = n as u32;
        }
        if let Some(n) = int("max_db_mb", 64, i64::MAX) {
            c.max_db_mb = n;
        }
        if let Some(n) = int("request_delay_ms", 250, 60_000) {
            c.request_delay_ms = n as u64;
        }
        if let Some(n) = int("timeout_secs", 1, 120) {
            c.timeout_secs = n as u64;
        }
        if let Some(n) = int("history_pages", 0, 1_000_000) {
            c.history_pages = n as u32;
        }
        if let Some(n) = int("late_per_second", 0, 1_000) {
            c.late_per_second = n;
        }
        c
    }
}

/// The `spots` object of config.toml: Spotnet spots of movies and TV, read from `free.pt` (`spotnet::ingest`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotsConfig {
    pub enabled: bool,
    pub poll_minutes: u32,
    /// how far back the first pass reads, in `free.pt` articles (about 340 a day)
    pub first_articles: u64,
    /// spots fetched whole in one pass at most; the rest wait for the next
    pub per_pass: usize,
    /// spots fetched at once; comments' texts are read at a quarter of it
    pub concurrency: usize,
    /// read the comments (`free.usenet`) and spam reports (`free.willey`) on the spots kept
    pub comments: bool,
    /// how far back the first pass reads comments and reports, in days: about as far as `first_articles` reads spots
    pub comment_days: u32,
    /// comments whose text is read in one pass at most; the rest wait for the next
    pub comments_per_pass: usize,
    /// the Spotnet blacklist of spotters, read once a day (`spotnet::blacklist`); empty for none
    pub blacklist_url: String,
}

impl Default for SpotsConfig {
    fn default() -> Self {
        SpotsConfig {
            enabled: true,
            poll_minutes: 15,
            first_articles: 20_000,
            per_pass: 200,
            concurrency: 16,
            comments: true,
            comment_days: 60,
            comments_per_pass: 2_000,
            blacklist_url: crate::spotnet::blacklist::DEFAULT_URL.to_string(),
        }
    }
}

impl SpotsConfig {
    fn from_value(v: Option<&Value>) -> SpotsConfig {
        let mut c = SpotsConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        let int = |key: &str, min: i64, max: i64| v.get(key).and_then(as_int).map(|n| n.clamp(min, max));
        if let Some(n) = int("poll_minutes", 1, 1_440) {
            c.poll_minutes = n as u32;
        }
        if let Some(n) = int("first_articles", 0, 10_000_000) {
            c.first_articles = n as u64;
        }
        if let Some(n) = int("per_pass", 1, 10_000) {
            c.per_pass = n as usize;
        }
        if let Some(n) = int("concurrency", 1, 64) {
            c.concurrency = n as usize;
        }
        if let Some(b) = v.get("comments").and_then(as_bool) {
            c.comments = b;
        }
        if let Some(n) = int("comment_days", 1, 3_650) {
            c.comment_days = n as u32;
        }
        if let Some(n) = int("comments_per_pass", 1, 100_000) {
            c.comments_per_pass = n as usize;
        }
        if let Some(url) = v.get("blacklist_url").and_then(|u| u.as_str()) {
            c.blacklist_url = url.trim().to_string();
        }
        c
    }
}

/// The `sealed_log` object of config.toml, see the README. Off unless it has an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedLogConfig {
    /// host:port of the `sealed-log` service, empty for none
    pub addr: String,
    /// move sealed articles there while indexing
    pub offload: bool,
    /// the most the move sends a second
    pub offload_mb_per_second: u64,
}

impl Default for SealedLogConfig {
    fn default() -> Self {
        SealedLogConfig { addr: String::new(), offload: false, offload_mb_per_second: 50 }
    }
}

impl SealedLogConfig {
    fn from_value(v: Option<&Value>) -> SealedLogConfig {
        let mut c = SealedLogConfig::default();
        let Some(v) = v else { return c };
        if let Some(a) = v.get("addr").and_then(Value::as_str) {
            c.addr = a.to_string();
        }
        if let Some(b) = v.get("offload").and_then(as_bool) {
            c.offload = b;
        }
        if let Some(n) = v.get("offload_mb_per_second").and_then(as_int).and_then(|n| u64::try_from(n).ok()) {
            c.offload_mb_per_second = n.max(1);
        }
        c
    }
}

/// The `overview_archive` object of config.toml (`crate::overview_archive`): every fetched XOVER row kept outside
/// SQLite, compressed. Off unless enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverviewArchiveConfig {
    pub enabled: bool,
    /// where it lives, `overview` next to the databases unless set (a relative path is taken from there too)
    pub dir: String,
    /// segments per group kept hot (fast to read); older ones are zstd compressed
    pub keep_hot: usize,
    pub zstd_level: i32,
}

impl Default for OverviewArchiveConfig {
    fn default() -> Self {
        OverviewArchiveConfig { enabled: false, dir: String::new(), keep_hot: 2, zstd_level: 9 }
    }
}

impl OverviewArchiveConfig {
    fn from_value(v: Option<&Value>) -> OverviewArchiveConfig {
        let mut c = OverviewArchiveConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(d) = v.get("dir").and_then(Value::as_str) {
            c.dir = d.trim().to_string();
        }
        if let Some(n) = v.get("keep_hot").and_then(as_int).and_then(|n| usize::try_from(n).ok()) {
            c.keep_hot = n.min(1_000_000);
        }
        if let Some(n) = v.get("zstd_level").and_then(as_int) {
            c.zstd_level = n.clamp(1, 22) as i32;
        }
        c
    }

    pub fn root(&self) -> std::path::PathBuf {
        // a relative dir is next to the databases, soo the indexer and the CLI agree whatever their cwd
        let dir = std::path::PathBuf::from(&self.dir);
        if self.dir.is_empty() {
            crate::paths::app_dir().join("overview")
        } else if dir.is_absolute() {
            dir
        } else {
            crate::paths::app_dir().join(dir)
        }
    }
}

/// The `header_store` object of config.toml (`crate::nxv_store`): the rolling sub-day segment header store that
/// keeps overview lines obfuscated per article for a while, and the linker that reads them to tie uploads back
/// together across groups. Off unless enabled. (A `linker` key from when the old SQLite linker was the other choice is ignored.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderStoreConfig {
    pub enabled: bool,
    /// where it lives, `header-store` next to the databases unless set (a relative path is taken from there too)
    pub dir: String,
}

impl HeaderStoreConfig {
    fn from_value(v: Option<&Value>) -> HeaderStoreConfig {
        let mut c = HeaderStoreConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(d) = v.get("dir").and_then(Value::as_str) {
            c.dir = d.trim().to_string();
        }
        c
    }

    pub fn root(&self) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(&self.dir);
        if self.dir.is_empty() {
            crate::paths::app_dir().join("header-store")
        } else if dir.is_absolute() {
            dir
        } else {
            crate::paths::app_dir().join(dir)
        }
    }
}

/// Default rolling retention window (hours) shared by `[article_store]` and `[header_store]`,
/// calibrated with safety margin above single-release P95/P99 article posting spans.
pub const DEFAULT_ROLLING_RETENTION_HOURS: f64 = 8.0;
pub const DEFAULT_HEADER_STORE_RETENTION_HOURS: f64 = DEFAULT_ROLLING_RETENTION_HOURS;
pub const DEFAULT_ARTICLE_STORE_RETENTION_HOURS: f64 = DEFAULT_ROLLING_RETENTION_HOURS;
pub const DEFAULT_SEGMENT_HOURS: f64 = 1.0;
pub const DEFAULT_SEGMENT_SECS: i64 = 3600;
pub const MIN_SEGMENT_SECS: i64 = 300;
pub const MAX_SEGMENT_SECS: i64 = 43_200;
pub const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 60;

fn as_f64(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

fn segment_secs_from(v: Option<&Value>) -> i64 {
    let Some(hours) = v.and_then(|v| v.get("segment_hours")).and_then(as_f64) else {
        return DEFAULT_SEGMENT_SECS;
    };
    if hours <= 0.0 {
        return DEFAULT_SEGMENT_SECS;
    }
    (hours * 3600.0).round().clamp(MIN_SEGMENT_SECS as f64, MAX_SEGMENT_SECS as f64) as i64
}

/// The `article_store` object of config.toml (`crate::article_local`): the local segmented `.nxv` store that holds
/// each release's articles (message ids, parts, sizes) so PostgreSQL keeps only releases and files. Off unless enabled.
/// The catalogue's counts are of the articles in it: once on, it stays on, and losing the store means a new catalogue.
#[derive(Clone, Debug, PartialEq)]
pub struct ArticleStoreConfig {
    pub enabled: bool,
    /// where it lives, `article-store` next to the databases unless set (a relative path is taken from there too)
    pub dir: String,
    /// calibrated rolling retention window in hours (default 8.0; 0 or less disables age expiry)
    pub retention_hours: f64,
    /// sub-day segment bucket duration in hours (default 1.0, clamped 5m..=12h -> 300..=43_200 seconds)
    pub segment_hours: f64,
    /// rolling expiry check interval in seconds (default 60, clamped 10..=86_400)
    pub sweep_interval_secs: u64,
}

impl Eq for ArticleStoreConfig {}

impl Default for ArticleStoreConfig {
    fn default() -> Self {
        ArticleStoreConfig {
            enabled: false,
            dir: String::new(),
            retention_hours: DEFAULT_ARTICLE_STORE_RETENTION_HOURS,
            segment_hours: DEFAULT_SEGMENT_HOURS,
            sweep_interval_secs: DEFAULT_SWEEP_INTERVAL_SECS,
        }
    }
}

impl ArticleStoreConfig {
    fn from_value(v: Option<&Value>) -> ArticleStoreConfig {
        let mut c = ArticleStoreConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(d) = v.get("dir").and_then(Value::as_str) {
            c.dir = d.trim().to_string();
        }
        if let Some(hours) = v.get("retention_hours").and_then(as_f64) {
            c.retention_hours = hours.max(0.0);
        }
        if let Some(hours) = v.get("segment_hours").and_then(as_f64)
            && hours > 0.0
        {
            c.segment_hours = hours.clamp(MIN_SEGMENT_SECS as f64 / 3600.0, MAX_SEGMENT_SECS as f64 / 3600.0);
        }
        if let Some(n) = v.get("sweep_interval_secs").and_then(as_int) {
            c.sweep_interval_secs = u64::try_from(n.clamp(10, 86_400)).unwrap_or(DEFAULT_SWEEP_INTERVAL_SECS);
        }
        // Legacy SQLite vacuum keys (`auto_vacuum`, `convert_legacy_vacuum`, `vacuum_interval_secs`,
        // `vacuum_pages_per_pass`, `vacuum_min_free_pages`) are ignored cleanly if present in old config.toml files.
        c
    }

    pub fn retention(&self) -> Option<std::time::Duration> {
        (self.retention_hours.is_finite() && self.retention_hours > 0.0)
            .then(|| std::time::Duration::from_secs_f64(self.retention_hours * 3600.0))
    }

    pub fn segment_secs(&self) -> i64 {
        if !self.segment_hours.is_finite() || self.segment_hours <= 0.0 {
            return DEFAULT_SEGMENT_SECS;
        }
        (self.segment_hours * 3600.0).round().clamp(MIN_SEGMENT_SECS as f64, MAX_SEGMENT_SECS as f64) as i64
    }

    pub fn root(&self) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(&self.dir);
        if self.dir.is_empty() {
            crate::paths::app_dir().join("article-store")
        } else if dir.is_absolute() {
            dir
        } else {
            crate::paths::app_dir().join(dir)
        }
    }
}

fn remux_mode(root: &Value) -> bool {
    root.get("remux_tiers_only").and_then(as_bool).unwrap_or(false)
}

pub(crate) fn remux_tiers_only() -> bool {
    read_file().as_ref().is_some_and(remux_mode)
}

// Never let an unlimited age or a day-sized segment defeat rolling
// retention in remux mode. Preserve shorter operator-selected windows.
fn remux_hours(hours: f64) -> f64 {
    if hours > 0.0 { hours.min(8.0) } else { 8.0 }
}

fn article_settings(root: &Value) -> ArticleStoreConfig {
    let mut cfg = ArticleStoreConfig::from_value(root.get("article_store"));
    if remux_mode(root) {
        cfg.retention_hours = remux_hours(cfg.retention_hours);
        cfg.segment_hours = cfg.segment_hours.min(1.0);
        cfg.sweep_interval_secs = cfg.sweep_interval_secs.min(60);
    }
    cfg
}

/// The file's `article_store` object: no keyring.
pub fn article_store_config() -> ArticleStoreConfig {
    read_file().as_ref().map_or_else(ArticleStoreConfig::default, article_settings)
}

fn parse_positive_hours(v: Option<&Value>) -> Option<f64> {
    as_f64(v?).filter(|&n| n > 0.0)
}

/// Background catalog retention (`[retention]` in config.toml): all age windows default to `None` (disabled).
#[derive(Clone, Debug, PartialEq)]
pub struct RetentionConfig {
    pub dead_incomplete_hours: Option<f64>,
    pub unnamed_after_hours: Option<f64>,
    pub processed_complete_hours: Option<f64>,
    pub interval_secs: u64,
    pub batch_size: usize,
}

impl Eq for RetentionConfig {}

impl Default for RetentionConfig {
    fn default() -> Self {
        RetentionConfig {
            dead_incomplete_hours: None,
            unnamed_after_hours: None,
            processed_complete_hours: None,
            interval_secs: 60,
            batch_size: 1000,
        }
    }
}

impl RetentionConfig {
    fn from_value(v: Option<&Value>) -> RetentionConfig {
        let mut c = RetentionConfig::default();
        let Some(v) = v else { return c };
        c.dead_incomplete_hours = parse_positive_hours(v.get("dead_incomplete_hours"));
        c.unnamed_after_hours = parse_positive_hours(v.get("unnamed_after_hours"));
        c.processed_complete_hours = parse_positive_hours(v.get("processed_complete_hours"));
        if let Some(n) = v.get("interval_secs").and_then(as_int) {
            c.interval_secs = u64::try_from(n.clamp(10, 86_400)).unwrap_or(60);
        }
        if let Some(n) = v.get("batch_size").and_then(as_int) {
            c.batch_size = usize::try_from(n.clamp(10, 10_000)).unwrap_or(1000);
        }
        c
    }

    pub fn enabled(&self) -> bool {
        self.dead_incomplete_hours.is_some()
            || self.unnamed_after_hours.is_some()
            || self.processed_complete_hours.is_some()
    }

    fn to_value(&self) -> Value {
        let mut m = Map::new();
        if let Some(h) = self.dead_incomplete_hours {
            m.insert("dead_incomplete_hours".into(), json!(h));
        }
        if let Some(h) = self.unnamed_after_hours {
            m.insert("unnamed_after_hours".into(), json!(h));
        }
        if let Some(h) = self.processed_complete_hours {
            m.insert("processed_complete_hours".into(), json!(h));
        }
        m.insert("interval_secs".into(), json!(self.interval_secs));
        m.insert("batch_size".into(), json!(self.batch_size));
        Value::Object(m)
    }
}

/// The file's `[retention]` object: no keyring.
pub fn retention_config() -> RetentionConfig {
    read_file().map_or_else(RetentionConfig::default, |v| RetentionConfig::from_value(v.get("retention")))
}

/// How long the header store keeps a segment file after its last write (`header_store.retention_hours`, default 8;
/// 0 or less keeps everything). Read apart from `HeaderStoreConfig` so a change doesn't restart the indexer's store.
pub fn header_store_retention() -> Option<std::time::Duration> {
    header_retention(&read_file().unwrap_or_default())
}

fn header_retention(root: &Value) -> Option<std::time::Duration> {
    let table = root.get("header_store");
    if remux_mode(root) {
        let hours = table.and_then(|t| t.get("retention_hours")).and_then(as_f64).unwrap_or_default();
        return Some(std::time::Duration::from_secs_f64(remux_hours(hours) * 3600.0));
    }
    header_store_retention_from(table)
}

fn header_store_retention_from(v: Option<&Value>) -> Option<std::time::Duration> {
    let hours = match v.and_then(|v| v.get("retention_hours")) {
        None | Some(Value::Null) => DEFAULT_HEADER_STORE_RETENTION_HOURS,
        Some(v) => as_f64(v).unwrap_or(DEFAULT_HEADER_STORE_RETENTION_HOURS),
    };
    (hours.is_finite() && hours > 0.0).then(|| std::time::Duration::from_secs_f64(hours * 3600.0))
}

/// Sub-day segment bucket duration in seconds for the header store (`header_store.segment_hours`, default 1.0h,
/// clamped 5m..=12h). Read apart from `HeaderStoreConfig` so its shape remains invariant.
pub fn header_store_segment_secs() -> i64 {
    let root = read_file().unwrap_or_default();
    let secs = header_store_segment_secs_from(root.get("header_store"));
    if remux_mode(&root) { secs.min(3600) } else { secs }
}

fn header_store_segment_secs_from(v: Option<&Value>) -> i64 {
    segment_secs_from(v)
}

/// The file's `header_store` object: no keyring.
pub fn header_store_config() -> HeaderStoreConfig {
    read_file().map_or_else(HeaderStoreConfig::default, |v| HeaderStoreConfig::from_value(v.get("header_store")))
}

/// The `indexing` object of config.toml: which servers a group is read from. With `ranked` (or a `prefer` list) a group
/// goes to the best server that carries it and fails over down the list, instead of being spread over every server
/// by a hash; `time_cursors` starts a group on a server it hasn't been reading at the time already read, not at the
/// newest article. All off by default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexingConfig {
    pub ranked: bool,
    /// hosts best first; servers not named follow, the most connections first
    pub prefer: Vec<String>,
    /// group -> hosts never asked for it
    pub ban: Vec<(String, Vec<String>)>,
    pub time_cursors: bool,
}

impl IndexingConfig {
    fn from_value(v: Option<&Value>) -> IndexingConfig {
        let mut c = IndexingConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("ranked").and_then(as_bool) {
            c.ranked = b;
        }
        if let Some(list) = v.get("prefer").and_then(Value::as_array) {
            c.prefer = list
                .iter()
                .filter_map(Value::as_str)
                .map(|h| h.trim().to_lowercase())
                .filter(|h| !h.is_empty())
                .collect();
        }
        if let Some(map) = v.get("ban").and_then(Value::as_object) {
            for (group, hosts) in map {
                let hosts: Vec<String> = match hosts {
                    Value::Array(a) => a.iter().filter_map(Value::as_str).map(|h| h.trim().to_lowercase()).collect(),
                    Value::String(h) => vec![h.trim().to_lowercase()],
                    _ => Vec::new(),
                };
                if !hosts.is_empty() {
                    c.ban.push((group.trim().to_string(), hosts));
                }
            }
        }
        if let Some(b) = v.get("time_cursors").and_then(as_bool) {
            c.time_cursors = b;
        }
        c
    }

    /// whether groups go to servers by rank (`ranked`, or a `prefer` list given)
    pub fn ranks(&self) -> bool {
        self.ranked || !self.prefer.is_empty()
    }
}

/// The file's `indexing` object: no keyring.
pub fn indexing_config() -> IndexingConfig {
    read_file().map_or_else(IndexingConfig::default, |v| IndexingConfig::from_value(v.get("indexing")))
}

/// The file's `overview_archive` object: no keyring.
pub fn overview_archive_config() -> OverviewArchiveConfig {
    read_file()
        .map_or_else(OverviewArchiveConfig::default, |v| OverviewArchiveConfig::from_value(v.get("overview_archive")))
}

/// The `shared_catalog` object of config.toml: a Postgres copy of every shard's release-level tables
/// (`crate::shared_catalog`). Off unless it's enabled and has a url.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedCatalogConfig {
    pub enabled: bool,
    /// a Postgres connection string, `host=... port=... user=... password=... dbname=...` or `postgresql://...`
    pub url: String,
    /// changes a batch takes from one shard's outbox at most
    pub batch: usize,
    /// how long the publisher rests when every outbox is empty, milliseconds
    pub interval_ms: u64,
    /// the connection isn't encrypted: without this, only a loopback or private network address is used
    pub allow_plaintext: bool,
    /// lookups across shards read the catalog instead of every shard, falling back to the shards when it can't
    /// answer (`shared_catalog::reader`)
    pub reads: bool,
}

impl Default for SharedCatalogConfig {
    fn default() -> Self {
        SharedCatalogConfig {
            enabled: false,
            url: String::new(),
            batch: 5_000,
            interval_ms: 1_000,
            allow_plaintext: false,
            reads: false,
        }
    }
}

impl SharedCatalogConfig {
    fn from_value(v: Option<&Value>) -> SharedCatalogConfig {
        let mut c = SharedCatalogConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(u) = v.get("url").and_then(Value::as_str) {
            c.url = u.to_string();
        }
        if let Some(n) = v.get("batch").and_then(as_int).and_then(|n| usize::try_from(n).ok()) {
            c.batch = n.clamp(1, 100_000);
        }
        if let Some(n) = v.get("interval_ms").and_then(as_int).and_then(|n| u64::try_from(n).ok()) {
            c.interval_ms = n.clamp(50, 60_000);
        }
        if let Some(b) = v.get("allow_plaintext").and_then(as_bool) {
            c.allow_plaintext = b;
        }
        if let Some(b) = v.get("reads").and_then(as_bool) {
            c.reads = b;
        }
        c
    }

    pub fn is_on(&self) -> bool {
        self.enabled && !self.url.is_empty()
    }
}

/// The file's PostgreSQL storage object. Callers must validate its destination before use.
pub fn storage_config() -> crate::pg::StorageConfig {
    read_file()
        .map_or_else(crate::pg::StorageConfig::default, |v| crate::pg::StorageConfig::from_value(v.get("storage")))
}

/// Checked backend selection never treats an unreadable or malformed config
/// as SQLite. The binary uses this same boundary before catalog maintenance.
pub fn checked_storage_config() -> Result<crate::pg::StorageConfig, String> {
    checked_storage_config_in(&crate::paths::app_dir())
}

fn checked_storage_config_in(dir: &Path) -> Result<crate::pg::StorageConfig, String> {
    // symlink_metadata observes the selected entry itself. A dangling TOML
    // symlink must not silently select JSON or an implicit destination instead.
    for name in ["config.toml", "config.json"] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => return checked_storage_config_at(&path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err("storage configuration unavailable".into()),
        }
    }
    Err("PostgreSQL storage configuration required".into())
}

fn checked_storage_config_at(path: &Path) -> Result<crate::pg::StorageConfig, String> {
    // Once an entry was observed, even its disappearance is an error.
    let text = fs::read_to_string(path).map_err(|_| "storage configuration unavailable".to_string())?;
    let value = parse_config(path, &text).map_err(|_| "storage configuration unavailable".to_string())?;
    if !value.is_object() {
        return Err("storage configuration unavailable".into());
    }
    if let Some(storage) = value.get("storage")
        && (!storage.is_object()
            || ["backend", "url", "schema"].iter().any(|key| storage.get(*key).is_some_and(|value| !value.is_string()))
            || storage.get("max_connections").is_some_and(|value| value.as_i64().is_none())
            || storage.get("allow_plaintext").is_some_and(|value| !value.is_boolean()))
    {
        return Err("storage configuration unavailable".into());
    }
    let storage = crate::pg::StorageConfig::from_value(value.get("storage"));
    storage.check().map_err(|_| "storage configuration unavailable".to_string())?;
    Ok(storage)
}

/// The file's `shared_catalog` object, for the fill and check commands: no keyring.
pub fn shared_catalog_config() -> SharedCatalogConfig {
    read_file().map_or_else(SharedCatalogConfig::default, |v| SharedCatalogConfig::from_value(v.get("shared_catalog")))
}

/// The file's `sealed_log` object, for anything that reads articles: no keyring.
pub fn sealed_log_config() -> SealedLogConfig {
    read_file().map_or_else(SealedLogConfig::default, |v| SealedLogConfig::from_value(v.get("sealed_log")))
}

/// The file's `metrics` object, for the web ui's stats page: no keyring.
pub fn metrics_config() -> MetricsConfig {
    read_file().map_or_else(MetricsConfig::default, |v| MetricsConfig::from_value(v.get("metrics")))
}

/// The `metrics` object of config.toml, see the README. Off unless asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricsConfig {
    pub enabled: bool,
    pub host: String,
    pub indexer_port: u16,
    pub api_port: u16,
    /// seconds between walks over every release, at least 4 times as long as the last walk took
    pub catalog_every_secs: u64,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        MetricsConfig {
            enabled: false,
            host: "127.0.0.1".into(),
            indexer_port: 9092,
            api_port: 9093,
            catalog_every_secs: 1800,
        }
    }
}

impl MetricsConfig {
    fn from_value(v: Option<&Value>) -> MetricsConfig {
        let mut c = MetricsConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(host) = v.get("host").and_then(Value::as_str).filter(|h| !h.is_empty()) {
            c.host = host.to_string();
        }
        let port = |key: &str| v.get(key).and_then(as_int).and_then(|n| u16::try_from(n).ok());
        if let Some(p) = port("indexer_port") {
            c.indexer_port = p;
        }
        if let Some(p) = port("api_port") {
            c.api_port = p;
        }
        if let Some(n) = v.get("catalog_every_secs").and_then(as_int).and_then(|n| u64::try_from(n).ok()) {
            c.catalog_every_secs = n.max(60);
        }
        c
    }
}

/// The `naming` object of config.json, see the README.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamingConfig {
    pub enabled: bool,
    pub nfo_step: bool,
}

impl Default for NamingConfig {
    fn default() -> Self {
        NamingConfig { enabled: true, nfo_step: true }
    }
}

impl NamingConfig {
    fn from_value(v: Option<&Value>) -> NamingConfig {
        let mut c = NamingConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(b) = v.get("nfo_step").and_then(as_bool) {
            c.nfo_step = b;
        }
        c
    }
}

/// The `archive` object of config.json, see the README.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveConfig {
    pub enabled: bool,
    pub max_bodies_per_release: i64,
    pub probe_files: i64,
    pub probes_per_minute: i64,
    pub max_names_mb: i64,
    /// a release's pictures are all read as it's processed when it has at most this many, all together at most
    /// `pictures_auto_max_mb`; past either, only its thumbnail or cover is, and the page offers each of the rest
    pub pictures_auto_max: i64,
    pub pictures_auto_max_mb: i64,
    /// the most articles one picture asked for on the page may take: at most 64, what one release's run may fetch
    /// (`postprocess.bodies_per_release`) by default
    pub picture_max_parts: i64,
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        ArchiveConfig {
            enabled: true,
            max_bodies_per_release: 16,
            probe_files: 8,
            probes_per_minute: 600,
            max_names_mb: 16_384,
            pictures_auto_max: 12,
            pictures_auto_max_mb: 16,
            picture_max_parts: 64,
        }
    }
}

impl ArchiveConfig {
    fn from_value(v: Option<&Value>) -> ArchiveConfig {
        let mut c = ArchiveConfig::default();
        let Some(v) = v else { return c };
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        let int = |key: &str, min: i64, max: i64, slot: &mut i64| {
            if let Some(n) = v.get(key).and_then(as_int) {
                *slot = n.clamp(min, max);
            }
        };
        int("max_bodies_per_release", 1, 16, &mut c.max_bodies_per_release);
        int("probe_files", 0, 8, &mut c.probe_files);
        int("probes_per_minute", 12, 600, &mut c.probes_per_minute);
        int("max_names_mb", 64, i64::MAX, &mut c.max_names_mb);
        int("pictures_auto_max", 0, 1_000, &mut c.pictures_auto_max);
        int("pictures_auto_max_mb", 0, 1_024, &mut c.pictures_auto_max_mb);
        int("picture_max_parts", 1, 64, &mut c.picture_max_parts);
        c
    }
}

/// A group's own floors, taken over the global ones when higher.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupRule {
    pub min_size_bytes: i64,
    pub min_files: i64,
}

/// The `postprocess` object of config.json, see the README. Each key has a
/// default, and a bad value reads as absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostprocessConfig {
    pub enabled: bool,
    pub workers: usize,
    pub settle_secs: i64,
    pub complete_settle_secs: i64,
    pub min_size_bytes: i64,
    pub min_files: i64,
    pub reject_par2_only: bool,
    pub group_rules: HashMap<String, GroupRule>,
    pub backlog_per_second: i64,
    pub body_fetches_per_minute: i64,
    pub body_connections: usize,
    /// net claims of one shard running at once, each a few releases one after another
    pub net_claims_per_shard: usize,
    pub body_min_size_bytes: i64,
    pub body_max_size_bytes: i64,
    pub body_max_bytes: i64,
    pub bodies_per_release: i64,
    pub min_completion_percent: i64,
    pub dead_after_secs: i64,
    pub max_attempts: i64,
    /// a body's time limit on each server it asks: asking eight servers can take eight of these
    pub body_timeout_secs: i64,
    /// how many times more a body asks a server that timed out or failed on it (not one that said it hasnt it)
    pub body_retries: i64,
}

impl Default for PostprocessConfig {
    fn default() -> Self {
        PostprocessConfig {
            enabled: true,
            workers: 2,
            settle_secs: 7200,
            complete_settle_secs: 900,
            min_size_bytes: 0,
            min_files: 1,
            reject_par2_only: false,
            group_rules: HashMap::new(),
            backlog_per_second: 2000,
            body_fetches_per_minute: 3000,
            body_connections: 4,
            net_claims_per_shard: 24,
            body_min_size_bytes: 0,
            body_max_size_bytes: 0,
            body_max_bytes: 16 << 20,
            bodies_per_release: 64,
            min_completion_percent: 0,
            dead_after_secs: 172_800,
            max_attempts: 5,
            body_timeout_secs: 60,
            body_retries: crate::nntp::BODY_RETRIES as i64,
        }
    }
}

impl PostprocessConfig {
    fn from_value(v: Option<&Value>) -> PostprocessConfig {
        let mut c = PostprocessConfig::default();
        let Some(v) = v else { return c };
        let int = |key: &str, slot: &mut i64, min: i64| {
            if let Some(n) = v.get(key).and_then(as_int).filter(|n| *n >= min) {
                *slot = n;
            }
        };
        int("settle_secs", &mut c.settle_secs, 0);
        int("complete_settle_secs", &mut c.complete_settle_secs, 0);
        int("min_size_bytes", &mut c.min_size_bytes, 0);
        int("min_files", &mut c.min_files, 0);
        int("backlog_per_second", &mut c.backlog_per_second, 0);
        int("body_fetches_per_minute", &mut c.body_fetches_per_minute, 0);
        int("body_min_size_bytes", &mut c.body_min_size_bytes, 0);
        int("body_max_size_bytes", &mut c.body_max_size_bytes, 0);
        int("body_max_bytes", &mut c.body_max_bytes, 1);
        int("bodies_per_release", &mut c.bodies_per_release, 0);
        int("min_completion_percent", &mut c.min_completion_percent, 0);
        int("dead_after_secs", &mut c.dead_after_secs, 0);
        int("max_attempts", &mut c.max_attempts, 1);
        int("body_timeout_secs", &mut c.body_timeout_secs, 1);
        int("body_retries", &mut c.body_retries, 0);
        c.settle_secs = c.settle_secs.max(1);
        c.complete_settle_secs = c.complete_settle_secs.max(1);
        c.min_completion_percent = c.min_completion_percent.min(100);
        let count = |key: &str, slot: &mut usize| {
            if let Some(n) = v.get(key).and_then(as_int).filter(|n| *n > 0) {
                *slot = n as usize;
            }
        };
        count("workers", &mut c.workers);
        count("body_connections", &mut c.body_connections);
        count("net_claims_per_shard", &mut c.net_claims_per_shard);
        if let Some(b) = v.get("enabled").and_then(as_bool) {
            c.enabled = b;
        }
        if let Some(b) = v.get("reject_par2_only").and_then(as_bool) {
            c.reject_par2_only = b;
        }
        if let Some(rules) = v.get("group_rules").and_then(Value::as_object) {
            for (group, rule) in rules {
                let field = |key: &str| rule.get(key).and_then(as_int).filter(|n| *n >= 0).unwrap_or(0);
                c.group_rules.insert(
                    group.clone(),
                    GroupRule { min_size_bytes: field("min_size_bytes"), min_files: field("min_files") },
                );
            }
        }
        c
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            servers: Vec::new(),
            group: String::new(),
            groups: Vec::new(),
            remux_tiers_only: false,
            index_mode: "dynamic".into(),
            api_port: None,
            api_host: DEFAULT_API_HOST.into(),
            api_key: None,
            batch_size: None,
            request_size: None,
            split_min_backlog: None,
            backfill_start_days_back: None,
            backfill_lockstep_days: None,
            native_helper_writers: None,
            native_reader_sessions: None,
            parallel_groups: None,
            auto_run_compact: false,
            inferred_parts: true,
            max_unsaved_headers: None,
            postprocess: PostprocessConfig::default(),
            archive: ArchiveConfig::default(),
            naming: NamingConfig::default(),
            metrics: MetricsConfig::default(),
            sealed_log: SealedLogConfig::default(),
            overview_archive: OverviewArchiveConfig::default(),
            shared_catalog: SharedCatalogConfig::default(),
            retention: RetentionConfig::default(),
            native_assets: None,
            predb: PredbConfig::default(),
            spots: SpotsConfig::default(),
            category: CategoryConfig::default(),
            media: MediaConfig::default(),
            freeze: FreezeConfig::default(),
        }
    }
}

impl Config {
    pub fn api_port(&self) -> u16 {
        self.api_port.unwrap_or(DEFAULT_API_PORT)
    }

    pub fn batch_size(&self) -> u64 {
        self.batch_size.unwrap_or(DEFAULT_BATCH_SIZE).max(1)
    }

    /// Groups indexed at once on each server, given each indexing server's
    /// connections: one group per `CONNECTIONS_PER_GROUP` connections, or
    /// `parallel_groups` shared out by connections. Every server gets at least one.
    pub fn workers_per_server(&self, connections: &[usize]) -> Vec<usize> {
        if connections.is_empty() {
            return Vec::new();
        }

        let Some(total) = self.parallel_groups else {
            return connections.iter().map(|c| (c / CONNECTIONS_PER_GROUP).clamp(1, MAX_PARALLEL_GROUPS)).collect();
        };

        let total = total.clamp(connections.len(), MAX_PARALLEL_GROUPS);
        let sum: usize = connections.iter().sum::<usize>().max(1);

        // largest remainder, at least one each
        let mut shares: Vec<(usize, usize, usize)> =
            connections.iter().enumerate().map(|(i, c)| (i, (total * c / sum).max(1), (total * c) % sum)).collect();
        let mut given: usize = shares.iter().map(|s| s.1).sum();

        shares.sort_by_key(|s| std::cmp::Reverse(s.2));
        let n = shares.len();
        let mut k = 0;
        while given < total {
            shares[k % n].1 += 1;
            given += 1;
            k += 1;
        }

        shares.sort_by_key(|s| s.0);
        shares.into_iter().map(|s| s.1).collect()
    }

    pub fn request_size(&self) -> u64 {
        self.request_size.unwrap_or(DEFAULT_REQUEST_SIZE).max(1)
    }

    /// headers the indexer fetches ahead of saving them, over every group at
    /// once: what the pool takes of the setting (`nntp::unsaved_cap`)
    pub fn max_unsaved_headers(&self) -> usize {
        let n = self.max_unsaved_headers.unwrap_or(DEFAULT_MAX_UNSAVED_HEADERS);
        crate::nntp::unsaved_cap(usize::try_from(n).unwrap_or(usize::MAX))
    }

    /// article numbers of backfill left before a group's backfill is split
    /// over every server that carries it
    pub fn split_min_backlog(&self) -> i64 {
        self.split_min_backlog.unwrap_or(SPLIT_MIN_BACKLOG).max(1)
    }

    /// the highest priority server
    pub fn primary(&self) -> Option<&UsenetServer> {
        self.servers.first()
    }

    /// `news.a.com` or `news.a.com (+2 fallback)`
    pub fn servers_label(&self) -> String {
        match self.servers.len() {
            0 => String::new(),
            1 => self.servers[0].host.clone(),
            n => format!("{} (+{} fallback)", self.servers[0].host, n - 1),
        }
    }

    /// stable sort: equal priorities keep their order from the file
    pub fn sort_servers(&mut self) {
        self.servers.sort_by_key(|s| s.priority);
    }

    /// Returns any `(host:port)` keys that appear more than once with the same `(host, port, username)`
    /// (and no distinct `key`), such as `news.newshosting.com` listed twice in a provider config,
    /// which would otherwise open double the account's permitted connections and trigger `502`/`482` refusals.
    pub fn duplicate_servers(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut duplicates = Vec::new();
        for s in &self.servers {
            let id = (s.host.trim().to_ascii_lowercase(), s.port, s.username.trim().to_string(), s.key.clone());
            if !seen.insert(id) {
                let label = format!("{}:{}", s.host.trim(), s.port);
                if !duplicates.contains(&label) {
                    duplicates.push(label);
                }
            }
        }
        duplicates
    }

    /// Removes duplicate `(host, port, username, key)` server entries in place, keeping the first occurrence.
    /// Returns the number of duplicate entries removed.
    pub fn dedup_servers(&mut self) -> usize {
        let before = self.servers.len();
        let mut seen = std::collections::HashSet::new();
        self.servers.retain(|s| {
            seen.insert((s.host.trim().to_ascii_lowercase(), s.port, s.username.trim().to_string(), s.key.clone()))
        });
        before - self.servers.len()
    }

    /// groups the indexer should walk, falls back to the single `group` field
    pub fn tracked_groups(&self) -> Vec<String> {
        let mut groups: Vec<String> =
            self.groups.iter().filter(|g| !g.is_empty() && !crate::filters::group_blocked(g)).cloned().collect();

        if groups.is_empty() && !self.group.is_empty() && !crate::filters::group_blocked(&self.group) {
            groups.push(self.group.clone());
        }
        if self.remux_tiers_only {
            let mut seen = std::collections::HashSet::new();
            groups.extend(
                include_str!("remux_groups.txt")
                    .lines()
                    .filter(|g| !g.is_empty() && !crate::filters::group_blocked(g))
                    .map(str::to_owned),
            );
            groups.retain(|g| seen.insert(g.to_ascii_lowercase()));
        }

        groups
    }

    /// configured groups that are never indexed, see `filters::group_blocked`
    pub fn blocked_groups(&self) -> Vec<String> {
        let mut blocked: Vec<String> =
            self.groups.iter().chain([&self.group]).filter(|g| crate::filters::group_blocked(g)).cloned().collect();
        blocked.sort_unstable();
        blocked.dedup();
        blocked
    }

    fn from_value(v: &Value) -> Config {
        let s = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();

        let mut servers: Vec<UsenetServer> = v
            .get("usenet_servers")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(UsenetServer::from_value).collect())
            .unwrap_or_default();

        // the old single server layout
        if servers.is_empty()
            && let Some(mut legacy) = UsenetServer::from_value(v)
        {
            legacy.priority = 1;
            legacy.connections = None;
            servers.push(legacy);
        }

        let mut cfg = Config {
            servers,
            group: s("group"),
            remux_tiers_only: remux_mode(v),
            groups: v
                .get("groups")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default(),
            index_mode: Some(s("index_mode")).filter(|m| !m.is_empty()).unwrap_or_else(|| "dynamic".into()),
            api_port: v.get("api_port").and_then(as_port),
            api_host: Some(s("api_host")).filter(|h| !h.is_empty()).unwrap_or_else(|| DEFAULT_API_HOST.into()),
            api_key: v.get("api_key").and_then(Value::as_str).filter(|k| !k.is_empty()).map(String::from),
            batch_size: v.get("batch_size").and_then(as_int).and_then(|n| u64::try_from(n).ok()).filter(|n| *n > 0),
            request_size: v.get("request_size").and_then(as_int).and_then(|n| u64::try_from(n).ok()).filter(|n| *n > 0),
            split_min_backlog: v.get("split_min_backlog").and_then(as_int).filter(|n| *n > 0),
            backfill_start_days_back: v.get("backfill_start_days_back").and_then(as_int).filter(|n| *n > 0),
            backfill_lockstep_days: v
                .get("backfill_lockstep_days")
                .and_then(as_int)
                .filter(|n| (1..=crate::chunks::LOCKSTEP_DAYS_MOST).contains(n)),
            native_helper_writers: v
                .get("native_helper_writers")
                .and_then(as_int)
                .filter(|n| (1..=crate::pg::ingest::HELPER_WRITERS_MOST as i64).contains(n))
                .map(|n| n as usize),
            native_reader_sessions: v.get("native_reader_sessions").and_then(as_int).filter(|n| *n >= 0).map(|n| {
                let most = crate::pg::indexer_runtime::READER_SESSIONS_MOST;
                if n as u64 > most as u64 {
                    eprintln!("native_reader_sessions = {n} is more than {most}; using {most}");
                }
                (n as u64).min(most as u64) as usize
            }),
            parallel_groups: v
                .get("parallel_groups")
                .and_then(as_int)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0),
            auto_run_compact: v.get("auto_run_compact").and_then(Value::as_bool).unwrap_or(false),
            inferred_parts: v.get("inferred_parts").and_then(Value::as_bool).unwrap_or(true),
            postprocess: PostprocessConfig::from_value(v.get("postprocess")),
            archive: ArchiveConfig::from_value(v.get("archive")),
            naming: NamingConfig::from_value(v.get("naming")),
            metrics: MetricsConfig::from_value(v.get("metrics")),
            sealed_log: SealedLogConfig::from_value(v.get("sealed_log")),
            overview_archive: OverviewArchiveConfig::from_value(v.get("overview_archive")),
            shared_catalog: SharedCatalogConfig::from_value(v.get("shared_catalog")),
            retention: RetentionConfig::from_value(v.get("retention")),
            native_assets: v.get("native_assets").map(NativeAssetsConfig::from_value),
            predb: PredbConfig::from_value(v.get("predb")),
            spots: SpotsConfig::from_value(v.get("spots")),
            category: CategoryConfig::from_value(v.get("category")),
            media: MediaConfig::from_value(v.get("media")),
            freeze: FreezeConfig::from_value(v.get("freeze")),
            max_unsaved_headers: v
                .get("max_unsaved_headers")
                .and_then(as_int)
                .and_then(|n| u64::try_from(n).ok())
                .filter(|n| *n > 0),
        };

        cfg.sort_servers();

        if cfg.groups.is_empty() && !cfg.group.is_empty() {
            cfg.groups = vec![cfg.group.clone()];
        }

        cfg
    }
}

#[cfg(test)]
pub(crate) fn from_value_for_test(value: &Value) -> Config {
    Config::from_value(value)
}

fn as_port(v: &Value) -> Option<u16> {
    as_int(v).and_then(|n| u16::try_from(n).ok())
}

fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_i64().map(|n| n != 0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn env_nonempty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.is_empty())
}

/// server creds come from ATLAS_NNTP_* (docker) instead of config.toml
pub fn env_creds_active() -> bool {
    ["ATLAS_NNTP_HOST", "ATLAS_NNTP_USER", "ATLAS_NNTP_PASS"].iter().all(|k| env_nonempty(k).is_some())
}

/// Why the config file cant be used though it's there, see `file_problem_at`.
pub fn file_problem() -> Option<String> {
    file_problem_at(&config_file())
}

/// Why the config file at `path` cant be used though it's there: it cant be
/// read, or doesnt parse (where, never the text: it holds passwords), or is
/// JSON that isnt an object (`null`, a list...: it would load as an empty
/// config, and setup would save over it). None when it's fine, or isnt there at all.
pub fn file_problem_at(path: &Path) -> Option<String> {
    let text = match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => return Some(format!("couldnt read {}: {e}", path.display())),
        Ok(text) => text,
    };
    match parse_config(path, &text) {
        Err(e) => Some(format!("{} isnt valid {e}", path.display())),
        Ok(Value::Object(_)) => None,
        Ok(other) => {
            let kind = match other {
                Value::Null => "null",
                Value::Bool(_) => "a boolean",
                Value::Number(_) => "a number",
                Value::String(_) => "a string",
                _ => "an array",
            };
            Some(format!("{} holds {kind}, not an object", path.display()))
        }
    }
}

fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
}

/// By its extension. An error names the format and where, never the text: toml's own display quotes the line.
fn parse_config(path: &Path, text: &str) -> Result<Value, String> {
    if is_json(path) {
        return serde_json::from_str(text).map_err(|e| format!("JSON: {e}"));
    }
    toml_edit::de::from_str(text).map_err(|e| {
        let at = e.span().map_or(0, |s| s.start).min(text.len());
        let line = text.as_bytes()[..at].iter().filter(|b| **b == b'\n').count() + 1;
        let first_line = e.message().lines().next().unwrap_or_default();
        // a message can quote a value: say only what's safe
        let what = if first_line.contains('`') || first_line.contains('"') { "syntax error" } else { first_line };
        format!("TOML: {what} at line {line}")
    })
}

fn read_file() -> Option<Value> {
    let path = config_file();
    let text = fs::read_to_string(&path).ok()?;
    parse_config(&path, &text).ok().filter(Value::is_object)
}

/// A config.json becomes config.toml, keeping the old one as `config.json.bak-toml` to go back with.
/// Run once at start. One that doesnt parse stays, for `file_problem` to report.
pub fn migrate_to_toml() -> io::Result<Option<PathBuf>> {
    let dir = crate::paths::app_dir();
    let (json, toml) = (dir.join("config.json"), dir.join("config.toml"));
    if toml.exists() || !json.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&json)?;
    let Ok(Value::Object(_)) = parse_config(&json, &text) else { return Ok(None) };
    let value = parse_config(&json, &text).unwrap_or(Value::Null);
    write_toml_at(&toml, &value)?;
    let back = fs::read_to_string(&toml).ok().and_then(|t| parse_config(&toml, &t).ok());
    if back.as_ref() != Some(&without_nulls(&value)) {
        let _ = fs::remove_file(&toml);
        return Err(io::Error::other("the converted config didnt read back the same"));
    }
    fs::rename(&json, dir.join("config.json.bak-toml"))?;
    Ok(Some(toml))
}

/// TOML has no null, and an absent key means the same to every reader here.
fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), without_nulls(v))).collect(),
        ),
        Value::Array(list) => Value::Array(list.iter().filter(|v| !v.is_null()).map(without_nulls).collect()),
        other => other.clone(),
    }
}

/// Only the keys that changed are replaced, soo comments elsewhere in the file survive a save. Always private: it can hold passwords.
fn write_toml_at(path: &Path, value: &Value) -> io::Result<()> {
    let value = without_nulls(value);
    // pretty: `[[usenet_servers]]` and `[media]`, not one long inline line
    let pretty = toml_edit::ser::to_string_pretty(&value).map_err(io::Error::other)?;
    let new = pretty.parse::<toml_edit::DocumentMut>().map_err(io::Error::other)?;
    let old_text = fs::read_to_string(path).unwrap_or_default();
    let text = match (old_text.parse::<toml_edit::DocumentMut>(), toml_edit::de::from_str::<Value>(&old_text)) {
        (Ok(mut doc), Ok(old)) => {
            let gone: Vec<String> = doc.iter().map(|(k, _)| k.to_string()).filter(|k| value.get(k).is_none()).collect();
            for key in gone {
                doc.remove(&key);
            }
            for (key, item) in new.iter() {
                if old.get(key) != value.get(key) {
                    doc[key] = item.clone();
                }
            }
            doc.to_string()
        }
        _ => pretty,
    };
    write_atomic(path, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Load config. Servers come from `usenet_servers` (or the old top level
/// host/username/password/port). `ATLAS_NNTP_*` env vars (docker) add a
/// server in front of those, while groups and the api key still come from
/// the file soo they survive restarts.
pub fn load_config() -> Option<Config> {
    let file = read_file();

    let host = env_nonempty("ATLAS_NNTP_HOST");
    let user = env_nonempty("ATLAS_NNTP_USER");
    let pass = env_nonempty("ATLAS_NNTP_PASS");

    if let (Some(host), Some(user), Some(pass)) = (host, user, pass) {
        let mut cfg = file.as_ref().map(Config::from_value).unwrap_or_default();

        let port = env::var("ATLAS_NNTP_PORT").ok().and_then(|p| p.trim().parse().ok()).unwrap_or(563);
        let mut server = UsenetServer::new(&host, &user, &pass, port);
        server.priority = i64::MIN;
        server.connections =
            env::var("ATLAS_NNTP_CONNECTIONS").ok().and_then(|c| c.trim().parse().ok()).filter(|c| *c > 0);

        cfg.servers.retain(|s| !s.host.eq_ignore_ascii_case(&server.host));
        cfg.servers.insert(0, server);

        if let Some(mode) = env_nonempty("ATLAS_INDEX_MODE") {
            cfg.index_mode = mode;
        }

        if let Some(port) = env_nonempty("ATLAS_API_PORT") {
            cfg.api_port = Some(port.trim().parse().unwrap_or(DEFAULT_API_PORT));
        }

        cfg.api_host = env_nonempty("ATLAS_API_HOST").unwrap_or_else(|| DEFAULT_API_HOST.into());

        return Some(cfg);
    }

    let mut cfg = Config::from_value(&file?);

    // passwords that arent in the file live in the os keyring
    for server in cfg.servers.iter_mut().filter(|s| s.password.is_empty()) {
        if let Some(password) = keyring::get(&server.username) {
            server.password = password;
        }
    }

    Some(cfg)
}

/// The settings in config.json, for a command that needs no password:
/// `load_config` asks the keyring.
pub fn load_settings() -> Config {
    read_file().map_or_else(Config::default, |v| Config::from_value(&v))
}

/// Persist the config, keeping any keys in config.json atlas doesnt know about.
///
/// One server is saved in the old top level layout with its password in the
/// os keyring when possible. Several servers are saved as `usenet_servers`;
/// a password that was already written in the file stays there, new ones go
/// to the keyring when it works. Server creds from env vars never get saved.
pub fn save_config(cfg: &Config) -> io::Result<()> {
    let (value, private) = config_value(cfg, read_file(), env_creds_active(), &keyring::set);
    write_config(&value, private)
}

/// What `save_config` writes: the file's map with `cfg` put over it, and whether the file holds a password.
/// `env_servers`: the servers come from `ATLAS_NNTP_*`, soo none are saved. `store` puts a password in the keyring,
/// and says whether it took it.
fn config_value(
    cfg: &Config,
    existing: Option<Value>,
    env_servers: bool,
    store: &dyn Fn(&str, &str) -> bool,
) -> (Value, bool) {
    let mut out = match &existing {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };

    let mut private = out.get("password").and_then(Value::as_str).is_some_and(|p| !p.is_empty());

    if !env_servers {
        let list_form = out.contains_key("usenet_servers") || cfg.servers.len() > 1;

        if list_form {
            let in_file = |host: &str| {
                existing.as_ref().map(Config::from_value).is_some_and(|old| {
                    old.servers.iter().any(|s| s.host.eq_ignore_ascii_case(host) && !s.password.is_empty())
                })
            };

            let servers: Vec<Value> = cfg
                .servers
                .iter()
                .map(|s| {
                    let plain = in_file(&s.host) || !store(&s.username, &s.password);
                    private |= plain && !s.password.is_empty();
                    s.to_value(plain)
                })
                .collect();

            for key in ["host", "username", "password", "port", "ssl"] {
                out.remove(key);
            }
            out.insert("usenet_servers".into(), Value::Array(servers));
            private |= out.get("password").is_some();
        } else {
            let server = cfg.servers.first().cloned().unwrap_or_else(|| UsenetServer::new("", "", "", 563));
            out.insert("host".into(), json!(server.host));
            out.insert("username".into(), json!(server.username));
            out.insert("port".into(), json!(server.port));

            if store(&server.username, &server.password) {
                out.remove("password");
                private = false;
            } else {
                out.insert("password".into(), json!(server.password));
                private = true;
            }
        }
    } else if out.get("usenet_servers").is_some() {
        private = true;
    }

    let api_port = cfg.api_port.or_else(|| out.get("api_port").and_then(as_port));
    let api_key = out
        .get("api_key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(String::from)
        .or_else(|| cfg.api_key.clone());

    out.insert("group".into(), json!(cfg.group));
    out.insert("groups".into(), json!(cfg.groups.iter().filter(|g| !g.is_empty()).collect::<Vec<_>>()));
    if cfg.remux_tiers_only || out.contains_key("remux_tiers_only") {
        out.insert("remux_tiers_only".into(), json!(cfg.remux_tiers_only));
    }
    out.insert("index_mode".into(), json!(cfg.index_mode));

    if let Some(port) = api_port {
        out.insert("api_port".into(), json!(port));
    }

    if let Some(key) = api_key {
        out.insert("api_key".into(), json!(key));
    }

    if let Some(n) = cfg.split_min_backlog {
        out.insert("split_min_backlog".into(), json!(n));
    }

    if let Some(n) = cfg.backfill_start_days_back {
        out.insert("backfill_start_days_back".into(), json!(n));
    }
    if let Some(n) = cfg.backfill_lockstep_days {
        out.insert("backfill_lockstep_days".into(), json!(n));
    }
    if let Some(n) = cfg.native_helper_writers {
        out.insert("native_helper_writers".into(), json!(n));
    }
    if let Some(n) = cfg.native_reader_sessions {
        out.insert("native_reader_sessions".into(), json!(n));
    }

    if cfg.auto_run_compact {
        out.insert("auto_run_compact".into(), json!(true));
    }

    if !cfg.inferred_parts {
        out.insert("inferred_parts".into(), json!(false));
    }

    // the settings pages edit these; None means "worked out", and the key goes
    for (key, value) in [
        ("parallel_groups", cfg.parallel_groups.map(|n| json!(n))),
        ("max_unsaved_headers", cfg.max_unsaved_headers.map(|n| json!(n))),
    ] {
        match value {
            Some(v) => {
                out.insert(key.into(), v);
            }
            None => {
                out.remove(key);
            }
        }
    }
    if cfg.api_host != DEFAULT_API_HOST || out.contains_key("api_host") {
        out.insert("api_host".into(), json!(cfg.api_host));
    }
    if cfg.retention != RetentionConfig::default() || out.contains_key("retention") {
        if cfg.retention == RetentionConfig::default() {
            out.remove("retention");
        } else {
            out.insert("retention".into(), cfg.retention.to_value());
        }
    }
    merge_media_keys(&mut out, &cfg.media);

    (Value::Object(out), private)
}

/// The metadata providers' keys from `media`, put into the file's `media` tables: a key that is set or was in the
/// file is written (empty clears it), the rest of each table is kept as it is.
fn merge_media_keys(out: &mut Map<String, Value>, media: &MediaConfig) {
    let keys: [(&str, &str, &str); 6] = [
        ("tmdb", "api_key", &media.tmdb.api_key),
        ("omdb", "api_key", &media.omdb.api_key),
        ("tvdb", "api_key", &media.tvdb.api_key),
        ("tvdb", "pin", &media.tvdb.pin),
        ("trakt", "client_id", &media.trakt.client_id),
        ("opensubtitles", "api_key", &media.opensubtitles.api_key),
    ];
    let table = out.entry("media").or_insert_with(|| Value::Object(Map::new()));
    if !table.is_object() {
        *table = Value::Object(Map::new());
    }
    let table = table.as_object_mut().expect("made an object above");
    for (provider, field, value) in keys {
        let had = table.get(provider).and_then(|p| p.get(field)).is_some();
        if value.is_empty() && !had {
            continue;
        }
        let entry = table.entry(provider).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        entry.as_object_mut().expect("made an object above").insert(field.into(), json!(value));
    }
    if table.is_empty() {
        out.remove("media");
    }
}

/// Returns the api key, generating and persisting one the first time.
/// The bool is true when a new key was made.
pub fn get_api_key(cfg: &mut Config) -> (String, bool) {
    if let Some(key) = &cfg.api_key {
        return (key.clone(), false);
    }

    let key = token_urlsafe(32);
    cfg.api_key = Some(key.clone());

    let mut saved = match read_file() {
        Some(Value::Object(map)) => map,
        Some(_) => return (key, true),
        None if config_file().exists() => return (key, true),
        None => Map::new(),
    };

    let has_password = saved.contains_key("password") || saved.contains_key("usenet_servers");
    saved.insert("api_key".into(), json!(key));
    let _ = write_config(&Value::Object(saved), has_password);

    (key, true)
}

fn write_config(value: &Value, private: bool) -> io::Result<()> {
    let path = config_file();
    if !is_json(&path) {
        return write_toml_at(&path, value);
    }
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b"    ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
    serde::Serialize::serialize(value, &mut ser).map_err(io::Error::other)?;

    write_atomic(&path, &buf)?;

    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }

    #[cfg(not(unix))]
    let _ = private;

    Ok(())
}

/// Same shape as python's secrets.token_urlsafe
pub fn token_urlsafe(nbytes: usize) -> String {
    use base64::Engine;

    let mut bytes = vec![0u8; nbytes];
    getrandom::fill(&mut bytes).expect("os rng unavailable");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub mod keyring {
    use super::SERVICE;

    fn disabled() -> bool {
        std::env::var_os("ATLAS_NO_KEYRING").is_some()
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub fn get(username: &str) -> Option<String> {
        if disabled() || username.is_empty() {
            return None;
        }

        ::keyring::Entry::new(SERVICE, username).and_then(|e| e.get_password()).ok().filter(|p| !p.is_empty())
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    pub fn set(username: &str, password: &str) -> bool {
        if disabled() || username.is_empty() {
            return false;
        }

        ::keyring::Entry::new(SERVICE, username).and_then(|e| e.set_password(password)).is_ok()
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    pub fn get(_username: &str) -> Option<String> {
        let _ = (SERVICE, disabled());
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    pub fn set(_username: &str, _password: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_storage_selection_refuses_invalid_selected_files_without_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let json = dir.path().join("config.json");
        let toml = dir.path().join("config.toml");
        fs::write(&json, r#"{"storage":{"backend":"postgres","url":"host=127.0.0.1 dbname=fixture"}}"#).unwrap();
        for invalid in [
            "[storage",
            "[storage]\nbackend=42",
            "[storage]\nbackend='postgres'",
            "storage='postgres'",
            "[storage]\nbackend='unknown'",
        ] {
            fs::write(&toml, invalid).unwrap();
            assert!(checked_storage_config_in(dir.path()).is_err());
        }
        fs::remove_file(&toml).unwrap();
        fs::create_dir(&toml).unwrap();
        assert!(checked_storage_config_in(dir.path()).is_err(), "selected unreadable-as-config entry cannot use JSON");
    }

    #[cfg(unix)]
    #[test]
    fn checked_storage_selection_refuses_dangling_toml_but_reads_explicit_postgres() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.json"),
            r#"{"storage":{"backend":"postgres","url":"host=127.0.0.1 dbname=fixture"}}"#,
        )
        .unwrap();
        let toml = dir.path().join("config.toml");
        std::os::unix::fs::symlink(dir.path().join("missing"), &toml).unwrap();
        assert!(checked_storage_config_in(dir.path()).is_err());
        fs::remove_file(&toml).unwrap();
        fs::write(&toml, "[storage]\nbackend='postgres'\nurl='host=127.0.0.1 dbname=fixture'\nschema='fixture'")
            .unwrap();
        assert_eq!(checked_storage_config_in(dir.path()).unwrap().backend, crate::pg::Backend::Postgres);
    }

    #[test]
    fn checked_storage_selection_requires_an_explicit_usable_postgres_destination() {
        let dir = tempfile::tempdir().unwrap();
        assert!(checked_storage_config_in(dir.path()).is_err());
        for source in [
            r#"{}"#,
            r#"{"storage":{}}"#,
            r#"{"storage":{"backend":"sqlite","url":"host=127.0.0.1 dbname=fixture"}}"#,
            r#"{"storage":{"backend":"postgres","url":"invalid connection text"}}"#,
        ] {
            fs::write(dir.path().join("config.json"), source).unwrap();
            assert!(checked_storage_config_in(dir.path()).is_err());
        }
        fs::write(dir.path().join("config.json"), b"{broken").unwrap();
        assert!(checked_storage_config_in(dir.path()).is_err());
    }

    #[test]
    fn tvmaze_is_on_when_absent_as_it_needs_no_key() {
        let c = Config::from_value(&json!({})).media;
        assert!(c.any_provider());
        assert!(c.parse);
    }

    #[test]
    fn allocine_is_on_unless_turned_off() {
        assert!(MediaConfig::default().allocine.enabled);
        let off = MediaConfig::from_value(Some(&json!({"allocine": {"enabled": false, "requests_per_minute": 9000}})));
        assert!(!off.allocine.enabled);
        assert_eq!(off.allocine.requests_per_minute, 120);
    }

    #[test]
    fn tvmaze_can_be_turned_off() {
        assert!(MediaConfig::from_value(Some(&json!({"tvmaze": {}}))).any_provider());
        assert!(!MediaConfig::from_value(Some(&json!({"tvmaze": {"enabled": false}}))).any_provider());
    }

    #[test]
    fn an_empty_key_is_off() {
        let c = json!({"tvmaze": {"enabled": false}, "tmdb": {"api_key": ""}});
        assert!(!MediaConfig::from_value(Some(&c)).any_provider());
    }

    #[test]
    fn a_key_turns_tmdb_on() {
        assert!(MediaConfig::from_value(Some(&json!({"tmdb": {"api_key": "K"}}))).any_provider());
    }

    #[test]
    fn a_client_id_turns_trakt_on() {
        assert!(MediaConfig::from_value(Some(&json!({"trakt": {"client_id": "ID"}}))).any_provider());
    }

    #[test]
    fn a_key_turns_tvdb_on() {
        assert!(MediaConfig::from_value(Some(&json!({"tvdb": {"api_key": "K"}}))).any_provider());
        let blank = json!({"tvmaze": {"enabled": false}, "tvdb": {"api_key": " "}});
        assert!(!MediaConfig::from_value(Some(&blank)).any_provider());
    }

    #[test]
    fn requests_per_minute_is_clamped() {
        let high = MediaConfig::from_value(Some(&json!({"tvmaze": {"requests_per_minute": 5000}})));
        assert_eq!(high.tvmaze.requests_per_minute, 120);
        let low = MediaConfig::from_value(Some(&json!({"tvmaze": {"requests_per_minute": 0}})));
        assert_eq!(low.tvmaze.requests_per_minute, 1);
    }

    #[test]
    fn the_example_turns_on_what_needs_no_key() {
        let example = parse_config(Path::new("config.toml"), include_str!("../config.example.toml")).unwrap();
        let media = Config::from_value(&example).media;
        assert!(media.tvmaze.enabled);
        assert!(media.tmdb.api_key.is_empty());
    }

    #[test]
    fn the_docs_describe_ids() {
        let readme = include_str!("../README.md");
        assert!(readme.contains("### TV and movie IDs"));
        assert!(!readme.contains("searches by ID, such as TVDB or IMDb, return nothing"));
    }

    #[test]
    fn category_defaults_when_absent() {
        assert_eq!(
            Config::from_value(&json!({})).category,
            CategoryConfig { enabled: true, foreign: true, web_dl: false }
        );
    }

    #[test]
    fn category_keys_parse() {
        let c = Config::from_value(&json!({"category": {"enabled": false, "foreign": false, "web_dl": true}})).category;
        assert_eq!(c, CategoryConfig { enabled: false, foreign: false, web_dl: true });
    }

    #[test]
    fn a_bad_category_value_falls_back() {
        let c = Config::from_value(&json!({"category": {"enabled": "perhaps", "web_dl": []}})).category;
        assert_eq!(c, CategoryConfig::default());
        assert_eq!(Config::from_value(&json!({"category": 1})).category, CategoryConfig::default());
    }

    #[test]
    fn the_docs_describe_categories() {
        let readme = include_str!("../README.md");
        assert!(readme.contains("### Categories") && readme.contains("cat=8000"));
        assert!(
            !readme.contains("Every release is in category")
                && !readme.contains("Atlas reports every release as category")
        );
        let example = parse_config(Path::new("config.toml"), include_str!("../config.example.toml")).unwrap();
        assert_eq!(Config::from_value(&example).category, CategoryConfig::default());
    }

    #[test]
    fn spots_keys_parse() {
        assert_eq!(Config::from_value(&json!({})).spots, SpotsConfig::default());
        let c = Config::from_value(
            &json!({"spots": {"enabled": false, "poll_minutes": 0, "first_articles": 500, "per_pass": 20, "concurrency": 99,
                "comments": false, "comment_days": 0, "comments_per_pass": 50, "blacklist_url": " "}}),
        )
        .spots;
        assert_eq!(
            c,
            SpotsConfig {
                enabled: false,
                poll_minutes: 1,
                first_articles: 500,
                per_pass: 20,
                concurrency: 64,
                comments: false,
                comment_days: 1,
                comments_per_pass: 50,
                blacklist_url: String::new(),
            }
        );
        assert_eq!(Config::from_value(&json!({"spots": "no"})).spots, SpotsConfig::default());
    }

    #[test]
    fn predb_defaults_when_absent() {
        assert!(!Config::default().predb.enabled);
        let c = Config::from_value(&json!({})).predb;
        assert_eq!(c, PredbConfig::default());
        assert!(!c.enabled);
        assert!(c.sources.is_empty());
    }

    #[test]
    fn predb_keys_parse() {
        let c = Config::from_value(&json!({"predb": {
            "enabled": true, "sources": ["predb_club", "xrel"], "poll_minutes": 10, "page_size": 50,
            "max_pages_per_poll": 2, "max_db_mb": 100, "request_delay_ms": 2000, "timeout_secs": 30,
            "history_pages": 7, "late_per_second": 3
        }}))
        .predb;
        assert!(c.enabled);
        assert_eq!(c.sources, ["predb_club", "xrel"]);
        assert_eq!((c.poll_minutes, c.page_size, c.max_pages_per_poll, c.history_pages), (10, 50, 2, 7));
        assert_eq!((c.max_db_mb, c.request_delay_ms, c.timeout_secs, c.late_per_second), (100, 2000, 30, 3));
    }

    #[test]
    fn a_bad_predb_value_falls_back() {
        let c = Config::from_value(&json!({"predb": {"enabled": "yes please", "sources": 7, "poll_minutes": "soon"}}))
            .predb;
        assert_eq!(c, PredbConfig::default());
        assert_eq!(Config::from_value(&json!({"predb": 3})).predb, PredbConfig::default());
    }

    #[test]
    fn values_are_clamped() {
        let c = Config::from_value(&json!({"predb": {
            "poll_minutes": 0, "page_size": 9000, "max_pages_per_poll": 99, "max_db_mb": 1,
            "request_delay_ms": 1, "timeout_secs": 999, "late_per_second": -4, "history_pages": -1
        }}))
        .predb;
        assert_eq!((c.poll_minutes, c.page_size, c.max_pages_per_poll), (1, 100, 20));
        assert_eq!((c.max_db_mb, c.request_delay_ms, c.timeout_secs), (64, 250, 120));
        assert_eq!((c.late_per_second, c.history_pages), (0, 0));
    }

    #[test]
    fn a_rate_of_minus_one_is_no_limit_and_zero_stays_the_slowest() {
        let omdb = |n: i64| {
            MediaConfig::from_value(Some(&json!({"omdb": {"requests_per_minute": n}}))).omdb.requests_per_minute
        };
        assert_eq!(omdb(-1), -1);
        assert_eq!(omdb(0), 1);
        assert_eq!(omdb(-5), 1);
        assert_eq!(omdb(5_000), 600);
    }

    #[test]
    fn metrics_settings_default_off_and_on_loopback() {
        let c = Config::from_value(&json!({})).metrics;
        assert_eq!(c, MetricsConfig::default());
        assert!(!c.enabled);
        assert_eq!(c.host, "127.0.0.1");
        let c = Config::from_value(&json!({"metrics": {"enabled": true, "host": "0.0.0.0", "indexer_port": 19092,
            "api_port": 19093, "catalog_every_secs": 5}}))
        .metrics;
        assert_eq!(
            c,
            MetricsConfig {
                enabled: true,
                host: "0.0.0.0".into(),
                indexer_port: 19092,
                api_port: 19093,
                catalog_every_secs: 60
            }
        );
        assert_eq!(Config::from_value(&json!({"metrics": {"indexer_port": 70000}})).metrics.indexer_port, 9092);
    }

    #[test]
    fn naming_defaults_when_absent() {
        let c = Config::from_value(&json!({})).naming;
        assert_eq!(c, NamingConfig { enabled: true, nfo_step: true });
    }

    #[test]
    fn naming_keys_parse() {
        let c = Config::from_value(&json!({"naming": {"enabled": false, "nfo_step": false}})).naming;
        assert_eq!(c, NamingConfig { enabled: false, nfo_step: false });
    }

    #[test]
    fn a_bad_naming_value_falls_back() {
        let c = Config::from_value(&json!({"naming": {"enabled": "perhaps", "nfo_step": 7}})).naming;
        assert_eq!(c, NamingConfig::default());
        assert_eq!(Config::from_value(&json!({"naming": 7})).naming, NamingConfig::default());
    }

    #[test]
    fn archive_defaults_when_absent() {
        let c = ArchiveConfig::from_value(None);
        assert!(c.enabled);
        assert_eq!(
            (c.max_bodies_per_release, c.probe_files, c.probes_per_minute, c.max_names_mb),
            (16, 8, 600, 16_384)
        );
        assert_eq!((c.pictures_auto_max, c.pictures_auto_max_mb, c.picture_max_parts), (12, 16, 64));
        let v = serde_json::json!({"pictures_auto_max": 40, "pictures_auto_max_mb": 5000, "picture_max_parts": 0});
        let c = ArchiveConfig::from_value(Some(&v));
        assert_eq!((c.pictures_auto_max, c.pictures_auto_max_mb, c.picture_max_parts), (40, 1_024, 1));
        let c = ArchiveConfig::from_value(Some(&serde_json::json!({"picture_max_parts": 500})));
        assert_eq!(c.picture_max_parts, 64);
    }

    #[test]
    fn archive_keys_parse() {
        let v = serde_json::json!({
            "enabled": false, "max_bodies_per_release": 2, "probe_files": 1, "probes_per_minute": 30, "max_names_mb": 128
        });
        let c = ArchiveConfig::from_value(Some(&v));
        assert!(!c.enabled);
        assert_eq!((c.max_bodies_per_release, c.probe_files, c.probes_per_minute, c.max_names_mb), (2, 1, 30, 128));
    }

    #[test]
    fn archive_values_clamp() {
        let v = serde_json::json!({
            "max_bodies_per_release": 500, "probe_files": 99, "probes_per_minute": 1, "max_names_mb": 1
        });
        let c = ArchiveConfig::from_value(Some(&v));
        assert_eq!((c.max_bodies_per_release, c.probe_files, c.probes_per_minute, c.max_names_mb), (16, 8, 12, 64));
        let c = ArchiveConfig::from_value(Some(
            &serde_json::json!({"max_bodies_per_release": 0, "probes_per_minute": 9000}),
        ));
        assert_eq!((c.max_bodies_per_release, c.probes_per_minute), (1, 600));
    }

    #[test]
    fn a_bad_archive_value_falls_back() {
        let c = ArchiveConfig::from_value(Some(&serde_json::json!({"enabled": "maybe", "probe_files": "many"})));
        assert!(c.enabled);
        assert_eq!(c.probe_files, 8);
        assert_eq!(ArchiveConfig::from_value(Some(&serde_json::json!(7))).probe_files, 8);
    }

    #[test]
    fn readme_lists_every_archive_key() {
        let readme = include_str!("../README.md");
        for key in ["max_bodies_per_release", "probe_files", "probes_per_minute", "max_names_mb"] {
            assert!(readme.contains(key), "{key}");
        }
    }

    #[test]
    fn token_is_43_chars_urlsafe() {
        let t = token_urlsafe(32);
        assert_eq!(t.len(), 43);
        assert!(t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn from_value_is_lenient() {
        let v = json!({"host": "h", "username": "u", "port": "119", "group": "a.b", "api_port": 8000});
        let cfg = Config::from_value(&v);
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(cfg.servers[0].port, 119);
        assert!(!cfg.servers[0].use_ssl());
        assert_eq!(cfg.groups, vec!["a.b".to_string()]);
        assert_eq!(cfg.api_port(), 8000);
        assert_eq!(cfg.api_host, "127.0.0.1");
        assert_eq!(cfg.index_mode, "dynamic");
        assert_eq!(cfg.max_unsaved_headers(), DEFAULT_MAX_UNSAVED_HEADERS as usize);
    }

    #[test]
    fn an_invalid_config_says_where_without_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        assert_eq!(file_problem_at(&path), None, "missing isnt a problem: setup offers to make one");

        // a trailing comma after the last server
        std::fs::write(&path, "{\n  \"usenet_servers\": [{\"host\": \"news.x\", \"password\": \"hunter2\"},]\n}\n")
            .unwrap();
        let problem = file_problem_at(&path).expect("a trailing comma is a problem");
        assert!(problem.contains(&path.display().to_string()), "{problem}");
        assert!(problem.contains("trailing comma at line 2 column"), "{problem}");
        assert!(!problem.contains("hunter2") && !problem.contains("news.x"), "no file contents: {problem}");

        std::fs::write(&path, "{\"groups\": []}").unwrap();
        assert_eq!(file_problem_at(&path), None);
    }

    #[test]
    fn valid_json_that_isnt_an_object_is_a_problem_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        // setup would save over any of these, as if there were no config
        for (text, kind) in [("null", "null"), ("[]", "an array"), ("\"hunter2\"", "a string"), ("42", "a number")] {
            std::fs::write(&path, text).unwrap();
            let problem = file_problem_at(&path).unwrap_or_else(|| panic!("{text} isnt a config"));
            assert!(problem.contains(&path.display().to_string()), "{problem}");
            assert!(problem.contains(&format!("{kind}, not an object")), "{problem}");
            assert!(!problem.contains("hunter2"), "no file contents: {problem}");
        }
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(file_problem_at(&path), None, "an empty object is still a config");
    }

    #[test]
    fn invalid_toml_says_where_without_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "groups = []\npassword = \"hunter2\n").unwrap();
        let problem = file_problem_at(&path).expect("an unclosed string");
        assert!(problem.contains("TOML") && problem.contains("line 2"), "{problem}");
        assert!(!problem.contains("hunter2"), "no file contents: {problem}");
        std::fs::write(&path, "groups = []\n").unwrap();
        assert_eq!(file_problem_at(&path), None);
    }

    #[test]
    fn a_save_keeps_comments_on_what_didnt_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "# my servers\napi_port = 9091 # the port\ngroups = [\"a\"]\n\n# mine\n[media]\nparse = true\n";
        std::fs::write(&path, text).unwrap();
        let value = json!({"api_port": 9091, "groups": ["a", "b"], "media": {"parse": true}});
        write_toml_at(&path, &value).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# the port") && saved.contains("# mine"), "{saved}");
        assert_eq!(parse_config(&path, &saved).unwrap(), value);
    }

    #[test]
    fn every_shape_of_config_survives_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let value = json!({
            "archive": {"enabled": true, "ratio": 0.5},
            "group": "alt.binaries.x",
            "groups": [],
            "note": null,
            "usenet_servers": [{"host": "a", "port": 563, "ssl": true}, {"host": "b"}],
            "z_after_tables": 1,
        });
        write_toml_at(&path, &value).unwrap();
        let back = parse_config(&path, &std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, without_nulls(&value));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn backfill_lockstep_days_from_the_file() {
        let cfg = |v: Value| Config::from_value(&v).backfill_lockstep_days;
        assert_eq!(cfg(json!({"backfill_lockstep_days": 3})), Some(3));
        assert_eq!(cfg(json!({})), None);
        assert_eq!(cfg(json!({"backfill_lockstep_days": 0})), None);
        assert_eq!(cfg(json!({"backfill_lockstep_days": 8})), None);
        assert_eq!(cfg(json!({"backfill_lockstep_days": 7})), Some(7));
    }

    #[test]
    fn native_reader_sessions_from_the_file_clamped() {
        let cfg = |v: Value| Config::from_value(&v).native_reader_sessions;
        assert_eq!(cfg(json!({"native_reader_sessions": 2})), Some(2));
        assert_eq!(cfg(json!({"native_reader_sessions": 0})), Some(0));
        assert_eq!(cfg(json!({"native_reader_sessions": 20})), Some(crate::pg::indexer_runtime::READER_SESSIONS_MOST));
        assert_eq!(cfg(json!({"native_reader_sessions": -1})), None);
        assert_eq!(cfg(json!({})), None);
    }

    #[test]
    fn native_helper_writers_from_the_file() {
        let cfg = |v: Value| Config::from_value(&v).native_helper_writers;
        assert_eq!(cfg(json!({"native_helper_writers": 6})), Some(6));
        assert_eq!(cfg(json!({})), None);
        assert_eq!(cfg(json!({"native_helper_writers": 0})), None);
        assert_eq!(cfg(json!({"native_helper_writers": 65})), None);
        assert_eq!(cfg(json!({"native_helper_writers": 64})), Some(64));
    }

    #[test]
    fn max_unsaved_headers_from_the_file() {
        let cfg = |v: Value| Config::from_value(&v).max_unsaved_headers();
        assert_eq!(cfg(json!({"max_unsaved_headers": 2_000_000})), 2_000_000);
        assert_eq!(cfg(json!({"max_unsaved_headers": "40000"})), 40_000);
        // nonsense falls back to the default
        assert_eq!(cfg(json!({"max_unsaved_headers": 0})), DEFAULT_MAX_UNSAVED_HEADERS as usize);
        assert_eq!(cfg(json!({"max_unsaved_headers": -5})), DEFAULT_MAX_UNSAVED_HEADERS as usize);
    }

    /// A cap past what the pool can hold reads as what the pool holds, soo
    /// the config reload (which compares the two) doesnt see a change every
    /// time it looks.
    #[test]
    fn a_max_unsaved_headers_past_the_pools_limit_reads_as_the_pools_cap() {
        let cfg = Config::from_value(&json!({"max_unsaved_headers": 1u64 << 62}));
        let pool = crate::nntp::Pool::new(&[]).with_max_unsaved(cfg.max_unsaved_headers());
        assert_eq!(cfg.max_unsaved_headers(), pool.max_unsaved());
    }

    #[test]
    fn multiple_servers_sorted_by_priority() {
        let v = json!({
            "usenet_servers": [
                {"host": "d.example", "username": "u", "password": "p", "port": 563, "ssl": true, "connections": 10, "priority": 4},
                {"host": "b.example", "username": "u", "password": "p", "port": 563, "ssl": true, "connections": 10, "priority": 2},
                {"host": "a.example", "username": "u", "password": "p", "port": 563, "ssl": true, "priority": 1},
                {"host": "e.example", "username": "u", "password": "p", "port": "119", "ssl": "false", "priority": 4},
                {"host": "", "username": "skipped"},
                {"host": "z.example", "username": "u", "password": "p"}
            ],
            "host": "ignored.legacy",
            "group": "alt.binaries.x"
        });
        let cfg = Config::from_value(&v);
        let hosts: Vec<_> = cfg.servers.iter().map(|s| s.host.as_str()).collect();
        // ties keep file order, missing priority goes last
        assert_eq!(hosts, vec!["a.example", "b.example", "d.example", "e.example", "z.example"]);
        assert_eq!(cfg.servers[1].connections(), 10);
        assert_eq!(cfg.servers[0].connections(), DEFAULT_CONNECTIONS);
        assert!(!cfg.servers[3].use_ssl());
        assert_eq!(cfg.servers[3].port, 119);
        assert_eq!(cfg.servers_label(), "a.example (+4 fallback)");
    }

    #[test]
    fn workers_follow_connections() {
        let auto = Config::default();
        assert_eq!(auto.workers_per_server(&[25, 25, 25, 25]), vec![25, 25, 25, 25]);
        assert_eq!(auto.workers_per_server(&[10, 0]), vec![10, 1], "at least one each");

        let fixed = Config { parallel_groups: Some(20), ..Config::default() };
        assert_eq!(fixed.workers_per_server(&[25, 25, 25, 25]), vec![5, 5, 5, 5]);
        assert_eq!(fixed.workers_per_server(&[10, 30]), vec![5, 15]);
        assert_eq!(fixed.workers_per_server(&[1, 1, 1]).iter().sum::<usize>(), 20);

        let tiny = Config { parallel_groups: Some(1), ..Config::default() };
        assert_eq!(tiny.workers_per_server(&[10, 10]), vec![1, 1], "every server gets one");
    }

    #[test]
    fn index_flag_round_trips() {
        let v = json!({"usenet_servers": [
            {"host": "a", "password": "p", "connections": 30},
            {"host": "b", "password": "p", "index": false}
        ]});
        let cfg = Config::from_value(&v);
        assert_eq!(cfg.servers[0].connections(), 30);
        assert!(cfg.servers[0].indexes());
        assert!(!cfg.servers[1].indexes());
        assert!(cfg.servers[0].to_value(true).get("index").is_none());
        assert!(cfg.servers[1].to_value(true)["index"] == false);
    }

    #[test]
    fn fallback_flag_round_trips() {
        let v = json!({"usenet_servers": [{"host": "a", "password": "p"}, {"host": "b", "password": "p", "fallback": true}]});
        let cfg = Config::from_value(&v);
        assert!(!cfg.servers[0].is_fallback());
        assert!(cfg.servers[1].is_fallback());
        assert!(cfg.servers[0].to_value(true).get("fallback").is_none());
        assert!(cfg.servers[1].to_value(true)["fallback"] == true);
    }

    #[test]
    fn postprocess_defaults_when_absent() {
        let c = Config::from_value(&json!({}));
        assert_eq!(c.postprocess, PostprocessConfig::default());
        assert!(c.postprocess.enabled);
        assert_eq!(c.postprocess.body_fetches_per_minute, 3000, "everything on unless turned off");
        assert_eq!((c.postprocess.min_completion_percent, c.postprocess.bodies_per_release), (0, 64));
        assert!(!c.postprocess.reject_par2_only);
    }

    #[test]
    fn postprocess_keys_parse() {
        let c = Config::from_value(&json!({"postprocess": {
            "enabled": false, "workers": 3, "settle_secs": 60, "complete_settle_secs": 30, "min_size_bytes": 5,
            "min_files": 2, "reject_par2_only": false, "backlog_per_second": 10, "body_fetches_per_minute": 300,
            "body_connections": 4, "net_claims_per_shard": 6, "body_min_size_bytes": 7, "body_max_size_bytes": 8,
            "body_max_bytes": 9,
            "bodies_per_release": 2, "min_completion_percent": 90, "dead_after_secs": 11, "max_attempts": 3,
            "group_rules": {"alt.binaries.x": {"min_size_bytes": 100, "min_files": 2}}
        }}))
        .postprocess;
        assert!(!c.enabled && !c.reject_par2_only);
        assert_eq!((c.workers, c.body_connections, c.net_claims_per_shard), (3, 4, 6));
        assert_eq!((c.settle_secs, c.complete_settle_secs, c.min_size_bytes, c.min_files), (60, 30, 5, 2));
        assert_eq!((c.backlog_per_second, c.body_fetches_per_minute), (10, 300));
        assert_eq!((c.body_min_size_bytes, c.body_max_size_bytes, c.body_max_bytes), (7, 8, 9));
        assert_eq!((c.bodies_per_release, c.min_completion_percent, c.dead_after_secs, c.max_attempts), (2, 90, 11, 3));
        assert_eq!(c.group_rules["alt.binaries.x"], GroupRule { min_size_bytes: 100, min_files: 2 });
    }

    #[test]
    fn a_bad_value_falls_back() {
        let c = Config::from_value(&json!({"postprocess": {
            "enabled": "maybe", "workers": 0, "settle_secs": 0, "complete_settle_secs": -5, "body_fetches_per_minute": "lots",
            "min_completion_percent": 500, "max_attempts": 0, "group_rules": 7
        }}))
        .postprocess;
        assert!(c.enabled);
        assert_eq!(c.workers, 2);
        assert_eq!(c.settle_secs, 1, "floored");
        assert_eq!(c.complete_settle_secs, 900);
        assert_eq!(c.body_fetches_per_minute, 3000);
        assert_eq!(c.min_completion_percent, 100);
        assert_eq!(c.max_attempts, 5);
        assert!(c.group_rules.is_empty());
        assert_eq!(Config::from_value(&json!({"postprocess": 3})).postprocess, PostprocessConfig::default());
    }

    #[test]
    fn duplicate_servers_and_dedup_servers_guard() {
        let mut c = Config::from_value(&json!({
            "usenet_servers": [
                {"host": "news.newshosting.com", "port": 563, "username": "u1", "password": "p1", "connections": 30},
                {"host": "news.eweka.nl", "port": 563, "username": "u2", "password": "p2", "connections": 30},
                {"host": "news.newshosting.com", "port": 563, "username": "u1", "password": "p1", "connections": 30}
            ]
        }));
        assert_eq!(c.duplicate_servers(), vec!["news.newshosting.com:563".to_string()]);
        assert_eq!(c.dedup_servers(), 1);
        assert_eq!(c.servers.len(), 2);
        assert!(c.duplicate_servers().is_empty());
    }

    fn no_store(_: &str, _: &str) -> bool {
        false
    }

    #[test]
    fn index_modes_are_the_three_the_indexer_knows() {
        for mode in INDEX_MODES {
            assert!(valid_index_mode(mode));
        }
        assert!(!valid_index_mode("Live") && !valid_index_mode("") && !valid_index_mode("fast"));
    }

    #[test]
    fn managed_keys_come_from_a_comma_list() {
        assert!(managed_keys_of(None).is_empty());
        assert!(managed_keys_of(Some(" , ")).is_empty());
        assert_eq!(managed_keys_of(Some("api_key, Groups ,parallel_groups")), ["api_key", "groups", "parallel_groups"]);
    }

    #[test]
    fn remux_scope_round_trip_preserves_custom_groups_and_shorter_windows() {
        let mut root = json!({"group":"custom.group", "article_store":{"retention_hours":0,"segment_hours":4,"sweep_interval_secs":800}, "header_store":{"retention_hours":0}});
        assert_eq!(Config::from_value(&root).tracked_groups(), ["custom.group"]);
        assert_eq!(article_settings(&root).retention_hours, 0.0);
        assert_eq!(header_retention(&root), None);
        root["remux_tiers_only"] = json!(true);
        let config = Config::from_value(&root);
        assert_eq!(config.tracked_groups()[0], "custom.group");
        let a = article_settings(&root);
        assert_eq!((a.retention_hours, a.segment_hours, a.sweep_interval_secs), (8.0, 1.0, 60));
        assert_eq!(header_retention(&root).unwrap().as_secs(), 28800);
        root["article_store"]["retention_hours"] = json!(2.5);
        root["header_store"]["retention_hours"] = json!(3);
        assert_eq!(article_settings(&root).retention_hours, 2.5);
        assert_eq!(header_retention(&root).unwrap().as_secs(), 10800);
        let (value, _) = config_value(&config, None, false, &no_store);
        let mut back = Config::from_value(&value);
        assert!(back.remux_tiers_only);
        assert_eq!(back.groups, ["custom.group"]);
        back.groups.extend(["ALT.BINARIES.FLOWED".into(), "alt.binaries.flowed".into()]);
        let tracked = back.tracked_groups();
        assert_eq!(tracked.len(), 83);
        assert!(tracked.iter().any(|g| g == "alt.binaries.wtfnzb.novemeber"));
        assert!(tracked.iter().all(|g| !crate::filters::group_blocked(g)));
        back.remux_tiers_only = false;
        let (value, _) = config_value(&back, Some(value), false, &no_store);
        assert!(!Config::from_value(&value).remux_tiers_only);
    }

    /// The settings pages edit these; the file has to take them and give them back.
    #[test]
    fn a_save_round_trips_the_indexing_and_api_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = Config {
            servers: vec![UsenetServer::new("news.x", "me", "pw", 563)],
            groups: vec!["alt.binaries.a".into()],
            group: "alt.binaries.a".into(),
            index_mode: "live".into(),
            api_host: "0.0.0.0".into(),
            api_port: Some(9191),
            parallel_groups: Some(3),
            max_unsaved_headers: Some(40_000),
            ..Config::default()
        };
        let (value, _) = config_value(&cfg, None, false, &no_store);
        write_toml_at(&path, &value).unwrap();
        let back = Config::from_value(&parse_config(&path, &std::fs::read_to_string(&path).unwrap()).unwrap());
        assert_eq!(back.index_mode, "live");
        assert_eq!(back.api_host, "0.0.0.0");
        assert_eq!(back.api_port, Some(9191));
        assert_eq!(back.parallel_groups, Some(3));
        assert_eq!(back.max_unsaved_headers, Some(40_000));
        assert_eq!(back.servers.len(), 1);
        assert_eq!(back.servers[0].password, "pw", "no keyring took it, soo it stays in the file");

        // back to "worked out": the keys go, rather than staying at the old numbers
        let cleared = Config { parallel_groups: None, max_unsaved_headers: None, ..back };
        let (value, _) = config_value(
            &cleared,
            Some(parse_config(&path, &std::fs::read_to_string(&path).unwrap()).unwrap()),
            false,
            &no_store,
        );
        assert!(value.get("parallel_groups").is_none() && value.get("max_unsaved_headers").is_none(), "{value}");
        assert_eq!(value.get("api_host"), Some(&json!("0.0.0.0")));
    }

    #[test]
    fn the_default_api_host_is_not_written_unless_it_was_there() {
        let cfg = Config::default();
        let (value, _) = config_value(&cfg, None, false, &no_store);
        assert!(value.get("api_host").is_none(), "{value}");
        let (value, _) = config_value(&cfg, Some(json!({"api_host": "0.0.0.0"})), false, &no_store);
        assert_eq!(value.get("api_host"), Some(&json!("127.0.0.1")), "a host in the file is kept up to date");
    }

    #[test]
    fn env_servers_are_never_saved() {
        let cfg = Config { servers: vec![UsenetServer::new("news.env", "me", "pw", 563)], ..Config::default() };
        let (value, _) = config_value(&cfg, Some(json!({"groups": ["a"]})), true, &no_store);
        assert!(value.get("usenet_servers").is_none() && value.get("host").is_none(), "{value}");
    }

    #[test]
    fn provider_keys_are_merged_into_their_tables() {
        let existing = json!({
            "media": {"tmdb": {"api_key": "old", "requests_per_minute": 9}, "tvmaze": {"enabled": false}},
            "groups": ["a"],
        });
        let mut cfg = Config::from_value(&existing);
        cfg.media.tmdb.api_key = "new".into();
        cfg.media.omdb.api_key = "om".into();
        let (value, _) = config_value(&cfg, Some(existing), false, &no_store);
        let media = value.get("media").unwrap();
        assert_eq!(media["tmdb"]["api_key"], json!("new"));
        assert_eq!(media["tmdb"]["requests_per_minute"], json!(9), "the rest of the table is kept");
        assert_eq!(media["tvmaze"]["enabled"], json!(false));
        assert_eq!(media["omdb"]["api_key"], json!("om"));
        assert!(media.get("trakt").is_none(), "an empty key that wasnt there isnt added: {media}");

        // clearing: the key stays, empty, as in config.example.toml
        cfg.media.tmdb.api_key.clear();
        let (value, _) = config_value(&cfg, Some(value), false, &no_store);
        assert_eq!(value["media"]["tmdb"]["api_key"], json!(""));
        let back = Config::from_value(&value);
        assert!(back.media.tmdb.api_key.is_empty() && back.media.omdb.api_key == "om");
    }

    #[test]
    fn a_config_without_provider_keys_gets_no_media_table() {
        let (value, _) = config_value(&Config::default(), None, false, &no_store);
        assert!(value.get("media").is_none(), "{value}");
    }

    #[test]
    fn indexing_reads_its_ranking_bans_and_time_cursors() {
        let v: Value = serde_json::json!({
            "ranked": false,
            "prefer": ["News.Newshosting.com", " news.eweka.nl "],
            "ban": { "alt.binaries.x": ["farm.example"], "alt.binaries.y": "viper.example" },
            "time_cursors": true
        });
        let c = IndexingConfig::from_value(Some(&v));
        assert_eq!(c.prefer, vec!["news.newshosting.com".to_string(), "news.eweka.nl".to_string()]);
        assert!(c.ranks(), "a prefer list ranks");
        assert!(c.time_cursors);
        let mut ban = c.ban.clone();
        ban.sort();
        assert_eq!(
            ban,
            vec![
                ("alt.binaries.x".to_string(), vec!["farm.example".to_string()]),
                ("alt.binaries.y".to_string(), vec!["viper.example".to_string()])
            ]
        );
        assert_eq!(IndexingConfig::from_value(None), IndexingConfig::default());
        assert!(!IndexingConfig::default().ranks());
    }

    #[test]
    fn header_store_retention_and_segment_secs_defaults_and_clamping() {
        assert_eq!(DEFAULT_ROLLING_RETENTION_HOURS, 8.0);
        assert_eq!(DEFAULT_HEADER_STORE_RETENTION_HOURS, DEFAULT_ROLLING_RETENTION_HOURS);
        assert_eq!(DEFAULT_ARTICLE_STORE_RETENTION_HOURS, DEFAULT_ROLLING_RETENTION_HOURS);

        let default_window = Some(std::time::Duration::from_secs(8 * 3600));
        assert_eq!(header_store_retention_from(None), default_window);
        assert_eq!(header_store_retention_from(Some(&json!({"enabled": true}))), default_window);
        assert_eq!(
            header_store_retention_from(Some(&json!({"retention_hours": 6}))),
            Some(std::time::Duration::from_secs(6 * 3600))
        );
        assert_eq!(
            header_store_retention_from(Some(&json!({"retention_hours": "1.5"}))),
            Some(std::time::Duration::from_secs(5400))
        );
        assert_eq!(header_store_retention_from(Some(&json!({"retention_hours": 0}))), None);
        assert_eq!(header_store_retention_from(Some(&json!({"retention_hours": -3}))), None);

        assert_eq!(header_store_segment_secs_from(None), 3600);
        assert_eq!(header_store_segment_secs_from(Some(&json!({"segment_hours": 0.5}))), 1800);
        assert_eq!(header_store_segment_secs_from(Some(&json!({"segment_hours": "2.0"}))), 7200);
        assert_eq!(header_store_segment_secs_from(Some(&json!({"segment_hours": 0.01}))), 300);
        assert_eq!(header_store_segment_secs_from(Some(&json!({"segment_hours": 48}))), 43_200);
        assert_eq!(header_store_segment_secs_from(Some(&json!({"segment_hours": 0}))), 3600);
        assert_eq!(header_store_segment_secs_from(Some(&json!({"segment_hours": -1}))), 3600);
    }

    #[test]
    fn article_store_and_retention_defaults_and_round_trip() {
        let as_def = ArticleStoreConfig::default();
        assert!(!as_def.enabled);
        assert!(as_def.dir.is_empty());
        assert_eq!(as_def.retention_hours, 8.0);
        assert_eq!(as_def.retention(), Some(std::time::Duration::from_secs(8 * 3600)));
        assert_eq!(as_def.segment_hours, 1.0);
        assert_eq!(as_def.segment_secs(), 3600);
        assert_eq!(as_def.sweep_interval_secs, 60);

        let as_parsed = ArticleStoreConfig::from_value(Some(&json!({
            "enabled": true,
            "dir": "articles",
            "retention_hours": 12.5,
            "segment_hours": 0.5,
            "sweep_interval_secs": 120
        })));
        assert!(as_parsed.enabled);
        assert_eq!(as_parsed.dir, "articles");
        assert_eq!(as_parsed.retention(), Some(std::time::Duration::from_secs(45_000)));
        assert_eq!(as_parsed.segment_secs(), 1800);
        assert_eq!(as_parsed.sweep_interval_secs, 120);

        let as_clamped = ArticleStoreConfig::from_value(Some(&json!({
            "retention_hours": 0,
            "segment_hours": 0.01,
            "sweep_interval_secs": 2,
            "auto_vacuum": false,
            "convert_legacy_vacuum": true,
            "vacuum_interval_secs": 0,
            "vacuum_pages_per_pass": 999_999,
            "vacuum_min_free_pages": 0
        })));
        assert_eq!(as_clamped.retention(), None);
        assert_eq!(as_clamped.segment_secs(), 300);
        assert_eq!(as_clamped.sweep_interval_secs, 10);

        let as_upper = ArticleStoreConfig::from_value(Some(&json!({
            "segment_hours": 48,
            "sweep_interval_secs": 999_999
        })));
        assert_eq!(as_upper.segment_secs(), 43_200);
        assert_eq!(as_upper.sweep_interval_secs, 86_400);

        let example = parse_config(Path::new("config.toml"), include_str!("../config.example.toml")).unwrap();
        assert_eq!(ArticleStoreConfig::from_value(example.get("article_store")), ArticleStoreConfig::default());
        assert_eq!(
            header_store_retention_from(example.get("header_store")),
            Some(std::time::Duration::from_secs(8 * 3600))
        );
        assert_eq!(header_store_segment_secs_from(example.get("header_store")), 3600);

        let r_def = RetentionConfig::default();
        assert!(!r_def.enabled());
        assert_eq!((r_def.interval_secs, r_def.batch_size), (60, 1000));

        let r_parsed = RetentionConfig::from_value(Some(&json!({
            "dead_incomplete_hours": 6,
            "unnamed_after_hours": "2.5",
            "processed_complete_hours": -1,
            "interval_secs": 5,
            "batch_size": 50_000
        })));
        assert!(r_parsed.enabled());
        assert_eq!(r_parsed.dead_incomplete_hours, Some(6.0));
        assert_eq!(r_parsed.unnamed_after_hours, Some(2.5));
        assert_eq!(r_parsed.processed_complete_hours, None);
        assert_eq!((r_parsed.interval_secs, r_parsed.batch_size), (10, 10_000));

        let cfg = Config { retention: r_parsed.clone(), ..Config::default() };
        let (val, _) = config_value(&cfg, None, false, &no_store);
        let back = Config::from_value(&val);
        assert_eq!(back.retention, r_parsed);
        let (def_val, _) = config_value(&Config::default(), None, false, &no_store);
        assert!(def_val.get("retention").is_none());
    }
}

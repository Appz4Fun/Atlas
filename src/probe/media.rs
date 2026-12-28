//! Tracks and format from the start of a media file: Matroska, WebM, MP4, AVI, ASF, MPEG program and transport
//! streams, DVD-Video title sets and Blu-ray playlists (see `avi`, `asf`, `mpegps`, `mpegts`, `dvd`, `bluray`). All total functions: bad or cut
//! off bytes give what was read before them.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaInfo {
    pub container: String,
    pub muxing_app: Option<String>,
    pub writing_app: Option<String>,
    /// the segment's own title, often the film's name or the release's
    pub title: Option<String>,
    pub duration_secs: Option<f64>,
    pub video: Vec<VideoTrack>,
    pub audio: Vec<AudioTrack>,
    pub subtitles: Vec<SubtitleTrack>,
    /// the first edition's chapters, in order
    pub chapters: Vec<Chapter>,
    /// The declared Chapters element and its selected entries were fully read,
    /// without hitting the parser's chapter cap. Missing old proof defaults false.
    pub chapters_complete: bool,
    /// when it was muxed, in Unix seconds
    pub muxed_at: Option<i64>,
    /// Matroska's SegmentUID, in hex: the same mux posted again has the same one
    pub segment_uid: Option<String>,
    /// how many chapter editions: more than one is often a seamless branching cut
    pub editions: u32,
    /// the encoder and its version, from the settings x264 and x265 write into the first frame
    pub encoder: Option<String>,
    /// those settings, as they're written
    pub encoder_options: Option<String>,
    /// files attached to it: fonts, cover art
    pub attachments: Vec<Attachment>,
    /// Every encountered Attachments element and its metadata was read without
    /// unknown/truncated lengths, lossy text or parser caps.
    pub attachments_complete: bool,
    /// Transient parser state for multiple Attachments elements.
    #[serde(skip)]
    pub attachment_elements_seen: bool,
    /// tags extracted from Tags element
    pub tags: HashMap<String, String>,
    /// a DVD's ID as libdvdread's `DVDDiscID` makes it (see `dvd::disc_id`): the same disc ripped twice has the same one.
    /// A Blu-ray's is its `id.bdmv` org ID and disc ID in hex (see `bluray::disc_id`).
    pub disc_id: Option<String>,
    /// cover art that was attached whole, kept apart from the JSON
    #[serde(skip)]
    pub cover: Option<Cover>,
    /// Everything before the video was read: the first cluster, or an MP4's `moov`, was reached. False means
    /// more of the file's start would say more.
    pub header_complete: bool,
    /// The encoder's settings ran to their end in what was read, not to the end of the read.
    pub encoder_complete: bool,
    /// Each Matroska track's UID, its kind (1 video, 2 audio, 17 subtitles) and its place in that list: Tags name
    /// their track by UID.
    #[serde(skip)]
    pub track_uids: Vec<(u64, u64, usize)>,
}

/// What mkvmerge counted on a track as it wrote the file, from its statistics tags: exact, not estimated. Two
/// files whose tracks have the same counts were most likely muxed from the same streams.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackStats {
    /// `BPS`: bits per second, over the whole track
    pub bps: Option<u64>,
    /// `NUMBER_OF_FRAMES`: frames, or a subtitle track's events
    pub frames: Option<u64>,
    /// `NUMBER_OF_BYTES`
    pub bytes: Option<u64>,
    /// `DURATION`, in seconds
    pub duration_secs: Option<f64>,
}

/// The title a file's tags name: an IMDb id (`IMDB=tt0133093`), a TMDB id with its kind (`TMDB=movie/603`,
/// `tv/1399`) and a TVDB id (`TVDB=81189`, or `TVDB2=series/81189` as some taggers write it). Only well-formed values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TitleIds {
    pub imdb: Option<i64>,
    /// `(movie, id)`: true for a movie, false for a TV show
    pub tmdb: Option<(bool, i64)>,
    pub tvdb: Option<i64>,
}

impl MediaInfo {
    /// What the tags say the title is.
    pub fn title_ids(&self) -> TitleIds {
        let tag = |name: &str| self.tags.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
        let number = |v: &str| {
            (!v.is_empty() && v.len() <= 10 && v.bytes().all(|b| b.is_ascii_digit()))
                .then(|| v.parse::<i64>().ok())
                .flatten()
                .filter(|n| *n > 0)
        };
        let imdb = tag("IMDB").and_then(|v| v.strip_prefix("tt")).and_then(number);
        let tmdb = tag("TMDB").and_then(|v| v.split_once('/')).and_then(|(kind, id)| match kind {
            "movie" => number(id).map(|n| (true, n)),
            "tv" => number(id).map(|n| (false, n)),
            _ => None,
        });
        let tvdb = tag("TVDB")
            .and_then(number)
            .or_else(|| tag("TVDB2").and_then(|v| v.strip_prefix("series/")).and_then(number));
        TitleIds { imdb, tmdb, tvdb }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attachment {
    pub name: String,
    pub mime: Option<String>,
    /// as the file says: what was read may be less
    pub size: u64,
    pub description: Option<String>,
}

/// A whole JPEG or PNG attached to the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Cover {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chapter {
    pub start_secs: f64,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoTrack {
    pub codec: String,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub display_width: Option<u64>,
    pub display_height: Option<u64>,
    pub frame_rate: Option<f64>,
    pub bit_depth: Option<u64>,
    /// `HDR10`, `HLG`, `PQ`
    pub hdr: Option<String>,
    pub primaries: Option<u64>,
    pub transfer: Option<u64>,
    /// brightest pixel and brightest frame average, in nits
    pub max_cll: Option<u64>,
    pub max_fall: Option<u64>,
    pub dv_profile: Option<u8>,
    pub dv_level: Option<u8>,
    pub dv_enhancement_layer: Option<bool>,
    pub dolby_vision: Option<DolbyVisionInfo>,
    pub language: Option<String>,
    /// The first keyframe's picture data, hashed: SHA-256 over its coded slices (no parameter sets, SEI or Dolby
    /// Vision NAL units, which muxers add and drop), first 8 bytes as 16 hex digits. A remux of the same video
    /// stream has the same; another encode doesn't. None unless that whole frame was in what was read.
    pub keyframe_key: Option<String>,
    /// mkvmerge's statistics tags for the track
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<TrackStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioTrack {
    pub codec: String,
    pub channels: Option<u64>,
    pub sample_rate: Option<f64>,
    pub language: Option<String>,
    pub name: Option<String>,
    /// from the track's name or bitstream probe
    pub atmos: bool,
    pub dtsx: bool,
    /// the commentary flag, or a name that says so
    pub commentary: bool,
    /// the player's pick when nothing else says
    pub default: bool,
    /// The audio stream itself, hashed, 16 hex digits: FLAC's STREAMINFO MD5 of the decoded samples, or the first
    /// eight different AC-3 or E-AC-3 sync frames, byte for byte (frames repeated, as silence is, count once). A remux
    /// of the same audio has the same in any container; another encode doesn't. None for other codecs, or when the
    /// frames read run out first.
    pub stream_key: Option<String>,
    /// mkvmerge's statistics tags for the track
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<TrackStats>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleTrack {
    pub codec: String,
    pub language: Option<String>,
    pub name: Option<String>,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub commentary: bool,
    pub default: bool,
    /// mkvmerge's statistics tags for the track
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<TrackStats>,
    /// A digest of the track's own header (`subtitle_header_key`): an ASS script's styles and info, or a VobSub's
    /// size and palette. The same subtitles muxed again have the same one.
    #[serde(default)]
    pub header_key: Option<String>,
}

const EBML_MAGIC: &[u8] = &[0x1a, 0x45, 0xdf, 0xa3];

pub fn is_matroska(data: &[u8]) -> bool {
    data.starts_with(EBML_MAGIC)
}

pub fn is_mp4(data: &[u8]) -> bool {
    data.get(4..8) == Some(b"ftyp")
}

pub fn parse(data: &[u8]) -> Option<MediaInfo> {
    let mut info = if is_matroska(data) {
        matroska(data)
    } else if is_mp4(data) {
        mp4(data)
    } else if super::avi::is_avi(data) {
        super::avi::avi(data)
    } else if super::asf::is_asf(data) {
        super::asf::asf(data)
    } else if super::mpegps::is_mpeg_ps(data) {
        super::mpegps::mpeg_ps(data)
    } else if super::mpegts::is_mpeg_ts(data) {
        super::mpegts::mpeg_ts(data)
    } else if super::dvd::is_dvd(data) {
        super::dvd::dvd(data)
    } else if super::bluray::is_bluray(data) {
        super::bluray::bluray(data)
    } else {
        return None;
    };
    if let Some((encoder, options, complete)) = encoder_settings(data) {
        info.encoder = Some(encoder);
        info.encoder_options = options;
        info.encoder_complete = complete;
    }
    Some(info)
}

/// The most characters kept of an encoder's settings. x265's run to about 3000.
const MAX_ENCODER_OPTIONS: usize = 6000;

/// What x264 and x265 write as text into an SEI of the first frame: `x264 - core 164 r3095 baee400 - H.264/MPEG-4
/// AVC codec - ... - options: cabac=1 ref=4 ...`, or `x265 (build 199) - 3.5+1-f0c1022b6:[Linux][GCC 10.2.1][64
/// bit] 10bit - H.265/HEVC codec - ... - options: cpuid=1111039 ...`. The encoder with its version, and the options.
/// The encoder, its settings, and whether they ended before the data did: false when they may go on in the next article.
fn encoder_settings(data: &[u8]) -> Option<(String, Option<String>, bool)> {
    let (at, x265) = [(b"x264 - core ".as_slice(), false), (b"x265 (build ".as_slice(), true)]
        .into_iter()
        .find_map(|(needle, x265)| data.windows(needle.len()).position(|w| w == needle).map(|at| (at, x265)))?;
    let rest = &data[at..];
    let stop = rest.iter().position(|b| *b == 0 || !(b.is_ascii_graphic() || *b == b' '));
    let end = stop.unwrap_or(rest.len());
    let complete = stop.is_some() || end >= MAX_ENCODER_OPTIONS + 512;
    let line = String::from_utf8_lossy(&rest[..end.min(MAX_ENCODER_OPTIONS + 512)]).into_owned();
    let mut parts = line.split(" - ");
    parts.next()?;
    let encoder = if x265 {
        // `x265 (build 199)`, then `3.5+1-f0c1022b6:[Linux][GCC 10.2.1][64 bit] 10bit`
        let version = parts.next().and_then(|v| v.split(':').next()).unwrap_or_default();
        format!("x265 {}", version.trim())
    } else {
        // `x264 - core 164 r3095 baee400`
        let core = parts.next().unwrap_or_default();
        format!("x264 {}", core.trim())
    };
    let options = line
        .split_once("options: ")
        .map(|(_, o)| o.trim().chars().take(MAX_ENCODER_OPTIONS).collect::<String>())
        .filter(|o| !o.is_empty());
    Some((encoder.trim().to_string(), options, complete))
}

// ---- EBML

pub(crate) fn element_id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return None;
    }
    let mut id = 0u32;
    for byte in b.get(..len)? {
        id = id << 8 | u32::from(*byte);
    }
    Some((id, len))
}

/// The size, or None for "unknown", and its length.
pub(crate) fn element_size(b: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let mut size = u64::from(first) & ((1u64 << (8 - len)) - 1);
    let mut all_ones = size == (1u64 << (8 - len)) - 1;
    for byte in b.get(1..len)? {
        all_ones &= *byte == 0xff;
        size = size << 8 | u64::from(*byte);
    }
    Some((if all_ones { None } else { Some(size) }, len))
}

/// Calls `each` with every element in `b`. One running past the end gets what's there, and ends the walk.
fn walk(b: &[u8], each: &mut dyn FnMut(u32, &[u8]) -> bool) {
    walk_sized(b, &mut |id, body, _| each(id, body));
}

/// `walk`, also giving the size each element says it has: more than its body when it runs past the end.
fn walk_sized<'a>(b: &'a [u8], each: &mut dyn FnMut(u32, &'a [u8], Option<u64>) -> bool) {
    let mut at = 0usize;
    while at < b.len() {
        let Some((id, id_len)) = b.get(at..).and_then(element_id) else { return };
        let Some((size, size_len)) = b.get(at + id_len..).and_then(element_size) else { return };
        let start = at + id_len + size_len;
        let end = size.map_or(b.len(), |s| start.saturating_add(s as usize)).min(b.len());
        let Some(body) = b.get(start..end) else { return };
        if !each(id, body, size) {
            return;
        }
        at = end;
    }
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |n, byte| n << 8 | u64::from(*byte))
}

fn float(b: &[u8]) -> Option<f64> {
    match b.len() {
        4 => Some(f64::from(f32::from_be_bytes(b.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(b.try_into().ok()?)),
        _ => None,
    }
}

fn text(b: &[u8]) -> String {
    let whole = String::from_utf8_lossy(b.get(..MAX_TRACK_TEXT * 4).unwrap_or(b));
    whole.trim_end_matches('\0').trim().chars().take(MAX_TRACK_TEXT).collect()
}

#[derive(Default)]
struct Track {
    number: Option<u64>,
    uid: Option<u64>,
    kind: u64,
    codec: String,
    language: Option<String>,
    name: Option<String>,
    forced: bool,
    hearing_impaired: bool,
    commentary: bool,
    /// None: not said, which means it is
    flag_default: Option<bool>,
    default_duration: Option<u64>,
    width: Option<u64>,
    height: Option<u64>,
    display_width: Option<u64>,
    display_height: Option<u64>,
    bit_depth: Option<u64>,
    transfer: Option<u64>,
    primaries: Option<u64>,
    mastering: bool,
    max_cll: Option<u64>,
    max_fall: Option<u64>,
    dv: Option<(u8, u8, bool)>,
    dolby_vision: Option<DolbyVisionInfo>,
    channels: Option<u64>,
    sample_rate: Option<f64>,
    codec_private: Option<Vec<u8>>,
}

/// A Dolby Vision configuration record: profile, level, enhancement layer.
fn dv_record(b: &[u8]) -> Option<(u8, u8, bool)> {
    let (a, c) = (*b.get(2)?, *b.get(3)?);
    Some((a >> 1, (a & 1) << 5 | c >> 3, c & 0b10 != 0))
}

fn hdr_name(transfer: Option<u64>, mastering: bool, primaries: Option<u64>, bit_depth: Option<u64>) -> Option<String> {
    match transfer {
        Some(16) if mastering => Some("HDR10".into()),
        Some(16) if primaries == Some(9) && bit_depth.unwrap_or(0) >= 10 => Some("HDR10".into()),
        Some(16) => Some("PQ".into()),
        Some(18) => Some("HLG".into()),
        // mastering data says HDR10 even when the transfer wasn't written down
        None if mastering => Some("HDR10".into()),
        _ => None,
    }
}

fn track_entry(b: &[u8]) -> Track {
    let mut t = Track::default();
    walk(b, &mut |id, v| {
        match id {
            0xD7 => t.number = Some(uint(v)),
            0x73C5 => t.uid = Some(uint(v)),
            0x83 => t.kind = uint(v),
            0x86 => t.codec = text(v),
            0x63A2 => t.codec_private = Some(v.to_vec()),
            0x22B59C => t.language = t.language.take().or_else(|| Some(text(v))),
            // the newer tag says more
            0x22B59D => t.language = Some(text(v)),
            0x536E => t.name = Some(text(v)),
            0x55AA => t.forced = uint(v) != 0,
            0x55AB => t.hearing_impaired = uint(v) != 0,
            0x55AF => t.commentary = uint(v) != 0,
            0x88 => t.flag_default = Some(uint(v) != 0),
            0x23E383 => t.default_duration = Some(uint(v)),
            0xE0 => walk(v, &mut |id, v| {
                match id {
                    0xB0 => t.width = Some(uint(v)),
                    0xBA => t.height = Some(uint(v)),
                    0x54B0 => t.display_width = Some(uint(v)),
                    0x54BA => t.display_height = Some(uint(v)),
                    0x55B0 => walk(v, &mut |id, v| {
                        match id {
                            0x55B2 => t.bit_depth = Some(uint(v)),
                            0x55BA => t.transfer = Some(uint(v)),
                            0x55BB => t.primaries = Some(uint(v)),
                            0x55D0 => t.mastering = true,
                            0x55BC => t.max_cll = Some(uint(v)),
                            0x55BD => t.max_fall = Some(uint(v)),
                            _ => {}
                        }
                        true
                    }),
                    _ => {}
                }
                true
            }),
            0xE1 => walk(v, &mut |id, v| {
                match id {
                    0xB5 => t.sample_rate = float(v),
                    0x9F => t.channels = Some(uint(v)),
                    _ => {}
                }
                true
            }),
            0x41E4 => {
                let (mut kind, mut extra) = (None, None);
                walk(v, &mut |id, v| {
                    match id {
                        0x41E7 => kind = Some(uint(v)),
                        0x41ED => extra = Some(v.to_vec()),
                        _ => {}
                    }
                    true
                });
                // the fourcc of dvcC or dvvC, as a number
                if matches!(kind, Some(0x6476_6343 | 0x6476_7643))
                    && let Some(extra) = extra
                {
                    t.dv = dv_record(&extra);
                    t.dolby_vision = DolbyVisionInfo::from_dvcc_dvvc(&extra);
                }
            }
            _ => {}
        }
        true
    });

    if t.kind == 1
        && let Some(cp) = &t.codec_private
    {
        let codec = t.codec.as_str();
        if codec.starts_with("V_MPEGH/ISO/HEVC") {
            if t.bit_depth.is_none()
                && let Some(d) = HevcDepth::from_hvcc(cp)
            {
                t.bit_depth = Some(u64::from(d));
            }
            if let Some(sps) = extract_sps_from_hvcc(cp)
                && let Some(vui) = H265Sps::parse_vui(&sps)
            {
                if t.primaries.is_none() && vui.colour_primaries > 0 {
                    t.primaries = Some(u64::from(vui.colour_primaries));
                }
                if t.transfer.is_none() && vui.transfer_characteristics > 0 {
                    t.transfer = Some(u64::from(vui.transfer_characteristics));
                }
                if t.bit_depth.is_none() && vui.bit_depth > 0 {
                    t.bit_depth = Some(u64::from(vui.bit_depth));
                }
            }
        } else if codec.starts_with("V_MPEG4/ISO/AVC")
            && t.bit_depth.is_none()
            && let Some(d) = AvcDepth::from_avcc(cp)
        {
            t.bit_depth = Some(u64::from(d));
        }
    }

    t
}

fn matroska(data: &[u8]) -> MediaInfo {
    let mut info = MediaInfo { container: "matroska".into(), ..MediaInfo::default() };
    walk(data, &mut |id, body| {
        match id {
            0x1A45_DFA3 => walk(body, &mut |id, v| {
                if id == 0x4282 {
                    info.container = text(v);
                }
                true
            }),
            0x1853_8067 => segment(body, &mut info),
            _ => {}
        }
        true
    });
    info
}

fn segment(body: &[u8], info: &mut MediaInfo) {
    let mut video_tracks: Vec<(u64, usize, usize)> = Vec::new();
    let mut audio_tracks: Vec<(u64, usize)> = Vec::new();
    let mut next_track_num = 1u64;
    walk_sized(body, &mut |id, v, declared| {
        match id {
            0x1549_A966 => {
                let (mut scale, mut duration) = (1_000_000u64, None);
                walk(v, &mut |id, v| {
                    match id {
                        0x4D80 => info.muxing_app = Some(text(v)),
                        0x7BA9 => info.title = Some(text(v)).filter(|t| !t.is_empty()),
                        0x5741 => info.writing_app = Some(text(v)),
                        0x2AD7B1 => scale = uint(v),
                        0x4489 => duration = float(v),
                        0x4461 => info.muxed_at = date_utc(v),
                        0x73A4 if v.len() == 16 => {
                            info.segment_uid = Some(v.iter().map(|b| format!("{b:02x}")).collect());
                        }
                        _ => {}
                    }
                    true
                });
                info.duration_secs = duration.map(|d| d * scale as f64 / 1e9);
            }
            0x1654_AE6B => walk(v, &mut |id, v| {
                if id == 0xAE {
                    let t = track_entry(v);
                    let track_num = t.number.unwrap_or(next_track_num);
                    next_track_num = track_num.saturating_add(1);
                    if t.kind == 1 && !is_full(info) {
                        // lengthSizeMinusOne: byte 4 of an avcC record, byte 21 of an hvcC one
                        let at = if t.codec.contains("AVC") { 4 } else { 21 };
                        let nal_length_size = t
                            .codec_private
                            .as_deref()
                            .and_then(|cp| cp.get(at))
                            .map(|&b| usize::from(b & 0x03) + 1)
                            .unwrap_or(4);
                        video_tracks.push((track_num, info.video.len(), nal_length_size));
                    } else if t.kind == 2 && !is_full(info) {
                        audio_tracks.push((track_num, info.audio.len()));
                    }
                    add_track(t, info);
                }
                true
            }),
            0x1043_A770 if info.chapters.is_empty() => {
                info.editions = 0;
                walk(v, &mut |id, _| {
                    info.editions += u32::from(id == 0x45B9);
                    true
                });
                let complete = chapters(v, info);
                info.chapters_complete = declared == Some(v.len() as u64) && complete;
            }
            0x1941_A469 => {
                let parsed = attachments(v, info);
                let complete = declared == Some(v.len() as u64) && parsed;
                info.attachments_complete =
                    if info.attachment_elements_seen { info.attachments_complete && complete } else { complete };
                info.attachment_elements_seen = true;
            }
            0x1254_C367 if info.tags.len() < MAX_TAGS => {
                tag_children(v, info, false);
                walk(v, &mut |id, tag| {
                    if info.tags.len() >= MAX_TAGS {
                        return false;
                    }
                    if id == 0x7373 {
                        walk(tag, &mut |id, simple_tag| {
                            if info.tags.len() >= MAX_TAGS {
                                return false;
                            }
                            if id == 0x67C8 {
                                let mut name = None;
                                let mut string_val = None;
                                walk(simple_tag, &mut |id, val| {
                                    match id {
                                        0x45A3 => name = Some(text(val)),
                                        0x4487 => string_val = Some(text(val)),
                                        _ => {}
                                    }
                                    true
                                });
                                if let (Some(n), Some(s)) = (name, string_val)
                                    && !n.is_empty()
                                    && !s.is_empty()
                                    && (info.tags.len() < MAX_TAGS || info.tags.contains_key(&n))
                                {
                                    info.tags.insert(n, s);
                                }
                            }
                            info.tags.len() < MAX_TAGS
                        });
                    }
                    info.tags.len() < MAX_TAGS
                });
            }
            // what's after the first cluster is the video itself
            0x1F43_B675 => {
                info.header_complete = true;
                probe_cluster(v, &video_tracks, &audio_tracks, info);
                return false;
            }
            _ => {}
        }
        true
    });
}

/// The most tags kept from Matroska `Tags` elements.
const MAX_TAGS: usize = 64;

/// The most chapters kept. A Blu-ray has a few dozen; these come from Usenet.
const MAX_CHAPTERS: usize = 256;

// A cut or malformed child cannot become proof merely because its containing
// element's declared bytes were available. This walks boundaries without copies.
fn complete_children(mut body: &[u8]) -> bool {
    while !body.is_empty() {
        let Some((_, id_len)) = element_id(body) else { return false };
        let Some((Some(size), size_len)) = body.get(id_len..).and_then(element_size) else { return false };
        let Some(end) = usize::try_from(size).ok().and_then(|size| id_len.checked_add(size_len)?.checked_add(size))
        else {
            return false;
        };
        let Some(rest) = body.get(end..) else { return false };
        body = rest;
    }
    true
}

/// Chapter extraction with hidden edition filtering (EditionFlagDefault / EditionFlagHidden).
fn chapters(body: &[u8], info: &mut MediaInfo) -> bool {
    let mut selected_chapters = Vec::new();
    let mut found_default = false;
    let mut complete = complete_children(body);

    walk(body, &mut |id, edition| {
        if id != 0x45B9 {
            return true;
        }
        let mut is_hidden = false;
        let mut is_default = false;
        let mut candidate_chaps = Vec::new();
        complete &= complete_children(edition);

        walk(edition, &mut |id, atom| {
            match id {
                0x45BD => is_hidden = uint(atom) != 0,
                0x45DB => is_default = uint(atom) != 0,
                0xB6 if candidate_chaps.len() < MAX_CHAPTERS => {
                    complete &= complete_children(atom);
                    let (mut start, mut chap_hidden, mut name) = (None, false, None);
                    walk(atom, &mut |id, v| {
                        match id {
                            0x91 => start = Some(uint(v)),
                            0x98 => chap_hidden = uint(v) != 0,
                            // the first display is the chapter's main name
                            0x80 if name.is_none() => {
                                complete &= complete_children(v);
                                walk(v, &mut |id, v| {
                                    if id == 0x85 {
                                        name = Some(text(v)).filter(|n| !n.is_empty());
                                    }
                                    true
                                });
                            }
                            _ => {}
                        }
                        true
                    });
                    if start.is_none() && !chap_hidden {
                        complete = false;
                    }
                    if let (Some(start), false) = (start, chap_hidden) {
                        candidate_chaps.push(Chapter { start_secs: start as f64 / 1e9, name });
                    }
                }
                0xB6 => complete = false,
                _ => {}
            }
            true
        });

        // Ignore hidden editions completely
        if is_hidden {
            return true;
        }

        if is_default && !found_default {
            selected_chapters = candidate_chaps;
            found_default = true;
        } else if selected_chapters.is_empty() {
            selected_chapters = candidate_chaps;
        }
        true
    });

    info.chapters = selected_chapters;
    complete
}

/// Matroska's dates count nanoseconds from 2001-01-01.
fn date_utc(b: &[u8]) -> Option<i64> {
    if b.len() != 8 {
        return None;
    }
    let ns = i64::from_be_bytes(b.try_into().ok()?);
    // a zero date is a muxer that didn't set one
    (ns != 0).then(|| 978_307_200 + ns.div_euclid(1_000_000_000))
}

/// The most attachments listed. Anime releases carry a few dozen fonts.
const MAX_ATTACHMENTS: usize = 64;
/// The most characters kept of an attachment's name, type or description: a list, not a store.
const MAX_ATTACHMENT_TEXT: usize = 96;

fn short(b: &[u8]) -> String {
    text(b).chars().take(MAX_ATTACHMENT_TEXT).collect()
}
/// The largest cover kept: covers are a few hundred KB, and each is stored with its release.
pub const MAX_COVER: usize = 512 * 1024;

fn attachment_text_complete(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    let text = text.trim_end_matches('\0').trim();
    text.chars().take(MAX_ATTACHMENT_TEXT + 1).count() <= MAX_ATTACHMENT_TEXT && text == short(bytes)
}

/// Every attachment, and the cover art when it's here whole.
fn attachments(body: &[u8], info: &mut MediaInfo) -> bool {
    let mut best: Option<(u8, Cover)> = None;
    let mut complete = complete_children(body);
    walk_sized(body, &mut |id, file, declared| {
        if id != 0x61A7 {
            return true;
        }
        if info.attachments.len() >= MAX_ATTACHMENTS {
            complete = false;
            return true;
        }
        complete &= declared == Some(file.len() as u64) && complete_children(file);
        let mut a = Attachment::default();
        let mut data: Option<(&[u8], bool)> = None;
        walk_sized(file, &mut |id, v, size| {
            match id {
                0x466E => {
                    complete &= !v.is_empty() && attachment_text_complete(v);
                    a.name = short(v);
                }
                0x4660 => {
                    complete &= attachment_text_complete(v);
                    a.mime = Some(short(v)).filter(|m| !m.is_empty());
                }
                0x467E => {
                    complete &= attachment_text_complete(v);
                    a.description = Some(short(v)).filter(|d| !d.is_empty());
                }
                0x465C => {
                    a.size = size.unwrap_or(v.len() as u64);
                    complete &= size == Some(v.len() as u64);
                    data = Some((v, size == Some(v.len() as u64)));
                }
                _ => {}
            }
            true
        });
        complete &= !a.name.is_empty() && data.is_some();
        if let Some((bytes, true)) = data
            && let Some(rank) = cover_rank(&a.name)
            && best.as_ref().is_none_or(|(r, _)| rank < *r)
            && let Some(cover) = cover_of(bytes)
        {
            best = Some((rank, cover));
        }
        info.attachments.push(a);
        true
    });
    if let Some((_, cover)) = best {
        info.cover = Some(cover);
    }
    complete
}

/// How good a cover a name makes, best first: the Matroska names for cover art, then any image.
pub(super) fn cover_rank(name: &str) -> Option<u8> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.rsplit_once('.').map_or(lower.as_str(), |(stem, _)| stem);
    match stem {
        "cover" => Some(0),
        "cover_land" => Some(1),
        "small_cover" => Some(2),
        "small_cover_land" => Some(3),
        _ if [".jpg", ".jpeg", ".png"].iter().any(|ext| lower.ends_with(ext)) => Some(4),
        _ => None,
    }
}

/// A JPEG or PNG that is all there, by its own markers, and small enough to keep.
pub(crate) fn cover_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() > MAX_COVER {
        return None;
    }
    let mime = if bytes.starts_with(&[0xff, 0xd8, 0xff]) && bytes.ends_with(&[0xff, 0xd9]) {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        && bytes.len() >= 12
        && &bytes[bytes.len() - 8..bytes.len() - 4] == b"IEND"
    {
        "image/png"
    } else {
        return None;
    };
    Some(mime)
}
fn cover_of(bytes: &[u8]) -> Option<Cover> {
    Some(Cover { mime: cover_mime(bytes)?, bytes: bytes.to_vec() })
}

fn says_commentary(name: Option<&str>) -> bool {
    name.is_some_and(|n| n.to_ascii_lowercase().contains("commentary"))
}

/// The most tracks kept. Real files have a few dozen at most, and these come from Usenet.
pub(super) const MAX_TRACKS: usize = 128;
/// The most characters kept of a track's codec, name or language.
pub(super) const MAX_TRACK_TEXT: usize = 256;

pub(super) fn is_full(info: &MediaInfo) -> bool {
    info.video.len() + info.audio.len() + info.subtitles.len() >= MAX_TRACKS
}

fn add_track(t: Track, info: &mut MediaInfo) {
    if is_full(info) {
        return;
    }
    let at = match t.kind {
        1 => Some(info.video.len()),
        2 => Some(info.audio.len()),
        17 => Some(info.subtitles.len()),
        _ => None,
    };
    if let (Some(uid), Some(at)) = (t.uid, at) {
        info.track_uids.push((uid, t.kind, at));
    }
    match t.kind {
        1 => {
            let mut dv_info = t.dolby_vision;
            if dv_info.is_none()
                && let Some((profile, level, el)) = t.dv
            {
                dv_info = Some(DolbyVisionInfo {
                    profile,
                    level: Some(level),
                    rpu_present: true,
                    el_present: el,
                    fel: profile == 7 && el,
                    cm_version: "v2.9".to_string(),
                    from_rpu: false,
                });
            }
            info.video.push(VideoTrack {
                hdr: hdr_name(t.transfer, t.mastering, t.primaries, t.bit_depth),
                codec: t.codec,
                width: t.width,
                height: t.height,
                display_width: t.display_width,
                display_height: t.display_height,
                frame_rate: t.default_duration.filter(|d| *d > 0).map(|d| 1e9 / d as f64),
                bit_depth: t.bit_depth,
                primaries: t.primaries,
                transfer: t.transfer,
                max_cll: t.max_cll,
                max_fall: t.max_fall,
                dv_profile: t.dv.map(|d| d.0),
                dv_level: t.dv.map(|d| d.1),
                dv_enhancement_layer: t.dv.map(|d| d.2),
                dolby_vision: dv_info,
                language: t.language,
                keyframe_key: None,
                stats: None,
            })
        }
        2 => info.audio.push(AudioTrack {
            stream_key: (t.codec == "A_FLAC")
                .then(|| t.codec_private.as_deref().and_then(|cp| cp.strip_prefix(b"fLaC")).and_then(flac_key))
                .flatten(),
            atmos: t.name.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains("atmos")),
            dtsx: t.name.as_deref().is_some_and(|n| {
                let lower = n.to_ascii_lowercase();
                lower.contains("dts:x") || lower.contains("dts-x") || lower.contains("dtsx")
            }),
            commentary: t.commentary || says_commentary(t.name.as_deref()),
            default: t.flag_default.unwrap_or(true),
            codec: t.codec,
            channels: t.channels,
            sample_rate: t.sample_rate,
            language: t.language,
            name: t.name,
            stats: None,
        }),
        17 => info.subtitles.push(SubtitleTrack {
            header_key: t.codec_private.as_deref().and_then(|cp| subtitle_header_key(&t.codec, cp)),
            forced: t.forced,
            commentary: t.commentary || says_commentary(t.name.as_deref()),
            hearing_impaired: t.hearing_impaired
                || t.name.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains("sdh")),
            default: t.flag_default.unwrap_or(true),
            codec: t.codec,
            language: t.language,
            name: t.name,
            stats: None,
        }),
        _ => {}
    }
}

// ---- Matroska Tags at the end of the file

/// The Tags element's ID, as a SeekHead names it.
const TAGS_ID: [u8; 4] = [0x12, 0x54, 0xC3, 0x67];

/// The tag names mkvmerge writes per track, counted while it muxed. They go on the track, not in `tags`.
const STATISTICS: [&str; 7] = [
    "BPS",
    "DURATION",
    "NUMBER_OF_FRAMES",
    "NUMBER_OF_BYTES",
    "_STATISTICS_WRITING_APP",
    "_STATISTICS_WRITING_DATE_UTC",
    "_STATISTICS_TAGS",
];

/// An element's ID, where its body starts, and its size (None: unknown), from its first byte at `at`.
fn head(b: &[u8], at: usize) -> Option<(u32, usize, Option<usize>)> {
    let (id, id_len) = element_id(b.get(at..)?)?;
    let (size, size_len) = element_size(b.get(at + id_len..)?)?;
    let size = match size {
        Some(s) => Some(usize::try_from(s).ok()?),
        None => None,
    };
    Some((id, at + id_len + size_len, size))
}

/// The whole length of the element starting `b`: its ID, size and body. None when it can't be told.
pub fn element_len(b: &[u8]) -> Option<u64> {
    let (_, body_at, size) = head(b, 0)?;
    Some(body_at as u64 + size? as u64)
}

/// Where the file's Tags are, as file offsets from its first byte, when the front's SeekHead puts them past the
/// first Cluster, where the front isn't read: mkvmerge writes its Tags, with the statistics of every track, after
/// the last one. Nearest first; empty when the SeekHead names none there.
pub fn matroska_tags_past(front: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some((id, body_at, size)) = head(front, at) {
        if id != 0x1853_8067 {
            let Some(size) = size else { return out };
            at = body_at.saturating_add(size);
            continue;
        }
        // the segment's children, up to its first Cluster; SeekPositions count from where its body starts
        let end = size.map_or(front.len(), |s| body_at.saturating_add(s)).min(front.len());
        let (mut child, mut cluster) = (body_at, None);
        while child < end {
            let Some((id, child_at, Some(size))) = head(front, child) else { break };
            if id == 0x1F43_B675 {
                cluster = Some(child);
                break;
            }
            if id == 0x114D_9B74 {
                let body = front.get(child_at..child_at.saturating_add(size).min(end)).unwrap_or_default();
                walk(body, &mut |id, seek| {
                    if id == 0x4DBB {
                        let (mut is_tags, mut position) = (false, None);
                        walk(seek, &mut |id, v| {
                            match id {
                                0x53AB => is_tags = v == TAGS_ID,
                                0x53AC if v.len() <= 8 => position = Some(uint(v)),
                                _ => {}
                            }
                            true
                        });
                        if let Some(position) = position
                            && is_tags
                        {
                            out.push((body_at as u64).saturating_add(position));
                        }
                    }
                    true
                });
            }
            child = child_at.saturating_add(size);
        }
        // Tags in front of the first Cluster were read with the rest of the header
        let past = cluster.unwrap_or(front.len()) as u64;
        out.retain(|p| *p >= past);
        out.sort_unstable();
        out.dedup();
        return out;
    }
    out
}

/// Reads a Tags element, `tags` starting at its ID, found after the Clusters: each track's statistics go on the
/// track, the other tags into `info.tags` as the front's do, except those that can name a person, which aren't kept.
/// Only whole Tag elements count: a value cut off at the end of what was read would be wrong. Whether it found any.
pub fn tail_tags(tags: &[u8], info: &mut MediaInfo) -> bool {
    let Some((_, body_at, size)) = head(tags, 0).filter(|(id, _, _)| *id == 0x1254_C367) else { return false };
    let end = size.map_or(tags.len(), |s| body_at.saturating_add(s)).min(tags.len());
    tag_children(tags.get(body_at..end).unwrap_or_default(), info, true)
}

/// The most tracks one Tag is read for.
const MAX_TAG_TARGETS: usize = 16;

/// Goes through a Tags element's body: the statistics of each Tag aimed at a track go on that track, and with
/// `keep`, the other tags go into `info.tags`. Whether a track got any.
fn tag_children(body: &[u8], info: &mut MediaInfo, keep: bool) -> bool {
    let mut found = false;
    walk_sized(body, &mut |id, tag, size| {
        // a Tag cut off at the end of what was read
        if id != 0x7373 || size != Some(tag.len() as u64) {
            return true;
        }
        let mut uids = Vec::new();
        let mut simple = Vec::new();
        walk_sized(tag, &mut |id, v, size| {
            match id {
                0x63C0 => walk(v, &mut |id, v| {
                    if id == 0x63C5 && v.len() <= 8 && uids.len() < MAX_TAG_TARGETS {
                        uids.push(uint(v));
                    }
                    true
                }),
                0x67C8 if size == Some(v.len() as u64) => {
                    let (mut name, mut value) = (None, None);
                    walk(v, &mut |id, v| {
                        match id {
                            0x45A3 => name = Some(text(v)),
                            0x4487 => value = Some(text(v)),
                            _ => {}
                        }
                        true
                    });
                    if let (Some(name), Some(value)) = (name, value)
                        && !name.is_empty()
                        && !value.is_empty()
                        && simple.len() < MAX_TAGS
                    {
                        simple.push((name, value));
                    }
                }
                _ => {}
            }
            true
        });
        for (name, value) in simple {
            let upper = name.to_ascii_uppercase();
            if STATISTICS.contains(&upper.as_str()) {
                // 0 aims at every track, which says nothing of one
                for uid in uids.iter().filter(|u| **u != 0) {
                    found |= track_stat(info, *uid, &upper, &value);
                }
            } else if keep
                && !names_a_person(&upper, &value)
                && (info.tags.len() < MAX_TAGS || info.tags.contains_key(&name))
            {
                info.tags.insert(name, value);
            }
        }
        true
    });
    found
}

/// A tag the release page never shows, as `web` has it: the encoder's or buyer's name, an e-mail address.
fn names_a_person(upper: &str, value: &str) -> bool {
    upper == "ENCODED_BY" || upper.starts_with("PURCHASE_") || upper.contains("EMAIL") || value.contains('@')
}

/// One statistics tag onto the track with that UID. Whether it was one of the counts kept.
fn track_stat(info: &mut MediaInfo, uid: u64, name: &str, value: &str) -> bool {
    let Some(&(_, kind, at)) = info.track_uids.iter().find(|(u, _, _)| *u == uid) else { return false };
    let stats = match kind {
        1 => info.video.get_mut(at).map(|t| &mut t.stats),
        2 => info.audio.get_mut(at).map(|t| &mut t.stats),
        17 => info.subtitles.get_mut(at).map(|t| &mut t.stats),
        _ => None,
    };
    let Some(stats) = stats else { return false };
    let number = || value.trim().parse::<u64>().ok();
    let s = stats.get_or_insert_with(TrackStats::default);
    match name {
        "BPS" => s.bps = number(),
        "NUMBER_OF_FRAMES" => s.frames = number(),
        "NUMBER_OF_BYTES" => s.bytes = number(),
        "DURATION" => s.duration_secs = clock_secs(value),
        _ => {}
    }
    if *s == TrackStats::default() {
        *stats = None;
        return false;
    }
    true
}

/// `01:23:45.678000000` as seconds.
fn clock_secs(value: &str) -> Option<f64> {
    let mut parts = value.trim().split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (h, m, s) = (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?, s.parse::<f64>().ok()?);
    if m >= 60 || !(0.0..60.0).contains(&s) {
        return None;
    }
    let whole_seconds = h.checked_mul(3600)?.checked_add(m * 60)?;
    Some(whole_seconds as f64 + s)
}

// ---- MP4

fn boxes<'a>(b: &'a [u8], each: &mut dyn FnMut(&[u8; 4], &'a [u8])) {
    let mut at = 0usize;
    while let Some(head_end) = at.checked_add(8)
        && let Some(head) = b.get(at..head_end)
    {
        let mut size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        let mut start = head_end;
        if size == 1 {
            let Some(ext_end) = at.checked_add(16) else { return };
            let Some(long) = b.get(head_end..ext_end) else { return };
            let Ok(long_size) = usize::try_from(u64::from_be_bytes(long.try_into().unwrap_or([0; 8]))) else {
                return;
            };
            size = long_size;
            start = ext_end;
        } else if size == 0 {
            size = b.len() - at;
        }
        if size < start - at {
            return;
        }
        let end = at.saturating_add(size).min(b.len());
        each(&kind, b.get(start..end).unwrap_or(&[]));
        at = end;
    }
}

fn mp4(data: &[u8]) -> MediaInfo {
    mp4_with(data, data)
}

/// `mp4`, with `file_start` the bytes the sample offsets count from: `data` itself for a file read from its start,
/// the file's front for a moov read alone from its end.
fn mp4_with(data: &[u8], file_start: &[u8]) -> MediaInfo {
    let mut info = MediaInfo { container: "mp4".into(), ..MediaInfo::default() };
    boxes(data, &mut |kind, body| {
        if kind == b"moov" {
            moov(body, data, file_start, &mut info);
        }
    });
    info.header_complete = has_whole_moov(data);

    if let Some(v) = info.video.first_mut()
        && v.dolby_vision.as_ref().is_none_or(|d| !d.rpu_present || (d.profile == 7 && !d.fel))
        && let Some(dv) = DolbyVisionInfo::parse_rpu(data)
    {
        apply_rpu_to_video_track(v, dv);
    }

    info
}

/// Whether a top level `moov` is all there.
fn has_whole_moov(data: &[u8]) -> bool {
    let mut at = 0usize;
    while let Some(head_end) = at.checked_add(8)
        && let Some(head) = data.get(at..head_end)
    {
        let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let mut head_size = 8u64;
        if size == 1 {
            let Some(ext_end) = at.checked_add(16) else { return false };
            let Some(long) = data.get(head_end..ext_end) else { return false };
            size = u64::from_be_bytes(long.try_into().unwrap_or([0; 8]));
            head_size = 16;
        } else if size == 0 {
            size = (data.len() - at) as u64;
        }
        if size < head_size {
            return false;
        }
        let Some(end) = usize::try_from(size).ok().and_then(|s| at.checked_add(s)) else { return false };
        if &head[4..8] == b"moov" {
            return end <= data.len();
        }
        if end > data.len() {
            return false;
        }
        at = end;
    }
    false
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn collect_moov_chunk_offsets(moov_body: &[u8]) -> Vec<usize> {
    const MAX_CHUNK_OFFSETS: usize = 16;
    let mut all_offsets = Vec::new();
    let mut traks_seen = 0usize;
    boxes(moov_body, &mut |kind, trak_v| {
        if kind != b"trak" || traks_seen >= MAX_TRACKS {
            return;
        }
        traks_seen += 1;
        boxes(trak_v, &mut |kind, mdia_v| {
            if kind == b"mdia" {
                boxes(mdia_v, &mut |kind, minf_v| {
                    if kind == b"minf" {
                        boxes(minf_v, &mut |kind, stbl_v| {
                            if kind == b"stbl" {
                                let mut track_offsets = 0usize;
                                boxes(stbl_v, &mut |kind, v| match kind {
                                    b"stco" => {
                                        let count = be32(v, 4).unwrap_or(0).min(MAX_CHUNK_OFFSETS as u32) as usize;
                                        for i in 0..count {
                                            if track_offsets >= MAX_CHUNK_OFFSETS {
                                                break;
                                            }
                                            if let Some(off) = be32(v, 8 + i * 4).map(|o| o as usize) {
                                                all_offsets.push(off);
                                                track_offsets += 1;
                                            }
                                        }
                                    }
                                    b"co64" => {
                                        let count = be32(v, 4).unwrap_or(0).min(MAX_CHUNK_OFFSETS as u32) as usize;
                                        for i in 0..count {
                                            if track_offsets >= MAX_CHUNK_OFFSETS {
                                                break;
                                            }
                                            if let Some(bytes) = v.get(8 + i * 8..16 + i * 8)
                                                && let Ok(arr) = <[u8; 8]>::try_from(bytes)
                                                && let Ok(off) = usize::try_from(u64::from_be_bytes(arr))
                                            {
                                                all_offsets.push(off);
                                                track_offsets += 1;
                                            }
                                        }
                                    }
                                    _ => {}
                                });
                            }
                        });
                    }
                });
            }
        });
    });
    all_offsets.sort_unstable();
    all_offsets.dedup();
    all_offsets
}

/// The first sample's size, from `stsz` or `stz2`.
fn first_sample_size(stsz: Option<&[u8]>, stz2: Option<&[u8]>) -> Option<usize> {
    if let Some(v) = stsz {
        let default_size = be32(v, 4)? as usize;
        if be32(v, 8)? == 0 {
            return None;
        }
        return Some(if default_size > 0 { default_size } else { be32(v, 12)? as usize }).filter(|n| *n > 0);
    }
    let v = stz2?;
    if be32(v, 8)? == 0 {
        return None;
    }
    let size = match *v.get(7)? {
        8 => usize::from(*v.get(12)?),
        16 => usize::from(be16(v, 12)?),
        // 4-bit sizes are for tiny samples, never a keyframe
        _ => return None,
    };
    Some(size).filter(|n| *n > 0)
}

fn mp4_chunk_byte_len(
    chunk_idx_1based: u32,
    stsc: &[(u32, u32)],
    stsz: Option<&[u8]>,
    stz2: Option<&[u8]>,
    max_probe: usize,
) -> Option<usize> {
    mp4_chunk_extent(chunk_idx_1based, stsc, stsz, stz2, max_probe).map(|(len, _)| len)
}

/// A chunk's length in bytes as `mp4_chunk_byte_len` reads it, and whether that is all of it: false when the
/// `max_probe` bytes or the 256 samples it sums at most cut it short.
fn mp4_chunk_extent(
    chunk_idx_1based: u32,
    stsc: &[(u32, u32)],
    stsz: Option<&[u8]>,
    stz2: Option<&[u8]>,
    max_probe: usize,
) -> Option<(usize, bool)> {
    if stsz.is_none() && stz2.is_none() {
        return None;
    }
    let chunk_idx = chunk_idx_1based.max(1);
    let (first_sample, samples_in_chunk) = if stsc.is_empty() {
        ((chunk_idx - 1) as usize, 1usize)
    } else {
        let samples_for_chunk = |c: u32| -> usize {
            stsc.iter()
                .rev()
                .find(|&&(first_chunk, _)| first_chunk <= c)
                .or_else(|| stsc.first())
                .map(|&(_, spc)| spc as usize)
                .unwrap_or(1)
        };
        let mut first = 0usize;
        for c in 1..chunk_idx {
            first = first.saturating_add(samples_for_chunk(c));
        }
        (first, samples_for_chunk(chunk_idx))
    };

    if samples_in_chunk == 0 {
        return Some((0, true));
    }

    if let Some(v) = stsz {
        let default_size = be32(v, 4)? as usize;
        let sample_count = be32(v, 8)? as usize;
        if default_size > 0 {
            if sample_count > 0 && first_sample >= sample_count {
                return Some((0, true));
            }
            let count =
                if sample_count > 0 { samples_in_chunk.min(sample_count - first_sample) } else { samples_in_chunk };
            let len = count.saturating_mul(default_size);
            return Some((len.min(max_probe), len <= max_probe));
        }
        if first_sample >= sample_count {
            return Some((0, true));
        }
        let all = samples_in_chunk.min(sample_count - first_sample);
        let count = all.min(256);
        let mut total = 0usize;
        for s in 0..count {
            let entry_off = 12usize.checked_add(first_sample.checked_add(s)?.checked_mul(4)?)?;
            let sz = be32(v, entry_off)? as usize;
            total = total.saturating_add(sz);
            if total >= max_probe {
                return Some((max_probe, false));
            }
        }
        return Some((total, count == all));
    }

    if let Some(v) = stz2 {
        let field_size = usize::from(*v.get(7)?);
        let sample_count = be32(v, 8)? as usize;
        if first_sample >= sample_count {
            return Some((0, true));
        }
        let all = samples_in_chunk.min(sample_count - first_sample);
        let count = all.min(256);
        let mut total = 0usize;
        for s in 0..count {
            let idx = first_sample.checked_add(s)?;
            let sz = match field_size {
                4 => {
                    let b = *v.get(12 + idx / 2)?;
                    usize::from(if idx % 2 == 0 { b >> 4 } else { b & 0x0F })
                }
                8 => usize::from(*v.get(12 + idx)?),
                16 => usize::from(be16(v, 12 + idx.checked_mul(2)?)?),
                _ => return None,
            };
            total = total.saturating_add(sz);
            if total >= max_probe {
                return Some((max_probe, false));
            }
        }
        return Some((total, count == all));
    }

    None
}

fn moov(body: &[u8], full_data: &[u8], file_start: &[u8], info: &mut MediaInfo) {
    let all_chunk_offsets = collect_moov_chunk_offsets(body);
    boxes(body, &mut |kind, v| match kind {
        b"mvhd" => {
            let (scale, duration) = if v.first() == Some(&1) {
                (be32(v, 20), v.get(24..32).map(|d| u64::from_be_bytes(d.try_into().unwrap_or([0; 8]))))
            } else {
                (be32(v, 12), be32(v, 16).map(u64::from))
            };
            if let (Some(scale), Some(duration)) = (scale, duration)
                && scale > 0
            {
                info.duration_secs = Some(duration as f64 / f64::from(scale));
            }
        }
        b"trak" => trak(v, full_data, file_start, &all_chunk_offsets, info),
        _ => {}
    });
}

fn mp4_language(code: u16) -> Option<String> {
    let c = |shift: u16| char::from(((code >> shift) & 0x1f) as u8 + 0x60);
    let lang: String = [c(10), c(5), c(0)].iter().collect();
    (lang.chars().all(|ch| ch.is_ascii_lowercase()) && lang != "und").then_some(lang)
}

/// Checks ETSI TS 102 366 Annex F `EC3SpecificBox` (`dec3`) for Dolby Atmos (JOC) extension flag.
fn parse_dec3_atmos(v: &[u8]) -> bool {
    if v.len() < 5 {
        return false;
    }
    let header = u16::from_be_bytes([v[0], v[1]]);
    let num_ind_sub = (header & 0x07) as usize;
    let mut pos = 2usize;
    for _ in 0..=num_ind_sub {
        let Some(sub) = v.get(pos..pos + 3) else { return false };
        let num_dep_sub = (sub[2] >> 1) & 0x0f;
        pos += if num_dep_sub > 0 { 4 } else { 3 };
    }
    let Some(&ext_flags) = v.get(pos) else { return false };
    (ext_flags & 0x01) != 0 && v.get(pos + 1).is_none_or(|&joc_objects| (1..=16).contains(&joc_objects))
}

/// Checks `MLPConfigBox` (`dmlp`) for TrueHD Atmos substream/channel configuration.
fn parse_dmlp_atmos(v: &[u8]) -> bool {
    if v.len() >= 10 {
        let substreams = (v[6] >> 4) & 0x0f;
        (v[6] & 0x80) != 0 || (substreams >= 1 && (v[7] & 0x01) != 0)
    } else {
        false
    }
}

fn trak(body: &[u8], full_data: &[u8], file_start: &[u8], all_chunk_offsets: &[usize], info: &mut MediaInfo) {
    const MAX_CHUNK_OFFSETS: usize = 16;
    const MAX_AUDIO_CHUNK_PROBE: usize = 4096;

    if is_full(info) {
        return;
    }
    let (mut handler, mut language, mut entry): ([u8; 4], Option<String>, Option<Vec<u8>>) = ([0; 4], None, None);
    let mut chunk_offsets: Vec<(u32, usize)> = Vec::new();
    let mut stsc_entries: Vec<(u32, u32)> = Vec::new();
    let mut stsz_box: Option<&[u8]> = None;
    let mut stz2_box: Option<&[u8]> = None;
    boxes(body, &mut |kind, v| {
        if kind == b"mdia" {
            boxes(v, &mut |kind, v| match kind {
                b"hdlr" => {
                    if let Some(h) = v.get(8..12) {
                        handler.copy_from_slice(h);
                    }
                }
                b"mdhd" => {
                    let at = if v.first() == Some(&1) { 32 } else { 20 };
                    language = be16(v, at).and_then(mp4_language);
                }
                b"minf" => boxes(v, &mut |kind, v| {
                    if kind == b"stbl" {
                        boxes(v, &mut |kind, v| match kind {
                            b"stsd" => {
                                entry = v.get(8..).map(<[u8]>::to_vec);
                            }
                            b"stco" => {
                                let count = be32(v, 4).unwrap_or(0).min(MAX_CHUNK_OFFSETS as u32) as usize;
                                for i in 0..count {
                                    if chunk_offsets.len() >= MAX_CHUNK_OFFSETS {
                                        break;
                                    }
                                    if let Some(off) = be32(v, 8 + i * 4).map(|o| o as usize)
                                        && !chunk_offsets.iter().any(|&(_, existing)| existing == off)
                                    {
                                        chunk_offsets.push((i as u32 + 1, off));
                                    }
                                }
                            }
                            b"co64" => {
                                let count = be32(v, 4).unwrap_or(0).min(MAX_CHUNK_OFFSETS as u32) as usize;
                                for i in 0..count {
                                    if chunk_offsets.len() >= MAX_CHUNK_OFFSETS {
                                        break;
                                    }
                                    if let Some(bytes) = v.get(8 + i * 8..16 + i * 8)
                                        && let Ok(arr) = <[u8; 8]>::try_from(bytes)
                                        && let Ok(off) = usize::try_from(u64::from_be_bytes(arr))
                                        && !chunk_offsets.iter().any(|&(_, existing)| existing == off)
                                    {
                                        chunk_offsets.push((i as u32 + 1, off));
                                    }
                                }
                            }
                            b"stsc" if stsc_entries.is_empty() => {
                                let count = be32(v, 4).unwrap_or(0).min(MAX_CHUNK_OFFSETS as u32) as usize;
                                for i in 0..count {
                                    let Some(first_chunk) = be32(v, 8 + i * 12) else { break };
                                    let Some(samples_per_chunk) = be32(v, 12 + i * 12) else { break };
                                    if first_chunk >= 1 {
                                        stsc_entries.push((first_chunk, samples_per_chunk));
                                    }
                                    if first_chunk > MAX_CHUNK_OFFSETS as u32 {
                                        break;
                                    }
                                }
                            }
                            b"stsz" if stsz_box.is_none() && v.len() >= 12 => {
                                stsz_box = Some(v);
                            }
                            b"stz2" if stz2_box.is_none() && v.len() >= 12 => {
                                stz2_box = Some(v);
                            }
                            _ => {}
                        });
                    }
                }),
                _ => {}
            });
        }
    });
    let chunk_slice = |chunk_idx: u32, off: usize| -> Option<&[u8]> {
        let mut end = off.saturating_add(MAX_AUDIO_CHUNK_PROBE).min(full_data.len());
        if let Some(chunk_len) = mp4_chunk_byte_len(chunk_idx, &stsc_entries, stsz_box, stz2_box, MAX_AUDIO_CHUNK_PROBE)
        {
            end = end.min(off.saturating_add(chunk_len));
        }
        if let Some(&next_off) = all_chunk_offsets.iter().find(|&&o| o > off) {
            end = end.min(next_off);
        }
        full_data.get(off..end)
    };
    let Some(entry) = entry else { return };
    let Some(fourcc) = entry.get(4..8) else { return };
    let codec = String::from_utf8_lossy(fourcc).to_string();
    match &handler {
        b"vide" => {
            let mut track = VideoTrack {
                codec,
                width: be16(&entry, 32).map(u64::from),
                height: be16(&entry, 34).map(u64::from),
                language,
                ..VideoTrack::default()
            };
            let mut nal_length_size = 4usize;
            boxes(entry.get(86..).unwrap_or(&[]), &mut |kind, v| {
                if (kind == b"dvcC" || kind == b"dvvC")
                    && track.dv_profile.is_none()
                    && let Some((profile, level, el)) = dv_record(v)
                {
                    track.dv_profile = Some(profile);
                    track.dv_level = Some(level);
                    track.dv_enhancement_layer = Some(el);
                    track.dolby_vision = DolbyVisionInfo::from_dvcc_dvvc(v);
                } else if kind == b"hvcC" {
                    if let Some(&len_byte) = v.get(21) {
                        nal_length_size = usize::from(len_byte & 0x03) + 1;
                    }
                    if track.bit_depth.is_none() {
                        track.bit_depth = HevcDepth::from_hvcc(v).map(u64::from);
                    }
                    if let Some(sps) = extract_sps_from_hvcc(v)
                        && let Some(vui) = H265Sps::parse_vui(&sps)
                    {
                        if track.primaries.is_none() && vui.colour_primaries > 0 {
                            track.primaries = Some(u64::from(vui.colour_primaries));
                        }
                        if track.transfer.is_none() && vui.transfer_characteristics > 0 {
                            track.transfer = Some(u64::from(vui.transfer_characteristics));
                        }
                        if track.bit_depth.is_none() && vui.bit_depth > 0 {
                            track.bit_depth = Some(u64::from(vui.bit_depth));
                        }
                        if track.hdr.is_none() {
                            track.hdr = vui.hdr;
                        }
                    }
                } else if kind == b"avcC" {
                    if let Some(&len_byte) = v.get(4) {
                        nal_length_size = usize::from(len_byte & 0x03) + 1;
                    }
                    if track.bit_depth.is_none() {
                        track.bit_depth = AvcDepth::from_avcc(v).map(u64::from);
                    }
                }
            });
            for &(chunk_idx, off) in &chunk_offsets {
                let Some(chunk) = chunk_slice(chunk_idx, off) else { continue };
                if let Some(dv) = DolbyVisionInfo::parse_rpu_with_length_size(chunk, nal_length_size) {
                    apply_rpu_to_video_track(&mut track, dv);
                    break;
                }
            }
            // the first sample, the first keyframe of a playable track, starts the first chunk
            if let Some(&(_, off)) = chunk_offsets.iter().find(|&&(chunk, _)| chunk == 1)
                && let Some(size) = first_sample_size(stsz_box, stz2_box)
                && let Some(frame) = file_start.get(off..off.saturating_add(size))
                && frame.len() == size
            {
                track.keyframe_key = keyframe_key(&track.codec, frame, nal_length_size);
            }
            if track.hdr.is_none() {
                track.hdr = hdr_name(track.transfer, false, track.primaries, track.bit_depth);
            }
            info.video.push(track);
        }
        b"soun" => {
            let mut atmos = false;
            let mut dtsx = codec.eq_ignore_ascii_case("dtsx");
            let can_probe_dtsx = codec.is_empty() || codec.to_ascii_lowercase().contains("dts");
            let mut stream_key = None;
            boxes(entry.get(36..).unwrap_or(&[]), &mut |kind, v| {
                if (kind == b"dec3" && parse_dec3_atmos(v)) || (kind == b"dmlp" && parse_dmlp_atmos(v)) {
                    atmos = true;
                }
                if kind == b"dfLa" && codec == "fLaC" {
                    stream_key = v.get(4..).and_then(flac_key);
                }
            });
            if is_ac3(&codec) {
                // chunk offsets count from the file's start, which a tail `moov` read apart from it doesn't hold
                stream_key =
                    mp4_ac3_key(&chunk_offsets, &stsc_entries, stsz_box, stz2_box, all_chunk_offsets, file_start);
            }
            for &(chunk_idx, off) in &chunk_offsets {
                if atmos && (dtsx || !can_probe_dtsx) {
                    break;
                }
                let Some(chunk) = chunk_slice(chunk_idx, off) else { continue };
                if !atmos {
                    let chunk_has_atmos = match codec.as_str() {
                        "ec-3" => AudioBitstream::has_eac3_atmos_frame(chunk),
                        "mlpa" => AudioBitstream::has_truehd_atmos(chunk),
                        _ => false,
                    };
                    if chunk_has_atmos {
                        atmos = true;
                    }
                }
                if !dtsx && can_probe_dtsx && AudioBitstream::has_dtsx_sync(chunk) {
                    dtsx = true;
                }
            }
            info.audio.push(AudioTrack {
                codec,
                channels: be16(&entry, 24).map(u64::from),
                sample_rate: be32(&entry, 32).map(|rate| f64::from(rate >> 16)),
                language,
                atmos,
                dtsx,
                stream_key,
                ..AudioTrack::default()
            });
        }
        b"subt" | b"text" | b"sbtl" => {
            info.subtitles.push(SubtitleTrack { codec, language, ..SubtitleTrack::default() });
        }
        _ => {}
    }
}

/// The AC-3 audio key of an MP4 track, from its first chunks in order, each read whole, while they're in `data`.
fn mp4_ac3_key(
    chunk_offsets: &[(u32, usize)],
    stsc: &[(u32, u32)],
    stsz: Option<&[u8]>,
    stz2: Option<&[u8]>,
    all_chunk_offsets: &[usize],
    data: &[u8],
) -> Option<String> {
    const MAX_CHUNK: usize = 1 << 20;
    let mut frame_key = FrameKey::default();
    for chunk_idx in 1u32.. {
        let Some(&(_, off)) = chunk_offsets.iter().find(|&&(idx, _)| idx == chunk_idx) else { break };
        let Some((len, whole)) = mp4_chunk_extent(chunk_idx, stsc, stsz, stz2, MAX_CHUNK).filter(|&(l, _)| l > 0)
        else {
            break;
        };
        // a chunk that runs into the next one's offset isn't what the tables say
        if all_chunk_offsets.iter().any(|&o| o > off && o < off.saturating_add(len)) {
            break;
        }
        let Some(chunk) = data.get(off..off.saturating_add(len)) else {
            frame_key.feed(data.get(off..).unwrap_or(&[]));
            break;
        };
        frame_key.feed(chunk);
        // a chunk read only in part: what's after it isn't the next frame
        if frame_key.done() || !whole {
            break;
        }
    }
    frame_key.key()
}

fn apply_rpu_to_video_track(v: &mut VideoTrack, mut dv: DolbyVisionInfo) {
    if v.dv_profile.is_none() {
        v.dv_profile = Some(dv.profile);
    }
    if v.dv_level.is_none() {
        v.dv_level = dv.level;
    } else if dv.level.is_none() || dv.level == Some(0) {
        dv.level = v.dv_level;
    }
    if v.dv_enhancement_layer.is_none() {
        v.dv_enhancement_layer = Some(dv.el_present);
    }
    v.dolby_vision = Some(dv);
}

fn skip_matroska_lace_header(flags: u8, payload: &[u8]) -> Option<&[u8]> {
    match (flags >> 1) & 0x03 {
        0 => Some(payload),
        1 => {
            let lace_count = usize::from(*payload.first()?);
            let mut pos = 1usize;
            for _ in 0..lace_count {
                while *payload.get(pos)? == 0xFF {
                    pos += 1;
                }
                pos += 1;
            }
            payload.get(pos..)
        }
        2 => payload.get(1..),
        3 => {
            let lace_count = usize::from(*payload.first()?);
            let mut pos = 1usize;
            for _ in 0..lace_count {
                let (_, vint_len) = element_size(payload.get(pos..)?)?;
                pos += vint_len;
            }
            payload.get(pos..)
        }
        _ => None,
    }
}

/// SHA-256 over a frame's coded slice NAL units, each as it's stored without its length, first 8 bytes in hex.
/// `frame` is `nal_length_size`-prefixed NAL units that must end exactly at its end, soo a frame cut off where the
/// read stopped gives None. HEVC slices are NAL types 0 to 31, H.264's 1 to 5; anything else gives None.
pub(super) fn keyframe_key(codec: &str, frame: &[u8], nal_length_size: usize) -> Option<String> {
    use sha2::{Digest, Sha256};
    let lower = codec.to_ascii_lowercase();
    // Matroska's V_MPEGH/ISO/HEVC and V_MPEG4/ISO/AVC; MP4's hvc1, hev1, avc1, avc3 and the Dolby Vision ones
    let hevc =
        lower.contains("hevc") || lower.contains("h265") || ["hvc1", "hev1", "dvh1", "dvhe"].contains(&lower.as_str());
    let avc = !hevc && (lower.contains("avc") || lower.contains("h264") || ["dva1", "dvav"].contains(&lower.as_str()));
    if !(hevc || avc) || !(1..=4).contains(&nal_length_size) {
        return None;
    }
    let mut h = Sha256::new();
    let (mut at, mut slices) = (0usize, 0usize);
    while at < frame.len() {
        let len = frame.get(at..at + nal_length_size)?.iter().fold(0usize, |n, b| n << 8 | usize::from(*b));
        let nal = frame.get(at + nal_length_size..(at + nal_length_size).checked_add(len)?)?;
        let first = *nal.first()?;
        // HEVC: base layer only (nuh_layer_id 0), soo a dual-layer Dolby Vision frame keys as its base layer does
        let slice = if hevc {
            let layer = (first & 1) << 5 | nal.get(1)? >> 3;
            (first >> 1) & 0x3f < 32 && layer == 0
        } else {
            (1..=5).contains(&(first & 0x1f))
        };
        if slice {
            h.update(nal);
            slices += 1;
        }
        at += nal_length_size + len;
    }
    if slices == 0 {
        return None;
    }
    Some(h.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect())
}

/// Different frames the AC-3 audio key is taken over: a quarter second of 32 ms frames.
const AUDIO_KEY_FRAMES: usize = 8;

/// An AC-3 or E-AC-3 sync frame's length in bytes, read from its header; None for anything else.
fn ac3_frame_len(b: &[u8]) -> Option<usize> {
    // kbit/s by frmsizecod / 2 (A/52 table 5.18)
    const KBPS: [usize; 19] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640];
    if b.get(..2)? != [0x0B, 0x77] {
        return None;
    }
    let bsid = b.get(5)? >> 3;
    let len = match bsid {
        // 9 and 10: AC-3 at a half and a quarter of the rate, framed the same
        0..=10 => {
            let (fscod, frmsizecod) = (b.get(4)? >> 6, usize::from(b.get(4)? & 0x3f));
            let kbps = *KBPS.get(frmsizecod / 2)?;
            // 16-bit words a frame at 48, 44.1 and 32 kHz
            let words = match fscod {
                0 => 2 * kbps,
                1 => kbps * 320 / 147 + (frmsizecod & 1),
                2 => 3 * kbps,
                _ => return None,
            };
            2 * words
        }
        11..=16 => 2 * ((usize::from(b.get(2)? & 0x07) << 8 | usize::from(*b.get(3)?)) + 1),
        _ => return None,
    };
    (len >= 6).then_some(len)
}

/// The AC-3 audio key, taken as the frames come: SHA-256 over the first `AUDIO_KEY_FRAMES` different sync frames.
/// Fed bytes must start on a frame and run on from the last; it stops at the first that doesn't parse or is cut off.
#[derive(Default)]
pub(super) struct FrameKey {
    hasher: sha2::Sha256,
    seen: Vec<[u8; 32]>,
    done: bool,
}

impl FrameKey {
    pub(super) fn feed(&mut self, data: &[u8]) {
        use sha2::{Digest, Sha256};
        let mut at = 0usize;
        while !self.done && at < data.len() {
            let Some(frame) = data.get(at..).and_then(ac3_frame_len).and_then(|len| data.get(at..at + len)) else {
                self.done = true;
                return;
            };
            let digest: [u8; 32] = Sha256::digest(frame).into();
            if !self.seen.contains(&digest) {
                if self.seen.is_empty() {
                    self.hasher.update(b"ac3");
                }
                self.seen.push(digest);
                self.hasher.update(frame);
                self.done = self.seen.len() >= AUDIO_KEY_FRAMES;
            }
            at += frame.len();
        }
    }

    pub(super) fn stop(&mut self) {
        self.done = true;
    }

    pub(super) fn done(&self) -> bool {
        self.done
    }

    pub(super) fn key(self) -> Option<String> {
        use sha2::Digest;
        (self.seen.len() >= AUDIO_KEY_FRAMES).then(|| hex8(&self.hasher.finalize()))
    }
}

/// Whether a codec's frames are AC-3 sync frames, as Matroska and MP4 name them.
fn is_ac3(codec: &str) -> bool {
    codec.starts_with("A_AC3") || matches!(codec, "A_EAC3" | "ac-3" | "ec-3")
}

/// The FLAC audio key: its STREAMINFO block's MD5 of the decoded samples, hashed. `blocks` are FLAC metadata
/// blocks, STREAMINFO first, as Matroska's CodecPrivate has them after `fLaC` and an MP4 `dfLa` box after its version.
/// None when the encoder left the MD5 unset.
fn flac_key(blocks: &[u8]) -> Option<String> {
    use sha2::{Digest, Sha256};
    let header = blocks.get(..4)?;
    let len = usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
    if header[0] & 0x7f != 0 || len < 34 {
        return None;
    }
    let md5 = blocks.get(4 + 18..4 + 34)?;
    if md5.iter().all(|&b| b == 0) {
        return None;
    }
    Some(hex8(&Sha256::new().chain_update(b"flac").chain_update(md5).finalize()))
}

/// Aegisub's own sections, which change each time the script is saved (scroll position, active line, audio file)
/// and say nothing of the subtitles.
const AEGISUB_SECTIONS: [&str; 2] = ["[aegisub project garbage]", "[aegisub extradata]"];
/// What Aegisub 2.x saved inside `[Script Info]` before it had a section of its own for it, in lower case.
const AEGISUB_FIELDS: [&str; 11] = [
    "scroll position:",
    "active line:",
    "video file:",
    "audio file:",
    "audio uri:",
    "video zoom",
    "video aspect ratio:",
    "video position:",
    "last style storage:",
    "keyframes file:",
    "export filters:",
];

/// The subtitle header key: SHA-256 over a track's header as its CodecPrivate holds it, the first 8 bytes in hex.
/// An ASS or SSA script's header (`[Script Info]`, the styles), Aegisub's own sections and blank lines left out and
/// line ends made one; or a VobSub's `size:` and `palette:` lines. None for any other codec, or a header without
/// styles or a palette.
pub(super) fn subtitle_header_key(codec: &str, private: &[u8]) -> Option<String> {
    use sha2::{Digest, Sha256};
    let text = String::from_utf8_lossy(private);
    let text = text.trim_start_matches('\u{feff}');
    let lines = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty());
    let (tag, kept): (&[u8], Vec<&str>) = match codec {
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => {
            let mut skip = false;
            let kept: Vec<&str> = lines
                .filter(|l| {
                    let t = l.trim();
                    let lower = t.to_ascii_lowercase();
                    if t.starts_with('[') {
                        skip = AEGISUB_SECTIONS.contains(&lower.as_str());
                    }
                    !skip && !AEGISUB_FIELDS.iter().any(|f| lower.starts_with(f))
                })
                .collect();
            if !kept.iter().any(|l| l.trim().to_ascii_lowercase().starts_with("style:")) {
                return None;
            }
            (b"ass", kept)
        }
        "S_VOBSUB" => {
            let kept: Vec<&str> = lines
                .filter(|l| {
                    let t = l.trim_start().to_ascii_lowercase();
                    t.starts_with("size:") || t.starts_with("palette:")
                })
                .collect();
            if !kept.iter().any(|l| l.trim_start().to_ascii_lowercase().starts_with("palette:")) {
                return None;
            }
            (b"vobsub", kept)
        }
        _ => return None,
    };
    let mut h = Sha256::new().chain_update(tag);
    for line in kept {
        h.update(b"\n");
        h.update(line.as_bytes());
    }
    Some(hex8(&h.finalize()))
}

fn hex8(digest: &[u8]) -> String {
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn probe_block(
    block: &[u8],
    complete: bool,
    video_tracks: &[(u64, usize, usize)],
    audio_tracks: &[(u64, usize)],
    video_rpu_found: &mut [bool],
    audio_keys: &mut [Option<FrameKey>],
    info: &mut MediaInfo,
) {
    let Some((Some(track_num), vint_len)) = element_size(block) else { return };
    let Some(&flags) = block.get(vint_len + 2) else { return };
    let Some(payload) = block.get(vint_len + 3..) else { return };

    if let Some(&(_, video_idx, nal_length_size)) = video_tracks.iter().find(|&&(num, _, _)| num == track_num) {
        // a SimpleBlock's keyframe flag, no lacing, and all of it read
        if complete
            && flags & 0x80 != 0
            && flags & 0x06 == 0
            && let Some(track) = info.video.get_mut(video_idx)
            && track.keyframe_key.is_none()
        {
            track.keyframe_key = keyframe_key(&track.codec, payload, nal_length_size);
        }
        if video_rpu_found.get(video_idx).copied() == Some(false)
            && let Some(frames) = skip_matroska_lace_header(flags, payload)
            && let Some(dv) = DolbyVisionInfo::parse_rpu_with_length_size(frames, nal_length_size)
            && let Some(track) = info.video.get_mut(video_idx)
        {
            apply_rpu_to_video_track(track, dv);
            if let Some(found) = video_rpu_found.get_mut(video_idx) {
                *found = true;
            }
        }
        return;
    }

    let Some(&(_, audio_idx)) = audio_tracks.iter().find(|&&(num, _)| num == track_num) else { return };
    if let Some(Some(frame_key)) = audio_keys.get_mut(audio_idx)
        && !frame_key.done()
    {
        match skip_matroska_lace_header(flags, payload) {
            Some(frames) => frame_key.feed(frames),
            None => frame_key.stop(),
        }
    }
    let Some(track) = info.audio.get_mut(audio_idx) else { return };
    let can_probe_dtsx = track.codec.is_empty() || track.codec.to_ascii_lowercase().contains("dts");
    if track.atmos && (track.dtsx || !can_probe_dtsx) {
        return;
    }
    let Some(frames) = skip_matroska_lace_header(flags, payload) else { return };
    if !track.atmos {
        let has_atmos = match track.codec.as_str() {
            "A_TRUEHD" | "A_MLP" => AudioBitstream::has_truehd_atmos(frames),
            "A_EAC3" => AudioBitstream::has_eac3_atmos_frame(frames),
            _ => false,
        };
        if has_atmos {
            track.atmos = true;
        }
    }
    if !track.dtsx && can_probe_dtsx && AudioBitstream::has_dtsx_sync(frames) {
        track.dtsx = true;
    }
}

fn probe_cluster(
    data: &[u8],
    video_tracks: &[(u64, usize, usize)],
    audio_tracks: &[(u64, usize)],
    info: &mut MediaInfo,
) {
    let mut video_rpu_found = vec![false; info.video.len()];
    let mut audio_keys: Vec<Option<FrameKey>> =
        info.audio.iter().map(|t| (is_ac3(&t.codec) && t.stream_key.is_none()).then(FrameKey::default)).collect();
    walk_sized(data, &mut |id, body, size| {
        match id {
            0xA3 => {
                let complete = size == Some(body.len() as u64);
                probe_block(body, complete, video_tracks, audio_tracks, &mut video_rpu_found, &mut audio_keys, info)
            }
            0xA0 => walk(body, &mut |sub_id, sub_body| {
                // a Block's flags have no keyframe bit: it's never taken for the keyframe key
                if sub_id == 0xA1 {
                    probe_block(
                        sub_body,
                        false,
                        video_tracks,
                        audio_tracks,
                        &mut video_rpu_found,
                        &mut audio_keys,
                        info,
                    );
                }
                true
            }),
            _ => {}
        }
        true
    });
    for (track, frame_key) in info.audio.iter_mut().zip(audio_keys) {
        if let Some(key) = frame_key.and_then(FrameKey::key) {
            track.stream_key = Some(key);
        }
    }

    if video_rpu_found.first().copied() == Some(false)
        && let Some(dv) = DolbyVisionInfo::parse_rpu(data)
        && let Some(v) = info.video.first_mut()
    {
        apply_rpu_to_video_track(v, dv);
    }
}

fn extract_sps_from_hvcc(hvcc: &[u8]) -> Option<Vec<u8>> {
    if hvcc.len() < 23 {
        return None;
    }
    let num_arrays = hvcc.get(22).copied()? as usize;
    let mut p = 23usize;
    for _ in 0..num_arrays {
        let nal_type = hvcc.get(p).copied()? & 0x3f;
        p = p.checked_add(1)?;
        let num_nalus = u16::from_be_bytes(hvcc.get(p..p + 2)?.try_into().ok()?) as usize;
        p = p.checked_add(2)?;
        for _ in 0..num_nalus {
            let nal_len = u16::from_be_bytes(hvcc.get(p..p + 2)?.try_into().ok()?) as usize;
            p = p.checked_add(2)?;
            let nal_bytes = hvcc.get(p..p + nal_len)?;
            p = p.checked_add(nal_len)?;
            if nal_type == 33 {
                return Some(nal_bytes.to_vec());
            }
        }
    }
    None
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DolbyVisionInfo {
    pub profile: u8,
    pub level: Option<u8>,
    pub rpu_present: bool,
    pub el_present: bool,
    pub fel: bool,
    pub cm_version: String,
    /// Whether `fel` and `cm_version` were read from an RPU. Without one they're only defaults: a `dvcC` box or a
    /// Matroska mapping says the profile, level and layers, not which enhancement layer or which content mapping.
    #[serde(default)]
    pub from_rpu: bool,
}

impl DolbyVisionInfo {
    pub fn from_dvcc_dvvc(b: &[u8]) -> Option<Self> {
        let (a, c) = (*b.get(2)?, *b.get(3)?);
        let profile = a >> 1;
        let level = (a & 1) << 5 | c >> 3;
        let rpu_present = c & 0b100 != 0;
        let el_present = c & 0b010 != 0;
        Some(DolbyVisionInfo {
            profile,
            level: Some(level),
            rpu_present,
            el_present,
            fel: false,
            cm_version: "v2.9".to_string(),
            from_rpu: false,
        })
    }

    pub fn parse_rpu_with_length_size(data: &[u8], nal_length_size: usize) -> Option<Self> {
        if let Some(nal_payload) = Self::extract_length_prefixed_rpu_nal(data, nal_length_size)
            && let Some(info) = Self::parse_rpu_payload(nal_payload)
        {
            return Some(info);
        }
        Self::parse_rpu(data)
    }

    pub fn parse_rpu(data: &[u8]) -> Option<Self> {
        if data.is_empty() {
            return None;
        }

        if let Some(nal_payload) = Self::extract_rpu_nal(data)
            && let Some(info) = Self::parse_rpu_payload(nal_payload)
        {
            return Some(info);
        }

        None
    }

    fn extract_length_prefixed_rpu_nal(data: &[u8], nal_length_size: usize) -> Option<&[u8]> {
        if !(1..=4).contains(&nal_length_size) || data.len() < nal_length_size + 2 {
            return None;
        }
        let mut pos = 0usize;
        while pos.saturating_add(nal_length_size).saturating_add(2) <= data.len() {
            let len_bytes = data.get(pos..pos + nal_length_size)?;
            let nal_len = len_bytes.iter().fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
            if nal_len < 2 {
                break;
            }
            let nal_start = pos + nal_length_size;
            let nal_end = nal_start.saturating_add(nal_len);
            let hdr0 = *data.get(nal_start)?;
            let hdr1 = *data.get(nal_start + 1)?;
            let forbidden_zero = (hdr0 & 0x80) == 0;
            let nal_type = (hdr0 >> 1) & 0x3f;
            let tid_plus1 = hdr1 & 0x07;
            if forbidden_zero && tid_plus1 != 0 && nal_type == 62 {
                let payload_end = nal_end.min(data.len());
                if nal_start + 2 < payload_end {
                    return Some(&data[nal_start + 2..payload_end]);
                }
            }
            if nal_end > data.len() {
                break;
            }
            pos = nal_end;
        }
        None
    }

    fn extract_rpu_nal(data: &[u8]) -> Option<&[u8]> {
        if data.len() >= 2 && (data[0] & 0x80) == 0 && ((data[0] >> 1) & 0x3f) == 62 && (data[1] & 0x07) != 0 {
            return Some(&data[2..]);
        }

        if data.len() >= 3 && data[0] == 0x19 {
            return Some(data);
        }

        let mut i = 0;
        while i + 4 < data.len() {
            let (start_len, offset) = if data[i..].starts_with(&[0, 0, 0, 1]) {
                (4, i + 4)
            } else if data[i..].starts_with(&[0, 0, 1]) {
                (3, i + 3)
            } else {
                i += 1;
                continue;
            };

            if offset < data.len() {
                let nal_type = (data[offset] >> 1) & 0x3f;
                if nal_type == 62 && offset + 2 <= data.len() {
                    let mut end = data.len();
                    for j in offset + 2..data.len().saturating_sub(3) {
                        if data[j..].starts_with(&[0, 0, 1]) || data[j..].starts_with(&[0, 0, 0, 1]) {
                            end = j;
                            break;
                        }
                    }
                    return Some(&data[offset + 2..end]);
                }
            }
            i += start_len;
        }

        Self::extract_length_prefixed_rpu_nal(data, 4).or_else(|| Self::extract_length_prefixed_rpu_nal(data, 2))
    }

    fn parse_rpu_payload(payload: &[u8]) -> Option<Self> {
        let rbsp = crate::video::bits::rbsp(payload);
        let trimmed_len = rbsp.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        let rbsp = &rbsp[..trimmed_len];
        if rbsp.len() < 4 {
            return None;
        }

        let mut r = crate::video::bits::BitReader::new(rbsp);
        let rpu_prefix = r.bits(8).ok()? as u8;
        if rpu_prefix != 0x19 {
            return None;
        }

        let rpu_type = r.bits(6).ok()? as u8;
        if rpu_type != 2 {
            return None;
        }
        let rpu_format = r.bits(11).ok()? as u16;
        let vdr_rpu_profile = r.bits(4).ok()? as u8;
        let vdr_rpu_level = r.bits(4).ok()? as u8;

        let mut coefficient_data_type = 0u8;
        let mut coeff_log2_denom_len = 0u32;
        let mut bl_video_full_range_flag = false;
        let mut bl_bit_depth_minus8 = 2u32;
        let mut el_bit_depth_minus8 = 2u32;
        let mut vdr_bit_depth_minus8 = 2u32;
        let mut reserved_zero_3bits = 0u8;
        let mut el_spatial_resampling_filter_flag = false;
        let mut disable_residual_flag = false;

        let vdr_seq_info_present = r.flag().ok()?;
        if vdr_seq_info_present {
            let _chroma_resampling_explicit_filter_flag = r.flag().ok()?;
            coefficient_data_type = r.bits(2).ok()? as u8;
            let coefficient_log2_denom = if coefficient_data_type == 0 { r.ue().ok()? } else { 0 };
            let _vdr_rpu_normalized_idc = r.bits(2).ok()?;
            bl_video_full_range_flag = r.flag().ok()?;
            if (rpu_format & 0x700) == 0 {
                bl_bit_depth_minus8 = r.ue().ok()?;
                el_bit_depth_minus8 = r.ue().ok()? & 0xFF;
                vdr_bit_depth_minus8 = r.ue().ok()?;
                let _spatial_resampling_filter_flag = r.flag().ok()?;
                reserved_zero_3bits = r.bits(3).ok()? as u8;
                el_spatial_resampling_filter_flag = r.flag().ok()?;
                disable_residual_flag = r.flag().ok()?;
            }
            coeff_log2_denom_len = match coefficient_data_type {
                0 => {
                    if coefficient_log2_denom > 32 {
                        return None;
                    }
                    coefficient_log2_denom
                }
                1 => 32,
                _ => return None,
            };
        }

        let vdr_dm_metadata_present_flag = r.flag().unwrap_or(false);
        let use_prev_vdr_rpu_flag = r.flag().unwrap_or(false);
        if use_prev_vdr_rpu_flag {
            let _prev_vdr_rpu_id = r.ue().ok()?;
        }

        let profile = if vdr_rpu_profile == 0 && bl_video_full_range_flag {
            5
        } else if vdr_rpu_profile == 1 {
            if el_spatial_resampling_filter_flag && !disable_residual_flag {
                if vdr_bit_depth_minus8 == 4 { 7 } else { 4 }
            } else {
                8
            }
        } else if vdr_rpu_profile == 0 {
            5
        } else {
            vdr_rpu_profile
        };

        let el_present = profile == 7 || profile == 4;

        let mut is_fel = false;
        let mut fel_read = profile != 7;
        let mut mapping_ok = use_prev_vdr_rpu_flag;
        if !use_prev_vdr_rpu_flag
            && let Some(parsed_fel) = Self::parse_rpu_mapping_and_nlq(
                &mut r,
                rpu_format,
                disable_residual_flag,
                coefficient_data_type,
                coeff_log2_denom_len,
                bl_bit_depth_minus8,
                el_bit_depth_minus8,
            )
        {
            mapping_ok = true;
            if profile == 7
                && let Some(fel) = parsed_fel
            {
                is_fel = fel;
                fel_read = true;
            }
        }

        let mut has_cm4 = false;
        let mut cm_read = false;
        if mapping_ok
            && vdr_dm_metadata_present_flag
            && let Some(cm4) = Self::parse_vdr_dm_data(&mut r, reserved_zero_3bits == 1)
        {
            has_cm4 = cm4;
            cm_read = true;
        }

        let cm_version = if has_cm4 { "v4.0".to_string() } else { "v2.9".to_string() };

        Some(DolbyVisionInfo {
            profile,
            level: Some(vdr_rpu_level),
            rpu_present: true,
            el_present,
            fel: is_fel,
            cm_version,
            // only when this RPU's own mapping and display management data were read: a truncated one, or one that
            // points back at an earlier RPU, leaves fel and cm_version at their defaults
            from_rpu: !use_prev_vdr_rpu_flag && fel_read && cm_read,
        })
    }

    fn parse_rpu_mapping_and_nlq(
        r: &mut crate::video::bits::BitReader<'_>,
        rpu_format: u16,
        disable_residual_flag: bool,
        coefficient_data_type: u8,
        coeff_log2_denom_len: u32,
        bl_bit_depth_minus8: u32,
        el_bit_depth_minus8: u32,
    ) -> Option<Option<bool>> {
        const NUM_COMPONENTS: usize = 3;
        const NLQ_NUM_PIVOTS: usize = 2;
        const MMR_MAX_COEFFS: usize = 7;

        let _vdr_rpu_id = r.ue().ok()?;
        let _mapping_color_space = r.ue().ok()?;
        let _mapping_chroma_format_idc = r.ue().ok()?;

        let bl_bit_depth = bl_bit_depth_minus8.checked_add(8)?;
        if bl_bit_depth > 32 {
            return None;
        }

        let mut num_pivots_minus2 = [0u32; NUM_COMPONENTS];
        for num_pm2 in &mut num_pivots_minus2 {
            let npm2 = r.ue().ok()?;
            if npm2 > 64 {
                return None;
            }
            *num_pm2 = npm2;
            let num_pivots = (npm2 as usize) + 2;
            for _ in 0..num_pivots {
                let _pivot = r.bits(bl_bit_depth).ok()?;
            }
        }

        let has_nlq = (rpu_format & 0x700) == 0 && !disable_residual_flag;
        let mut nlq_method_idc = None;
        if has_nlq {
            let method = r.bits(3).ok()? as u8;
            if method != 0 {
                return None;
            }
            nlq_method_idc = Some(method);
            for _ in 0..NLQ_NUM_PIVOTS {
                let _pv = r.bits(bl_bit_depth).ok()?;
            }
        }

        let _num_x_partitions_minus1 = r.ue().ok()?;
        let _num_y_partitions_minus1 = r.ue().ok()?;

        for &npm2 in &num_pivots_minus2 {
            let num_pieces = (npm2 as usize) + 1;
            for pivot_idx in 0..num_pieces {
                let mapping_idc = r.ue().ok()?;
                match mapping_idc {
                    0 => {
                        let poly_order_minus1 = r.ue().ok()?;
                        if poly_order_minus1 > 1 {
                            return None;
                        }
                        let linear_interp_flag = if poly_order_minus1 == 0 { r.flag().ok()? } else { false };
                        if poly_order_minus1 == 0 && linear_interp_flag {
                            if coefficient_data_type == 0 {
                                let _ = r.ue().ok()?;
                            }
                            let _ = r.bits(coeff_log2_denom_len).ok()?;
                            if pivot_idx as u32 == npm2 {
                                if coefficient_data_type == 0 {
                                    let _ = r.ue().ok()?;
                                }
                                let _ = r.bits(coeff_log2_denom_len).ok()?;
                            }
                        } else {
                            let poly_coef_count = (poly_order_minus1 as usize) + 2;
                            for _ in 0..poly_coef_count {
                                if coefficient_data_type == 0 {
                                    let _ = r.se().ok()?;
                                }
                                let _ = r.bits(coeff_log2_denom_len).ok()?;
                            }
                        }
                    }
                    1 => {
                        let mmr_order_minus1 = r.bits(2).ok()? as usize;
                        if mmr_order_minus1 > 2 {
                            return None;
                        }
                        if coefficient_data_type == 0 {
                            let _ = r.se().ok()?;
                        }
                        let _ = r.bits(coeff_log2_denom_len).ok()?;
                        for _ in 0..(mmr_order_minus1 + 1) {
                            for _ in 0..MMR_MAX_COEFFS {
                                if coefficient_data_type == 0 {
                                    let _ = r.se().ok()?;
                                }
                                let _ = r.bits(coeff_log2_denom_len).ok()?;
                            }
                        }
                    }
                    _ => return None,
                }
            }
        }

        if let Some(0) = nlq_method_idc {
            let el_bit_depth = el_bit_depth_minus8.checked_add(8)?;
            if el_bit_depth > 32 {
                return None;
            }
            let mut nlq_offset = [0u32; NUM_COMPONENTS];
            let mut vdr_in_max_int = [0u32; NUM_COMPONENTS];
            let mut vdr_in_max = [0u32; NUM_COMPONENTS];
            let mut linear_deadzone_slope_int = [0u32; NUM_COMPONENTS];
            let mut linear_deadzone_slope = [0u32; NUM_COMPONENTS];
            let mut linear_deadzone_threshold_int = [0u32; NUM_COMPONENTS];
            let mut linear_deadzone_threshold = [0u32; NUM_COMPONENTS];

            for cmp in 0..NUM_COMPONENTS {
                nlq_offset[cmp] = r.bits(el_bit_depth).ok()?;
                if coefficient_data_type == 0 {
                    vdr_in_max_int[cmp] = r.ue().ok()?;
                }
                vdr_in_max[cmp] = r.bits(coeff_log2_denom_len).ok()?;
                if coefficient_data_type == 0 {
                    linear_deadzone_slope_int[cmp] = r.ue().ok()?;
                }
                linear_deadzone_slope[cmp] = r.bits(coeff_log2_denom_len).ok()?;
                if coefficient_data_type == 0 {
                    linear_deadzone_threshold_int[cmp] = r.ue().ok()?;
                }
                linear_deadzone_threshold[cmp] = r.bits(coeff_log2_denom_len).ok()?;
            }

            let is_mel = nlq_offset == [0; 3]
                && vdr_in_max_int == [1; 3]
                && vdr_in_max == [0; 3]
                && linear_deadzone_slope_int == [0; 3]
                && linear_deadzone_slope == [0; 3]
                && linear_deadzone_threshold_int == [0; 3]
                && linear_deadzone_threshold == [0; 3];
            return Some(Some(!is_mel));
        }

        Some(None)
    }

    fn parse_dm_ext_blocks(r: &mut crate::video::bits::BitReader<'_>, has_cm4: &mut bool) -> Option<()> {
        let num_ext_blocks = r.ue().ok()?;
        if num_ext_blocks > 256 {
            return None;
        }
        while !r.is_byte_aligned() {
            if r.flag().ok()? {
                return None;
            }
        }
        for _ in 0..num_ext_blocks {
            let ext_block_length = r.ue().ok()? as usize;
            let ext_block_level = r.bits(8).ok()? as u8;
            if matches!(ext_block_level, 3 | 8 | 9 | 10 | 11 | 254) {
                *has_cm4 = true;
            }
            r.skip(ext_block_length.checked_mul(8)?).ok()?;
        }
        Some(())
    }

    fn parse_vdr_dm_data(r: &mut crate::video::bits::BitReader<'_>, compressed_dm_data: bool) -> Option<bool> {
        const DM_DATA_PAYLOAD2_MIN_BITS: usize = 56;

        let _affected_dm_metadata_id = r.ue().ok()?;
        let _current_dm_metadata_id = r.ue().ok()?;
        let _scene_refresh_flag = r.ue().ok()?;
        if !compressed_dm_data {
            r.skip(509).ok()?;
        }
        let mut has_cm4 = false;
        Self::parse_dm_ext_blocks(r, &mut has_cm4)?;
        if r.bits_left() >= DM_DATA_PAYLOAD2_MIN_BITS {
            let _ = Self::parse_dm_ext_blocks(r, &mut has_cm4);
        }
        Some(has_cm4)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VuiInfo {
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coeffs: u8,
    pub bit_depth: u8,
    pub full_range: bool,
    pub hdr: Option<String>,
}

pub struct H265Sps;

impl H265Sps {
    pub fn parse_vui(nal: &[u8]) -> Option<VuiInfo> {
        let mut nal_slice = nal;
        if nal_slice.starts_with(&[0, 0, 0, 1]) {
            nal_slice = &nal_slice[4..];
        } else if nal_slice.starts_with(&[0, 0, 1]) {
            nal_slice = &nal_slice[3..];
        }
        if nal_slice.len() < 2 {
            return None;
        }
        if (nal_slice[0] & 0x80) != 0 || ((nal_slice[0] >> 1) & 0x3F) != 33 {
            return None;
        }

        let sps = crate::video::hevc::params::parse_sps(nal_slice).ok()?;
        let (primaries, transfer, matrix) = sps.colour.unwrap_or((0, 0, 0));
        let bit_depth = sps.bit_depth_luma;
        let hdr = if transfer == 16 && primaries == 9 && bit_depth >= 10 {
            Some("HDR10".to_string())
        } else if transfer == 18 && primaries == 9 {
            Some("HLG".to_string())
        } else if transfer == 16 {
            Some("PQ".to_string())
        } else if primaries == 1 && transfer == 1 {
            Some("BT.709".to_string())
        } else {
            None
        };
        Some(VuiInfo {
            colour_primaries: primaries,
            transfer_characteristics: transfer,
            matrix_coeffs: matrix,
            bit_depth,
            full_range: sps.full_range,
            hdr,
        })
    }
}

pub struct HevcDepth;

impl HevcDepth {
    pub fn from_hvcc(hvcc: &[u8]) -> Option<u8> {
        if hvcc.len() >= 23 {
            let depth = (hvcc.get(17)? & 0x07) + 8;
            Some(depth)
        } else {
            None
        }
    }

    pub fn from_sps(sps: &[u8]) -> Option<u8> {
        H265Sps::parse_vui(sps).map(|v| v.bit_depth)
    }
}

pub struct AvcDepth;

impl AvcDepth {
    pub fn from_avcc(avcc: &[u8]) -> Option<u8> {
        if avcc.len() < 7 {
            return None;
        }
        if let Ok(parsed) = crate::video::h264::parse_avcc(avcc) {
            for unit in &parsed.units {
                if unit.first().is_some_and(|&h| (h & 0x1F) == 7)
                    && let Some(depth) = Self::from_sps(unit)
                {
                    return Some(depth);
                }
            }
        }

        let profile = *avcc.get(1)?;
        if !matches!(profile, 100 | 110 | 122 | 144 | 244) {
            return Some(8);
        }

        let mut at = 5usize;
        let num_sps = usize::from(*avcc.get(at)? & 0x1F);
        at += 1;
        for _ in 0..num_sps {
            let len = usize::from(u16::from_be_bytes([*avcc.get(at)?, *avcc.get(at + 1)?]));
            at = at.checked_add(2)?.checked_add(len)?;
            let sps = avcc.get(at - len..at)?;
            if sps.first().is_some_and(|&h| (h & 0x1F) == 7)
                && let Some(depth) = Self::from_sps(sps)
            {
                return Some(depth);
            }
        }
        let num_pps = usize::from(*avcc.get(at)?);
        at += 1;
        for _ in 0..num_pps {
            let len = usize::from(u16::from_be_bytes([*avcc.get(at)?, *avcc.get(at + 1)?]));
            at = at.checked_add(2)?.checked_add(len)?;
            avcc.get(at - len..at)?;
        }

        if let Some(&depth_byte) = avcc.get(at + 1) {
            let depth = (depth_byte & 0x07) + 8;
            if (8..=14).contains(&depth) {
                return Some(depth);
            }
        }
        if profile == 100 { Some(8) } else { None }
    }

    pub fn from_sps(nal: &[u8]) -> Option<u8> {
        let mut nal_slice = nal;
        if nal_slice.starts_with(&[0, 0, 0, 1]) {
            nal_slice = &nal_slice[4..];
        } else if nal_slice.starts_with(&[0, 0, 1]) {
            nal_slice = &nal_slice[3..];
        }
        if let Ok(sps) = crate::video::h264::params::parse_sps(nal_slice) {
            return Some(sps.bit_depth_luma);
        }
        let data = crate::video::bits::rbsp(nal_slice.get(1..)?);
        let mut r = crate::video::bits::BitReader::new(&data);
        let profile = r.bits(8).ok()? as u8;
        r.skip(16).ok()?;
        let _id = r.ue_max(31, "SPS id").ok()?;
        if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
            let chroma_format = r.ue_max(3, "chroma format").ok()?;
            if chroma_format == 3 {
                let _ = r.flag().ok()?;
            }
            let depth_luma = r.ue_max(6, "bit depth").ok()? as u8 + 8;
            Some(depth_luma)
        } else {
            Some(8)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioProbeResult {
    pub has_atmos: bool,
    pub has_dtsx: bool,
    pub format: Option<String>,
}

pub struct AudioBitstream;

impl AudioBitstream {
    pub fn has_truehd_atmos(data: &[u8]) -> bool {
        for (i, window) in data.windows(4).enumerate() {
            if (window == [0xF8, 0x72, 0x6F, 0xBA] || window == [0xBA, 0x6F, 0x72, 0xF8])
                && data.get(i + 17).is_some_and(|&b| b & 0x80 != 0)
            {
                return true;
            }
        }
        false
    }

    fn has_valid_joc_emdf_payload(container: &[u8]) -> bool {
        let mut r = crate::video::bits::BitReader::new(container);
        let Ok(emdf_version) = r.bits(2) else { return false };
        if emdf_version != 0 {
            return false;
        }
        let Ok(key_id) = r.bits(3) else { return false };
        if key_id == 7 {
            loop {
                let Ok(ext) = r.bits(3) else { return false };
                if ext != 7 {
                    break;
                }
            }
        }
        let Ok(mut payload_id) = r.bits(5) else { return false };
        if payload_id == 0x1F {
            let Ok(ext) = r.bits(5) else { return false };
            payload_id += ext;
        }
        if payload_id != 14 {
            return false;
        }
        // joc_header(): joc_dmx_config_idx (3b), joc_num_objects_bits (6b), joc_ext_config_idx (3b)
        r.bits(12).is_ok()
    }

    fn has_valid_joc_emdf_container(emdf_slice: &[u8]) -> bool {
        if emdf_slice.len() < 4 || emdf_slice[0] != 0x58 || emdf_slice[1] != 0x38 {
            return false;
        }
        let container_len = usize::from(u16::from_be_bytes([emdf_slice[2], emdf_slice[3]]));
        if container_len == 0 || 4 + container_len > emdf_slice.len() {
            return false;
        }
        Self::has_valid_joc_emdf_payload(&emdf_slice[4..4 + container_len])
    }

    pub fn has_eac3_atmos_frame(data: &[u8]) -> bool {
        let mut offset = 0usize;
        let mut verified_no_emdf_start = 0usize;
        while let Some(slice) = data.get(offset..) {
            let Some(pos) = find_subsequence(slice, &[0x0B, 0x77]) else { break };
            let frame_start = offset + pos;
            let frame = &data[frame_start..];
            if frame.len() >= 8 {
                let strmtyp = (frame[2] >> 6) & 0x03;
                let frmsiz = ((usize::from(frame[2] & 0x07)) << 8) | usize::from(frame[3]);
                let frame_size = (frmsiz + 1) * 2;
                let bsid = (frame[5] >> 3) & 0x1F;
                if strmtyp != 3 && frmsiz >= 3 && (11..=16).contains(&bsid) {
                    let body_start = frame_start + 6;
                    let body_end = frame_start.saturating_add(frame_size).min(data.len());
                    let scan_start = body_start.max(verified_no_emdf_start);
                    if scan_start < body_end {
                        let body = &data[scan_start..body_end];
                        let mut emdf_off = 0usize;
                        let mut max_verified_end = body_end.saturating_sub(3);
                        while let Some(emdf_slice) = body.get(emdf_off..) {
                            let Some(emdf_pos) = find_subsequence(emdf_slice, &[0x58, 0x38]) else { break };
                            if Self::has_valid_joc_emdf_container(&emdf_slice[emdf_pos..]) {
                                return true;
                            }
                            let abs_emdf_pos = scan_start + emdf_off + emdf_pos;
                            if Self::has_valid_joc_emdf_container(&data[abs_emdf_pos..]) {
                                max_verified_end = max_verified_end.min(abs_emdf_pos);
                                break;
                            }
                            emdf_off = emdf_off.saturating_add(emdf_pos + 2);
                        }
                        verified_no_emdf_start = verified_no_emdf_start.max(max_verified_end);
                    }
                }
            }
            offset = frame_start.saturating_add(2);
        }
        false
    }

    fn has_raw_emdf_payload(data: &[u8]) -> bool {
        if data.len() > 256 || is_matroska(data) || is_mp4(data) || find_subsequence(data, &[0x0B, 0x77]).is_some() {
            return false;
        }
        if let Some(pos) = find_subsequence(data, &[0x58, 0x38]) {
            data[..pos].iter().all(|&b| b == 0) && Self::has_valid_joc_emdf_container(&data[pos..])
        } else {
            false
        }
    }

    pub fn has_dtsx_sync(data: &[u8]) -> bool {
        find_subsequence(data, &[0x02, 0x00, 0x08, 0x50]).is_some()
            || find_subsequence(data, &[0x50, 0x08, 0x00, 0x02]).is_some()
            || find_subsequence(data, &[0xF1, 0x40, 0x00, 0xD0]).is_some()
    }

    pub fn probe(data: &[u8]) -> AudioProbeResult {
        let mut result = AudioProbeResult::default();

        if is_matroska(data) || is_mp4(data) {
            if let Some(info) = parse(data) {
                if let Some(track) = info.audio.iter().find(|a| a.atmos) {
                    result.has_atmos = true;
                    result.format = Some(match track.codec.as_str() {
                        "A_TRUEHD" | "A_MLP" | "mlpa" => "TrueHD Atmos".to_string(),
                        _ => "E-AC-3 Atmos".to_string(),
                    });
                }
                if info.audio.iter().any(|a| a.dtsx) {
                    result.has_dtsx = true;
                    if result.format.is_none() {
                        result.format = Some("DTS:X".to_string());
                    }
                }
            }
            return result;
        }

        if Self::has_truehd_atmos(data) {
            result.has_atmos = true;
            result.format = Some("TrueHD Atmos".to_string());
        } else if Self::has_eac3_atmos_frame(data) || Self::has_raw_emdf_payload(data) {
            result.has_atmos = true;
            result.format = Some("E-AC-3 Atmos".to_string());
        }

        if Self::has_dtsx_sync(data) {
            result.has_dtsx = true;
            if result.format.is_none() {
                result.format = Some("DTS:X".to_string());
            }
        }

        result
    }

    pub fn probe_truehd_atmos(data: &[u8]) -> bool {
        Self::has_truehd_atmos(data)
    }

    pub fn probe_dtsx(data: &[u8]) -> bool {
        Self::probe(data).has_dtsx
    }
}

pub struct Mp4Prober;

impl Mp4Prober {
    pub fn find_moov_offset(data: &[u8]) -> Option<u64> {
        let mut at = 0usize;
        while let Some(head_end) = at.checked_add(8)
            && let Some(head) = data.get(at..head_end)
        {
            let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
            let kind = &head[4..8];
            let mut head_size = 8u64;
            if size == 1 {
                let ext_end = at.checked_add(16)?;
                let long = data.get(head_end..ext_end)?;
                size = u64::from_be_bytes(long.try_into().unwrap_or([0; 8]));
                head_size = 16;
            } else if size == 0 {
                return None;
            }
            if size < head_size {
                return None;
            }
            if kind == b"mdat" {
                return (at as u64).checked_add(size);
            }
            let step = usize::try_from(size).ok()?;
            let end = at.checked_add(step)?;
            if end > data.len() {
                return None;
            }
            at = end;
        }
        None
    }

    pub fn probe_tail_moov(data: &[u8]) -> Option<MediaInfo> {
        Self::probe_tail_moov_with(data, &[])
    }

    /// `probe_tail_moov`, with `front` the file's first bytes, which its sample offsets count from: the first
    /// keyframe is read from there.
    pub fn probe_tail_moov_with(data: &[u8], front: &[u8]) -> Option<MediaInfo> {
        if is_mp4(data) || Self::has_moov_box(data) { Some(mp4_with(data, front)) } else { None }
    }

    fn has_moov_box(data: &[u8]) -> bool {
        let mut at = 0usize;
        while let Some(head_end) = at.checked_add(8)
            && let Some(head) = data.get(at..head_end)
        {
            let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
            let kind = &head[4..8];
            if !kind.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
                return false;
            }
            let mut head_size = 8u64;
            if size == 1 {
                let Some(ext_end) = at.checked_add(16) else { return false };
                let Some(long) = data.get(head_end..ext_end) else { return false };
                size = u64::from_be_bytes(long.try_into().unwrap_or([0; 8]));
                head_size = 16;
            } else if size == 0 {
                size = (data.len() - at) as u64;
            }
            if size < head_size {
                return false;
            }
            if kind == b"moov" {
                return true;
            }
            let Some(step) = usize::try_from(size).ok() else { return false };
            let Some(end) = at.checked_add(step) else { return false };
            if end > data.len() {
                return false;
            }
            at = end;
        }
        false
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscInfo {
    pub disc_type: String,
    pub volume_id: Option<String>,
    pub dvd_disc_id: Option<String>,
    pub is_bluray: bool,
    pub is_dvd: bool,
}

pub struct DiscProber;

impl DiscProber {
    pub fn probe(data: &[u8]) -> Option<DiscInfo> {
        let mut info = DiscInfo::default();
        let mut recognized = false;

        if data.len() >= 0x8800
            && let Some(sector16) = data.get(0x8000..0x8800)
            && sector16.get(1..6) == Some(b"CD001")
        {
            recognized = true;
            info.disc_type = "ISO9660".into();
            if let Some(vol_id_bytes) = sector16.get(40..72) {
                let vol_id = String::from_utf8_lossy(vol_id_bytes).trim().to_string();
                if !vol_id.is_empty() {
                    info.volume_id = Some(vol_id);
                }
            }
        }

        if data.len() >= 0x80800
            && let Some(sector256) = data.get(0x80000..0x80800)
            && sector256.starts_with(&[0x02, 0x00])
        {
            recognized = true;
            if info.disc_type.is_empty() || info.disc_type == "ISO9660" {
                info.disc_type = "UDF".into();
            }
        }

        if find_subsequence(data, b"VIDEO_TS.IFO").is_some() || find_subsequence(data, b"video_ts.ifo").is_some() {
            info.is_dvd = true;
            info.disc_type = "DVD".into();
        }

        if find_subsequence(data, b"index.bdmv").is_some()
            || find_subsequence(data, b"INDEX.BDMV").is_some()
            || find_subsequence(data, b"BDMV").is_some()
        {
            info.is_bluray = true;
            info.disc_type = "Blu-ray".into();
        }

        if recognized || info.is_dvd || info.is_bluray { Some(info) } else { None }
    }

    pub fn dvd_disc_id(video_ts: &[u8], vts: &[u8]) -> [u8; 16] {
        use md5::{Digest, Md5};
        let mut hasher = Md5::new();
        hasher.update(video_ts);
        hasher.update(vts);
        hasher.finalize().into()
    }

    pub fn dvd_disc_id_hex(video_ts: &[u8], vts: &[u8]) -> String {
        let hash = Self::dvd_disc_id(video_ts, vts);
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }
}

pub struct MediaProber;

impl MediaProber {
    pub fn probe(data: &[u8]) -> Option<MediaInfo> {
        parse(data)
    }
}

pub struct MkvMetadata;

impl MkvMetadata {
    pub fn parse(data: &[u8]) -> Option<MediaInfo> {
        if is_matroska(data) { Some(matroska(data)) } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_extent_tracks_sample_runs_and_clips_the_last_chunk() {
        let runs = &[(1, 2), (3, 3)];
        let fixed = [0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 6];
        let extent = |chunk, limit| mp4_chunk_extent(chunk, runs, Some(&fixed), None, limit);
        assert_eq!(extent(3, 20), Some((18, true)));
        assert_eq!(extent(3, 17), Some((17, false)));
        assert_eq!(extent(4, 20), Some((0, true)));

        let sizes: Vec<_> = [0u32, 0, 6, 1, 2, 3, 4, 5, 6].into_iter().flat_map(u32::to_be_bytes).collect();
        let variable = |chunk, limit| mp4_chunk_extent(chunk, runs, Some(&sizes), None, limit);
        assert_eq!(variable(2, 20), Some((7, true)));
        assert_eq!(variable(3, 20), Some((11, true)));
        assert_eq!(variable(3, 9), Some((9, false)));
        assert_eq!(variable(4, 20), Some((0, true)));
        assert_eq!(mp4_chunk_extent(3, runs, Some(&sizes[..35]), None, 20), None);
    }

    #[test]
    fn compact_sample_tables_can_begin_a_chunk_in_the_low_nibble() {
        for (width, data) in [(4, &[0x12, 0x30][..]), (8, &[1, 2, 3]), (16, &[0, 1, 0, 2, 0, 3])] {
            let mut table = vec![0, 0, 0, 0, 0, 0, 0, width, 0, 0, 0, 3];
            table.extend_from_slice(data);
            let extent = |chunk, limit| mp4_chunk_extent(chunk, &[(1, 1), (2, 2)], None, Some(&table), limit);
            assert_eq!(extent(2, 6), Some((5, true)));
            assert_eq!(extent(2, 4), Some((4, false)));
            assert_eq!(extent(3, 6), Some((0, true)));
            table.pop();
            assert_eq!(mp4_chunk_extent(2, &[(1, 1), (2, 2)], None, Some(&table), 6), None);
        }
    }

    /// Length-prefixed (4 bytes) HEVC NAL units, each a two-byte header of `kind` and then `body`.
    fn hevc_frame(nals: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (kind, body) in nals {
            out.extend(((body.len() + 2) as u32).to_be_bytes());
            out.extend([kind << 1, 1]);
            out.extend(*body);
        }
        out
    }

    #[test]
    fn the_subtitle_header_key_leaves_out_what_aegisub_saves() {
        let script = "[Script Info]\r\nTitle: x\r\nScriptType: v4.00+\r\n\r\n[V4+ Styles]\r\nFormat: Name, Fontname\r\nStyle: Default,Arial\r\n";
        let key = subtitle_header_key("S_TEXT/ASS", script.as_bytes()).unwrap();
        let saved = format!(
            "{}\n[Aegisub Project Garbage]\nScroll Position: 40\nActive Line: 3\n",
            script.replace("\r\n", "\n")
        );
        assert_eq!(subtitle_header_key("S_TEXT/ASS", saved.as_bytes()).as_deref(), Some(key.as_str()));
        let restyled = script.replace("Arial", "Gandhi Sans");
        assert_ne!(subtitle_header_key("S_TEXT/ASS", restyled.as_bytes()).as_deref(), Some(key.as_str()));
        assert_eq!(subtitle_header_key("S_TEXT/ASS", b"[Script Info]\nTitle: x\n"), None, "no styles");
        let old = script.replace("Title: x", "Title: x\r\nScroll Position: 12\r\nActive Line: 7\r\nVideo File: a.mkv");
        assert_eq!(subtitle_header_key("S_TEXT/ASS", old.as_bytes()).as_deref(), Some(key.as_str()), "Aegisub 2.x");
        let bom = format!("\u{feff}[Aegisub Project Garbage]\nActive Line: 1\n{script}");
        assert_eq!(subtitle_header_key("S_TEXT/ASS", bom.as_bytes()).as_deref(), Some(key.as_str()), "with a BOM");
        assert_eq!(subtitle_header_key("S_TEXT/UTF8", script.as_bytes()), None);
        let idx = "# VobSub index file, v7\nsize: 720x480\norg: 0, 0\npalette: 000000, 828282, 828282\n";
        let vob = subtitle_header_key("S_VOBSUB", idx.as_bytes()).unwrap();
        assert_eq!(
            subtitle_header_key("S_VOBSUB", idx.replace("org: 0, 0", "org: 4, 4").as_bytes()),
            Some(vob.clone())
        );
        assert_ne!(subtitle_header_key("S_VOBSUB", idx.replace("720x480", "720x576").as_bytes()), Some(vob));
        assert_eq!(subtitle_header_key("S_VOBSUB", b"size: 720x480\n"), None, "no palette");
    }

    #[test]
    fn the_keyframe_key_is_over_its_slices_alone() {
        let slice: &[u8] = &[0xAF, 0x01, 0x02, 0x03];
        let plain = hevc_frame(&[(19, slice)]);
        let muxed =
            hevc_frame(&[(32, b"vps"), (33, b"sps"), (34, b"pps"), (39, b"x265 info"), (19, slice), (62, b"rpu")]);
        let key = keyframe_key("V_MPEGH/ISO/HEVC", &plain, 4).unwrap();
        assert_eq!(key.len(), 16);
        assert_eq!(keyframe_key("hvc1", &muxed, 4).as_deref(), Some(key.as_str()), "SEI, parameter sets, RPU left out");
        assert_ne!(
            keyframe_key("hvc1", &hevc_frame(&[(19, &[0xAF, 0x01, 0x02, 0x04])]), 4).as_deref(),
            Some(key.as_str())
        );
        assert_eq!(keyframe_key("hvc1", &muxed[..muxed.len() - 1], 4), None, "a frame cut off gives none");
        assert_eq!(keyframe_key("hvc1", &hevc_frame(&[(39, b"sei only")]), 4), None);
        // an enhancement layer slice (nuh_layer_id 1) beside the same base layer slice: the same key
        let mut el = hevc_frame(&[(19, slice)]);
        el.extend(5u32.to_be_bytes());
        el.extend([19 << 1, 1 << 3 | 1, 0xAA, 0xBB, 0xCC]);
        assert_eq!(keyframe_key("hvc1", &el, 4).as_deref(), Some(key.as_str()), "enhancement layer left out");
        assert_eq!(keyframe_key("V_MPEG4/ISO/AVC", &[0, 0, 0, 2, 0x65, 0x88], 4).map(|k| k.len()), Some(16));
        assert_eq!(keyframe_key("V_AV1", &plain, 4), None);
    }

    /// An E-AC-3 sync frame of 32 bytes, its payload all `fill`.
    fn eac3_frame(fill: u8) -> Vec<u8> {
        let mut f = vec![0x0B, 0x77, 0x00, 15, 0x3F, 16 << 3];
        f.resize(32, fill);
        f
    }

    #[test]
    fn ac3_frame_lengths_come_from_the_header() {
        // AC-3, 48 kHz, 448 kbit/s: 1792 bytes; 44.1 kHz at 32 kbit/s, odd frmsizecod: 70 words
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x1E, 8 << 3]), Some(1792));
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x40 | 0x01, 8 << 3]), Some(140));
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x1E, 9 << 3]), Some(1792), "half rate, framed the same");
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x1E, 10 << 3]), Some(1792), "quarter rate");
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 0, 0xC0, 8 << 3]), None, "fscod 3 is reserved");
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x26, 8 << 3]), None, "frmsizecod past 37");
        assert_eq!(ac3_frame_len(&eac3_frame(0)), Some(32));
        assert_eq!(ac3_frame_len(&[0x0B, 0x78, 0, 15, 0, 16 << 3]), None);
        assert_eq!(ac3_frame_len(&[0x0B, 0x77, 0, 15, 0, 20 << 3]), None, "no such bsid");
    }

    #[test]
    fn the_ac3_key_is_over_eight_different_frames() {
        let key = |data: &[u8]| {
            let mut k = FrameKey::default();
            k.feed(data);
            k.key()
        };
        let frames: Vec<u8> = (1..=8).flat_map(eac3_frame).collect();
        let want = key(&frames);
        assert_eq!(want.as_ref().map(String::len), Some(16));
        // silence first, repeated: counted once, soo the key doesn't need more than was read
        let silence: Vec<u8> = [eac3_frame(1), eac3_frame(1), eac3_frame(1)].concat();
        let lead: Vec<u8> = [silence.clone(), (2..=8).flat_map(eac3_frame).collect()].concat();
        assert_eq!(key(&lead), want);
        // the same frames fed in other pieces
        let mut split = FrameKey::default();
        split.feed(&frames[..64]);
        split.feed(&frames[64..]);
        assert_eq!(split.key(), want);
        assert_eq!(key(&frames[..7 * 32]), None, "seven frames are too few");
        assert_eq!(key(&frames[..frames.len() - 1]), None, "the eighth cut off");
        let other: Vec<u8> = (2..=9).flat_map(eac3_frame).collect();
        assert_ne!(key(&other), want);
        assert_eq!(key(&silence.repeat(10)), None, "silence alone never makes a key");
    }

    #[test]
    fn a_matroska_ac3_track_gives_the_audio_key() {
        let frames: Vec<Vec<u8>> = (1..=8).map(eac3_frame).collect();
        let block = |data: &[u8]| {
            let mut body = vec![0x82, 0, 0, 0x80];
            body.extend(data);
            let mut out = vec![0xA3, 0x80 | body.len() as u8];
            out.extend(body);
            out
        };
        let probe = |cluster: Vec<u8>, codec: &str| {
            let mut info = MediaInfo {
                audio: vec![AudioTrack { codec: codec.into(), ..Default::default() }],
                ..Default::default()
            };
            probe_cluster(&cluster, &[], &[(2, 0)], &mut info);
            info.audio[0].stream_key.clone()
        };
        let one_each: Vec<u8> = frames.iter().flat_map(|f| block(f)).collect();
        let two_each: Vec<u8> = frames.chunks(2).flat_map(|p| block(&p.concat())).collect();
        let mut k = FrameKey::default();
        k.feed(&frames.concat());
        let want = k.key();
        assert!(want.is_some());
        assert_eq!(probe(one_each.clone(), "A_EAC3"), want);
        assert_eq!(probe(two_each, "A_EAC3"), want, "however the frames are put in blocks");
        assert_eq!(probe(one_each.clone(), "A_DTS"), None);
        assert_eq!(probe(one_each[..one_each.len() - 3].to_vec(), "A_EAC3"), None, "the last block cut off");
    }

    #[test]
    fn the_flac_key_is_its_streaminfo_md5() {
        let streaminfo = |md5: [u8; 16]| {
            let mut b = vec![0x80, 0, 0, 34];
            b.extend([0u8; 18]);
            b.extend(md5);
            b
        };
        let key = flac_key(&streaminfo([7; 16])).unwrap();
        assert_eq!(key.len(), 16);
        assert_ne!(flac_key(&streaminfo([8; 16])), Some(key.clone()));
        assert_eq!(flac_key(&streaminfo([0; 16])), None, "MD5 left unset");
        assert_eq!(flac_key(&streaminfo([7; 16])[..30]), None);
        let mut not_first = streaminfo([7; 16]);
        not_first[0] = 0x04;
        assert_eq!(flac_key(&not_first), None, "STREAMINFO comes first");
        // the same from Matroska's CodecPrivate
        let mut info = MediaInfo::default();
        let codec_private = [b"fLaC".to_vec(), streaminfo([7; 16])].concat();
        add_track(
            Track { kind: 2, codec: "A_FLAC".into(), codec_private: Some(codec_private), ..Default::default() },
            &mut info,
        );
        assert_eq!(info.audio[0].stream_key.as_deref(), Some(key.as_str()));
    }

    #[test]
    fn an_mp4_ac3_track_is_keyed_from_its_chunks_in_order() {
        // two chunks of four 32-byte samples, the second first in the file
        let frames: Vec<u8> = (1..=8).flat_map(eac3_frame).collect();
        let data = [vec![0u8; 16], frames[128..].to_vec(), vec![0u8; 16], frames[..128].to_vec()].concat();
        let (second, first) = (16usize, 16 + 128 + 16);
        let stsz = [[0u8; 4], 32u32.to_be_bytes(), 8u32.to_be_bytes()].concat();
        let stsc = [(1u32, 4u32)];
        let offsets = [(1u32, first), (2, second)];
        let mut k = FrameKey::default();
        k.feed(&frames);
        let want = k.key();
        assert!(want.is_some());
        assert_eq!(mp4_ac3_key(&offsets, &stsc, Some(&stsz), None, &[second, first], &data), want);
        assert_eq!(mp4_ac3_key(&offsets[..1], &stsc, Some(&stsz), None, &[first], &data), None, "a chunk not read");
        assert_eq!(mp4_ac3_key(&offsets, &stsc, None, None, &[second, first], &data), None, "no sample sizes");
        // a chunk of 257 samples, past the 256 its length is summed over: the key stops there rather than skip
        // the 257th frame and go on with the next chunk
        let long: Vec<u8> = [eac3_frame(1).repeat(256), eac3_frame(2)].concat();
        let data = [long.clone(), (3..=9).flat_map(eac3_frame).collect()].concat();
        let mut stsz = [[0u8; 4], 0u32.to_be_bytes(), 264u32.to_be_bytes()].concat();
        for _ in 0..264 {
            stsz.extend(32u32.to_be_bytes());
        }
        let offsets = [(1u32, 0usize), (2, long.len())];
        let stsc = [(1u32, 257u32), (2, 7)];
        assert_eq!(mp4_ac3_key(&offsets, &stsc, Some(&stsz), None, &[0, long.len()], &data), None);
    }

    #[test]
    fn a_matroska_keyframe_read_whole_gives_the_key() {
        let frame = hevc_frame(&[(39, b"sei"), (19, &[0xAF, 9, 9])]);
        let block = |flags: u8, declared_extra: usize| {
            let mut body = vec![0x81, 0, 0, flags];
            body.extend(&frame);
            let mut out = vec![0xA3, 0x80 | (body.len() + declared_extra) as u8];
            out.extend(body);
            out
        };
        let probe = |cluster: Vec<u8>| {
            let mut info = MediaInfo {
                video: vec![VideoTrack { codec: "V_MPEGH/ISO/HEVC".into(), ..Default::default() }],
                ..Default::default()
            };
            probe_cluster(&cluster, &[(1, 0, 4)], &[], &mut info);
            info.video[0].keyframe_key.clone()
        };
        let want = keyframe_key("V_MPEGH/ISO/HEVC", &frame, 4);
        assert!(want.is_some());
        assert_eq!(probe(block(0x80, 0)), want);
        assert_eq!(probe(block(0x00, 0)), None, "not a keyframe");
        assert_eq!(probe(block(0x80, 5)), None, "the block runs past what was read");
    }

    #[test]
    fn hdr_names_follow_the_transfer_and_mastering_data() {
        assert_eq!(hdr_name(Some(16), true, None, None).as_deref(), Some("HDR10"));
        assert_eq!(hdr_name(Some(16), false, None, None).as_deref(), Some("PQ"));
        assert_eq!(hdr_name(Some(18), false, None, None).as_deref(), Some("HLG"));
        assert_eq!(hdr_name(None, true, None, None).as_deref(), Some("HDR10"));
        assert_eq!(hdr_name(Some(1), false, None, None), None);
    }

    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        assert!(body.len() < 0x3fff);
        out.extend([0x40 | (body.len() >> 8) as u8, body.len() as u8]);
        out.extend(body);
        out
    }

    fn sample_mkv() -> Vec<u8> {
        let colour = [el(&[0x55, 0xB2], &[10]), el(&[0x55, 0xBA], &[16]), el(&[0x55, 0xD0], &[])].concat();
        let video = [el(&[0xB0], &[0x0f, 0x00]), el(&[0xBA], &[0x08, 0x70]), el(&[0x55, 0xB0], &colour)].concat();
        let dv =
            [el(&[0x41, 0xE7], &[0x64, 0x76, 0x76, 0x43]), el(&[0x41, 0xED], &[1, 0, 8 << 1, 6 << 3 | 0b101])].concat();
        let t1 = [
            el(&[0x83], &[1]),
            el(&[0x86], b"V_MPEGH/ISO/HEVC"),
            el(&[0x23, 0xE3, 0x83], &40_000_000u32.to_be_bytes()),
            el(&[0xE0], &video),
            el(&[0x41, 0xE4], &dv),
        ]
        .concat();
        let audio = [el(&[0x9F], &[6]), el(&[0xB5], &48000f32.to_be_bytes())].concat();
        let t2 = [
            el(&[0x83], &[2]),
            el(&[0x86], b"A_EAC3"),
            el(&[0x22, 0xB5, 0x9C], b"eng"),
            el(&[0x53, 0x6E], b"DD+ 5.1 Atmos"),
            el(&[0xE1], &audio),
        ]
        .concat();
        let t3 =
            [el(&[0x83], &[17]), el(&[0x86], b"S_HDMV/PGS"), el(&[0x22, 0xB5, 0x9C], b"kor"), el(&[0x55, 0xAA], &[1])]
                .concat();
        let t4 = [el(&[0x83], &[2]), el(&[0x86], b"A_AC3"), el(&[0x53, 0x6E], b"Director's Commentary")].concat();
        let t5 = [el(&[0x83], &[17]), el(&[0x86], b"S_TEXT/UTF8"), el(&[0x55, 0xAF], &[1])].concat();
        let tracks =
            [el(&[0xAE], &t1), el(&[0xAE], &t2), el(&[0xAE], &t3), el(&[0xAE], &t4), el(&[0xAE], &t5)].concat();
        let atom = |start_ns: u64, name: &[u8], hidden: bool| {
            let display = [el(&[0x85], name), el(&[0x43, 0x7C], b"eng")].concat();
            let mut body = [el(&[0x91], &start_ns.to_be_bytes()), el(&[0x80], &display)].concat();
            if hidden {
                body.extend(el(&[0x98], &[1]));
            }
            el(&[0xB6], &body)
        };
        let edition =
            [atom(0, b"Opening", false), atom(5_000_000_000, b"menu", true), atom(90_500_000_000, b"", false)].concat();
        let chapters = el(
            &[0x10, 0x43, 0xA7, 0x70],
            &[el(&[0x45, 0xB9], &edition), el(&[0x45, 0xB9], &atom(1, b"x", false))].concat(),
        );
        let info = [
            el(&[0x7B, 0xA9], b"The Film (2001)"),
            el(&[0x4D, 0x80], b"libebml"),
            el(&[0x57, 0x41], b"mkvmerge v80"),
            el(&[0x44, 0x89], &(7_200_000f64).to_be_bytes()),
        ]
        .concat();
        let segment = [
            el(&[0x15, 0x49, 0xA9, 0x66], &info),
            el(&[0x16, 0x54, 0xAE, 0x6B], &tracks),
            chapters,
            el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 32]),
        ]
        .concat();
        [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), el(&[0x18, 0x53, 0x80, 0x67], &segment)]
            .concat()
    }

    #[test]
    fn a_flood_of_tracks_is_cut_short() {
        let video = el(&[0x83], &[1]);
        let entry = el(&[0xAE], &video);
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &entry.repeat(MAX_TRACKS * 2));
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &tracks);
        let data = [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), segment].concat();
        assert_eq!(parse(&data).unwrap().video.len(), MAX_TRACKS);
        assert_eq!(text(&[b'a'; 10_000]).len(), MAX_TRACK_TEXT);
    }

    #[test]
    fn matroska_tracks_come_out() {
        let m = parse(&sample_mkv()).unwrap();
        assert_eq!(m.container, "matroska");
        assert_eq!(m.writing_app.as_deref(), Some("mkvmerge v80"));
        assert_eq!(m.duration_secs, Some(7200.0));
        let v = &m.video[0];
        assert_eq!((v.width, v.height, v.bit_depth), (Some(3840), Some(2160), Some(10)));
        assert_eq!(v.codec, "V_MPEGH/ISO/HEVC");
        assert_eq!(v.hdr.as_deref(), Some("HDR10"));
        assert_eq!(v.frame_rate, Some(25.0));
        assert_eq!((v.dv_profile, v.dv_level, v.dv_enhancement_layer), (Some(8), Some(6), Some(false)));
        let a = &m.audio[0];
        assert_eq!((a.codec.as_str(), a.channels, a.sample_rate), ("A_EAC3", Some(6), Some(48000.0)));
        assert!(a.atmos);
        assert!(!a.commentary);
        assert_eq!(a.language.as_deref(), Some("eng"));
        assert!(m.audio[1].commentary, "named as one");
        assert!(m.subtitles[0].forced);
        assert!(m.subtitles[1].commentary, "flagged as one");
        assert_eq!(m.title.as_deref(), Some("The Film (2001)"));
        assert_eq!(
            m.chapters,
            [Chapter { start_secs: 0.0, name: Some("Opening".into()) }, Chapter { start_secs: 90.5, name: None },],
            "the hidden one and the second edition are left out"
        );
        assert!(m.header_complete);
    }

    #[test]
    fn a_header_cut_short_says_so() {
        let whole = sample_mkv();
        let cut = parse(&whole[..whole.len() - 40]).unwrap();
        assert!(!cut.header_complete);
        assert!(parse(&whole).unwrap().header_complete);
    }

    #[test]
    fn old_probe_json_still_reads() {
        let old = r#"{"container":"matroska","muxing_app":null,"writing_app":null,"duration_secs":1.0,
            "video":[],"audio":[{"codec":"A_AC3","channels":2,"sample_rate":null,"language":null,"name":null,"atmos":false}],
            "subtitles":[]}"#;
        let m: MediaInfo = serde_json::from_str(old).unwrap();
        assert!(m.chapters.is_empty());
        assert!(!m.audio[0].commentary);
    }

    #[test]
    fn a_cut_off_file_gives_what_was_read() {
        let whole = sample_mkv();
        for cut in [0, 4, 10, 40, whole.len() / 2, whole.len() - 1] {
            let _ = parse(&whole[..cut]);
        }
        assert_eq!(parse(b"not a video"), None);
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out
    }

    #[test]
    fn mp4_track_languages_follow_each_media_header_version() {
        let mut entry = vec![0; 86];
        entry[..4].copy_from_slice(&86u32.to_be_bytes());
        entry[4..8].copy_from_slice(b"avc1");
        let mut stsd = vec![0; 8];
        stsd[7] = 1;
        stsd.extend(entry);
        let stbl = mp4_box(b"stbl", &mp4_box(b"stsd", &stsd));
        let track = |header: &[u8]| {
            let mut mdia = mp4_box(b"hdlr", &[&[0; 8][..], b"vide"].concat());
            mdia.extend(mp4_box(b"mdhd", header));
            mdia.extend(mp4_box(b"minf", &stbl));
            mp4_box(b"trak", &mp4_box(b"mdia", &mdia))
        };
        let mut header = [0; 36];
        header[20..22].copy_from_slice(&0x15c7u16.to_be_bytes()); // eng
        let mut tracks = track(&header[..24]);
        header[0] = 1;
        // The old language offset now falls inside the modification time.
        header[32..34].copy_from_slice(&0x1a41u16.to_be_bytes()); // fra
        tracks.extend(track(&header));
        tracks.extend(track(&header[..33]));
        header[32..34].copy_from_slice(&0x55c4u16.to_be_bytes()); // und
        tracks.extend(track(&header));

        let mut info = MediaInfo::default();
        moov(&tracks, &[], &[], &mut info);
        let languages: Vec<_> = info.video.iter().map(|v| v.language.as_deref()).collect();
        assert_eq!(languages, [Some("eng"), Some("fra"), None, None]);
    }

    #[test]
    fn mp4_tracks_come_out() {
        let mut entry = vec![0u8; 86];
        entry[4..8].copy_from_slice(b"hvc1");
        entry[32..34].copy_from_slice(&1920u16.to_be_bytes());
        entry[34..36].copy_from_slice(&1080u16.to_be_bytes());
        entry.extend(mp4_box(b"dvvC", &[1, 0, 7 << 1, 6 << 3 | 0b011]));
        let mut stsd = vec![0u8; 8];
        stsd.extend(&entry);
        let stbl = mp4_box(b"stbl", &mp4_box(b"stsd", &stsd));
        let mut hdlr = vec![0u8; 8];
        hdlr.extend(b"vide");
        hdlr.extend([0u8; 12]);
        let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&60_000u32.to_be_bytes());
        let moov = [mp4_box(b"mvhd", &mvhd), mp4_box(b"trak", &mp4_box(b"mdia", &mdia))].concat();
        let file = [mp4_box(b"ftyp", b"isom"), mp4_box(b"moov", &moov)].concat();
        let m = parse(&file).unwrap();
        assert!(m.header_complete);
        assert!(!parse(&file[..file.len() - 4]).unwrap().header_complete);
        assert_eq!(m.container, "mp4");
        assert_eq!(m.duration_secs, Some(60.0));
        let v = &m.video[0];
        assert_eq!((v.codec.as_str(), v.width, v.height), ("hvc1", Some(1920), Some(1080)));
        assert_eq!((v.dv_profile, v.dv_enhancement_layer), (Some(7), Some(true)));
    }
    fn attached(name: &[u8], mime: &[u8], data: &[u8]) -> Vec<u8> {
        let body = [el(&[0x46, 0x6E], name), el(&[0x46, 0x60], mime), el(&[0x46, 0x5C], data)].concat();
        el(&[0x61, 0xA7], &body)
    }

    fn with_attachments(files: &[u8], cut: usize) -> Vec<u8> {
        let info = [el(&[0x44, 0x61], &(86_400i64 * 1_000_000_000).to_be_bytes())].concat();
        let segment = [el(&[0x15, 0x49, 0xA9, 0x66], &info), el(&[0x19, 0x41, 0xA4, 0x69], files)].concat();
        let mut data =
            [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), el(&[0x18, 0x53, 0x80, 0x67], &segment)]
                .concat();
        data.truncate(data.len() - cut);
        data
    }

    fn font_fixture(files: &[u8]) -> Vec<u8> {
        let body = [el(&[0x19, 0x41, 0xA4, 0x69], files), el(&[0x1F, 0x43, 0xB6, 0x75], &[])].concat();
        [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), el(&[0x18, 0x53, 0x80, 0x67], &body)].concat()
    }

    #[test]
    fn capped_or_truncated_font_metadata_never_gets_a_persisted_complete_key() {
        let prefix = (0..MAX_ATTACHMENTS)
            .flat_map(|n| attached(format!("font-{n}.ttf").as_bytes(), b"font/ttf", b"a"))
            .collect::<Vec<_>>();
        for suffix in [b"tail-a.ttf".as_slice(), b"tail-b.ttf".as_slice()] {
            let media = parse(&font_fixture(&[prefix.clone(), attached(suffix, b"font/ttf", b"a")].concat())).unwrap();
            assert!(media.header_complete);
            assert_eq!(media.attachments.len(), MAX_ATTACHMENTS);
            let json =
                serde_json::to_string(&crate::probe::ProbeInfo { media: Some(media), ..Default::default() }).unwrap();
            let back: crate::probe::ProbeInfo = serde_json::from_str(&json).unwrap();
            assert!(
                crate::keys::fonts_text(back.media.as_ref().unwrap()).is_none(),
                "unread 65th font must not equal the first64-font signature"
            );
        }
        let long = [vec![b'a'; MAX_ATTACHMENT_TEXT + 1], b".ttf".to_vec()].concat();
        for name in [long.as_slice(), b"\xff.ttf".as_slice()] {
            let files = [attached(name, b"font/ttf", b"a"), attached(b"b.ttf", b"font/ttf", b"b")].concat();
            let media = parse(&font_fixture(&files)).unwrap();
            assert!(media.header_complete);
            let back: MediaInfo = serde_json::from_str(&serde_json::to_string(&media).unwrap()).unwrap();
            assert!(
                crate::keys::fonts_text(&back).is_none(),
                "unknown/truncated attachment name is not a complete font list"
            );
        }
        // Exactly64 is admissible when the declared element really ends here.
        let whole = parse(&font_fixture(&prefix)).unwrap();
        assert!(crate::keys::fonts_text(&whole).is_some());
        let unicode = format!("{}.ttf", "é".repeat(50));
        let files = [attached(unicode.as_bytes(), b"font/ttf", b"a"), attached(b"b.ttf", b"font/ttf", b"b")].concat();
        assert!(
            crate::keys::fonts_text(&parse(&font_fixture(&files)).unwrap()).is_some(),
            "complete Unicode text is not mistaken for truncation"
        );
    }

    #[test]
    fn persisted_complete_fonts_keep_the_producer_proof_while_old_and_partial_fonts_do_not() {
        let fonts = [attached(b"A.ttf", b"font/ttf", b"font-a"), attached(b"B.ttf", b"font/ttf", b"font-b")].concat();
        let header = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska"));
        let body = [el(&[0x19, 0x41, 0xA4, 0x69], &fonts), el(&[0x1F, 0x43, 0xB6, 0x75], &[])].concat();
        let whole = [header, el(&[0x18, 0x53, 0x80, 0x67], &body)].concat();
        let media = parse(&whole).unwrap();
        assert!(media.header_complete);
        let expected = crate::keys::fonts_text(&media).unwrap();
        let info = crate::probe::ProbeInfo { media: Some(media), ..Default::default() };
        let mut saved = serde_json::to_value(&info).unwrap();
        let restored: crate::probe::ProbeInfo = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(crate::keys::fonts_text(restored.media.as_ref().unwrap()), Some(expected));
        saved["media"].as_object_mut().unwrap().remove("header_complete");
        let old: crate::probe::ProbeInfo = serde_json::from_value(saved).unwrap();
        assert!(
            crate::keys::fonts_text(old.media.as_ref().unwrap()).is_none(),
            "old proof is unknown, never upgraded by presence of fonts"
        );
        let partial = parse(&with_attachments(&fonts, 0)).unwrap();
        assert!(!partial.header_complete);
        assert!(crate::keys::fonts_text(&partial).is_none());
    }

    #[test]
    fn persisted_subtitle_headers_distinguish_known_absence_from_older_missing_fields() {
        let media = parse(&sample_mkv()).unwrap();
        assert!(!media.subtitles.is_empty());
        let saved = serde_json::to_value(crate::probe::ProbeInfo { media: Some(media), ..Default::default() }).unwrap();
        for track in saved["media"]["subtitles"].as_array().unwrap() {
            assert_eq!(
                track.get("header_key"),
                Some(&serde_json::Value::Null),
                "current producer records the attempted/absent header key"
            );
        }
    }

    fn chapter_fixture(starts: &[u64]) -> (Vec<u8>, usize) {
        let atoms = starts.iter().map(|start| el(&[0xB6], &el(&[0x91], &start.to_be_bytes()))).collect::<Vec<_>>();
        let chapters = el(&[0x10, 0x43, 0xA7, 0x70], &el(&[0x45, 0xB9], &atoms.concat()));
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &chapters);
        let header = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska"));
        // el emits a two-byte size; this ends exactly after three full atoms,
        // inside the still-incomplete declared Chapters and Edition elements.
        let cut = header.len() + 6 + 6 + 4 + atoms.iter().take(3).map(Vec::len).sum::<usize>();
        ([header, segment].concat(), cut)
    }

    #[test]
    fn partial_chapter_prefixes_never_become_persisted_whole_signatures() {
        let (one, cut) = chapter_fixture(&[0, 92_342_000_000, 1_301_100_000_000, 2_544_000_000_000]);
        let (two, _) = chapter_fixture(&[0, 92_342_000_000, 1_301_100_000_000, 3_600_000_000_000]);
        let whole_one = parse(&one).unwrap();
        let whole_two = parse(&two).unwrap();
        assert!(!whole_one.header_complete, "complete Chapters proof is independent of reaching Cluster");
        assert_ne!(crate::keys::chapters_text(&whole_one), crate::keys::chapters_text(&whole_two));
        assert!(crate::keys::chapters_text(&whole_one).is_some());
        for bytes in [&one[..cut], &two[..cut]] {
            let partial = parse(bytes).unwrap();
            assert_eq!(partial.chapters.len(), 3);
            let json =
                serde_json::to_string(&crate::probe::ProbeInfo { media: Some(partial), ..Default::default() }).unwrap();
            let restored: crate::probe::ProbeInfo = serde_json::from_str(&json).unwrap();
            assert!(
                crate::keys::chapters_text(restored.media.as_ref().unwrap()).is_none(),
                "shared prefix cannot suppress audio fingerprinting"
            );
        }
        for end in cut..=one.len() {
            let parsed = parse(&one[..end]).unwrap();
            if end < one.len() {
                assert!(crate::keys::chapters_text(&parsed).is_none())
            } else {
                assert_eq!(crate::keys::chapters_text(&parsed), crate::keys::chapters_text(&whole_one))
            }
        }
        let mut old =
            serde_json::to_value(crate::probe::ProbeInfo { media: Some(whole_one), ..Default::default() }).unwrap();
        old["media"].as_object_mut().unwrap().remove("chapters_complete");
        let old: crate::probe::ProbeInfo = serde_json::from_value(old).unwrap();
        assert!(
            crate::keys::chapters_text(old.media.as_ref().unwrap()).is_none(),
            "old cached list has no whole-element proof"
        );
    }

    #[test]
    fn chapter_caps_and_malformed_nested_extents_never_certify_a_shortened_list() {
        let starts = (0..=MAX_CHAPTERS).map(|n| n as u64 * n as u64 * 1_000_000_000).collect::<Vec<_>>();
        let (file, _) = chapter_fixture(&starts);
        let parsed = parse(&file).unwrap();
        assert_eq!(parsed.chapters.len(), MAX_CHAPTERS);
        assert!(!parsed.chapters_complete);
        assert!(crate::keys::chapters_text(&parsed).is_none());
        // An outer element can be available in full while one child's declared
        // extent runs past its parent. That is not a complete chapter proof.
        let mut atom = el(&[0xB6], &el(&[0x91], &92_000_000_000u64.to_be_bytes()));
        atom[2] = atom[2].checked_add(1).unwrap();
        let chapters = el(&[0x10, 0x43, 0xA7, 0x70], &el(&[0x45, 0xB9], &atom));
        let file =
            [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), el(&[0x18, 0x53, 0x80, 0x67], &chapters)]
                .concat();
        assert!(!parse(&file).unwrap().chapters_complete);
    }

    #[test]
    fn attachments_are_listed_and_the_cover_kept() {
        let jpeg = [&[0xff, 0xd8, 0xff, 0xe0][..], &[7; 100], &[0xff, 0xd9]].concat();
        let small = [&[0xff, 0xd8, 0xff, 0xe0][..], &[1; 10], &[0xff, 0xd9]].concat();
        let files = [
            attached(b"Arial.ttf", b"font/ttf", &[0; 50]),
            attached(b"small_cover.jpg", b"image/jpeg", &small),
            attached(b"cover.jpg", b"image/jpeg", &jpeg),
        ]
        .concat();
        let m = parse(&with_attachments(&files, 0)).unwrap();
        let names: Vec<_> = m.attachments.iter().map(|a| (a.name.as_str(), a.size)).collect();
        assert_eq!(names, [("Arial.ttf", 50), ("small_cover.jpg", 16), ("cover.jpg", 106)]);
        assert_eq!(m.attachments[0].mime.as_deref(), Some("font/ttf"));
        assert_eq!(m.cover, Some(Cover { mime: "image/jpeg", bytes: jpeg.clone() }), "the better name wins");
        assert_eq!(m.muxed_at, Some(978_307_200 + 86_400));

        // cut off inside the cover: listed at its full size, but not kept
        let m = parse(&with_attachments(&attached(b"cover.jpg", b"image/jpeg", &jpeg), 10)).unwrap();
        assert_eq!(m.attachments[0].size, 106);
        assert_eq!(m.cover, None);
        let json = serde_json::to_string(&m).unwrap();
        assert!(!json.contains("cover\":{"), "the image stays out of the JSON: {json}");
    }

    #[test]
    fn encoder_settings_come_from_the_first_frame() {
        let x265 = b"\x00\x00\x01\x4e\x01\x05x265 (build 199) - 3.5+1-f0c1022b6:[Linux][GCC 10.2.1][64 bit] 10bit - H.265/HEVC codec - Copyright 2013-2018 (c) Multicoreware, Inc - http://x265.org - options: cpuid=1111039 crf=18.0 preset=slow\x00\x80";
        let (encoder, options, complete) = encoder_settings(x265).unwrap();
        assert!(complete);
        assert_eq!(encoder, "x265 3.5+1-f0c1022b6");
        assert_eq!(options.as_deref(), Some("cpuid=1111039 crf=18.0 preset=slow"));
        let x264 = b"junk x264 - core 164 r3095 baee400 - H.264/MPEG-4 AVC codec - Copyleft 2003-2022 - http://www.videolan.org/x264.html - options: cabac=1 ref=4 crf=16.0\x00";
        let (encoder, options, _) = encoder_settings(x264).unwrap();
        assert_eq!(encoder, "x264 core 164 r3095 baee400");
        assert_eq!(options.as_deref(), Some("cabac=1 ref=4 crf=16.0"));
        // cut off by the end of the article: it may go on in the next
        let (_, cut, complete) = encoder_settings(&x264[..x264.len() - 4]).unwrap();
        assert_eq!(cut.as_deref(), Some("cabac=1 ref=4 crf=1"));
        assert!(!complete);
        assert_eq!(encoder_settings(b"nothing here"), None);
    }

    #[test]
    fn the_segment_uid_editions_and_default_flags_come_out() {
        let uid: Vec<u8> = (1..=16).collect();
        let info = el(&[0x73, 0xA4], &uid);
        let atom = el(&[0xB6], &el(&[0x91], &[0]));
        let chapters = el(&[0x10, 0x43, 0xA7, 0x70], &[el(&[0x45, 0xB9], &atom), el(&[0x45, 0xB9], &atom)].concat());
        let a1 = [el(&[0x83], &[2]), el(&[0x86], b"A_AC3")].concat();
        let a2 = [el(&[0x83], &[2]), el(&[0x86], b"A_AC3"), el(&[0x88], &[0])].concat();
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &[el(&[0xAE], &a1), el(&[0xAE], &a2)].concat());
        let segment = [el(&[0x15, 0x49, 0xA9, 0x66], &info), tracks, chapters].concat();
        let data =
            [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), el(&[0x18, 0x53, 0x80, 0x67], &segment)]
                .concat();
        let m = parse(&data).unwrap();
        assert_eq!(m.segment_uid.as_deref(), Some("0102030405060708090a0b0c0d0e0f10"));
        assert_eq!(m.editions, 2);
        assert_eq!(m.audio.iter().map(|a| a.default).collect::<Vec<_>>(), [true, false], "unsaid means default");
    }

    #[test]
    fn a_flood_of_attachments_is_cut_short() {
        let long = vec![b'a'; 100];
        let files = attached(&long, &long, &[0; 4]).repeat(MAX_ATTACHMENTS + 2);
        let m = parse(&with_attachments(&files, 0)).unwrap();
        assert_eq!(m.attachments.len(), MAX_ATTACHMENTS);
        assert_eq!(m.attachments[0].name.len(), MAX_ATTACHMENT_TEXT);
        assert_eq!(m.attachments[0].mime.as_ref().unwrap().len(), MAX_ATTACHMENT_TEXT);
    }

    #[test]
    fn only_whole_small_images_make_a_cover() {
        let png = [&b"\x89PNG\r\n\x1a\n"[..], &[0; 20], b"\0\0\0\0IEND\xae\x42\x60\x82"].concat();
        assert_eq!(cover_of(&png).map(|c| c.mime), Some("image/png"));
        assert_eq!(cover_of(&png[..png.len() - 1]), None);
        assert_eq!(cover_of(&[0xff, 0xd8, 0xff, 0xe0, 0, 0]), None, "no end marker");
        let huge = [&[0xff, 0xd8, 0xff][..], &vec![0; MAX_COVER], &[0xff, 0xd9]].concat();
        assert_eq!(cover_of(&huge), None);
        assert_eq!(cover_rank("Cover.JPG"), Some(0));
        assert_eq!(cover_rank("font.otf"), None);
    }

    #[test]
    fn avc_track_with_23_byte_codec_private_uses_avcc_parser() {
        // 27-byte ISO/IEC 14496-15 High 10 avcC record:
        // 1 SPS (8 bytes -> byte 6 is 0x00), 1 PPS (4 bytes -> byte 17 is 0x00 so
        // HevcDepth::from_hvcc would misread it as 8-bit), plus 4-byte configuration extension.
        let sps = [0x67, 110, 0x00, 0x28, 0xA6, 0xCE, 0x9E, 0x40];
        let pps = [0x68, 0xEE, 0x3C, 0x80];
        let mut avcc = vec![1, 110, 0x00, 0x28, 0xFF, 0xE1, 0x00, sps.len() as u8];
        avcc.extend_from_slice(&sps);
        avcc.extend_from_slice(&[0x01, 0x00, pps.len() as u8]);
        avcc.extend_from_slice(&pps);
        avcc.extend_from_slice(&[0xFD, 0xFA, 0xFA, 0x00]);
        assert!(avcc.len() >= 23);
        assert_eq!(avcc[6], 0);
        assert_eq!(avcc[17], 0);

        let t1 = [el(&[0x83], &[1]), el(&[0x86], b"V_MPEG4/ISO/AVC"), el(&[0x63, 0xA2], &avcc)].concat();
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &el(&[0xAE], &t1));
        // a keyframe with 4-byte NAL lengths, as avcC byte 4 (0xFF) says: an IDR slice
        let frame = [0, 0, 0, 3, 0x65, 0x88, 0x84];
        let block = [&[0x81u8, 0, 0, 0x80][..], &frame].concat();
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &el(&[0xA3], &block));
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &[tracks, cluster].concat());
        let mkv = [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), segment].concat();

        let info = parse(&mkv).unwrap();
        assert_eq!(info.video[0].codec, "V_MPEG4/ISO/AVC");
        assert_eq!(info.video[0].bit_depth, Some(10));
        assert_eq!(info.video[0].keyframe_key, keyframe_key("V_MPEG4/ISO/AVC", &frame, 4));
        assert!(info.video[0].keyframe_key.is_some(), "the NAL length width comes from avcC byte 4");
    }

    #[test]
    fn probe_tail_moov_parses_standalone_moov_without_ftyp() {
        let mut entry = vec![0u8; 86];
        entry[4..8].copy_from_slice(b"hvc1");
        entry[32..34].copy_from_slice(&3840u16.to_be_bytes());
        entry[34..36].copy_from_slice(&2160u16.to_be_bytes());
        let mut stsd = vec![0u8; 8];
        stsd.extend(&entry);
        let stbl = mp4_box(b"stbl", &mp4_box(b"stsd", &stsd));
        let mut hdlr = vec![0u8; 8];
        hdlr.extend(b"vide");
        hdlr.extend([0u8; 12]);
        let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&90_000u32.to_be_bytes());
        let moov = mp4_box(b"moov", &[mp4_box(b"mvhd", &mvhd), mp4_box(b"trak", &mp4_box(b"mdia", &mdia))].concat());

        // Whole file with ftyp + mdat + moov: slice at find_moov_offset starts with `moov`
        let file = [mp4_box(b"ftyp", b"isom"), mp4_box(b"mdat", &[0u8; 64]), moov.clone()].concat();
        let moov_off = Mp4Prober::find_moov_offset(&file).expect("must find moov offset") as usize;
        let tail_slice = &file[moov_off..];
        assert_eq!(&tail_slice[4..8], b"moov");

        let info = Mp4Prober::probe_tail_moov(tail_slice).expect("standalone moov tail slice must parse");
        assert_eq!(info.container, "mp4");
        assert!(info.header_complete);
        assert_eq!(info.duration_secs, Some(90.0));
        assert_eq!(info.video[0].codec, "hvc1");
        assert_eq!((info.video[0].width, info.video[0].height), (Some(3840), Some(2160)));
        assert!(Mp4Prober::probe_tail_moov(b"not a moov box").is_none());
    }

    #[test]
    fn a_tail_moov_finds_its_first_keyframe_in_the_front() {
        let frame = [0u8, 0, 0, 4, 19 << 1, 1, 0xAF, 0x07];
        // ftyp (12 bytes), then mdat's header (8): the first sample starts at 20
        let front = [mp4_box(b"ftyp", b"isom"), mp4_box(b"mdat", &frame)].concat();
        let mut entry = vec![0u8; 86];
        entry[4..8].copy_from_slice(b"hvc1");
        let mut stsd = vec![0u8; 8];
        stsd.extend(&entry);
        let stco = [&[0u8; 4][..], &1u32.to_be_bytes(), &20u32.to_be_bytes()].concat();
        let stsz =
            [&[0u8; 4][..], &0u32.to_be_bytes(), &1u32.to_be_bytes(), &(frame.len() as u32).to_be_bytes()].concat();
        let stbl =
            mp4_box(b"stbl", &[mp4_box(b"stsd", &stsd), mp4_box(b"stco", &stco), mp4_box(b"stsz", &stsz)].concat());
        let mut hdlr = vec![0u8; 8];
        hdlr.extend(b"vide");
        hdlr.extend([0u8; 12]);
        let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
        let moov = mp4_box(b"moov", &mp4_box(b"trak", &mp4_box(b"mdia", &mdia)));

        let want = keyframe_key("hvc1", &frame, 4);
        assert!(want.is_some());
        let with_front = Mp4Prober::probe_tail_moov_with(&moov, &front).unwrap();
        assert_eq!(with_front.video[0].keyframe_key, want);
        // without the front the offsets point at nothing it has
        assert_eq!(Mp4Prober::probe_tail_moov(&moov).unwrap().video[0].keyframe_key, None);
        // and a whole file reads it from itself
        assert_eq!(mp4(&[front, moov].concat()).video[0].keyframe_key, want);
    }

    #[test]
    fn a_tail_moov_keys_its_audio_from_the_front() {
        let frames: Vec<u8> = (1..=8).flat_map(eac3_frame).collect();
        // ftyp (12 bytes), then mdat's header (8): the one chunk of eight samples starts at 20
        let front = [mp4_box(b"ftyp", b"isom"), mp4_box(b"mdat", &frames)].concat();
        let mut entry = vec![0u8; 36];
        entry[4..8].copy_from_slice(b"ec-3");
        let mut stsd = vec![0u8; 8];
        stsd.extend(&entry);
        let stco = [&[0u8; 4][..], &1u32.to_be_bytes(), &20u32.to_be_bytes()].concat();
        let stsc = [&[0u8; 4][..], &1u32.to_be_bytes(), &1u32.to_be_bytes(), &8u32.to_be_bytes(), &1u32.to_be_bytes()]
            .concat();
        let stsz = [&[0u8; 4][..], &32u32.to_be_bytes(), &8u32.to_be_bytes()].concat();
        let stbl = mp4_box(
            b"stbl",
            &[mp4_box(b"stsd", &stsd), mp4_box(b"stco", &stco), mp4_box(b"stsc", &stsc), mp4_box(b"stsz", &stsz)]
                .concat(),
        );
        let mut hdlr = vec![0u8; 8];
        hdlr.extend(b"soun");
        hdlr.extend([0u8; 12]);
        let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
        let moov = mp4_box(b"moov", &mp4_box(b"trak", &mp4_box(b"mdia", &mdia)));

        let mut k = FrameKey::default();
        k.feed(&frames);
        let want = k.key();
        assert!(want.is_some());
        assert_eq!(Mp4Prober::probe_tail_moov_with(&moov, &front).unwrap().audio[0].stream_key, want);
        assert_eq!(Mp4Prober::probe_tail_moov(&moov).unwrap().audio[0].stream_key, None);
        assert_eq!(mp4(&[front, moov].concat()).audio[0].stream_key, want);
    }

    #[test]
    fn repeated_mp4_stco_boxes_are_deduplicated_and_bounded() {
        let mut entry = vec![0u8; 36];
        entry[4..8].copy_from_slice(b"ec-3");
        entry[24..26].copy_from_slice(&6u16.to_be_bytes());
        entry[32..36].copy_from_slice(&(48000u32 << 16).to_be_bytes());
        let mut stsd = vec![0u8; 8];
        stsd.extend(&entry);

        // Build 256 repeated stco boxes each containing 64 duplicate zero offsets
        let mut stco_body = vec![0u8; 8 + 64 * 4];
        stco_body[4..8].copy_from_slice(&64u32.to_be_bytes());
        let stco = mp4_box(b"stco", &stco_body);
        let mut stbl_children = mp4_box(b"stsd", &stsd);
        for _ in 0..256 {
            stbl_children.extend_from_slice(&stco);
        }
        let stbl = mp4_box(b"stbl", &stbl_children);
        let mut hdlr = vec![0u8; 8];
        hdlr.extend(b"soun");
        hdlr.extend([0u8; 12]);
        let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
        let moov = mp4_box(b"moov", &mp4_box(b"trak", &mp4_box(b"mdia", &mdia)));
        let file = [mp4_box(b"ftyp", b"isom"), moov, mp4_box(b"mdat", &vec![0u8; 65_536])].concat();

        let info = parse(&file).expect("mp4 with repeated stco must parse quickly");
        assert_eq!(info.audio.len(), 1);
        assert!(!info.audio[0].atmos);
    }

    #[test]
    fn atmos_is_validated_within_matching_audio_track_not_video_or_first_track() {
        // Track 1: Video (containing accidental 0x58 0x38 in its block)
        let t1 = [el(&[0xD7], &[1]), el(&[0x83], &[1]), el(&[0x86], b"V_MPEGH/ISO/HEVC")].concat();
        // Track 2: First audio track (stereo AC-3, non-Atmos)
        let t2 = [el(&[0xD7], &[2]), el(&[0x83], &[2]), el(&[0x86], b"A_AC3")].concat();
        // Track 3: Second audio track (E-AC-3 with Atmos frame)
        let t3 = [el(&[0xD7], &[3]), el(&[0x83], &[2]), el(&[0x86], b"A_EAC3")].concat();
        let tracks = [el(&[0xAE], &t1), el(&[0xAE], &t2), el(&[0xAE], &t3)].concat();

        // Cluster 1: only video block with 0x58 0x38 -> neither audio track should be marked Atmos
        let video_block = el(&[0xA3], &[0x81, 0x00, 0x00, 0x80, 0x11, 0x58, 0x38, 0x22]);
        let seg_video_only =
            [el(&[0x16, 0x54, 0xAE, 0x6B], &tracks), el(&[0x1F, 0x43, 0xB6, 0x75], &video_block)].concat();
        let mkv_video_only = [
            el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")),
            el(&[0x18, 0x53, 0x80, 0x67], &seg_video_only),
        ]
        .concat();
        let info_no_atmos = parse(&mkv_video_only).unwrap();
        assert!(!info_no_atmos.audio[0].atmos);
        assert!(!info_no_atmos.audio[1].atmos);

        // Cluster 2: valid E-AC-3 Atmos syncframe on Track 3 (second audio track)
        // Sync 0x0B77, strmtyp=0, frmsiz=15 (32 bytes), fscod=0, bsid=16 (16 << 3 = 0x80),
        // EMDF 0x5838 + len=4 + version=0, key_id=0, payload_id=14 (0x03, 0x80) + 12-bit joc_header
        let mut eac3_frame = vec![0u8; 32];
        eac3_frame[0] = 0x0B;
        eac3_frame[1] = 0x77;
        eac3_frame[2] = 0x00;
        eac3_frame[3] = 15;
        eac3_frame[4] = 0x00;
        eac3_frame[5] = 16 << 3;
        eac3_frame[10..18].copy_from_slice(&[0x58, 0x38, 0x00, 0x04, 0x03, 0x80, 0x00, 0x00]);
        let mut audio_block_body = vec![0x83, 0x00, 0x00, 0x80]; // TrackNumber = 3
        audio_block_body.extend_from_slice(&eac3_frame);
        let cluster_with_atmos = [video_block, el(&[0xA3], &audio_block_body)].concat();
        let seg_with_atmos =
            [el(&[0x16, 0x54, 0xAE, 0x6B], &tracks), el(&[0x1F, 0x43, 0xB6, 0x75], &cluster_with_atmos)].concat();
        let mkv_with_atmos = [
            el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")),
            el(&[0x18, 0x53, 0x80, 0x67], &seg_with_atmos),
        ]
        .concat();
        let info_atmos = parse(&mkv_with_atmos).unwrap();
        assert!(!info_atmos.audio[0].atmos, "first audio track must remain non-Atmos");
        assert!(info_atmos.audio[1].atmos, "second audio track must be marked Atmos");
    }

    #[test]
    fn dvcc_profile7_defers_fel_until_rpu_is_inspected() {
        let dv_box = [1, 0, 7 << 1, (6 << 3) | 0b011];
        let info = DolbyVisionInfo::from_dvcc_dvvc(&dv_box).expect("must parse dvvC");
        assert_eq!(info.profile, 7);
        assert_eq!(info.level, Some(6));
        assert!(info.el_present);
        assert!(!info.fel, "configuration record alone cannot classify MEL vs FEL");
    }

    #[test]
    fn a_flood_of_mkv_tags_is_cut_short_at_max_tags() {
        let mut tag_entries = Vec::new();
        for i in 0..(MAX_TAGS + 20) {
            let name = format!("TAG_{i}");
            let simple = [el(&[0x45, 0xA3], name.as_bytes()), el(&[0x44, 0x87], b"val")].concat();
            tag_entries.extend(el(&[0x73, 0x73], &el(&[0x67, 0xC8], &simple)));
        }
        let tags_elem = el(&[0x12, 0x54, 0xC3, 0x67], &tag_entries);
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &tags_elem);
        let mkv = [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), segment].concat();

        let info = parse(&mkv).expect("mkv with many tags must parse");
        assert_eq!(info.tags.len(), MAX_TAGS);
    }

    #[test]
    fn truehd_repeated_sync_words_scan_in_one_linear_pass() {
        let mut frame = [0u8; 24];
        frame[0..4].copy_from_slice(&[0xF8, 0x72, 0x6F, 0xBA]);
        let mut payload = frame.repeat(4_096);
        assert!(!AudioBitstream::has_truehd_atmos(&payload));
        let last = payload.len() - 24;
        // Bit 7 at +7 (channel assignment field) must NOT falsely trigger Atmos
        payload[last + 7] = 0x80;
        assert!(!AudioBitstream::has_truehd_atmos(&payload));
        // Bit 7 at +17 (substream_info 4th substream flag) must trigger Atmos
        payload[last + 17] = 0x80;
        assert!(AudioBitstream::has_truehd_atmos(&payload));
    }

    #[test]
    fn eac3_repeated_sync_words_in_4mib_scan_in_linear_time() {
        // 4 MiB of repeated [0x0B, 0x77, 0x07, 0xFF, 0x00, 0x80] (frmsiz=2047 -> 4096-byte frame, bsid=16)
        let pattern = [0x0B, 0x77, 0x07, 0xFF, 0x00, 0x80];
        let mut payload = pattern.repeat(4 * 1024 * 1024 / pattern.len());
        assert!(!AudioBitstream::has_eac3_atmos_frame(&payload));
        // Timed against one plain pass for the sync word over as many bytes on the same machine, the best of three
        // runs each, not against a fixed limit that a slower machine or a debug build misses: the scan runs at about
        // 3 such passes, and one that read each frame's 4 KiB body again from every sync word would be ~680.
        let best = |f: &dyn Fn()| {
            (0..3)
                .map(|_| {
                    let start = std::time::Instant::now();
                    f();
                    start.elapsed()
                })
                .min()
                .unwrap()
        };
        let plain = best(&|| {
            std::hint::black_box(find_subsequence(std::hint::black_box(&payload[1..]), &[0x77, 0x0B]));
        });
        let scan = best(&|| {
            std::hint::black_box(AudioBitstream::has_eac3_atmos_frame(std::hint::black_box(&payload)));
        });
        assert!(
            scan < plain * 30 + std::time::Duration::from_millis(5),
            "4 MiB repeated E-AC-3 sync word scan must stay linear: {scan:?}, a plain pass {plain:?}"
        );
        let tail = payload.len() - 16;
        // Coincidental [0x58, 0x38, 0x00, 0x00] (zero container length) must NOT report Atmos
        payload[tail..tail + 4].copy_from_slice(&[0x58, 0x38, 0x00, 0x00]);
        assert!(!AudioBitstream::has_eac3_atmos_frame(&payload));
        // Non-JOC EMDF container (payload_id=11 -> 0x02, 0xC0) must NOT report Atmos
        payload[tail..tail + 8].copy_from_slice(&[0x58, 0x38, 0x00, 0x04, 0x02, 0xC0, 0x00, 0x00]);
        assert!(!AudioBitstream::has_eac3_atmos_frame(&payload));
        // Valid JOC EMDF container (len=4, version=0, key_id=0, payload_id=14 -> 0x03, 0x80 + 12b joc_header)
        payload[tail..tail + 8].copy_from_slice(&[0x58, 0x38, 0x00, 0x04, 0x03, 0x80, 0x00, 0x00]);
        assert!(AudioBitstream::has_eac3_atmos_frame(&payload));
    }

    #[test]
    fn mkv_simpleblock_length_prefixed_hevc_nal62_rpu_upgrades_dvcc_profile7_fel() {
        // Track 1: HEVC with dvvC BlockAdditionMapping (Profile 7, Level 6, el_present=1, fel initially false)
        let dvvc = [1u8, 0, 7 << 1, (6 << 3) | 0b111];
        let mapping = el(&[0x41, 0xE4], &el(&[0x41, 0xED], &dvvc));
        // Minimal 23-byte hvcC with lengthSizeMinusOne = 3 (4-byte NAL length prefixes) at byte 21
        let mut hvcc = [0u8; 23];
        hvcc[0] = 1;
        hvcc[21] = 0xFC | 0x03;
        let t1 =
            [el(&[0xD7], &[1]), el(&[0x83], &[1]), el(&[0x86], b"V_MPEGH/ISO/HEVC"), el(&[0x63, 0xA2], &hvcc), mapping]
                .concat();
        let tracks = el(&[0xAE], &t1);

        // Build a SimpleBlock for Track 1 containing two 4-byte length-prefixed HEVC NAL units:
        // 1. IDR slice NAL (type 19 -> header 0x26, 0x01) of 6 bytes
        // 2. Dolby Vision RPU NAL (type 62 -> header 0x7C, 0x01) with 0x19 prefix + Profile 7 FEL + CM v4.0
        let push_bits = |bits: &mut Vec<bool>, val: u32, count: u32| {
            for i in (0..count).rev() {
                bits.push(((val >> i) & 1) != 0);
            }
        };
        let push_ue = |bits: &mut Vec<bool>, val: u32| {
            let v = val + 1;
            let lz = 31 - v.leading_zeros();
            for _ in 0..lz {
                bits.push(false);
            }
            push_bits(bits, v, lz + 1);
        };
        let mut rpu_bits = Vec::new();
        push_bits(&mut rpu_bits, 0x19, 8); // rpu_nal_prefix = 25
        push_bits(&mut rpu_bits, 2, 6); // rpu_type = 2
        push_bits(&mut rpu_bits, 18, 11); // rpu_format = 18
        push_bits(&mut rpu_bits, 1, 4); // vdr_rpu_profile = 1
        push_bits(&mut rpu_bits, 6, 4); // vdr_rpu_level = 6
        rpu_bits.push(true); // vdr_seq_info_present_flag
        rpu_bits.push(false); // chroma_resampling_explicit_filter_flag
        push_bits(&mut rpu_bits, 0, 2); // coefficient_data_type = 0
        push_ue(&mut rpu_bits, 0); // coefficient_log2_denom = 0
        push_bits(&mut rpu_bits, 1, 2); // vdr_rpu_normalized_idc = 1
        rpu_bits.push(false); // bl_video_full_range_flag = false
        push_ue(&mut rpu_bits, 2); // bl_bit_depth_minus8 = 2
        push_ue(&mut rpu_bits, 2); // el_bit_depth_minus8 = 2
        push_ue(&mut rpu_bits, 4); // vdr_bit_depth_minus8 = 4 (Profile 7)
        rpu_bits.push(false); // spatial_resampling_filter_flag
        push_bits(&mut rpu_bits, 1, 3); // reserved_zero_3bits = 1 (compressed_dm_data)
        rpu_bits.push(true); // el_spatial_resampling_filter_flag = true
        rpu_bits.push(false); // disable_residual_flag = false
        rpu_bits.push(true); // vdr_dm_metadata_present_flag = true
        rpu_bits.push(false); // use_prev_vdr_rpu_flag = false
        // RpuDataMapping
        push_ue(&mut rpu_bits, 0); // vdr_rpu_id
        push_ue(&mut rpu_bits, 0); // mapping_color_space
        push_ue(&mut rpu_bits, 0); // mapping_chroma_format_idc
        for _ in 0..3 {
            push_ue(&mut rpu_bits, 0); // num_pivots_minus2 = 0
            push_bits(&mut rpu_bits, 0, 10);
            push_bits(&mut rpu_bits, 1023, 10);
        }
        push_bits(&mut rpu_bits, 0, 3); // nlq_method_idc = 0
        push_bits(&mut rpu_bits, 0, 10); // nlq_pred_pivot_value[0]
        push_bits(&mut rpu_bits, 1023, 10); // nlq_pred_pivot_value[1]
        push_ue(&mut rpu_bits, 0); // num_x_partitions_minus1
        push_ue(&mut rpu_bits, 0); // num_y_partitions_minus1
        for _ in 0..3 {
            push_ue(&mut rpu_bits, 0); // mapping_idc = 0 (Polynomial)
            push_ue(&mut rpu_bits, 0); // poly_order_minus1 = 0
            rpu_bits.push(false); // linear_interp_flag = false
            push_ue(&mut rpu_bits, 0); // poly_coef_int[0] = 0 (se(0) == ue(0))
            push_ue(&mut rpu_bits, 1); // poly_coef_int[1] = 1 (se(1) == ue(1))
        }
        // RpuDataNlq (FEL: non-zero nlq_offset)
        for _ in 0..3 {
            push_bits(&mut rpu_bits, 512, 10); // nlq_offset = 512 (non-MEL -> FEL)
            push_ue(&mut rpu_bits, 1); // vdr_in_max_int = 1
            push_ue(&mut rpu_bits, 1); // linear_deadzone_slope_int = 1
            push_ue(&mut rpu_bits, 0); // linear_deadzone_threshold_int = 0
        }
        // VdrDmData (compressed_dm_data = true + 1 CM v4.0 Level 254 block + CRC32 + 0x80)
        push_ue(&mut rpu_bits, 0); // affected_dm_metadata_id
        push_ue(&mut rpu_bits, 0); // current_dm_metadata_id
        push_ue(&mut rpu_bits, 0); // scene_refresh_flag
        push_ue(&mut rpu_bits, 0); // cmv29 num_ext_blocks = 0
        while rpu_bits.len() % 8 != 0 {
            rpu_bits.push(false);
        }
        push_ue(&mut rpu_bits, 1); // cmv40 num_ext_blocks = 1
        while rpu_bits.len() % 8 != 0 {
            rpu_bits.push(false);
        }
        push_ue(&mut rpu_bits, 2); // ext_block_length = 2 bytes
        push_bits(&mut rpu_bits, 254, 8); // ext_block_level = 254 (CM v4.0)
        push_bits(&mut rpu_bits, 0x0001, 16); // Level 254 payload
        while rpu_bits.len() % 8 != 0 {
            rpu_bits.push(false);
        }
        push_bits(&mut rpu_bits, 0x1234_5678, 32); // CRC32
        push_bits(&mut rpu_bits, 0x80, 8); // 0x80 terminator
        let mut rpu_nal = vec![0x7C, 0x01];
        for chunk in rpu_bits.chunks(8) {
            let mut b = 0u8;
            for (idx, &bit) in chunk.iter().enumerate() {
                if bit {
                    b |= 1 << (7 - idx);
                }
            }
            rpu_nal.push(b);
        }
        let idr_nal = [0x26u8, 0x01, 0xAA, 0xBB, 0xCC, 0xDD];

        let mut simple_block_body = vec![0x81, 0x00, 0x00, 0x80]; // Track 1, pts=0, keyframe, no lacing
        simple_block_body.extend_from_slice(&(idr_nal.len() as u32).to_be_bytes());
        simple_block_body.extend_from_slice(&idr_nal);
        simple_block_body.extend_from_slice(&(rpu_nal.len() as u32).to_be_bytes());
        simple_block_body.extend_from_slice(&rpu_nal);

        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &el(&[0xA3], &simple_block_body));
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &[el(&[0x16, 0x54, 0xAE, 0x6B], &tracks), cluster].concat());
        let mkv = [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), segment].concat();

        let info = parse(&mkv).expect("mkv with length-prefixed HEVC SimpleBlock must parse");
        assert_eq!(info.video.len(), 1);
        let dv = info.video[0].dolby_vision.as_ref().expect("Dolby Vision info must be present");
        assert_eq!(dv.profile, 7);
        assert_eq!(dv.level, Some(6));
        assert!(dv.el_present);
        assert!(dv.fel, "in-band length-prefixed RPU must upgrade Profile 7 FEL flag");
        assert_eq!(dv.cm_version, "v4.0");
        assert!(dv.from_rpu, "a fully read RPU says its FEL and CM facts are read");
    }

    #[test]
    fn interleaved_mp4_short_audio_chunks_do_not_bleed_atmos_across_tracks() {
        // Track 1: 32-byte non-Atmos E-AC-3 frame at mdat offset 0
        let mut non_atmos_frame = vec![0u8; 32];
        non_atmos_frame[0] = 0x0B;
        non_atmos_frame[1] = 0x77;
        non_atmos_frame[2] = 0x00;
        non_atmos_frame[3] = 15; // frmsiz=15 -> 32 bytes
        non_atmos_frame[4] = 0x00;
        non_atmos_frame[5] = 16 << 3; // bsid=16

        // Immediately following at mdat offset 32: 32-byte Atmos E-AC-3 frame
        let mut atmos_frame = non_atmos_frame.clone();
        atmos_frame[10..18].copy_from_slice(&[0x58, 0x38, 0x00, 0x04, 0x03, 0x80, 0x00, 0x00]);

        let mut mdat_payload = Vec::new();
        mdat_payload.extend_from_slice(&non_atmos_frame);
        mdat_payload.extend_from_slice(&atmos_frame);

        let ftyp = mp4_box(b"ftyp", b"isom");

        // Build an audio trak helper with stsd + stsc (1 sample/chunk) + stsz (sample_size = 32) + stco
        let make_audio_trak = |chunk_off: u32| -> Vec<u8> {
            let mut entry = vec![0u8; 36];
            entry[4..8].copy_from_slice(b"ec-3");
            entry[24..26].copy_from_slice(&6u16.to_be_bytes());
            entry[32..36].copy_from_slice(&(48000u32 << 16).to_be_bytes());
            let mut stsd = vec![0u8; 8];
            stsd.extend(&entry);

            let mut stsc = vec![0u8; 8];
            stsc[4..8].copy_from_slice(&1u32.to_be_bytes());
            stsc.extend_from_slice(&1u32.to_be_bytes()); // first_chunk = 1
            stsc.extend_from_slice(&1u32.to_be_bytes()); // samples_per_chunk = 1
            stsc.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index = 1

            let mut stsz = vec![0u8; 12];
            stsz[4..8].copy_from_slice(&32u32.to_be_bytes()); // sample_size = 32
            stsz[8..12].copy_from_slice(&1u32.to_be_bytes()); // sample_count = 1

            let mut stco = vec![0u8; 12];
            stco[4..8].copy_from_slice(&1u32.to_be_bytes());
            stco[8..12].copy_from_slice(&chunk_off.to_be_bytes());

            let stbl = mp4_box(
                b"stbl",
                &[mp4_box(b"stsd", &stsd), mp4_box(b"stsc", &stsc), mp4_box(b"stsz", &stsz), mp4_box(b"stco", &stco)]
                    .concat(),
            );
            let mut hdlr = vec![0u8; 8];
            hdlr.extend(b"soun");
            hdlr.extend([0u8; 12]);
            let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
            mp4_box(b"trak", &mp4_box(b"mdia", &mdia))
        };

        // Dummy placeholder so we can compute exact file offsets for mdat
        let placeholder_moov = mp4_box(b"moov", &[make_audio_trak(0), make_audio_trak(0)].concat());
        let mdat_data_start = (ftyp.len() + placeholder_moov.len() + 8) as u32;
        let moov =
            mp4_box(b"moov", &[make_audio_trak(mdat_data_start), make_audio_trak(mdat_data_start + 32)].concat());
        let file = [ftyp, moov, mp4_box(b"mdat", &mdat_payload)].concat();

        let info = parse(&file).expect("interleaved mp4 must parse");
        assert_eq!(info.audio.len(), 2);
        assert!(!info.audio[0].atmos, "first non-Atmos track must not read into adjacent track's chunk");
        assert!(info.audio[1].atmos, "second Atmos track must be detected");
    }

    #[test]
    fn container_mkv_and_mp4_probe_dtsx_audio_tracks() {
        // Matroska with A_DTS audio track and SimpleBlock containing DTS:X sync word 0x02000850
        let t_audio = [el(&[0xD7], &[1]), el(&[0x83], &[2]), el(&[0x86], b"A_DTS")].concat();
        let tracks = el(&[0xAE], &t_audio);
        let mut block = vec![0x81, 0x00, 0x00, 0x80];
        block.extend_from_slice(&[0x00, 0x00, 0x02, 0x00, 0x08, 0x50, 0x00, 0x00]);
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &el(&[0xA3], &block));
        let seg = el(&[0x18, 0x53, 0x80, 0x67], &[el(&[0x16, 0x54, 0xAE, 0x6B], &tracks), cluster].concat());
        let mkv = [el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska")), seg].concat();

        let mkv_probe = AudioBitstream::probe(&mkv);
        assert!(mkv_probe.has_dtsx, "Matroska A_DTS SimpleBlock with DTS:X sync must set has_dtsx");
        assert_eq!(mkv_probe.format.as_deref(), Some("DTS:X"));
        assert!(AudioBitstream::probe_dtsx(&mkv));

        // MP4 with dtsh audio track and mdat chunk containing DTS:X sync word 0x02000850
        let ftyp = mp4_box(b"ftyp", b"isom");
        let make_dts_trak = |chunk_off: u32| -> Vec<u8> {
            let mut entry = vec![0u8; 36];
            entry[4..8].copy_from_slice(b"dtsh");
            entry[24..26].copy_from_slice(&8u16.to_be_bytes());
            entry[32..36].copy_from_slice(&(48000u32 << 16).to_be_bytes());
            let mut stsd = vec![0u8; 8];
            stsd.extend(&entry);
            let mut stco = vec![0u8; 12];
            stco[4..8].copy_from_slice(&1u32.to_be_bytes());
            stco[8..12].copy_from_slice(&chunk_off.to_be_bytes());
            let stbl = mp4_box(b"stbl", &[mp4_box(b"stsd", &stsd), mp4_box(b"stco", &stco)].concat());
            let mut hdlr = vec![0u8; 8];
            hdlr.extend(b"soun");
            hdlr.extend([0u8; 12]);
            let mdia = [mp4_box(b"hdlr", &hdlr), mp4_box(b"minf", &stbl)].concat();
            mp4_box(b"trak", &mp4_box(b"mdia", &mdia))
        };
        let placeholder_moov = mp4_box(b"moov", &make_dts_trak(0));
        let mdat_data_start = (ftyp.len() + placeholder_moov.len() + 8) as u32;
        let moov = mp4_box(b"moov", &make_dts_trak(mdat_data_start));
        let mdat = mp4_box(b"mdat", &[0x00, 0x00, 0x02, 0x00, 0x08, 0x50, 0x00, 0x00]);
        let mp4 = [ftyp, moov, mdat].concat();

        let mp4_probe = AudioBitstream::probe(&mp4);
        assert!(mp4_probe.has_dtsx, "MP4 dtsh chunk with DTS:X sync must set has_dtsx");
        assert_eq!(mp4_probe.format.as_deref(), Some("DTS:X"));
        assert!(AudioBitstream::probe_dtsx(&mp4));
    }

    #[test]
    fn tags_name_the_title_only_when_well_formed() {
        let with = |pairs: &[(&str, &str)]| MediaInfo {
            tags: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        };
        let ids = with(&[("IMDB", "tt0133093"), ("TMDB", "movie/603"), ("TVDB", "81189")]).title_ids();
        assert_eq!(ids, TitleIds { imdb: Some(133_093), tmdb: Some((true, 603)), tvdb: Some(81_189) });
        assert_eq!(with(&[("tmdb", "tv/1399"), ("TVDB2", "series/81189")]).title_ids().tmdb, Some((false, 1399)));
        assert_eq!(with(&[("TVDB2", "series/81189")]).title_ids().tvdb, Some(81_189));
        let bad = with(&[("IMDB", "tt"), ("TMDB", "person/1"), ("TVDB", "12a"), ("IMDB2", "tt1")]).title_ids();
        assert_eq!(bad, TitleIds::default());
    }

    fn simple_tag(name: &str, value: &str) -> Vec<u8> {
        el(&[0x67, 0xC8], &[el(&[0x45, 0xA3], name.as_bytes()), el(&[0x44, 0x87], value.as_bytes())].concat())
    }

    /// A Tag aimed at the track with UID `uid` (none: the whole file) with these simple tags.
    fn tag(uid: Option<u64>, simple: &[(&str, &str)]) -> Vec<u8> {
        let targets = uid.map_or(Vec::new(), |u| el(&[0x63, 0xC5], &u.to_be_bytes()));
        let mut body = el(&[0x63, 0xC0], &targets);
        for (n, v) in simple {
            body.extend(simple_tag(n, v));
        }
        el(&[0x73, 0x73], &body)
    }

    /// The statistics mkvmerge writes on a track.
    fn statistics(bps: &str, frames: &str, bytes: &str, duration: &str) -> Vec<(&'static str, String)> {
        vec![
            ("BPS", bps.into()),
            ("DURATION", duration.into()),
            ("NUMBER_OF_FRAMES", frames.into()),
            ("NUMBER_OF_BYTES", bytes.into()),
            ("_STATISTICS_WRITING_APP", "mkvmerge v80.0 ('Roundabout') 64-bit".into()),
            ("_STATISTICS_WRITING_DATE_UTC", "2024-01-02 03:04:05".into()),
            ("_STATISTICS_TAGS", "BPS DURATION NUMBER_OF_FRAMES NUMBER_OF_BYTES".into()),
        ]
    }

    /// An mkvmerge-style file: a SeekHead naming the Tags, a video, an audio and a subtitle track with UIDs, one
    /// Cluster, then the Tags with each track's statistics and two file tags. With `front_tags`, the Tags come
    /// before the Cluster instead, as Lavf writes them. The file and where its Tags start.
    fn mkvmerge_file(front_tags: bool) -> (Vec<u8>, usize) {
        let track = |kind: u8, uid: u64, codec: &[u8]| {
            el(&[0xAE], &[el(&[0x83], &[kind]), el(&[0x73, 0xC5], &uid.to_be_bytes()), el(&[0x86], codec)].concat())
        };
        let tracks = el(
            &[0x16, 0x54, 0xAE, 0x6B],
            &[track(1, 0xAAAA, b"V_MPEGH/ISO/HEVC"), track(2, 0xBBBB, b"A_EAC3"), track(17, 0xCCCC, b"S_TEXT/UTF8")]
                .concat(),
        );
        let info = el(&[0x15, 0x49, 0xA9, 0x66], &el(&[0x57, 0x41], b"mkvmerge v80"));
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 32]);
        let mut all = Vec::new();
        for (uid, stats) in [
            (0xAAAA, statistics("8123456", "172345", "7302958152", "01:59:52.432000000")),
            (0xBBBB, statistics("640000", "224740", "575334400", "01:59:52.448000000")),
            (0xCCCC, statistics("72", "1534", "64893", "01:56:10.120000000")),
        ] {
            let pairs: Vec<(&str, &str)> = stats.iter().map(|(n, v)| (*n, v.as_str())).collect();
            all.extend(tag(Some(uid), &pairs));
        }
        all.extend(tag(
            None,
            &[("IMDB", "tt0133093"), ("ENCODED_BY", "Some Person"), ("COMMENT", "ask me@example.com")],
        ));
        let tags = el(&[0x12, 0x54, 0xC3, 0x67], &all);
        // a fixed width SeekPosition, soo the SeekHead's size doesn't depend on it
        let seek_head = |position: u32| {
            let seek = [el(&[0x53, 0xAB], &[0x12, 0x54, 0xC3, 0x67]), el(&[0x53, 0xAC], &position.to_be_bytes())];
            el(&[0x11, 0x4D, 0x9B, 0x74], &el(&[0x4D, 0xBB], &seek.concat()))
        };
        let head_len = seek_head(0).len() + info.len() + tracks.len();
        let (position, body) = if front_tags {
            (head_len, [seek_head(head_len as u32), info, tracks, tags, cluster].concat())
        } else {
            let at = head_len + cluster.len();
            (at, [seek_head(at as u32), info, tracks, cluster, tags].concat())
        };
        let ebml = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"matroska"));
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &body);
        // the segment's ID and its 2-byte size, then its body
        let tags_at = ebml.len() + 4 + 2 + position;
        ([ebml, segment].concat(), tags_at)
    }

    #[test]
    fn mkvmerge_statistics_come_from_the_tags_at_the_end() {
        let (file, tags_at) = mkvmerge_file(false);
        assert_eq!(&file[tags_at..tags_at + 4], &[0x12, 0x54, 0xC3, 0x67]);
        let front = &file[..tags_at];
        let mut info = parse(front).unwrap();
        assert!(info.header_complete);
        assert!(info.video[0].stats.is_none(), "the front has no statistics");
        assert_eq!(matroska_tags_past(front), [tags_at as u64]);
        assert_eq!(matroska_tags_past(&file), [tags_at as u64], "past the first Cluster, read or not");
        assert_eq!(element_len(&file[tags_at..]), Some((file.len() - tags_at) as u64));
        assert!(tail_tags(&file[tags_at..], &mut info));
        let v = info.video[0].stats.as_ref().unwrap();
        assert_eq!((v.bps, v.frames, v.bytes), (Some(8_123_456), Some(172_345), Some(7_302_958_152)));
        assert!((v.duration_secs.unwrap() - 7192.432).abs() < 1e-6);
        let a = info.audio[0].stats.as_ref().unwrap();
        assert_eq!((a.bps, a.frames, a.bytes), (Some(640_000), Some(224_740), Some(575_334_400)));
        let s = info.subtitles[0].stats.as_ref().unwrap();
        assert_eq!((s.bps, s.frames, s.bytes), (Some(72), Some(1534), Some(64_893)));
        // the file's own tags join the front's, but never one that names a person, and no statistics
        assert_eq!(info.tags.get("IMDB").map(String::as_str), Some("tt0133093"));
        assert!(!info.tags.contains_key("ENCODED_BY") && !info.tags.contains_key("COMMENT"));
        assert!(!info.tags.contains_key("BPS") && !info.tags.contains_key("_STATISTICS_WRITING_APP"));
        // kept in the JSON; a track without them writes nothing new, and old JSON reads
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"stats\":{\"bps\":8123456,\"frames\":172345"), "{json}");
        let back: MediaInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back.video[0].stats, info.video[0].stats);
        assert!(!serde_json::to_string(&VideoTrack::default()).unwrap().contains("stats"));
    }

    #[test]
    fn statistics_in_front_of_the_cluster_are_read_with_the_header() {
        let (file, tags_at) = mkvmerge_file(true);
        let info = parse(&file).unwrap();
        assert_eq!(info.video[0].stats.as_ref().and_then(|s| s.frames), Some(172_345));
        assert_eq!(info.subtitles[0].stats.as_ref().and_then(|s| s.frames), Some(1534));
        assert!(matroska_tags_past(&file).is_empty(), "nothing at the end to fetch");
        assert!(tags_at < file.len());
    }

    #[test]
    fn clock_duration_rejects_overflowing_whole_seconds() {
        for value in ["18446744073709551615:00:00", "5124095576030432:00:00", "5124095576030431:01:00"] {
            assert_eq!(clock_secs(value), None, "{value}");
        }
    }

    #[test]
    fn clock_duration_preserves_valid_boundaries() {
        assert_eq!(clock_secs("00:00:00"), Some(0.0));
        assert_eq!(clock_secs("00:59:59.5"), Some(3599.5));
        assert_eq!(clock_secs(" 01:23:45.5 "), Some(5025.5));
        // The largest safe hour product rounds to 2^64 when converted to f64.
        assert_eq!(clock_secs("5124095576030431:00:00"), Some(18_446_744_073_709_551_616.0));
        assert_eq!(clock_secs("00:60:00"), None);
        assert_eq!(clock_secs("00:00:60"), None);
    }

    #[test]
    fn clock_duration_overflow_does_not_discard_other_track_statistics() {
        let (file, tags_at) = mkvmerge_file(false);
        let mut info = parse(&file[..tags_at]).unwrap();
        let tags = el(
            &[0x12, 0x54, 0xC3, 0x67],
            &tag(Some(0xAAAA), &[("BPS", "8123456"), ("DURATION", "18446744073709551615:00:00")]),
        );
        assert!(tail_tags(&tags, &mut info));
        let stats = info.video[0].stats.as_ref().unwrap();
        assert_eq!(stats.bps, Some(8_123_456));
        assert_eq!(stats.duration_secs, None);
    }

    #[test]
    fn cut_or_odd_tail_tags_never_give_a_wrong_count() {
        let (file, tags_at) = mkvmerge_file(false);
        let front = &file[..tags_at];
        let base = parse(front).unwrap();
        let tail = &file[tags_at..];
        for cut in 0..=tail.len() {
            let mut info = base.clone();
            tail_tags(&tail[..cut], &mut info);
            // a count is the whole one or none at all
            for stats in [&info.video[0].stats, &info.audio[0].stats, &info.subtitles[0].stats].into_iter().flatten() {
                assert!(stats.bytes.is_none_or(|b| [7_302_958_152, 575_334_400, 64_893].contains(&b)), "{cut}");
                assert!(stats.frames.is_none_or(|f| [172_345, 224_740, 1534].contains(&f)), "{cut}");
            }
        }
        for cut in 0..file.len() {
            let _ = matroska_tags_past(&file[..cut]);
            let _ = parse(&file[..cut]);
        }
        // a Tag for a track that isn't there, junk values, a Tags element that isn't one
        let mut info = base.clone();
        let odd = el(
            &[0x12, 0x54, 0xC3, 0x67],
            &[
                tag(Some(0xDEAD), &[("BPS", "1")]),
                tag(Some(0xAAAA), &[("BPS", "fast"), ("DURATION", "99:99:99")]),
                tag(Some(0), &[("NUMBER_OF_FRAMES", "5")]),
            ]
            .concat(),
        );
        assert!(!tail_tags(&odd, &mut info));
        assert!(info.video[0].stats.is_none());
        assert!(!tail_tags(&el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 8]), &mut info));
        assert!(!tail_tags(&[0xFF; 64], &mut info));
        assert!(
            matroska_tags_past(&[0x1A, 0x45, 0xDF, 0xA3, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).is_empty()
        );
        // a SeekPosition far past any file still comes out, for the caller to check against the file's size
        let huge = [0x53, 0xAC, 0x88, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let seek = el(&[0x4D, 0xBB], &[el(&[0x53, 0xAB], &[0x12, 0x54, 0xC3, 0x67]).as_slice(), &huge].concat());
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &el(&[0x11, 0x4D, 0x9B, 0x74], &seek));
        assert_eq!(matroska_tags_past(&segment), [u64::MAX]);
        assert_eq!(clock_secs("00:00:01.5"), Some(1.5));
        assert_eq!(clock_secs("1:60:00"), None);
        assert_eq!(clock_secs("x"), None);
    }
}

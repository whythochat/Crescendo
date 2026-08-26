//! Track metadata, folder scanning, and on-disk persistence of the library index.

use anyhow::{Context, Result};
use directories::ProjectDirs;
use lofty::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

/// File extensions we attempt to index. Kept in sync with what Symphonia can
/// actually decode so the library never lists a track it cannot play.
pub const AUDIO_EXTS: &[&str] = &[
    "mp3", "m4a", "mp4", "aac", "flac", "wav", "wave", "aiff", "aif", "aifc", "ogg", "oga", "caf",
];

#[derive(Clone, Serialize, Deserialize)]
pub struct Track {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Duration in seconds; 0.0 if unknown.
    pub duration: f64,
    /// Track number; 0 if unknown.
    pub track_no: u32,
    /// "Date added": the file's modified time (unix seconds), preserved across
    /// rescans. Used for the default sort.
    #[serde(default)]
    pub added: u64,
}

/// Stable string key for a track path (used in the stats maps).
pub fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

/// The persisted library: which folders the user added, the flattened track
/// index, and a small amount of remembered UI state.
#[derive(Clone, Serialize, Deserialize)]
pub struct Library {
    pub folders: Vec<PathBuf>,
    pub tracks: Vec<Track>,
    #[serde(default = "default_volume")]
    pub volume: f32,
    /// The "Up Next" queue, persisted across restarts.
    #[serde(default)]
    pub queue: Vec<Track>,
    /// Whether the queue sidebar is shown.
    #[serde(default = "default_true")]
    pub show_queue: bool,
    /// The track that was loaded when the app last closed (restored, paused).
    #[serde(default)]
    pub now_playing: Option<Track>,
    /// Listening statistics.
    #[serde(default)]
    pub stats: Stats,
    /// User-customizable colors for light and dark mode.
    #[serde(default)]
    pub theme: ThemeConfig,
    /// 3-band DJ equalizer settings.
    #[serde(default)]
    pub eq: EqSettings,
    /// Crossfade duration in seconds for track transitions; 0 = off (hard cut).
    #[serde(default)]
    pub crossfade_secs: f32,
    /// Dog Mode: dichromatic dog-vision theme, canine-safe audio, paw-sized
    /// controls, and howl-along / home-alone helpers.
    #[serde(default)]
    pub dog_mode: bool,
}

/// 3-band DJ EQ: Low / Mid / High gains in dB, each with a kill switch.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct EqSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub low: f32,
    #[serde(default)]
    pub mid: f32,
    #[serde(default)]
    pub high: f32,
    #[serde(default)]
    pub kill_low: bool,
    #[serde(default)]
    pub kill_mid: bool,
    #[serde(default)]
    pub kill_high: bool,
}

impl Default for EqSettings {
    fn default() -> Self {
        EqSettings {
            enabled: false,
            low: 0.0,
            mid: 0.0,
            high: 0.0,
            kill_low: false,
            kill_mid: false,
            kill_high: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ThemeMode {
    Auto,
    Light,
    Dark,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Palette {
    pub bg: [u8; 3],
    pub text: [u8; 3],
    pub component: [u8; 3],
    pub accent: [u8; 3],
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ThemeConfig {
    #[serde(default)]
    pub mode: ThemeMode,
    pub light: Palette,
    pub dark: Palette,
}

impl Default for ThemeMode {
    fn default() -> Self {
        ThemeMode::Auto
    }
}

impl Palette {
    pub fn dark_default() -> Self {
        Palette {
            bg: [0x1D, 0x21, 0x28],
            text: [0xF4, 0xF2, 0xF2],
            component: [0x21, 0x5E, 0x61],
            accent: [0xFF, 0x9E, 0x20],
        }
    }
    pub fn light_default() -> Self {
        Palette {
            bg: [0xF4, 0xF2, 0xF2],
            text: [0x1D, 0x21, 0x28],
            component: [0x21, 0x5E, 0x61],
            accent: [0xFF, 0x9E, 0x20],
        }
    }
}

impl Default for ThemeConfig {
    fn default() -> Self {
        ThemeConfig {
            mode: ThemeMode::Auto,
            light: Palette::light_default(),
            dark: Palette::dark_default(),
        }
    }
}

/// Persistent listening statistics.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Stats {
    /// Total seconds of actual playback, all time.
    #[serde(default)]
    pub total_secs: f64,
    /// Play count per track path.
    #[serde(default)]
    pub plays: HashMap<String, u32>,
    /// Last-played time (unix seconds) per track path.
    #[serde(default)]
    pub last_played: HashMap<String, u64>,
    /// Seconds listened per day, keyed by day index (unix days since epoch).
    #[serde(default)]
    pub by_day: HashMap<i64, f64>,
}

fn default_volume() -> f32 {
    0.8
}

fn default_true() -> bool {
    true
}

impl Default for Library {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            tracks: Vec::new(),
            volume: default_volume(),
            queue: Vec::new(),
            show_queue: true,
            now_playing: None,
            stats: Stats::default(),
            theme: ThemeConfig::default(),
            eq: EqSettings::default(),
            crossfade_secs: 0.0,
            dog_mode: false,
        }
    }
}

impl Library {
    pub fn load() -> Self {
        let path = match data_file() {
            Some(p) => p,
            None => return Self::default(),
        };
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = data_file().context("no data directory available")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).ok();
        }
        let bytes = serde_json::to_vec_pretty(self)?;
        fs::write(&path, bytes)?;
        Ok(())
    }

    /// Replace all tracks belonging to `folder` with a freshly scanned set,
    /// registering the folder if it is new. Preserves each track's "date added".
    pub fn replace_folder(&mut self, folder: &Path, mut fresh: Vec<Track>) {
        let prior: HashMap<PathBuf, u64> =
            self.tracks.iter().map(|t| (t.path.clone(), t.added)).collect();
        for t in fresh.iter_mut() {
            if let Some(&a) = prior.get(&t.path) {
                if a > 0 {
                    t.added = a;
                }
            }
        }
        self.tracks.retain(|t| !t.path.starts_with(folder));
        self.tracks.append(&mut fresh);
        if !self.folders.iter().any(|f| f == folder) {
            self.folders.push(folder.to_path_buf());
        }
        self.sort();
    }

    /// Remove a folder and all of its tracks from the library.
    pub fn remove_folder(&mut self, folder: &Path) {
        self.tracks.retain(|t| !t.path.starts_with(folder));
        self.folders.retain(|f| f != folder);
    }

    /// Sort by artist, then album, then track number, then title — a stable,
    /// predictable browse order.
    pub fn sort(&mut self) {
        self.tracks.sort_by(|a, b| {
            a.artist
                .to_lowercase()
                .cmp(&b.artist.to_lowercase())
                .then(a.album.to_lowercase().cmp(&b.album.to_lowercase()))
                .then(a.track_no.cmp(&b.track_no))
                .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
    }
}

fn data_file() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "Crescendo", "Crescendo")?;
    Some(dirs.data_dir().join("library.json"))
}

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Read tag/metadata for a single file. Never fails: missing tags fall back to
/// the file name and sensible placeholders.
pub fn read_track(path: &Path) -> Track {
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;
    let mut album: Option<String> = None;
    let mut duration = 0.0_f64;
    let mut track_no = 0_u32;

    if let Ok(tagged) = lofty::read_from_path(path) {
        duration = tagged.properties().duration().as_secs_f64();
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            title = tag.title().map(|c| c.to_string());
            artist = tag.artist().map(|c| c.to_string());
            album = tag.album().map(|c| c.to_string());
            track_no = tag.track().unwrap_or(0);
        }
    }

    let title = title.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown")
            .to_string()
    });

    let added = fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    Track {
        path: path.to_path_buf(),
        title,
        artist: non_empty(artist, "Unknown Artist"),
        album: non_empty(album, "Unknown Album"),
        duration,
        track_no,
        added,
    }
}

/// Current unix time in seconds.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Current day index (unix days since epoch, UTC).
pub fn today_index() -> i64 {
    (now_unix() / 86_400) as i64
}

/// Walk a folder recursively and read metadata for every audio file found.
pub fn scan_folder(root: &Path) -> Vec<Track> {
    WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && is_audio_file(e.path()))
        .map(|e| read_track(e.path()))
        .collect()
}

/// Lyrics for a track: time-synced (LRC), plain unsynced text, or none.
#[derive(Clone)]
pub enum Lyrics {
    /// (timestamp seconds, line) pairs, sorted by time.
    Synced(Vec<(f64, String)>),
    Unsynced(Vec<String>),
    None,
}

/// Load lyrics for a track: a sidecar `.lrc` file first (time-synced), then
/// embedded tag lyrics (which may themselves be LRC-formatted, else plain).
pub fn load_lyrics(path: &Path) -> Lyrics {
    let lrc = path.with_extension("lrc");
    if let Ok(text) = fs::read_to_string(&lrc) {
        let v = parse_lrc(&text);
        if !v.is_empty() {
            return Lyrics::Synced(v);
        }
    }

    if let Ok(tagged) = lofty::read_from_path(path) {
        if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
            let embedded = tag
                .get_string(ItemKey::Lyrics)
                .or_else(|| tag.get_string(ItemKey::UnsyncLyrics));
            if let Some(s) = embedded {
                let synced = parse_lrc(s);
                if !synced.is_empty() {
                    return Lyrics::Synced(synced);
                }
                let lines: Vec<String> = s.lines().map(|l| l.to_string()).collect();
                if lines.iter().any(|l| !l.trim().is_empty()) {
                    return Lyrics::Unsynced(lines);
                }
            }
        }
    }
    Lyrics::None
}

fn parse_lrc(text: &str) -> Vec<(f64, String)> {
    let mut out: Vec<(f64, String)> = Vec::new();
    for line in text.lines() {
        let mut rest = line;
        let mut times: Vec<f64> = Vec::new();
        // A line may carry several timestamps: [00:12.30][00:45.10] text
        while rest.starts_with('[') {
            let Some(end) = rest.find(']') else { break };
            if let Some(t) = parse_lrc_time(&rest[1..end]) {
                times.push(t);
            }
            rest = &rest[end + 1..];
        }
        let txt = rest.trim().to_string();
        for t in times {
            out.push((t, txt.clone()));
        }
    }
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// Parse an LRC timestamp body like `mm:ss.xx` (metadata tags like `ar:` fail
/// the numeric parse and are skipped).
fn parse_lrc_time(s: &str) -> Option<f64> {
    let (m, rest) = s.split_once(':')?;
    let minutes: f64 = m.trim().parse().ok()?;
    let seconds: f64 = rest.trim().parse().ok()?;
    Some(minutes * 60.0 + seconds)
}

/// Extract embedded cover art bytes (JPEG/PNG/etc.) for a track, if present.
pub fn load_artwork(path: &Path) -> Option<Vec<u8>> {
    let tagged = lofty::read_from_path(path).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let pic = tag.pictures().first()?;
    Some(pic.data().to_vec())
}

fn non_empty(value: Option<String>, fallback: &str) -> String {
    value
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

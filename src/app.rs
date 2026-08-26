//! The egui application: state, scanning, browsing views, queue, transport.

use crate::audio::AudioPlayer;
use crate::library::{self, Library, Track};
use crate::theme;
use eframe::CreationContext;
use egui::{
    vec2, Align2, Color32, ColorImage, CornerRadius, FontId, Id, Pos2, Rect, RichText, Sense,
    Stroke, TextureHandle,
};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ARTIST_ROW_HEIGHT: f32 = 50.0;
/// Target album-tile width; the grid fits as many columns of ~this size as it can.
const TILE_W: f32 = 170.0;
const ART_BUDGET_PER_FRAME: usize = 8;

/// (artist, album) — identifies one album.
type AlbumKey = (String, String);

struct ScanResult {
    folder: PathBuf,
    tracks: Vec<Track>,
}

#[derive(Clone)]
struct AlbumGroup {
    key: AlbumKey,
    artist: String,
    album: String,
    art_path: PathBuf,
    tracks: Vec<usize>, // indices into lib.tracks, in track order
}

struct ArtistGroup {
    name: String,
    albums: Vec<AlbumKey>,
    track_count: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Songs,
    Albums,
    Artists,
}

#[derive(Clone)]
enum Open {
    Album(AlbumKey),
    Artist(String),
}

#[derive(Clone, Copy, PartialEq)]
enum SortKey {
    DateAdded,
    Title,
    Artist,
    Album,
    Duration,
    PlayCount,
    RecentlyPlayed,
}

impl SortKey {
    fn label(self) -> &'static str {
        match self {
            SortKey::DateAdded => "Date added",
            SortKey::Title => "Title",
            SortKey::Artist => "Artist",
            SortKey::Album => "Album",
            SortKey::Duration => "Duration",
            SortKey::PlayCount => "Play count",
            SortKey::RecentlyPlayed => "Recently played",
        }
    }
    const ALL: [SortKey; 7] = [
        SortKey::DateAdded,
        SortKey::Title,
        SortKey::Artist,
        SortKey::Album,
        SortKey::Duration,
        SortKey::PlayCount,
        SortKey::RecentlyPlayed,
    ];
}

#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    Off,
    All,
    One,
}

enum Icon {
    Play,
    Pause,
    Prev,
    Next,
}

/// A message from the background separation worker to the UI thread.
enum SepMsg {
    /// Progress text ("Downloading model… 42%", "Separating vocals… 60%").
    Status(String),
    /// Stems (instrumental, vocals) are ready for `path`, at 44.1 kHz stereo.
    Ready {
        path: PathBuf,
        inst: Arc<Vec<f32>>,
        voc: Arc<Vec<f32>>,
    },
    /// Separation could not be set up (model download / load failed).
    Failed(String),
}

/// Payload dragged from a track row into the queue.
struct LibDrag(Track);
/// Payload for reordering an item already in the queue (its current index).
struct QueueDrag(usize);

#[derive(Clone, Copy)]
enum RowAction {
    PlayNow(usize),
    PlayNext(usize),
    Enqueue(usize),
}

#[derive(Clone, Copy)]
enum QueueOp {
    Remove(usize),
    Move { from: usize, to: usize },
}

pub struct CrescendoApp {
    lib: Library,
    audio: Option<AudioPlayer>,
    audio_err: Option<String>,

    search: String,
    filtered: Vec<usize>, // indices into lib.tracks (Songs view)
    albums: Vec<AlbumGroup>,
    artists: Vec<ArtistGroup>,

    tab: Tab,
    nav: Vec<Open>, // drill-in stack; empty = top-level tab view

    now_playing: Option<Track>,
    history: Vec<Track>,
    started_at: Option<Instant>,
    seeking: bool,
    seek_preview: f64,

    // Artwork cache, keyed by album, with a per-frame decode budget.
    art_cache: HashMap<AlbumKey, TextureHandle>,
    art_failed: HashSet<AlbumKey>,
    art_budget: usize,
    art_pending: bool,

    now_playing_view: bool,
    show_lyrics: bool,
    lyrics_cache: HashMap<PathBuf, library::Lyrics>,

    // Karaoke / AI stem separation.
    karaoke_on: bool,
    karaoke_music: bool,  // include the instrumental stem
    karaoke_vocals: bool, // include the vocal stem
    /// Cached separated stems (instrumental, vocals) @ 44.1 kHz, by track path.
    stems: HashMap<PathBuf, (Arc<Vec<f32>>, Arc<Vec<f32>>)>,
    /// What the engine currently has loaded as stems: (path, music, vocals).
    /// `None` means the original file is playing.
    karaoke_loaded: Option<(PathBuf, bool, bool)>,
    karaoke_status: Option<String>,
    sep_job_tx: Option<Sender<PathBuf>>,
    sep_msg_rx: Option<Receiver<SepMsg>>,
    sep_inflight: Option<PathBuf>,
    viz_kind: crate::viz::VizKind,
    visualizer: crate::viz::Visualizer,

    // Turntable scratch: last pointer angle while dragging the vinyl.
    scratch_prev_angle: Option<f32>,
    scratching: bool,
    // A crossfade into the next track has been fired for the current one.
    crossfade_fired: bool,

    sort: SortKey,
    sort_desc: bool,
    shuffle: bool,
    repeat: Repeat,

    // Stats accrual for the current play.
    last_tick: Option<Instant>,
    play_progress: f64,
    play_counted: bool,

    // Library management window.
    library_window_open: bool,

    // Theme editor window + live-apply tracking.
    theme_window_open: bool,
    theme_dirty: bool,
    last_dark: Option<bool>,
    last_dog: bool,

    // Dog Mode extras (session toggles).
    home_alone: bool,
    calm_meter: bool,
    nap_deadline: Option<Instant>,
    nap_len: Duration,
    bark_on: bool,
    bark: Option<crate::bark::BarkListener>,
    last_bark_count: u64,
    bark_pending: Option<Instant>,

    eq_window_open: bool,

    native_menu: Option<crate::menu::NativeMenu>,

    scan_rx: Option<Receiver<ScanResult>>,
    pending_scans: usize,
}

fn album_key(t: &Track) -> AlbumKey {
    (t.artist.clone(), t.album.clone())
}

impl CrescendoApp {
    pub fn new(cc: &CreationContext<'_>, initial_folder: Option<PathBuf>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        theme::install_fonts(&cc.egui_ctx);

        let lib = Library::load();
        let now_playing = lib.now_playing.clone();
        let lib_show_queue = lib.show_queue;
        let system_dark = cc
            .egui_ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(true);
        let initial_dark = theme::effective_dark(&lib.theme, system_dark);
        if lib.dog_mode {
            theme::apply_dog(&cc.egui_ctx);
        } else {
            theme::apply(&cc.egui_ctx, &lib.theme, system_dark);
        }
        let dog_mode = lib.dog_mode;
        let (audio, audio_err) = match AudioPlayer::new() {
            Ok(mut a) => {
                a.set_volume(lib.volume);
                a.set_dog_safe(dog_mode);
                (Some(a), None)
            }
            Err(e) => (None, Some(e.to_string())),
        };

        let mut app = Self {
            lib,
            audio,
            audio_err,
            search: String::new(),
            filtered: Vec::new(),
            albums: Vec::new(),
            artists: Vec::new(),
            tab: Tab::Songs,
            nav: Vec::new(),
            now_playing,
            history: Vec::new(),
            started_at: None,
            seeking: false,
            seek_preview: 0.0,
            art_cache: HashMap::new(),
            art_failed: HashSet::new(),
            art_budget: ART_BUDGET_PER_FRAME,
            art_pending: false,
            now_playing_view: false,
            show_lyrics: true,
            lyrics_cache: HashMap::new(),
            karaoke_on: false,
            karaoke_music: true,
            karaoke_vocals: false,
            stems: HashMap::new(),
            karaoke_loaded: None,
            karaoke_status: None,
            sep_job_tx: None,
            sep_msg_rx: None,
            sep_inflight: None,
            viz_kind: crate::viz::VizKind::AlbumArt,
            visualizer: crate::viz::Visualizer::new(),
            scratch_prev_angle: None,
            scratching: false,
            crossfade_fired: false,
            sort: SortKey::DateAdded,
            sort_desc: true,
            shuffle: false,
            repeat: Repeat::Off,
            last_tick: None,
            play_progress: 0.0,
            play_counted: false,
            library_window_open: false,
            theme_window_open: false,
            theme_dirty: false,
            last_dark: Some(initial_dark),
            last_dog: dog_mode,
            home_alone: false,
            calm_meter: false,
            nap_deadline: None,
            nap_len: Duration::ZERO,
            bark_on: false,
            bark: None,
            last_bark_count: 0,
            bark_pending: None,
            eq_window_open: false,
            native_menu: crate::menu::NativeMenu::new(&cc.egui_ctx, lib_show_queue, dog_mode),
            scan_rx: None,
            pending_scans: 0,
        };
        app.rebuild_filter();
        app.rebuild_groups();
        if let Some(folder) = initial_folder {
            app.start_scan(vec![folder]);
        }
        app
    }

    fn save(&mut self) {
        self.lib.now_playing = self.now_playing.clone();
        if let Err(e) = self.lib.save() {
            self.audio_err = Some(format!("save failed: {e}"));
        }
    }

    // --- library / scanning -------------------------------------------------

    fn rebuild_filter(&mut self) {
        let q = self.search.trim().to_lowercase();
        let mut v: Vec<usize> = self
            .lib
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                q.is_empty()
                    || t.title.to_lowercase().contains(&q)
                    || t.artist.to_lowercase().contains(&q)
                    || t.album.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        self.sort_indices(&mut v);
        self.filtered = v;
    }

    fn play_count(&self, idx: usize) -> u32 {
        self.lib
            .stats
            .plays
            .get(&library::path_key(&self.lib.tracks[idx].path))
            .copied()
            .unwrap_or(0)
    }

    fn last_played(&self, idx: usize) -> u64 {
        self.lib
            .stats
            .last_played
            .get(&library::path_key(&self.lib.tracks[idx].path))
            .copied()
            .unwrap_or(0)
    }

    fn sort_indices(&self, v: &mut [usize]) {
        let t = &self.lib.tracks;
        match self.sort {
            SortKey::DateAdded => v.sort_by(|&a, &b| t[a].added.cmp(&t[b].added)),
            SortKey::Title => {
                v.sort_by(|&a, &b| t[a].title.to_lowercase().cmp(&t[b].title.to_lowercase()))
            }
            SortKey::Artist => v.sort_by(|&a, &b| {
                t[a].artist
                    .to_lowercase()
                    .cmp(&t[b].artist.to_lowercase())
                    .then(t[a].album.to_lowercase().cmp(&t[b].album.to_lowercase()))
                    .then(t[a].track_no.cmp(&t[b].track_no))
            }),
            SortKey::Album => v.sort_by(|&a, &b| {
                t[a].album
                    .to_lowercase()
                    .cmp(&t[b].album.to_lowercase())
                    .then(t[a].track_no.cmp(&t[b].track_no))
            }),
            SortKey::Duration => {
                v.sort_by(|&a, &b| t[a].duration.total_cmp(&t[b].duration))
            }
            SortKey::PlayCount => {
                v.sort_by(|&a, &b| self.play_count(a).cmp(&self.play_count(b)))
            }
            SortKey::RecentlyPlayed => {
                v.sort_by(|&a, &b| self.last_played(a).cmp(&self.last_played(b)))
            }
        }
        if self.sort_desc {
            v.reverse();
        }
    }

    fn rebuild_groups(&mut self) {
        let mut amap: HashMap<AlbumKey, AlbumGroup> = HashMap::new();
        for (i, t) in self.lib.tracks.iter().enumerate() {
            let key = album_key(t);
            amap.entry(key.clone())
                .or_insert_with(|| AlbumGroup {
                    key: key.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    art_path: t.path.clone(),
                    tracks: Vec::new(),
                })
                .tracks
                .push(i);
        }
        let mut albums: Vec<AlbumGroup> = amap.into_values().collect();
        albums.sort_by(|a, b| {
            a.artist
                .to_lowercase()
                .cmp(&b.artist.to_lowercase())
                .then(a.album.to_lowercase().cmp(&b.album.to_lowercase()))
        });

        let mut armap: HashMap<String, ArtistGroup> = HashMap::new();
        for a in &albums {
            let g = armap.entry(a.artist.clone()).or_insert_with(|| ArtistGroup {
                name: a.artist.clone(),
                albums: Vec::new(),
                track_count: 0,
            });
            g.albums.push(a.key.clone());
            g.track_count += a.tracks.len();
        }
        let mut artists: Vec<ArtistGroup> = armap.into_values().collect();
        artists.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

        self.albums = albums;
        self.artists = artists;
    }

    fn add_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.start_scan(vec![folder]);
        }
    }

    fn rescan_all(&mut self) {
        let folders = self.lib.folders.clone();
        if !folders.is_empty() {
            self.start_scan(folders);
        }
    }

    fn start_scan(&mut self, folders: Vec<PathBuf>) {
        let (tx, rx) = mpsc::channel();
        self.pending_scans += folders.len();
        for folder in folders {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let tracks = library::scan_folder(&folder);
                let _ = tx.send(ScanResult { folder, tracks });
            });
        }
        self.scan_rx = Some(rx);
    }

    fn poll_scans(&mut self) {
        let mut changed = false;
        if let Some(rx) = &self.scan_rx {
            while let Ok(result) = rx.try_recv() {
                self.pending_scans = self.pending_scans.saturating_sub(1);
                eprintln!(
                    "scanned {}: {} tracks",
                    result.folder.display(),
                    result.tracks.len()
                );
                self.lib.replace_folder(&result.folder, result.tracks);
                changed = true;
            }
        }
        if changed {
            self.rebuild_filter();
            self.rebuild_groups();
            self.art_cache.clear();
            self.art_failed.clear();
            self.save();
        }
        if self.pending_scans == 0 {
            self.scan_rx = None;
        }
    }

    // --- artwork ------------------------------------------------------------

    fn cover(&mut self, ctx: &egui::Context, key: &AlbumKey, path: &Path) -> Option<TextureHandle> {
        if let Some(t) = self.art_cache.get(key) {
            return Some(t.clone());
        }
        if self.art_failed.contains(key) {
            return None;
        }
        if self.art_budget == 0 {
            self.art_pending = true; // load on a subsequent frame
            return None;
        }
        self.art_budget -= 1;

        let decoded = library::load_artwork(path)
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
            .map(|img| img.to_rgba8());
        match decoded {
            Some(img) => {
                let size = [img.width() as usize, img.height() as usize];
                let color = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                let tex = ctx.load_texture("cover", color, egui::TextureOptions::LINEAR);
                self.art_cache.insert(key.clone(), tex.clone());
                Some(tex)
            }
            None => {
                self.art_failed.insert(key.clone());
                None
            }
        }
    }

    // --- playback -----------------------------------------------------------

    fn play_track(&mut self, track: Track, record_history: bool, crossfade: f64) {
        let path = track.path.clone();
        if let Some(audio) = &mut self.audio {
            match audio.play_file(&path, crossfade) {
                Ok(()) => {
                    if record_history {
                        if let Some(prev) = self.now_playing.take() {
                            self.history.push(prev);
                            if self.history.len() > 200 {
                                self.history.remove(0);
                            }
                        }
                    }
                    self.now_playing = Some(track);
                    self.started_at = Some(Instant::now());
                    self.seeking = false;
                    self.play_progress = 0.0;
                    self.play_counted = false;
                    self.crossfade_fired = false;
                    // The engine now holds the original file; karaoke (if on)
                    // re-separates and swaps this new track in via reconcile.
                    self.karaoke_loaded = None;
                }
                Err(e) => self.audio_err = Some(e.to_string()),
            }
        }
    }

    /// Crossfade duration for automatic/Next transitions (0 when disabled).
    fn xfade(&self) -> f64 {
        self.lib.crossfade_secs.max(0.0) as f64
    }

    /// Whether a "next" track exists to advance/crossfade into.
    fn has_next(&self) -> bool {
        !self.lib.queue.is_empty()
            || self.repeat != Repeat::Off
            || (self.shuffle && !self.filtered.is_empty())
            || self.library_neighbor(1).is_some()
    }

    fn library_neighbor(&self, delta: isize) -> Option<usize> {
        let np = self.now_playing.as_ref()?;
        let cur = self.lib.tracks.iter().position(|t| t.path == np.path)?;
        let pos = self.filtered.iter().position(|&i| i == cur)?;
        let next = pos as isize + delta;
        if next < 0 || next as usize >= self.filtered.len() {
            return None;
        }
        Some(self.filtered[next as usize])
    }

    fn random_filtered(&self) -> Option<usize> {
        if self.filtered.is_empty() {
            return None;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0);
        let cur = self
            .now_playing
            .as_ref()
            .and_then(|np| self.lib.tracks.iter().position(|t| t.path == np.path));
        let mut pick = self.filtered[nanos % self.filtered.len()];
        // Avoid immediately repeating the current track when possible.
        if Some(pick) == cur && self.filtered.len() > 1 {
            pick = self.filtered[(nanos + 1) % self.filtered.len()];
        }
        Some(pick)
    }

    fn next_track(&mut self, crossfade: f64) {
        if self.repeat == Repeat::One {
            if let Some(t) = self.now_playing.clone() {
                self.play_track(t, false, crossfade);
                return;
            }
        }
        if !self.lib.queue.is_empty() {
            let t = self.lib.queue.remove(0);
            self.play_track(t, true, crossfade);
            self.save();
            return;
        }
        if self.shuffle {
            if let Some(idx) = self.random_filtered() {
                self.play_track(self.lib.tracks[idx].clone(), true, crossfade);
                return;
            }
        }
        if let Some(idx) = self.library_neighbor(1) {
            self.play_track(self.lib.tracks[idx].clone(), true, crossfade);
        } else if self.repeat == Repeat::All {
            if let Some(&idx) = self.filtered.first() {
                self.play_track(self.lib.tracks[idx].clone(), true, crossfade);
            }
        } else {
            self.stop();
        }
    }

    fn prev_track(&mut self) {
        if let Some(audio) = &self.audio {
            if audio.position() > 3.0 {
                audio.seek(0.0);
                return;
            }
        }
        if let Some(prev) = self.history.pop() {
            self.play_track(prev, false, 0.0);
        } else if let Some(idx) = self.library_neighbor(-1) {
            self.play_track(self.lib.tracks[idx].clone(), false, 0.0);
        }
    }

    fn stop(&mut self) {
        if let Some(audio) = &self.audio {
            audio.stop();
        }
        self.now_playing = None;
        self.started_at = None;
    }

    fn toggle_pause(&mut self) {
        // If the shown track is actually loaded in the engine, just toggle it.
        if let Some(audio) = &self.audio {
            if self.now_playing.is_some() && !audio.is_empty() {
                audio.toggle_pause();
                return;
            }
        }
        // Otherwise nothing is loaded (e.g. a track restored from last session,
        // or a finished track) — load and start something.
        if let Some(track) = self.now_playing.clone() {
            self.play_track(track, false, 0.0);
        } else if !self.lib.queue.is_empty() {
            let t = self.lib.queue.remove(0);
            self.play_track(t, true, 0.0);
            self.save();
        } else if let Some(&idx) = self.filtered.first() {
            self.play_track(self.lib.tracks[idx].clone(), true, 0.0);
        }
    }

    fn apply_row_action(&mut self, action: RowAction) {
        match action {
            RowAction::PlayNow(idx) => {
                if let Some(t) = self.lib.tracks.get(idx).cloned() {
                    self.play_track(t, true, 0.0);
                }
            }
            RowAction::PlayNext(idx) => {
                if let Some(t) = self.lib.tracks.get(idx).cloned() {
                    self.lib.queue.insert(0, t);
                    self.save();
                }
            }
            RowAction::Enqueue(idx) => {
                if let Some(t) = self.lib.tracks.get(idx).cloned() {
                    self.lib.queue.push(t);
                    self.save();
                }
            }
        }
    }

    fn play_album(&mut self, album_idx: usize) {
        let Some(tracks) = self.albums.get(album_idx).map(|a| a.tracks.clone()) else {
            return;
        };
        if let Some((&first, rest)) = tracks.split_first() {
            self.play_track(self.lib.tracks[first].clone(), true, 0.0);
            for &i in rest {
                self.lib.queue.push(self.lib.tracks[i].clone());
            }
            self.save();
        }
    }

    fn queue_album(&mut self, album_idx: usize) {
        let Some(tracks) = self.albums.get(album_idx).map(|a| a.tracks.clone()) else {
            return;
        };
        for i in tracks {
            self.lib.queue.push(self.lib.tracks[i].clone());
        }
        self.save();
    }

    /// Keyboard transport: play/pause, seek, and track skip. Bound to the space
    /// bar and arrow keys (which always reach us), plus the F7/F8/F9 media-key
    /// legends when the OS delivers them as function keys. Ignored while a text
    /// field or slider has focus, so typing in search still works.
    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Skip while a widget (search field, slider) holds keyboard focus.
        if ctx.memory(|m| m.focused()).is_some() {
            return;
        }
        use egui::Key;
        let pressed = |k: Key| ctx.input(|i| i.key_pressed(k));

        // Play / pause.
        if pressed(Key::Space) || pressed(Key::F8) {
            self.toggle_pause();
        }
        // Rewind / forward by 5 s.
        if pressed(Key::ArrowLeft) {
            self.seek_relative(-5.0);
        }
        if pressed(Key::ArrowRight) {
            self.seek_relative(5.0);
        }
        // Previous / next track (Mac media-key legends ⏮ / ⏭).
        if pressed(Key::F7) {
            self.prev_track();
        }
        if pressed(Key::F9) {
            self.next_track(self.xfade());
        }
    }

    /// Seek the current track by `delta` seconds, clamped to its bounds.
    fn seek_relative(&mut self, delta: f64) {
        let (Some(audio), Some(np)) = (&self.audio, &self.now_playing) else {
            return;
        };
        let target = (audio.position() + delta).clamp(0.0, np.duration.max(0.0));
        audio.seek(target);
    }

    fn auto_advance(&mut self) {
        // Club crossfade: start the next track early, so it fades in as the
        // current one fades out (with a bass-swap). Fires once per track.
        let xf = self.xfade();
        if xf > 0.0 && !self.crossfade_fired && self.has_next() {
            let should = match (&self.audio, &self.now_playing) {
                (Some(audio), Some(np)) => {
                    !audio.is_paused()
                        && !audio.is_empty()
                        && np.duration > xf + 0.5
                        && np.duration - audio.position() <= xf
                }
                _ => false,
            };
            if should {
                self.crossfade_fired = true;
                self.next_track(xf);
                return;
            }
        }

        let finished = match (&self.audio, &self.now_playing, self.started_at) {
            (Some(audio), Some(_), Some(started)) => {
                !audio.is_paused()
                    && audio.is_empty()
                    && started.elapsed() > Duration::from_millis(400)
            }
            _ => false,
        };
        if finished {
            self.next_track(0.0);
        }
    }

    /// Accumulate listening time and, once past the ≥50%/4-min threshold, count a play.
    fn accrue_stats(&mut self) {
        let now = Instant::now();
        let dt = self.last_tick.map(|l| (now - l).as_secs_f64()).unwrap_or(0.0);
        self.last_tick = Some(now);

        let playing = matches!(&self.audio, Some(a) if !a.is_paused() && !a.is_empty())
            && self.now_playing.is_some();
        if !playing || dt <= 0.0 || dt > 2.0 {
            return; // ignore paused time and large gaps
        }

        self.play_progress += dt;
        self.lib.stats.total_secs += dt;
        *self.lib.stats.by_day.entry(library::today_index()).or_insert(0.0) += dt;

        if !self.play_counted {
            let info = self
                .now_playing
                .as_ref()
                .map(|t| (t.duration, library::path_key(&t.path)));
            if let Some((dur, key)) = info {
                let threshold = (dur * 0.5).min(240.0);
                if threshold > 0.0 && self.play_progress >= threshold {
                    *self.lib.stats.plays.entry(key.clone()).or_insert(0) += 1;
                    self.lib.stats.last_played.insert(key, library::now_unix());
                    self.play_counted = true;
                    self.save();
                }
            }
        }
    }

    fn is_current(&self, track: &Track) -> bool {
        self.now_playing
            .as_ref()
            .map_or(false, |t| t.path == track.path)
    }

    // --- UI: top bar --------------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        // Title-bar row (draws into the native title bar).
        let bar_height = 30.0;
        let full_w = ui.available_width();
        let (bar_rect, drag) =
            ui.allocate_exact_size(vec2(full_w, bar_height), Sense::click_and_drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let builder = egui::UiBuilder::new()
            .max_rect(bar_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center));
        ui.scope_builder(builder, |ui| {
            ui.add_space(78.0); // clear the macOS traffic lights
            // Crescendo hairpin wordmark, stretched to span the title bar —
            // leave room on the right for the stats chip + track count (and, off
            // macOS, the in-window Options menu that follows the mark).
            #[allow(unused_mut)]
            let mut reserved_left = 0.0f32;
            #[cfg(not(target_os = "macos"))]
            {
                reserved_left = 82.0;
            }
            let hp_w = (ui.available_width() - 234.0 - reserved_left).max(60.0);
            let (hp_rect, _) = ui.allocate_exact_size(vec2(hp_w, 20.0), Sense::hover());
            paint_hairpin(ui.painter(), hp_rect, theme::accent());
            // On macOS the Options menu lives in the native menu bar instead.
            #[cfg(not(target_os = "macos"))]
            {
                ui.add_space(6.0);
                self.options_menu(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(10.0);
                if self.pending_scans > 0 {
                    ui.spinner();
                    ui.label(RichText::new("Scanning…").color(theme::muted()).size(12.0));
                } else {
                    ui.label(
                        RichText::new(format!("{} tracks", self.lib.tracks.len()))
                            .color(theme::muted())
                            .size(12.0),
                    );
                }
                ui.add_space(10.0);
                // Compact listening-time chip → opens the stats popover.
                let total = self.lib.stats.total_secs;
                ui.menu_button(format!("♪ {}", fmt_dur_long(total)), |ui| {
                    self.stats_menu(ui);
                })
                .response
                .on_hover_text("Listening stats");
            });
        });

        // Search row — a rounded pill with a magnifier icon and a clear button.
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let frame = egui::Frame::NONE
                .fill(theme::field())
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::symmetric(10, 6));
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (icon_rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    paint_search_icon(ui.painter(), icon_rect, theme::muted());
                    ui.add_space(8.0);
                    let clear_w = if self.search.is_empty() { 0.0 } else { 26.0 };
                    let te_w = (ui.available_width() - clear_w - 10.0).max(40.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .frame(egui::Frame::NONE)
                            .hint_text("Search")
                            .desired_width(te_w),
                    );
                    if resp.changed() {
                        self.rebuild_filter();
                    }
                    if !self.search.is_empty() && close_button(ui).clicked() {
                        self.search.clear();
                        self.rebuild_filter();
                    }
                });
            });
        });

        // Tabs row (+ Sort menu in the Songs view).
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            for (tab, label) in [
                (Tab::Songs, "Songs"),
                (Tab::Albums, "Albums"),
                (Tab::Artists, "Artists"),
            ] {
                if ui.selectable_label(self.tab == tab, label).clicked() {
                    self.tab = tab;
                    self.nav.clear();
                }
            }
            if self.tab == Tab::Songs && self.nav.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.menu_button(format!("Sort: {}", self.sort.label()), |ui| {
                        for key in SortKey::ALL {
                            if ui.selectable_label(self.sort == key, key.label()).clicked() {
                                self.sort = key;
                                self.rebuild_filter();
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.selectable_label(!self.sort_desc, "Ascending").clicked() {
                            self.sort_desc = false;
                            self.rebuild_filter();
                            ui.close();
                        }
                        if ui.selectable_label(self.sort_desc, "Descending").clicked() {
                            self.sort_desc = true;
                            self.rebuild_filter();
                            ui.close();
                        }
                    });
                });
            }
        });
        ui.add_space(6.0);
    }

    #[cfg(not(target_os = "macos"))]
    fn options_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Options", |ui| {
            if ui.button("Library management…").clicked() {
                self.library_window_open = true;
                ui.close();
            }
            if ui.button("Theme…").clicked() {
                self.theme_window_open = true;
                ui.close();
            }
            if ui.button("Equalizer…").clicked() {
                self.eq_window_open = true;
                ui.close();
            }
            let can_rescan = !self.lib.folders.is_empty() && self.pending_scans == 0;
            if ui
                .add_enabled(can_rescan, egui::Button::new("Rescan library"))
                .clicked()
            {
                self.rescan_all();
                ui.close();
            }
            ui.separator();
            let mut show = self.lib.show_queue;
            if ui.checkbox(&mut show, "Show queue").changed() {
                self.lib.show_queue = show;
                self.save();
            }
            let clear_enabled = !self.lib.queue.is_empty();
            if ui
                .add_enabled(clear_enabled, egui::Button::new("Clear queue"))
                .clicked()
            {
                self.lib.queue.clear();
                self.save();
                ui.close();
            }
            ui.separator();
            let mut dog = self.lib.dog_mode;
            if ui.checkbox(&mut dog, "🐾 Dog Mode").changed() {
                self.toggle_dog_mode();
            }
        });
    }

    // --- UI: main content dispatch ------------------------------------------

    fn content(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if self.lib.tracks.is_empty() {
            self.empty_state(ui);
            return;
        }
        match self.nav.last().cloned() {
            Some(Open::Album(key)) => self.album_detail(ctx, ui, &key),
            Some(Open::Artist(name)) => self.artist_detail(ctx, ui, &name),
            None => match self.tab {
                Tab::Songs => self.songs_view(ctx, ui),
                Tab::Albums => self.albums_view(ctx, ui),
                Tab::Artists => self.artists_view(ui),
            },
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(80.0);
            ui.label(RichText::new("No music yet").size(18.0).color(theme::text()));
            ui.add_space(6.0);
            ui.label(
                RichText::new("Add a folder from the Options menu to build your library.")
                    .color(theme::muted())
                    .size(13.0),
            );
            ui.add_space(14.0);
            if ui.button("Add Folder…").clicked() {
                self.add_folder();
            }
        });
    }

    fn songs_view(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let action: Cell<Option<RowAction>> = Cell::new(None);
        let n = self.filtered.len();
        let row_h = responsive_row_h(ui.available_width());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_h, n, |ui, range| {
                for row in range {
                    let idx = self.filtered[row];
                    let key = album_key(&self.lib.tracks[idx]);
                    let path = self.lib.tracks[idx].path.clone();
                    let tex = self.cover(ctx, &key, &path);
                    let current = self.is_current(&self.lib.tracks[idx]);
                    let track = &self.lib.tracks[idx];
                    let resp = track_row(ui, track, current, tex.as_ref(), row_h);
                    handle_track_row(&resp, idx, track, &action);
                }
            });
        if let Some(a) = action.get() {
            self.apply_row_action(a);
        }
    }

    fn albums_view(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let q = self.search.trim().to_lowercase();
        let ids: Vec<usize> = self
            .albums
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                q.is_empty()
                    || a.album.to_lowercase().contains(&q)
                    || a.artist.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();

        let clicked: Cell<Option<usize>> = Cell::new(None);
        let op: Cell<Option<(usize, bool)>> = Cell::new(None);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.album_grid(ctx, ui, &ids, &clicked, Some(&op));
            });

        if let Some(ai) = clicked.get() {
            let key = self.albums[ai].key.clone();
            self.nav.push(Open::Album(key));
        }
        if let Some((ai, now)) = op.get() {
            if now {
                self.play_album(ai);
            } else {
                self.queue_album(ai);
            }
        }
    }

    /// Responsive album grid: tiles grow/shrink so the row fills the width, and
    /// a new column appears as the window widens.
    fn album_grid(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        ids: &[usize],
        clicked: &Cell<Option<usize>>,
        op: Option<&Cell<Option<(usize, bool)>>>,
    ) {
        let spacing = 12.0;
        let avail = ui.available_width();
        let cols = (((avail + spacing) / (TILE_W + spacing)).floor() as usize).max(1);
        let tile_w = ((avail - spacing * (cols as f32 - 1.0)) / cols as f32)
            .floor()
            .max(110.0);
        ui.add_space(6.0);
        let mut k = 0;
        while k < ids.len() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for _ in 0..cols {
                    if k >= ids.len() {
                        break;
                    }
                    let ai = ids[k];
                    k += 1;
                    let (key, album, artist, path) = {
                        let a = &self.albums[ai];
                        (a.key.clone(), a.album.clone(), a.artist.clone(), a.art_path.clone())
                    };
                    let tex = self.cover(ctx, &key, &path);
                    let resp = album_tile(ui, tex.as_ref(), &album, &artist, tile_w);
                    if resp.clicked() {
                        clicked.set(Some(ai));
                    }
                    if let Some(op) = op {
                        resp.context_menu(|ui| {
                            if ui.button("Play album").clicked() {
                                op.set(Some((ai, true)));
                                ui.close();
                            }
                            if ui.button("Add album to queue").clicked() {
                                op.set(Some((ai, false)));
                                ui.close();
                            }
                        });
                    }
                }
            });
            ui.add_space(spacing);
        }
    }

    fn artists_view(&mut self, ui: &mut egui::Ui) {
        let q = self.search.trim().to_lowercase();
        let ids: Vec<usize> = self
            .artists
            .iter()
            .enumerate()
            .filter(|(_, a)| q.is_empty() || a.name.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();

        let clicked: Cell<Option<usize>> = Cell::new(None);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ARTIST_ROW_HEIGHT, ids.len(), |ui, range| {
                for r in range {
                    let ai = ids[r];
                    let a = &self.artists[ai];
                    if artist_row(ui, &a.name, a.albums.len(), a.track_count).clicked() {
                        clicked.set(Some(ai));
                    }
                }
            });

        if let Some(ai) = clicked.get() {
            let name = self.artists[ai].name.clone();
            self.nav.push(Open::Artist(name));
        }
    }

    fn album_detail(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, key: &AlbumKey) {
        let Some(ai) = self.albums.iter().position(|a| &a.key == key) else {
            self.nav.pop();
            return;
        };
        let (album, artist, path, tracks) = {
            let a = &self.albums[ai];
            (a.album.clone(), a.artist.clone(), a.art_path.clone(), a.tracks.clone())
        };
        let tex = self.cover(ctx, key, &path);

        let mut go_back = false;
        let mut do_play = false;
        let mut do_queue = false;

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            if ui.button("‹ Back").clicked() {
                go_back = true;
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let (crect, _) = ui.allocate_exact_size(vec2(96.0, 96.0), Sense::hover());
            paint_cover(ui.painter(), crect, tex.as_ref());
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.add_space(10.0);
                ui.label(RichText::new(&album).heading().color(theme::text()));
                ui.label(RichText::new(&artist).size(13.0).color(theme::muted()));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("{} tracks", tracks.len()))
                        .size(12.0)
                        .color(theme::muted()),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("▶  Play").clicked() {
                        do_play = true;
                    }
                    if ui.button("+  Queue").clicked() {
                        do_queue = true;
                    }
                });
            });
        });
        ui.add_space(10.0);
        ui.separator();

        let action: Cell<Option<RowAction>> = Cell::new(None);
        let row_h = responsive_row_h(ui.available_width());
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for &idx in &tracks {
                    let current = self.is_current(&self.lib.tracks[idx]);
                    let track = &self.lib.tracks[idx];
                    let resp = track_row(ui, track, current, tex.as_ref(), row_h);
                    handle_track_row(&resp, idx, track, &action);
                }
            });

        if go_back {
            self.nav.pop();
        }
        if do_play {
            self.play_album(ai);
        }
        if do_queue {
            self.queue_album(ai);
        }
        if let Some(a) = action.get() {
            self.apply_row_action(a);
        }
    }

    fn artist_detail(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, name: &str) {
        let Some(ari) = self.artists.iter().position(|a| a.name == name) else {
            self.nav.pop();
            return;
        };
        let album_keys = self.artists[ari].albums.clone();
        let ids: Vec<usize> = album_keys
            .iter()
            .filter_map(|k| self.albums.iter().position(|a| &a.key == k))
            .collect();

        let mut go_back = false;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            if ui.button("‹ Back").clicked() {
                go_back = true;
            }
            ui.add_space(8.0);
            ui.label(RichText::new(name).heading().color(theme::text()));
        });
        ui.add_space(6.0);
        ui.separator();

        let clicked: Cell<Option<usize>> = Cell::new(None);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.album_grid(ctx, ui, &ids, &clicked, None);
            });

        if go_back {
            self.nav.pop();
        }
        if let Some(ai) = clicked.get() {
            let key = self.albums[ai].key.clone();
            self.nav.push(Open::Album(key));
        }
    }

    // --- UI: Now Playing full view ------------------------------------------

    // --- karaoke / AI stem separation ---------------------------------------

    /// Toggle karaoke. Turning it on kicks off (or reuses) separation of the
    /// current track; turning it off restores the original file.
    fn toggle_karaoke(&mut self) {
        self.karaoke_on = !self.karaoke_on;
        if !self.karaoke_on {
            self.karaoke_status = None;
            self.restore_original();
        }
    }

    /// Lazily spawn the background separation worker (downloads the model on
    /// first use, then loads it and serves separation jobs off the UI thread).
    fn ensure_worker(&mut self) {
        if self.sep_job_tx.is_some() {
            return;
        }
        let (job_tx, job_rx) = mpsc::channel::<PathBuf>();
        let (msg_tx, msg_rx) = mpsc::channel::<SepMsg>();
        std::thread::spawn(move || {
            let model = match crate::separate::ensure_model(|d, t| {
                let pct = if t > 0 { d * 100 / t } else { 0 };
                let _ = msg_tx.send(SepMsg::Status(format!("Downloading model… {pct}%")));
            }) {
                Ok(p) => p,
                Err(e) => {
                    let _ = msg_tx.send(SepMsg::Failed(e.to_string()));
                    return;
                }
            };
            let mut sep = match crate::separate::Separator::load(&model) {
                Ok(s) => s,
                Err(e) => {
                    let _ = msg_tx.send(SepMsg::Failed(e.to_string()));
                    return;
                }
            };
            for path in job_rx {
                // Reuse a disk-cached separation if we have one.
                if let Some((inst, voc)) = crate::separate::load_stems(&path) {
                    let _ = msg_tx.send(SepMsg::Ready {
                        path,
                        inst: Arc::new(inst),
                        voc: Arc::new(voc),
                    });
                    continue;
                }
                let (samples, ch, rate) = match crate::audio::decode_pcm(&path) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = msg_tx.send(SepMsg::Failed(e.to_string()));
                        continue;
                    }
                };
                let stereo = crate::separate::to_model_stereo(&samples, ch, rate);
                let inst = match sep.separate(&stereo, |p| {
                    let _ = msg_tx
                        .send(SepMsg::Status(format!("Separating vocals… {}%", (p * 100.0) as u32)));
                }) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = msg_tx.send(SepMsg::Failed(e.to_string()));
                        continue;
                    }
                };
                let voc: Vec<f32> = stereo.iter().zip(&inst).map(|(o, i)| o - i).collect();
                crate::separate::save_stems(&path, &inst, &voc);
                let _ = msg_tx.send(SepMsg::Ready {
                    path,
                    inst: Arc::new(inst),
                    voc: Arc::new(voc),
                });
            }
        });
        self.sep_job_tx = Some(job_tx);
        self.sep_msg_rx = Some(msg_rx);
    }

    /// Ask the worker to separate `path` (unless it's cached or already running).
    fn request_separation(&mut self, path: PathBuf) {
        if self.stems.contains_key(&path) || self.sep_inflight.as_ref() == Some(&path) {
            return;
        }
        self.ensure_worker();
        if let Some(tx) = &self.sep_job_tx {
            if tx.send(path.clone()).is_ok() {
                self.sep_inflight = Some(path);
                self.karaoke_status = Some("Separating vocals…".to_string());
            }
        }
    }

    /// Drain worker messages: update status, install finished stems.
    fn poll_separation(&mut self) {
        let Some(rx) = &self.sep_msg_rx else { return };
        let msgs: Vec<SepMsg> = rx.try_iter().collect();
        for msg in msgs {
            match msg {
                SepMsg::Status(s) => {
                    if self.sep_inflight.is_some() {
                        self.karaoke_status = Some(s);
                    }
                }
                SepMsg::Ready { path, inst, voc } => {
                    if self.stems.len() > 5 {
                        // Keep memory bounded; the current track re-caches on demand.
                        self.stems.clear();
                    }
                    self.stems.insert(path.clone(), (inst, voc));
                    if self.sep_inflight.as_ref() == Some(&path) {
                        self.sep_inflight = None;
                        self.karaoke_status = None;
                    }
                }
                SepMsg::Failed(e) => {
                    self.audio_err = Some(format!("vocal separation: {e}"));
                    self.karaoke_status = None;
                    self.sep_inflight = None;
                    self.karaoke_on = false;
                    self.restore_original();
                }
            }
        }
    }

    /// Reconcile playback with the karaoke state each frame: while on, swap the
    /// engine to the selected stems of the current track (separating first if
    /// needed); the original keeps playing until the stems are ready.
    fn reconcile_karaoke(&mut self) {
        if !self.karaoke_on {
            return;
        }
        let Some(path) = self.now_playing.as_ref().map(|t| t.path.clone()) else {
            return;
        };
        let desired = (path.clone(), self.karaoke_music, self.karaoke_vocals);
        if self.karaoke_loaded.as_ref() == Some(&desired) {
            return;
        }
        if let Some((inst, voc)) = self.stems.get(&path).cloned() {
            self.load_stem_mix(&inst, &voc);
            self.karaoke_loaded = Some(desired);
            self.karaoke_status = None;
        } else {
            self.request_separation(path);
        }
    }

    /// Build the interleaved buffer for the current Music/Vocals selection and
    /// swap the engine to it at the current position.
    fn load_stem_mix(&mut self, inst: &Arc<Vec<f32>>, voc: &Arc<Vec<f32>>) {
        let pos = self.audio.as_ref().map(|a| a.position()).unwrap_or(0.0);
        let mix: Arc<Vec<f32>> = match (self.karaoke_music, self.karaoke_vocals) {
            (true, false) => inst.clone(),
            (false, true) => voc.clone(),
            (true, true) => Arc::new(
                inst.iter().zip(voc.iter()).map(|(a, b)| a + b).collect(),
            ),
            (false, false) => Arc::new(vec![0.0; inst.len()]),
        };
        if let Some(audio) = &mut self.audio {
            audio.play_pcm(mix, 2, crate::separate::MODEL_SR as f64, pos);
        }
    }

    /// Restore the original (unseparated) file into the engine at the current
    /// position — used when karaoke is turned off.
    fn restore_original(&mut self) {
        if self.karaoke_loaded.is_none() {
            return;
        }
        self.karaoke_loaded = None;
        let Some(path) = self.now_playing.as_ref().map(|t| t.path.clone()) else {
            return;
        };
        let pos = self.audio.as_ref().map(|a| a.position()).unwrap_or(0.0);
        if let Ok((samples, ch, rate)) = crate::audio::decode_pcm(&path) {
            if let Some(audio) = &mut self.audio {
                audio.play_pcm(samples, ch, rate, pos);
            }
        }
    }

    // --- Dog Mode -----------------------------------------------------------

    /// Toggle Dog Mode: dichromatic dog-vision theme, canine-safe audio, and (via
    /// the theme scale) paw-sized controls. Also defaults to a motion-forward
    /// visualizer, which reads better to a dog's motion-tuned eyes.
    fn toggle_dog_mode(&mut self) {
        self.lib.dog_mode = !self.lib.dog_mode;
        if let Some(a) = &self.audio {
            a.set_dog_safe(self.lib.dog_mode);
        }
        if self.lib.dog_mode {
            self.viz_kind = crate::viz::VizKind::Particles;
        } else {
            self.home_alone = false;
        }
        self.save();
    }

    /// Howl-along: play the isolated vocal stem so the dog can sing to it — just
    /// karaoke with Music off and Vocals on.
    fn howl_along(&mut self) {
        self.karaoke_music = false;
        self.karaoke_vocals = true;
        self.karaoke_on = true; // reconcile_karaoke separates + swaps in the acapella
    }

    /// Home Alone: keep gentle music going for a dog left by itself — loop the
    /// whole library on shuffle and make sure something is playing.
    fn toggle_home_alone(&mut self) {
        self.home_alone = !self.home_alone;
        if self.home_alone {
            self.repeat = Repeat::All;
            self.shuffle = true;
            let idle = matches!(&self.audio, Some(a) if a.is_paused()) || self.now_playing.is_none();
            if idle {
                self.toggle_pause();
            }
        }
    }

    /// Fetch: bound to a random track right now. "Go get a song!"
    fn fetch(&mut self) {
        if let Some(idx) = self.random_filtered() {
            self.play_track(self.lib.tracks[idx].clone(), true, 0.0);
        }
    }

    /// Zoomies: high-energy play — shuffle on, the busiest visualizer, and a
    /// fresh random track to burn off the excitement.
    fn start_zoomies(&mut self) {
        self.shuffle = true;
        self.viz_kind = crate::viz::VizKind::Particles;
        self.fetch();
    }

    /// Start (or cancel with 0) a nap timer: after `mins` the volume fades out
    /// over the final minute and playback pauses.
    fn set_nap(&mut self, mins: u64) {
        if mins == 0 {
            self.nap_deadline = None;
            self.nap_len = Duration::ZERO;
            if let Some(a) = &self.audio {
                a.set_fade(1.0);
            }
        } else {
            self.nap_len = Duration::from_secs(mins * 60);
            self.nap_deadline = Some(Instant::now() + self.nap_len);
        }
    }

    /// Each frame: run the nap-timer fade and pause at the end.
    fn update_nap(&mut self) {
        let Some(deadline) = self.nap_deadline else { return };
        let now = Instant::now();
        let fade = if now >= deadline {
            0.0
        } else {
            let remaining = (deadline - now).as_secs_f32();
            (remaining / 60.0).min(1.0) // fade over the last minute
        };
        if let Some(a) = &self.audio {
            a.set_fade(fade);
        }
        if now >= deadline {
            // Time's up: pause and reset the fade so the next play is at full level.
            if let Some(a) = &self.audio {
                if !a.is_paused() {
                    a.toggle_pause();
                }
                a.set_fade(1.0);
            }
            self.nap_deadline = None;
        }
    }

    /// Remaining nap time in whole minutes, if a nap is running.
    fn nap_remaining_min(&self) -> Option<u64> {
        self.nap_deadline.map(|d| {
            let s = d.saturating_duration_since(Instant::now()).as_secs();
            s.div_ceil(60)
        })
    }

    /// Toggle experimental bark control (mic → play/pause). Opens the mic lazily.
    fn toggle_bark(&mut self) {
        self.bark_on = !self.bark_on;
        if self.bark_on {
            if self.bark.is_none() {
                match crate::bark::BarkListener::new() {
                    Ok(b) => {
                        self.last_bark_count = b.count();
                        self.bark = Some(b);
                    }
                    Err(e) => {
                        self.audio_err = Some(format!("bark control: {e}"));
                        self.bark_on = false;
                    }
                }
            }
            if let Some(b) = &self.bark {
                b.set_enabled(true);
            }
        } else if let Some(b) = &self.bark {
            b.set_enabled(false);
        }
    }

    /// Each frame: one bark toggles play/pause; two quick barks (< 600 ms apart)
    /// skip to the next track.
    fn poll_bark(&mut self) {
        if !self.bark_on {
            return;
        }
        let Some(b) = &self.bark else { return };
        let count = b.count();
        let now = Instant::now();
        let window = Duration::from_millis(600);
        if count != self.last_bark_count {
            self.last_bark_count = count;
            match self.bark_pending.take() {
                // A second bark within the window → next track.
                Some(prev) if now.duration_since(prev) < window => {
                    self.next_track(self.xfade());
                }
                // First bark → wait to see if a second one follows.
                _ => self.bark_pending = Some(now),
            }
        } else if let Some(prev) = self.bark_pending {
            if now.duration_since(prev) >= window {
                self.bark_pending = None;
                self.toggle_pause(); // lone bark → play/pause
            }
        }
    }

    fn lyrics_for(&mut self, path: &Path) -> library::Lyrics {
        if let Some(l) = self.lyrics_cache.get(path) {
            return l.clone();
        }
        let l = library::load_lyrics(path);
        self.lyrics_cache.insert(path.to_path_buf(), l.clone());
        l
    }

    /// Minimal draggable strip so the traffic lights have room and the window
    /// can be moved; the Back/Lyrics/etc. controls live in the view itself now.
    fn now_playing_top(&mut self, ui: &mut egui::Ui) {
        let full_w = ui.available_width();
        let (_rect, drag) =
            ui.allocate_exact_size(vec2(full_w, 30.0), Sense::click_and_drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }

    /// The Lyrics / Karaoke / Visual / Crossfade controls shared by the Now
    /// Playing control row — rendered right-aligned normally, or inline in the
    /// wrapping Dog-Mode toolbar.
    fn np_shared_controls(&mut self, ui: &mut egui::Ui) {
        if ui.selectable_label(self.show_lyrics, "Lyrics").clicked() {
            self.show_lyrics = !self.show_lyrics;
        }
        ui.add_space(4.0);
        // Karaoke: AI stem separation. When on, Music / Vocals choose which
        // separated stems to play; a spinner shows while a track is separating.
        if self.karaoke_on {
            if let Some(status) = self.karaoke_status.clone() {
                ui.spinner();
                ui.label(RichText::new(status).size(11.0).color(theme::muted()));
            }
            ui.checkbox(&mut self.karaoke_vocals, "Vocals");
            ui.checkbox(&mut self.karaoke_music, "Music");
        }
        if ui
            .selectable_label(self.karaoke_on, "Karaoke")
            .on_hover_text("AI vocal removal — separate the instrumental")
            .clicked()
        {
            self.toggle_karaoke();
        }
        ui.add_space(4.0);
        ui.menu_button(format!("Visual: {}", self.viz_kind.label()), |ui| {
            for k in crate::viz::VizKind::ALL {
                if ui.selectable_label(self.viz_kind == k, k.label()).clicked() {
                    self.viz_kind = k;
                    ui.close();
                }
            }
        });
        ui.add_space(4.0);
        // Club crossfade: fade + bass-swap between tracks on auto-advance and
        // Next. 0 = hard cut.
        let xf_label = if self.lib.crossfade_secs <= 0.0 {
            "Crossfade: off".to_string()
        } else {
            format!("Crossfade: {:.0}s", self.lib.crossfade_secs)
        };
        ui.menu_button(xf_label, |ui| {
            for secs in [0.0f32, 3.0, 6.0, 10.0] {
                let label = if secs <= 0.0 {
                    "Off".to_string()
                } else {
                    format!("{secs:.0} seconds")
                };
                if ui
                    .selectable_label((self.lib.crossfade_secs - secs).abs() < 0.01, label)
                    .clicked()
                {
                    self.lib.crossfade_secs = secs;
                    self.save();
                    ui.close();
                }
            }
        });
    }

    /// The Dog-Mode-only helpers for the wrapping toolbar.
    fn np_dog_controls(&mut self, ui: &mut egui::Ui) {
        if ui
            .selectable_label(
                self.karaoke_on && self.karaoke_vocals && !self.karaoke_music,
                "🐺 Howl-along",
            )
            .on_hover_text("Play just the vocals to sing to (as a howling pack)")
            .clicked()
        {
            self.howl_along();
        }
        if ui.button("🦴 Fetch").on_hover_text("Fetch a random song!").clicked() {
            self.fetch();
        }
        if ui
            .button("⚡ Zoomies")
            .on_hover_text("High-energy: shuffle + a fresh random track")
            .clicked()
        {
            self.start_zoomies();
        }
        if ui
            .selectable_label(self.home_alone, "🏠 Home Alone")
            .on_hover_text("Loop gentle music on shuffle while you're out")
            .clicked()
        {
            self.toggle_home_alone();
        }
        if ui
            .selectable_label(self.calm_meter, "🧘 Calm")
            .on_hover_text("Soothe the visuals during loud passages (visuals only)")
            .clicked()
        {
            self.calm_meter = !self.calm_meter;
        }
        // Nap timer: fade out and pause after a while.
        let nap_label = match self.nap_remaining_min() {
            Some(m) => format!("😴 Nap: {m}m"),
            None => "😴 Nap".to_string(),
        };
        ui.menu_button(nap_label, |ui| {
            if ui.selectable_label(self.nap_deadline.is_none(), "Off").clicked() {
                self.set_nap(0);
                ui.close();
            }
            for mins in [15u64, 30, 60] {
                if ui.selectable_label(false, format!("{mins} minutes")).clicked() {
                    self.set_nap(mins);
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text("Fade out and pause after a while");
        if ui
            .selectable_label(self.bark_on, "🔊 Bark")
            .on_hover_text("Experimental: 1 bark = play/pause, 2 = next (best on headphones)")
            .clicked()
        {
            self.toggle_bark();
        }
    }

    fn now_playing_full(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(track) = self.now_playing.clone() else {
            self.now_playing_view = false;
            return;
        };

        // Control row. In Dog Mode it's a wrapping toolbar of paw-sized buttons
        // that flow onto the next line instead of colliding; otherwise the usual
        // Back on the left with the controls right-aligned.
        if self.lib.dog_mode {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().button_padding = vec2(18.0, 12.0);
                ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                ui.spacing_mut().interact_size.y = 42.0;
                ui.spacing_mut().icon_width = 24.0;
                if ui.button("‹ Back").clicked() {
                    self.now_playing_view = false;
                }
                self.np_dog_controls(ui);
                self.np_shared_controls(ui);
            });
        } else {
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                if ui.button("‹ Back").clicked() {
                    self.now_playing_view = false;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    self.np_shared_controls(ui);
                });
            });
        }
        ui.add_space(6.0);
        ui.separator();

        let key = album_key(&track);
        let tex = self.cover(ctx, &key, &track.path);
        let lyrics = self.lyrics_for(&track.path);
        let pos = self.audio.as_ref().map(|a| a.position()).unwrap_or(0.0);
        let mut analysis = self.audio.as_ref().map(|a| a.analysis()).unwrap_or_default();
        if self.calm_meter {
            // Calm-o-meter: damp loud/busy passages so the visuals stay soothing
            // (visuals only — never touches the volume).
            analysis.level *= 0.35;
            analysis.bass *= 0.4;
            analysis.beat_strength *= 0.25;
            for s in &mut analysis.spectrum {
                *s *= 0.5;
            }
        }
        let dt = ctx.input(|i| i.stable_dt);
        let want_lyrics = self.show_lyrics && !matches!(lyrics, library::Lyrics::None);

        if want_lyrics {
            ui.columns(2, |cols| {
                self.np_visual(&mut cols[0], tex.as_ref(), &track, &analysis, dt, pos);
                np_lyrics(&mut cols[1], &lyrics, pos);
            });
        } else {
            self.np_visual(ui, tex.as_ref(), &track, &analysis, dt, pos);
        }
    }

    /// Render either the album art or the selected visualizer in the art area,
    /// with the track title/artist beneath. The vinyl can be scratched by drag.
    fn np_visual(
        &mut self,
        ui: &mut egui::Ui,
        tex: Option<&TextureHandle>,
        track: &Track,
        analysis: &crate::audio::Analysis,
        dt: f32,
        pos: f64,
    ) {
        if self.viz_kind == crate::viz::VizKind::AlbumArt {
            np_art(ui, tex, track);
            return;
        }
        let kind = self.viz_kind;
        ui.vertical_centered(|ui| {
            let avail = ui.available_size();
            let size = avail.x.min((avail.y - 96.0).max(120.0)).clamp(160.0, 560.0);
            ui.add_space(18.0);
            // The spinning vinyl is draggable: dragging it scratches the audio.
            let sense = if kind == crate::viz::VizKind::Vinyl {
                Sense::click_and_drag()
            } else {
                Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(vec2(size, size), sense);
            if kind == crate::viz::VizKind::Vinyl {
                self.handle_scratch(ui, &resp, rect, dt);
            }
            ui.painter()
                .rect_filled(rect, CornerRadius::same(10), theme::cover());
            let clip = ui.painter().with_clip_rect(rect);
            self.visualizer.render(&clip, rect, analysis, kind, dt, pos, tex);
            ui.add_space(16.0);
            ui.label(RichText::new(&track.title).heading().color(theme::text()));
            ui.label(
                RichText::new(format!("{} — {}", track.artist, track.album))
                    .size(14.0)
                    .color(theme::muted()),
            );
        });
    }

    /// Translate a drag on the vinyl into a scratch: the pointer's angular
    /// velocity around the record's center becomes the playback rate (one
    /// 33⅓ revolution ≈ 1.8 s of audio), so dragging backward reverses it and
    /// holding it still freezes the sound.
    fn handle_scratch(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: Rect, dt: f32) {
        let center = rect.center();
        let angle_of = |p: Pos2| (p.y - center.y).atan2(p.x - center.x);

        if resp.drag_started() {
            if let Some(audio) = &self.audio {
                audio.scratch_begin();
            }
            self.scratching = true;
            self.scratch_prev_angle =
                ui.input(|i| i.pointer.hover_pos()).map(angle_of);
        }

        if self.scratching && resp.dragged() {
            resp.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
                let a = angle_of(p);
                if let Some(prev) = self.scratch_prev_angle {
                    // Shortest signed angular delta this frame.
                    let mut d = a - prev;
                    while d > std::f32::consts::PI {
                        d -= std::f32::consts::TAU;
                    }
                    while d < -std::f32::consts::PI {
                        d += std::f32::consts::TAU;
                    }
                    let dt = dt.max(1.0 / 240.0);
                    // rate = (dθ/dt) / (TAU / 1.8): natural spin speed = 1.0×.
                    let rate = d * 1.8 / (std::f32::consts::TAU * dt);
                    if let Some(audio) = &self.audio {
                        audio.set_scratch_rate(rate);
                    }
                }
                self.scratch_prev_angle = Some(a);
            }
        }

        if self.scratching && !resp.dragged() {
            if let Some(audio) = &self.audio {
                audio.scratch_end();
            }
            self.scratching = false;
            self.scratch_prev_angle = None;
        }
    }

    // --- Stats --------------------------------------------------------------

    fn album_play_extremes(&self) -> (Option<(String, u32)>, Option<(String, u32)>) {
        let mut by_album: HashMap<AlbumKey, u32> = HashMap::new();
        for t in &self.lib.tracks {
            let c = self
                .lib
                .stats
                .plays
                .get(&library::path_key(&t.path))
                .copied()
                .unwrap_or(0);
            if c > 0 {
                *by_album.entry(album_key(t)).or_insert(0) += c;
            }
        }
        let most = by_album
            .iter()
            .max_by_key(|(_, n)| **n)
            .map(|(k, &n)| (k.1.clone(), n));
        let least = by_album
            .iter()
            .min_by_key(|(_, n)| **n)
            .map(|(k, &n)| (k.1.clone(), n));
        (most, least)
    }

    fn top_tracks(&self, n: usize) -> Vec<(String, u32)> {
        let mut v: Vec<(String, u32)> = self
            .lib
            .tracks
            .iter()
            .filter_map(|t| {
                let c = self
                    .lib
                    .stats
                    .plays
                    .get(&library::path_key(&t.path))
                    .copied()
                    .unwrap_or(0);
                (c > 0).then(|| (t.title.clone(), c))
            })
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.truncate(n);
        v
    }

    fn top_artists(&self, n: usize) -> Vec<(String, u32)> {
        let mut by_artist: HashMap<String, u32> = HashMap::new();
        for t in &self.lib.tracks {
            let c = self
                .lib
                .stats
                .plays
                .get(&library::path_key(&t.path))
                .copied()
                .unwrap_or(0);
            if c > 0 {
                *by_artist.entry(t.artist.clone()).or_insert(0) += c;
            }
        }
        let mut v: Vec<(String, u32)> = by_artist.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        v.truncate(n);
        v
    }

    fn listening_streak(&self) -> i64 {
        let mut streak = 0;
        let mut d = library::today_index();
        while self.lib.stats.by_day.get(&d).copied().unwrap_or(0.0) > 0.0 {
            streak += 1;
            d -= 1;
        }
        streak
    }

    fn last_days(&self, n: i64) -> Vec<(String, f64)> {
        let today = library::today_index();
        (0..n)
            .map(|i| {
                let label = match i {
                    0 => "Today".to_string(),
                    1 => "Yesterday".to_string(),
                    _ => format!("{i} days ago"),
                };
                let secs = self.lib.stats.by_day.get(&(today - i)).copied().unwrap_or(0.0);
                (label, secs)
            })
            .collect()
    }

    fn stats_menu(&self, ui: &mut egui::Ui) {
        ui.set_min_width(320.0);
        ui.label(RichText::new("Listening stats").heading().color(theme::text()));
        ui.add_space(4.0);

        let total_plays: u32 = self.lib.stats.plays.values().sum();
        let unique = self.lib.stats.plays.values().filter(|&&c| c > 0).count();
        ui.label(format!("Total time: {}", fmt_dur_long(self.lib.stats.total_secs)));
        ui.label(format!("Total plays: {total_plays}   ·   Unique tracks: {unique}"));

        ui.separator();
        ui.label(RichText::new("Albums").strong().color(theme::text()));
        let (most, least) = self.album_play_extremes();
        match most {
            Some((name, n)) => ui.label(format!("Most: {name} ({n} plays)")),
            None => ui.label(RichText::new("Most: —").color(theme::muted())),
        };
        match least {
            Some((name, n)) => ui.label(format!("Least: {name} ({n} plays)")),
            None => ui.label(RichText::new("Least: —").color(theme::muted())),
        };

        ui.separator();
        ui.label(RichText::new("Top tracks").strong().color(theme::text()));
        let tt = self.top_tracks(5);
        if tt.is_empty() {
            ui.label(RichText::new("Nothing played yet.").color(theme::muted()));
        }
        for (title, n) in tt {
            ui.label(format!("{title}  —  {n}"));
        }

        ui.separator();
        ui.label(RichText::new("Top artists").strong().color(theme::text()));
        for (name, n) in self.top_artists(5) {
            ui.label(format!("{name}  —  {n}"));
        }

        ui.separator();
        ui.label(
            RichText::new(format!("Streak: {} day(s)", self.listening_streak()))
                .strong()
                .color(theme::text()),
        );
        for (label, secs) in self.last_days(7) {
            ui.label(
                RichText::new(format!("{label}: {}", fmt_dur_long(secs)))
                    .size(12.0)
                    .color(theme::muted()),
            );
        }
    }

    // --- Equalizer window ---------------------------------------------------

    fn show_eq_window(&mut self, ctx: &egui::Context) {
        let mut keep_open = true;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("eq-window"),
            egui::ViewportBuilder::default()
                .with_title("Equalizer")
                .with_inner_size([440.0, 320.0]),
            |vctx, _class| {
                egui::CentralPanel::default().show(vctx, |ui| {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Equalizer").heading().color(theme::text()));
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let mut on = self.lib.eq.enabled;
                                if ui.checkbox(&mut on, "On").changed() {
                                    self.lib.eq.enabled = on;
                                }
                            },
                        );
                    });
                    ui.label(
                        RichText::new("3-band DJ EQ (Low / Mid / High) with kills")
                            .size(12.0)
                            .color(theme::muted()),
                    );
                    ui.add_space(12.0);

                    eq_band(ui, "Low", &mut self.lib.eq.low, &mut self.lib.eq.kill_low);
                    ui.add_space(6.0);
                    eq_band(ui, "Mid", &mut self.lib.eq.mid, &mut self.lib.eq.kill_mid);
                    ui.add_space(6.0);
                    eq_band(ui, "High", &mut self.lib.eq.high, &mut self.lib.eq.kill_high);

                    ui.add_space(14.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Flat").clicked() {
                            self.lib.eq.low = 0.0;
                            self.lib.eq.mid = 0.0;
                            self.lib.eq.high = 0.0;
                            self.lib.eq.kill_low = false;
                            self.lib.eq.kill_mid = false;
                            self.lib.eq.kill_high = false;
                        }
                        if ui.button("Bass boost").clicked() {
                            self.lib.eq.low = 6.0;
                            self.lib.eq.mid = 0.0;
                            self.lib.eq.high = 1.0;
                        }
                        if ui.button("Vocal").clicked() {
                            self.lib.eq.low = -2.0;
                            self.lib.eq.mid = 4.0;
                            self.lib.eq.high = 1.0;
                        }
                    });
                });
                if vctx.input(|i| i.viewport().close_requested()) {
                    keep_open = false;
                }
            },
        );
        if !keep_open {
            self.eq_window_open = false;
            self.save();
        }
    }

    // --- Library management window ------------------------------------------

    fn show_library_window(&mut self, ctx: &egui::Context) {
        let mut keep_open = true;
        let mut add = false;
        let mut rescan = false;
        let mut remove: Option<PathBuf> = None;

        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("library-window"),
            egui::ViewportBuilder::default()
                .with_title("Library management")
                .with_inner_size([480.0, 400.0]),
            |vctx, _class| {
                egui::CentralPanel::default().show(vctx, |ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Library folders").heading().color(theme::text()));
                    ui.label(
                        RichText::new("Folders scanned into your library.")
                            .color(theme::muted())
                            .size(12.0),
                    );
                    ui.add_space(10.0);

                    if self.lib.folders.is_empty() {
                        ui.label(RichText::new("No folders yet — add one below.").color(theme::muted()));
                    }
                    for folder in self.lib.folders.clone() {
                        ui.horizontal(|ui| {
                            ui.label(elide(&folder.display().to_string(), 48));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Remove").clicked() {
                                        remove = Some(folder.clone());
                                    }
                                },
                            );
                        });
                    }

                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Add folder…").clicked() {
                            add = true;
                        }
                        let can = !self.lib.folders.is_empty() && self.pending_scans == 0;
                        if ui
                            .add_enabled(can, egui::Button::new("Rescan all"))
                            .clicked()
                        {
                            rescan = true;
                        }
                        if self.pending_scans > 0 {
                            ui.spinner();
                        }
                    });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("{} tracks indexed", self.lib.tracks.len()))
                            .color(theme::muted())
                            .size(12.0),
                    );
                });

                if vctx.input(|i| i.viewport().close_requested()) {
                    keep_open = false;
                }
            },
        );

        if add {
            self.add_folder();
        }
        if let Some(folder) = remove {
            self.lib.remove_folder(&folder);
            self.rebuild_filter();
            self.rebuild_groups();
            self.save();
        }
        if rescan {
            self.rescan_all();
        }
        if !keep_open {
            self.library_window_open = false;
        }
    }

    // --- Theme editor window ------------------------------------------------

    fn show_theme_window(&mut self, ctx: &egui::Context) {
        let mut keep_open = true;
        let mut changed = false;
        let mut reset = false;

        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("theme-window"),
            egui::ViewportBuilder::default()
                .with_title("Theme")
                .with_inner_size([540.0, 600.0]),
            |vctx, _class| {
                egui::CentralPanel::default().show(vctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.add_space(6.0);
                        ui.label(RichText::new("Theme").heading().color(theme::text()));
                        ui.add_space(8.0);

                        ui.horizontal(|ui| {
                            ui.label("Appearance:");
                            for (m, label) in [
                                (library::ThemeMode::Auto, "Auto"),
                                (library::ThemeMode::Light, "Light"),
                                (library::ThemeMode::Dark, "Dark"),
                            ] {
                                if ui
                                    .selectable_label(self.lib.theme.mode == m, label)
                                    .clicked()
                                {
                                    self.lib.theme.mode = m;
                                    changed = true;
                                }
                            }
                            ui.label(
                                RichText::new("(Auto follows macOS)")
                                    .size(11.0)
                                    .color(theme::muted()),
                            );
                        });

                        ui.add_space(10.0);
                        ui.label(RichText::new("Light mode").strong().color(theme::text()));
                        ui.add_space(4.0);
                        changed |= palette_editor(ui, &mut self.lib.theme.light);

                        ui.add_space(14.0);
                        ui.separator();
                        ui.add_space(10.0);
                        ui.label(RichText::new("Dark mode").strong().color(theme::text()));
                        ui.add_space(4.0);
                        changed |= palette_editor(ui, &mut self.lib.theme.dark);

                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(8.0);
                        if ui.button("Reset to defaults").clicked() {
                            reset = true;
                        }
                    });
                });

                if vctx.input(|i| i.viewport().close_requested()) {
                    keep_open = false;
                }
            },
        );

        if reset {
            self.lib.theme = library::ThemeConfig::default();
            changed = true;
        }
        if changed {
            self.theme_dirty = true;
        }
        if !keep_open {
            self.theme_window_open = false;
        }
    }

    // --- UI: queue sidebar --------------------------------------------------

    fn queue_sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new("Up Next").strong().size(15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{}", self.lib.queue.len()))
                        .color(theme::muted())
                        .size(12.0),
                );
            });
        });
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(6.0);

        let op: Cell<Option<QueueOp>> = Cell::new(None);
        let drag_active = egui::DragAndDrop::has_payload_of_type::<LibDrag>(ui.ctx());
        let avail = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(avail, Sense::hover());
        let hovering = drag_active && resp.contains_pointer();
        let fill = if hovering { theme::component() } else { theme::surface() };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        if hovering {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(2.0, theme::accent()),
                egui::StrokeKind::Inside,
            );
        }

        let builder = egui::UiBuilder::new()
            .max_rect(rect.shrink(8.0))
            .layout(egui::Layout::top_down(egui::Align::Min));
        ui.scope_builder(builder, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if self.lib.queue.is_empty() {
                        ui.add_space(16.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new("Drag songs here").color(theme::muted()).size(12.0));
                            ui.label(
                                RichText::new("or right-click → Add to Queue")
                                    .color(theme::muted())
                                    .size(11.0),
                            );
                        });
                    }
                    for i in 0..self.lib.queue.len() {
                        self.queue_item(ui, i, &op);
                    }

                    // Auto-scroll while dragging a queue item near the top/bottom edge.
                    if egui::DragAndDrop::has_payload_of_type::<QueueDrag>(ui.ctx()) {
                        if let Some(p) = ui.input(|inp| inp.pointer.hover_pos()) {
                            let clip = ui.clip_rect();
                            let margin = 46.0;
                            let speed = 14.0;
                            if p.y < clip.top() + margin {
                                ui.scroll_with_delta(vec2(0.0, speed));
                                ui.ctx().request_repaint();
                            } else if p.y > clip.bottom() - margin {
                                ui.scroll_with_delta(vec2(0.0, -speed));
                                ui.ctx().request_repaint();
                            }
                        }
                    }
                });
        });

        if let Some(payload) = resp.dnd_release_payload::<LibDrag>() {
            self.lib.queue.push(payload.0.clone());
            self.save();
        }
        if let Some(op) = op.get() {
            self.apply_queue_op(op);
        }
    }

    fn queue_item(&self, ui: &mut egui::Ui, i: usize, op: &Cell<Option<QueueOp>>) {
        let track = &self.lib.queue[i];
        let id = Id::new(("queue-item", i));
        ui.horizontal(|ui| {
            let inner = ui
                .dnd_drag_source(id, QueueDrag(i), |ui| {
                    ui.horizontal(|ui| {
                        // Obvious drag handle (grip dots).
                        let (grip, gresp) =
                            ui.allocate_exact_size(vec2(22.0, 38.0), Sense::hover());
                        paint_grip(ui.painter(), grip, gresp.hovered());
                        ui.add_space(2.0);
                        ui.vertical(|ui| {
                            ui.add_space(2.0);
                            ui.label(RichText::new(&track.title).size(13.0).color(theme::text()));
                            ui.label(RichText::new(&track.artist).size(11.0).color(theme::muted()));
                            ui.add_space(2.0);
                        });
                    });
                })
                .response
                .on_hover_cursor(egui::CursorIcon::Grab);

            if let Some(drag) = inner.dnd_hover_payload::<QueueDrag>() {
                let from = drag.0;
                if from != i {
                    let after = ui
                        .input(|inp| inp.pointer.hover_pos())
                        .map(|p| p.y > inner.rect.center().y)
                        .unwrap_or(false);
                    let y = if after {
                        inner.rect.bottom()
                    } else {
                        inner.rect.top()
                    };
                    ui.painter()
                        .hline(inner.rect.x_range(), y, Stroke::new(2.0, theme::accent()));
                    if inner.dnd_release_payload::<QueueDrag>().is_some() {
                        let to = if after { i + 1 } else { i };
                        op.set(Some(QueueOp::Move { from, to }));
                    }
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if close_button(ui).on_hover_text("Remove from queue").clicked() {
                    op.set(Some(QueueOp::Remove(i)));
                }
            });
        });
    }

    fn apply_queue_op(&mut self, op: QueueOp) {
        match op {
            QueueOp::Remove(i) => {
                if i < self.lib.queue.len() {
                    self.lib.queue.remove(i);
                    self.save();
                }
            }
            QueueOp::Move { from, to } => {
                if from < self.lib.queue.len() {
                    let item = self.lib.queue.remove(from);
                    let mut t = to;
                    if from < t {
                        t -= 1;
                    }
                    t = t.min(self.lib.queue.len());
                    self.lib.queue.insert(t, item);
                    self.save();
                }
            }
        }
    }

    // --- UI: transport ------------------------------------------------------

    fn transport_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut open_np = false;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);

            let art = self
                .now_playing
                .as_ref()
                .map(|t| (album_key(t), t.path.clone()));
            let tex = art.and_then(|(k, p)| self.cover(ctx, &k, &p));
            let has_np = self.now_playing.is_some();
            let (rect, cover_resp) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::click());
            paint_cover(ui.painter(), rect, tex.as_ref());
            if has_np
                && cover_resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            {
                open_np = true;
            }

            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.add_space(4.0);
                match &self.now_playing {
                    Some(t) => {
                        let title = ui.add(
                            egui::Label::new(
                                RichText::new(&t.title).size(14.0).color(theme::text()).strong(),
                            )
                            .sense(Sense::click()),
                        );
                        if title.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            open_np = true;
                        }
                        ui.label(
                            RichText::new(format!("{} — {}", t.artist, t.album))
                                .size(12.0)
                                .color(theme::muted()),
                        );
                    }
                    None => {
                        ui.label(RichText::new("Nothing playing").size(14.0).color(theme::muted()));
                        ui.label(RichText::new(" ").size(12.0));
                    }
                }
                ui.add_space(4.0);
                self.seek_row(ui);
            });
        });
        ui.add_space(8.0);
        if open_np {
            self.now_playing_view = true;
        }
    }

    fn seek_row(&mut self, ui: &mut egui::Ui) {
        let duration = self.now_playing.as_ref().map(|t| t.duration).unwrap_or(0.0);
        let live_pos = self.audio.as_ref().map(|a| a.position()).unwrap_or(0.0);
        let mut pos = if self.seeking { self.seek_preview } else { live_pos };

        // Paw-sized transport in Dog Mode.
        let s = if self.lib.dog_mode { 1.5 } else { 1.0 };
        ui.horizontal(|ui| {
            let is_paused = self.audio.as_ref().map(|a| a.is_paused()).unwrap_or(true);
            let playing = self.now_playing.is_some() && !is_paused;

            if toggle_icon_button(ui, Toggle::Shuffle, self.shuffle, 20.0 * s)
                .on_hover_text("Shuffle")
                .clicked()
            {
                self.shuffle = !self.shuffle;
            }
            if icon_button(ui, Icon::Prev, 22.0 * s).clicked() {
                self.prev_track();
            }
            let play_icon = if playing { Icon::Pause } else { Icon::Play };
            if icon_button(ui, play_icon, 26.0 * s).clicked() {
                self.toggle_pause();
            }
            if icon_button(ui, Icon::Next, 22.0 * s).clicked() {
                self.next_track(self.xfade());
            }
            let (loop_kind, loop_hint) = match self.repeat {
                Repeat::Off => (Toggle::Loop, "Repeat: off"),
                Repeat::All => (Toggle::Loop, "Repeat: all"),
                Repeat::One => (Toggle::LoopOne, "Repeat: one"),
            };
            if toggle_icon_button(ui, loop_kind, self.repeat != Repeat::Off, 20.0 * s)
                .on_hover_text(loop_hint)
                .clicked()
            {
                self.repeat = match self.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::One,
                    Repeat::One => Repeat::Off,
                };
            }

            ui.add_space(6.0);
            ui.label(RichText::new(fmt_time(pos)).size(11.0).color(theme::muted()).monospace());

            let volume_w = 120.0;
            let time_w = 44.0;
            let slider_w = (ui.available_width() - volume_w - time_w).max(60.0);
            ui.spacing_mut().slider_width = slider_w;
            let max = duration.max(0.1);
            let resp = ui.add(
                egui::Slider::new(&mut pos, 0.0..=max)
                    .show_value(false)
                    .trailing_fill(true)
                    .handle_shape(egui::style::HandleShape::Circle),
            );
            if resp.drag_started() {
                self.seeking = true;
            }
            if self.seeking {
                self.seek_preview = pos;
            }
            if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                if let Some(audio) = &self.audio {
                    audio.seek(pos);
                }
                self.seeking = false;
            }

            ui.label(
                RichText::new(fmt_time(duration))
                    .size(11.0)
                    .color(theme::muted())
                    .monospace(),
            );

            ui.add_space(6.0);
            if let Some(audio) = &mut self.audio {
                let mut v = audio.volume();
                ui.spacing_mut().slider_width = 80.0;
                if ui
                    .add(
                        egui::Slider::new(&mut v, 0.0..=1.0)
                            .show_value(false)
                            .trailing_fill(true),
                    )
                    .changed()
                {
                    audio.set_volume(v);
                    self.lib.volume = v;
                }
            }
        });
    }
}

impl eframe::App for CrescendoApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.art_budget = ART_BUDGET_PER_FRAME;
        self.art_pending = false;
        self.poll_scans();
        self.handle_keys(&ctx);
        self.auto_advance();
        self.poll_separation();
        self.reconcile_karaoke();
        self.poll_bark();
        self.update_nap();
        // Howl effect: on while Howl-along is playing the isolated vocal.
        if let Some(a) = &self.audio {
            let howling =
                self.lib.dog_mode && self.karaoke_on && self.karaoke_vocals && !self.karaoke_music;
            a.set_howl(howling);
        }
        self.accrue_stats();
        if let Some(a) = &self.audio {
            a.apply_eq(&self.lib.eq);
        }

        // Native menu bar (macOS): apply any clicked items, keep it in sync.
        let menu_actions = self.native_menu.as_ref().map(|m| m.poll()).unwrap_or_default();
        for action in menu_actions {
            match action {
                crate::menu::MenuAction::LibraryManagement => self.library_window_open = true,
                crate::menu::MenuAction::Theme => self.theme_window_open = true,
                crate::menu::MenuAction::Equalizer => self.eq_window_open = true,
                crate::menu::MenuAction::Rescan => self.rescan_all(),
                crate::menu::MenuAction::ToggleQueue => {
                    self.lib.show_queue = !self.lib.show_queue;
                    self.save();
                }
                crate::menu::MenuAction::ClearQueue => {
                    self.lib.queue.clear();
                    self.save();
                }
                crate::menu::MenuAction::ToggleDogMode => self.toggle_dog_mode(),
            }
        }
        if let Some(m) = &self.native_menu {
            m.sync(self.lib.show_queue, self.lib.dog_mode);
        }

        // Re-apply the theme when the OS light/dark flips or the user edited it.
        let system_dark = ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(true);
        let dark = theme::effective_dark(&self.lib.theme, system_dark);
        let dog = self.lib.dog_mode;
        if self.theme_dirty || self.last_dark != Some(dark) || self.last_dog != dog {
            if dog {
                theme::apply_dog(&ctx);
            } else {
                theme::apply(&ctx, &self.lib.theme, system_dark);
            }
            self.last_dark = Some(dark);
            self.last_dog = dog;
            if self.theme_dirty {
                self.save();
                self.theme_dirty = false;
            }
        }

        // Enable the audio-analysis tap only while a visualizer is showing, and
        // drive it at full frame rate for smooth animation.
        let viz_active = self.now_playing_view
            && self.now_playing.is_some()
            && self.viz_kind != crate::viz::VizKind::AlbumArt;
        if let Some(a) = &self.audio {
            a.set_analysis_enabled(viz_active);
        }
        if viz_active {
            ctx.request_repaint();
        }

        if self.now_playing_view && self.now_playing.is_some() {
            // Full-window Now Playing view (list + queue hidden).
            egui::Panel::top("np-top").show(ui, |ui| self.now_playing_top(ui));
            egui::Panel::bottom("transport")
                .show_separator_line(true)
                .show(ui, |ui| self.transport_bar(&ctx, ui));
            egui::CentralPanel::default().show(ui, |ui| self.now_playing_full(&ctx, ui));
        } else {
            egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));

            if let Some(err) = self.audio_err.clone() {
                egui::Panel::top("error").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::from_rgb(255, 120, 120), format!("⚠ {err}"));
                        if ui.small_button("dismiss").clicked() {
                            self.audio_err = None;
                        }
                    });
                });
            }

            egui::Panel::bottom("transport")
                .show_separator_line(true)
                .show(ui, |ui| self.transport_bar(&ctx, ui));
            if self.lib.show_queue {
                egui::Panel::right("queue")
                    .resizable(true)
                    .default_size(264.0)
                    .show(ui, |ui| self.queue_sidebar(ui));
            }
            egui::CentralPanel::default().show(ui, |ui| self.content(&ctx, ui));
        }

        if self.library_window_open {
            self.show_library_window(&ctx);
        }
        if self.theme_window_open {
            self.show_theme_window(&ctx);
        }
        if self.eq_window_open {
            self.show_eq_window(&ctx);
        }

        let playing =
            matches!(&self.audio, Some(a) if !a.is_paused() && self.now_playing.is_some());
        // Keep polling the separation worker (progress, and swap when ready)
        // even while paused.
        let separating = self.sep_inflight.is_some();
        if playing || self.pending_scans > 0 || self.art_pending || separating {
            let ms = if self.art_pending {
                16
            } else if separating {
                150
            } else {
                200
            };
            ctx.request_repaint_after(Duration::from_millis(ms));
        }
    }

    fn on_exit(&mut self) {
        self.save();
    }
}

// --- rendering helpers ------------------------------------------------------

/// Shared click/drag/context handling for a library track row.
fn handle_track_row(
    resp: &egui::Response,
    idx: usize,
    track: &Track,
    action: &Cell<Option<RowAction>>,
) {
    if resp.double_clicked() {
        action.set(Some(RowAction::PlayNow(idx)));
    }
    if resp.dragged() {
        resp.dnd_set_drag_payload(LibDrag(track.clone()));
    }
    resp.context_menu(|ui| {
        if ui.button("Play Now").clicked() {
            action.set(Some(RowAction::PlayNow(idx)));
            ui.close();
        }
        if ui.button("Play Next").clicked() {
            action.set(Some(RowAction::PlayNext(idx)));
            ui.close();
        }
        if ui.button("Add to Queue").clicked() {
            action.set(Some(RowAction::Enqueue(idx)));
            ui.close();
        }
    });
}

fn track_row(
    ui: &mut egui::Ui,
    track: &Track,
    is_current: bool,
    art: Option<&TextureHandle>,
    row_h: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), row_h),
        Sense::click_and_drag(),
    );
    let painter = ui.painter();

    if is_current {
        painter.rect_filled(rect, CornerRadius::same(8), theme::accent().linear_multiply(0.16));
    } else if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), theme::hover());
    }

    let pad = 10.0;
    let cover_sz = row_h - 16.0;
    let cover_rect = Rect::from_min_size(
        egui::pos2(rect.left() + pad, rect.center().y - cover_sz / 2.0),
        vec2(cover_sz, cover_sz),
    );
    paint_cover(painter, cover_rect, art);

    let title_color = if is_current { theme::accent() } else { theme::text() };
    let left = cover_rect.right() + 12.0;
    // Reserve room for the right-aligned duration so text can't overlap it.
    let text_max = (rect.right() - pad - 50.0 - left).max(40.0);

    paint_line(
        painter,
        egui::pos2(left, rect.top() + 9.0),
        &track.title,
        FontId::proportional(15.0),
        title_color,
        text_max,
    );
    paint_line(
        painter,
        egui::pos2(left, rect.bottom() - 25.0),
        &format!("{} — {}", track.artist, track.album),
        FontId::proportional(12.0),
        theme::muted(),
        text_max,
    );
    painter.text(
        egui::pos2(rect.right() - pad, rect.center().y),
        Align2::RIGHT_CENTER,
        fmt_time(track.duration),
        FontId::monospace(12.0),
        theme::muted(),
    );

    resp
}

/// Paint a single line of text, truncated with an ellipsis to `max_width`.
fn paint_line(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font_id: FontId,
    color: Color32,
    max_width: f32,
) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font_id, color);
    job.wrap = egui::text::TextWrapping {
        max_width,
        max_rows: 1,
        overflow_character: Some('…'),
        ..Default::default()
    };
    let galley = painter.layout_job(job);
    painter.galley(pos, galley, color);
}

fn album_tile(
    ui: &mut egui::Ui,
    art: Option<&TextureHandle>,
    album: &str,
    artist: &str,
    tile_w: f32,
) -> egui::Response {
    let height = tile_w + 46.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(tile_w, height), Sense::click());
    let painter = ui.painter();

    if resp.hovered() {
        painter.rect_filled(rect.expand(2.0), CornerRadius::same(10), theme::hover());
    }

    let cover = Rect::from_min_size(
        rect.left_top() + vec2(4.0, 4.0),
        vec2(tile_w - 8.0, tile_w - 8.0),
    );
    paint_cover(painter, cover, art);

    // Scale label truncation with tile width so wider tiles show more text.
    let title_chars = (tile_w / 8.5) as usize;
    painter.text(
        egui::pos2(rect.left() + 6.0, cover.bottom() + 8.0),
        Align2::LEFT_TOP,
        elide(album, title_chars),
        FontId::proportional(13.0),
        theme::text(),
    );
    painter.text(
        egui::pos2(rect.left() + 6.0, cover.bottom() + 26.0),
        Align2::LEFT_TOP,
        elide(artist, title_chars + 2),
        FontId::proportional(11.0),
        theme::muted(),
    );
    resp
}

fn artist_row(ui: &mut egui::Ui, name: &str, albums: usize, songs: usize) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), ARTIST_ROW_HEIGHT), Sense::click());
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), theme::hover());
    }
    let pad = 12.0;
    painter.text(
        egui::pos2(rect.left() + pad, rect.center().y - 8.0),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(15.0),
        theme::text(),
    );
    let sub = format!(
        "{} album{} · {} song{}",
        albums,
        if albums == 1 { "" } else { "s" },
        songs,
        if songs == 1 { "" } else { "s" }
    );
    painter.text(
        egui::pos2(rect.left() + pad, rect.center().y + 9.0),
        Align2::LEFT_CENTER,
        sub,
        FontId::proportional(11.0),
        theme::muted(),
    );
    resp
}

fn paint_cover(painter: &egui::Painter, rect: Rect, art: Option<&TextureHandle>) {
    painter.rect_filled(rect, CornerRadius::same(6), theme::cover());
    match art {
        Some(tex) => {
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "♪",
                FontId::proportional(rect.height() * 0.4),
                theme::muted(),
            );
        }
    }
}

fn elide(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut r: String = s.chars().take(max.saturating_sub(1)).collect();
        r.push('…');
        r
    }
}

/// Song-row height scales gently with the panel width (bigger window = larger
/// rows + thumbnails), clamped to a sensible range.
fn responsive_row_h(width: f32) -> f32 {
    (46.0 + (width - 520.0) * 0.02).clamp(46.0, 64.0)
}

/// Large centered album art with title/artist beneath — the Now Playing hero.
fn np_art(ui: &mut egui::Ui, art: Option<&TextureHandle>, track: &Track) {
    ui.vertical_centered(|ui| {
        let avail = ui.available_size();
        let size = avail.x.min((avail.y - 96.0).max(120.0)).clamp(140.0, 560.0);
        ui.add_space(18.0);
        let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        paint_cover(ui.painter(), rect, art);
        ui.add_space(16.0);
        ui.label(RichText::new(&track.title).heading().color(theme::text()));
        ui.label(
            RichText::new(format!("{} — {}", track.artist, track.album))
                .size(14.0)
                .color(theme::muted()),
        );
    });
}

/// Time-synced lyrics (highlighted + auto-scrolled) or plain scrolling text.
fn np_lyrics(ui: &mut egui::Ui, lyrics: &library::Lyrics, pos: f64) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(24.0);
            match lyrics {
                library::Lyrics::Synced(lines) => {
                    let active = lines.iter().rposition(|(t, _)| *t <= pos);
                    for (i, (_, txt)) in lines.iter().enumerate() {
                        let is = Some(i) == active;
                        let text = if txt.is_empty() { "♪" } else { txt.as_str() };
                        let mut rt = RichText::new(text)
                            .size(if is { 18.0 } else { 15.0 })
                            .color(if is { theme::accent() } else { theme::muted() });
                        if is {
                            rt = rt.strong();
                        }
                        ui.label(rt);
                        if is {
                            ui.scroll_to_cursor(Some(egui::Align::Center));
                        }
                        ui.add_space(6.0);
                    }
                }
                library::Lyrics::Unsynced(lines) => {
                    for l in lines {
                        let text = if l.trim().is_empty() { " " } else { l.as_str() };
                        ui.label(RichText::new(text).size(15.0).color(theme::text()));
                        ui.add_space(3.0);
                    }
                }
                library::Lyrics::None => {
                    ui.label(RichText::new("No lyrics found").color(theme::muted()));
                }
            }
            ui.add_space(60.0);
        });
}

/// A drag-handle affordance: two columns of three dots.
fn paint_grip(painter: &egui::Painter, rect: Rect, hovered: bool) {
    let c = rect.center();
    let col = if hovered { theme::text() } else { theme::muted() };
    let (dx, dy, r) = (3.0, 5.0, 1.5);
    for gx in [-dx, dx] {
        for gy in [-dy, 0.0, dy] {
            painter.circle_filled(egui::pos2(c.x + gx, c.y + gy), r, col);
        }
    }
}

/// A small round remove button that paints a crisp ✕ (no font glyph reliance).
fn close_button(ui: &mut egui::Ui) -> egui::Response {
    let sz = 22.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(sz, sz), Sense::click());
    let painter = ui.painter();
    let hovered = resp.hovered();
    if hovered {
        painter.circle_filled(rect.center(), sz * 0.5, Color32::from_rgb(0x4A, 0x2C, 0x2C));
    }
    let color = if hovered {
        Color32::from_rgb(0xF0, 0x7A, 0x6A)
    } else {
        theme::muted()
    };
    let c = rect.center();
    let r = sz * 0.22;
    let stroke = Stroke::new(2.0, color);
    painter.line_segment([egui::pos2(c.x - r, c.y - r), egui::pos2(c.x + r, c.y + r)], stroke);
    painter.line_segment([egui::pos2(c.x - r, c.y + r), egui::pos2(c.x + r, c.y - r)], stroke);
    resp
}

#[derive(Clone, Copy)]
enum Toggle {
    Shuffle,
    Loop,
    LoopOne,
}

/// Draw two short lines forming an arrowhead at `tip` pointing along `dir`.
fn arrow_head(painter: &egui::Painter, tip: Pos2, dir: egui::Vec2, len: f32, stroke: Stroke) {
    let d = dir.normalized();
    let perp = egui::vec2(-d.y, d.x);
    let a = tip - d * len + perp * (len * 0.6);
    let b = tip - d * len - perp * (len * 0.6);
    painter.line_segment([tip, a], stroke);
    painter.line_segment([tip, b], stroke);
}

/// A shuffle/loop toggle drawn as a monochrome icon (accent when active).
fn toggle_icon_button(ui: &mut egui::Ui, kind: Toggle, active: bool, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size + 10.0, size + 8.0), Sense::click());
    let color = if active {
        theme::accent()
    } else if resp.hovered() {
        theme::text()
    } else {
        theme::muted()
    };
    let painter = ui.painter();
    let c = rect.center();
    let s = size * 0.5;
    let stroke = Stroke::new(1.8, color);

    match kind {
        Toggle::Shuffle => {
            let x0 = c.x - s * 0.95;
            let x1 = c.x + s * 0.55;
            let yt = c.y - s * 0.62;
            let yb = c.y + s * 0.62;
            painter.line_segment([egui::pos2(x0, yt), egui::pos2(x1, yb)], stroke);
            painter.line_segment([egui::pos2(x0, yb), egui::pos2(x1, yt)], stroke);
            arrow_head(painter, egui::pos2(x1, yb), egui::vec2(x1 - x0, yb - yt), s * 0.5, stroke);
            arrow_head(painter, egui::pos2(x1, yt), egui::vec2(x1 - x0, yt - yb), s * 0.5, stroke);
        }
        Toggle::Loop | Toggle::LoopOne => {
            let w = s * 1.75;
            let h = s * 1.2;
            let lr = Rect::from_center_size(c, vec2(w, h));
            painter.rect_stroke(
                lr,
                CornerRadius::same((h * 0.5) as u8),
                stroke,
                egui::StrokeKind::Middle,
            );
            let tip = egui::pos2(c.x + w * 0.2, lr.top());
            arrow_head(painter, tip, egui::vec2(1.0, 0.0), s * 0.5, stroke);
            if matches!(kind, Toggle::LoopOne) {
                painter.text(c, Align2::CENTER_CENTER, "1", FontId::monospace(s), color);
            }
        }
    }
    resp
}

fn icon_button(ui: &mut egui::Ui, icon: Icon, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size + 8.0, size + 8.0), Sense::click());
    let color = if resp.hovered() { theme::accent() } else { theme::text() };
    let painter = ui.painter();
    let c = rect.center();
    let s = size * 0.5;

    match icon {
        Icon::Play => {
            let pts = vec![
                egui::pos2(c.x - s * 0.6, c.y - s * 0.8),
                egui::pos2(c.x - s * 0.6, c.y + s * 0.8),
                egui::pos2(c.x + s * 0.85, c.y),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Pause => {
            let bar = vec2(s * 0.45, s * 1.6);
            let gap = s * 0.35;
            painter.rect_filled(
                Rect::from_center_size(egui::pos2(c.x - gap, c.y), bar),
                CornerRadius::same(2),
                color,
            );
            painter.rect_filled(
                Rect::from_center_size(egui::pos2(c.x + gap, c.y), bar),
                CornerRadius::same(2),
                color,
            );
        }
        Icon::Prev | Icon::Next => {
            let d = if matches!(icon, Icon::Next) { 1.0 } else { -1.0 };
            let tw = s * 0.40;
            let th = s * 0.60;
            let tri = |cx: f32| {
                let apex = egui::pos2(cx + d * tw, c.y);
                let base_x = cx - d * tw;
                egui::Shape::convex_polygon(
                    vec![
                        apex,
                        egui::pos2(base_x, c.y - th),
                        egui::pos2(base_x, c.y + th),
                    ],
                    color,
                    Stroke::NONE,
                )
            };
            painter.add(tri(c.x - d * 0.50 * s));
            painter.add(tri(c.x + d * 0.12 * s));
            let bar_x = c.x + d * 0.72 * s;
            painter.rect_filled(
                Rect::from_center_size(egui::pos2(bar_x, c.y), vec2(s * 0.20, th * 2.0)),
                CornerRadius::same(1),
                color,
            );
        }
    }
    resp
}

/// Editor for one palette (four color roles) plus accent-harmony swatches.
fn palette_editor(ui: &mut egui::Ui, p: &mut library::Palette) -> bool {
    let mut changed = false;
    changed |= color_row(ui, "Background", &mut p.bg);
    changed |= color_row(ui, "Text", &mut p.text);
    changed |= color_row(ui, "Components", &mut p.component);
    changed |= color_row(ui, "Accent", &mut p.accent);

    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(
            RichText::new("Goes with accent →")
                .size(12.0)
                .color(theme::muted()),
        );
        for sug in harmony(p.accent) {
            let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), Color32::from_rgb(sug[0], sug[1], sug[2]));
            if resp.hovered() {
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(5),
                    Stroke::new(2.0, theme::text()),
                    egui::StrokeKind::Inside,
                );
            }
            if resp
                .on_hover_text("Use as Components color")
                .clicked()
            {
                p.component = sug;
                changed = true;
            }
        }
    });
    changed
}

fn color_row(ui: &mut egui::Ui, label: &str, c: &mut [u8; 3]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        if ui.color_edit_button_srgb(c).changed() {
            changed = true;
        }
        ui.label(label);
    });
    changed
}

/// Harmonious colors derived from a base by rotating hue: complementary,
/// two analogous, two triadic.
fn harmony(base: [u8; 3]) -> Vec<[u8; 3]> {
    let hsva = egui::epaint::Hsva::from_srgb(base);
    let rot = |deg: f32| {
        let mut h = hsva;
        h.h = (h.h + deg / 360.0).rem_euclid(1.0);
        h.to_srgb()
    };
    vec![rot(180.0), rot(30.0), rot(-30.0), rot(120.0), rot(-120.0)]
}

/// Draw the crescendo hairpin (an elongated "<" opening to the right).
fn paint_hairpin(painter: &egui::Painter, rect: Rect, color: Color32) {
    let tip = egui::pos2(rect.left(), rect.center().y);
    let top = egui::pos2(rect.right(), rect.top());
    let bot = egui::pos2(rect.right(), rect.bottom());
    let stroke = Stroke::new(2.2, color);
    painter.line_segment([tip, top], stroke);
    painter.line_segment([tip, bot], stroke);
}

/// Draw a small magnifier icon (circle + handle) inside `rect`.
fn paint_search_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width() * 0.28;
    let center = egui::pos2(c.x - r * 0.35, c.y - r * 0.35);
    painter.circle_stroke(center, r, Stroke::new(1.6, color));
    let start = center + vec2(r * 0.72, r * 0.72);
    let end = start + vec2(r * 0.85, r * 0.85);
    painter.line_segment([start, end], Stroke::new(1.8, color));
}

/// One EQ band: a labeled gain slider (dB) plus a kill toggle.
fn eq_band(ui: &mut egui::Ui, label: &str, gain: &mut f32, kill: &mut bool) {
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        ui.add_sized(
            [42.0, 20.0],
            egui::Label::new(RichText::new(label).strong().color(theme::text())),
        );
        ui.add(egui::Slider::new(gain, -26.0..=8.0).suffix(" dB").trailing_fill(true));
        let k = *kill;
        if ui.selectable_label(k, "Kill").clicked() {
            *kill = !k;
        }
    });
}

/// Human-friendly long duration, e.g. "3h 5m" or "12m".
fn fmt_dur_long(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{}s", s % 60)
    }
}

fn fmt_time(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "0:00".to_string();
    }
    let total = secs.round() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

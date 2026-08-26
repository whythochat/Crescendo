//! Custom in-memory playback engine.
//!
//! Instead of streaming a file straight through rodio, we decode each track
//! fully to interleaved PCM (`Vec<f32>`) and own the entire sample read / mix /
//! DSP loop ourselves in one persistent `EngineSource` that is added to the
//! device mixer once at startup. Owning the read loop is what makes the
//! turntable **scratch** (variable-rate / reversed reads of the buffer) and the
//! club **crossfade + bass-swap** (two decks playing at once with volume and
//! low-shelf ramps) possible and correct: we resample against the *output*
//! sample rate directly, so we never touch rodio's resampler (the source of the
//! old 2×-speed regression).
//!
//! The UI thread talks to the engine two ways:
//!   * continuous, real-time-safe controls via atomics (pause, master volume,
//!     scratch rate, the 3-band DJ EQ), and
//!   * discrete events that carry large data (a freshly decoded track, seeks,
//!     stop) via a lock-free command channel drained once per output frame.
//! The engine publishes playback position and an end-of-track flag back through
//! atomics, plus the FFT `Analysis` the visualizers read.

use crate::library::EqSettings;
use anyhow::{anyhow, Result};
use rodio::source::SeekError;
use rodio::{
    ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, SampleRate, Source,
};
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FFT_SIZE: usize = 1024;
const HOP: usize = 512;
/// Number of log-spaced spectrum bins exposed to the UI.
pub const BINS: usize = 48;

/// How far the bass is rolled during a crossfade's bass-swap, in dB.
const CROSSFADE_BASS_DB: f32 = -16.0;
/// Corner frequency of the crossfade bass-swap low-shelf.
const CROSSFADE_BASS_HZ: f32 = 180.0;

/// Snapshot of the current audio analysis, read by the visualizers.
#[derive(Clone)]
pub struct Analysis {
    /// Log-spaced spectrum magnitudes, each ~0..1.
    pub spectrum: Vec<f32>,
    /// Overall loudness, ~0..1.
    pub level: f32,
    /// Low-frequency energy, ~0..1.
    pub bass: f32,
    /// Monotonic counter incremented on each detected beat/onset.
    pub beat_count: u64,
    /// Strength of the most recent beat, ~0..1.
    pub beat_strength: f32,
}

impl Default for Analysis {
    fn default() -> Self {
        Analysis {
            spectrum: vec![0.0; BINS],
            level: 0.0,
            bass: 0.0,
            beat_count: 0,
            beat_strength: 0.0,
        }
    }
}

/// Discrete engine commands that carry data too large for an atomic.
enum Command {
    /// Load a freshly decoded track. `crossfade` > 0 fades from the current
    /// track into this one over that many seconds (with a bass-swap).
    Load {
        seq: u64,
        samples: Arc<Vec<f32>>,
        channels: usize,
        src_rate: f64,
        crossfade: f64,
    },
    /// Load a provided PCM buffer (a swap to/from an AI-separated stem),
    /// starting at `at_secs` and preserving the play/pause state.
    LoadPcm {
        seq: u64,
        samples: Arc<Vec<f32>>,
        channels: usize,
        src_rate: f64,
        at_secs: f64,
    },
    /// Seek the front deck to `secs`.
    Seek(f64),
    /// Clear all decks (idle).
    Stop,
}

/// State shared between the UI thread and the audio thread. Continuous controls
/// are atomics; feedback (position / end-of-track) is published here too.
struct Shared {
    paused: AtomicBool,
    master_vol: AtomicU32, // f32 bits
    // Scratch: while `scratch` is set the front deck is driven at `scratch_rate`
    // (a signed playback-rate multiplier; negative = reversed) instead of 1.0,
    // and it advances even while paused so you hear the record move.
    scratch: AtomicBool,
    scratch_rate: AtomicU32, // f32 bits
    // Dog Mode: roll off harsh highs (dogs hear far past us and dislike them) and
    // soft-limit peaks to protect sensitive ears.
    dog_safe: AtomicBool,
    // Howl effect: turn the isolated vocal into a wailing, echoing howl.
    howl: AtomicBool,
    // Nap-timer fade multiplier (1.0 normal → 0.0), separate from master volume.
    fade: AtomicU32, // f32 bits
    // Feedback (audio -> UI).
    position: AtomicU64, // f64 bits, seconds, front deck
    finished: AtomicBool,
    has_source: AtomicBool,
    // The most recently applied Load seq, so stale async decodes are ignored.
    applied_seq: AtomicU64,
    // Analysis tap.
    analysis: Mutex<Analysis>,
    analysis_enabled: AtomicBool,
    // User 3-band DJ EQ.
    eq: EqControls,
}

impl Shared {
    fn new(volume: f32) -> Self {
        Shared {
            paused: AtomicBool::new(false),
            master_vol: AtomicU32::new(volume.to_bits()),
            scratch: AtomicBool::new(false),
            scratch_rate: AtomicU32::new(1.0f32.to_bits()),
            dog_safe: AtomicBool::new(false),
            howl: AtomicBool::new(false),
            fade: AtomicU32::new(1.0f32.to_bits()),
            position: AtomicU64::new(0.0f64.to_bits()),
            finished: AtomicBool::new(false),
            has_source: AtomicBool::new(false),
            applied_seq: AtomicU64::new(0),
            analysis: Mutex::new(Analysis::default()),
            analysis_enabled: AtomicBool::new(false),
            eq: EqControls::default(),
        }
    }
}

pub struct AudioPlayer {
    /// Keeps the OS output stream alive; dropping it stops all playback.
    _device: MixerDeviceSink,
    shared: Arc<Shared>,
    cmd_tx: Sender<Command>,
    volume: f32,
    /// Monotonic Load sequence, so the newest requested track always wins.
    seq: u64,
}

impl AudioPlayer {
    pub fn new() -> Result<Self> {
        let mut device =
            DeviceSinkBuilder::open_default_sink().map_err(|e| anyhow!("audio output: {e}"))?;
        device.log_on_drop(false); // don't print rodio's shutdown notice

        let cfg = device.config();
        let out_ch = cfg.channel_count();
        let out_sr = cfg.sample_rate();

        let volume = 0.8;
        let shared = Arc::new(Shared::new(volume));
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();

        let engine = EngineSource::new(shared.clone(), cmd_rx, out_ch, out_sr);
        // Add our single, infinite source directly to the device mixer. cpal
        // pulls the mixer forever (silence when empty), so this plays for the
        // life of the app; the engine outputs 0.0 whenever no deck is active.
        device.mixer().add(engine);

        Ok(Self {
            _device: device,
            shared,
            cmd_tx,
            volume,
            seq: 0,
        })
    }

    /// Push the current EQ settings to the audio thread.
    pub fn apply_eq(&self, s: &EqSettings) {
        self.shared.eq.set(s);
    }

    /// Decode a file fully to PCM and start (or crossfade into) playing it.
    ///
    /// `crossfade` seconds > 0 fades from whatever is currently playing into the
    /// new track with a bass-swap; 0 is a hard cut. Decoding happens on the
    /// calling thread, but the audio thread is independent, so any currently
    /// playing track keeps sounding smoothly while the next one decodes.
    pub fn play_file(&mut self, path: &Path, crossfade: f64) -> Result<()> {
        let (samples, channels, src_rate) = decode_pcm(path)?;
        self.seq += 1;
        self.cmd_tx
            .send(Command::Load {
                seq: self.seq,
                samples,
                channels,
                src_rate,
                crossfade: crossfade.max(0.0),
            })
            .map_err(|_| anyhow!("audio engine gone"))?;
        self.shared.paused.store(false, Ordering::Relaxed);
        self.shared.finished.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// A clone of the latest analysis snapshot.
    pub fn analysis(&self) -> Analysis {
        self.shared
            .analysis
            .lock()
            .map(|a| a.clone())
            .unwrap_or_default()
    }

    /// Enable/disable analysis work in the audio thread (only on while a
    /// visualizer is showing, to save CPU).
    pub fn set_analysis_enabled(&self, on: bool) {
        self.shared.analysis_enabled.store(on, Ordering::Relaxed);
    }

    pub fn toggle_pause(&self) {
        let p = self.shared.paused.load(Ordering::Relaxed);
        self.shared.paused.store(!p, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    /// True when nothing is actively playable (idle or the current track ended).
    pub fn is_empty(&self) -> bool {
        !self.shared.has_source.load(Ordering::Relaxed)
            || self.shared.finished.load(Ordering::Relaxed)
    }

    /// Playback position of the current (front) track, in seconds.
    pub fn position(&self) -> f64 {
        f64::from_bits(self.shared.position.load(Ordering::Relaxed))
    }

    pub fn seek(&self, secs: f64) {
        let _ = self.cmd_tx.send(Command::Seek(secs.max(0.0)));
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn set_volume(&mut self, v: f32) {
        self.volume = v.clamp(0.0, 1.0);
        self.shared
            .master_vol
            .store(self.volume.to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        let _ = self.cmd_tx.send(Command::Stop);
    }

    // --- turntable scratch --------------------------------------------------

    /// Begin scratching: the front deck follows `set_scratch_rate` and advances
    /// even while paused, so the record can be moved by hand.
    pub fn scratch_begin(&self) {
        self.shared.scratch.store(true, Ordering::Relaxed);
    }

    /// Set the scratch playback-rate multiplier (1.0 = normal, 0 = held still,
    /// negative = reversed). Only takes effect between begin/end.
    pub fn set_scratch_rate(&self, rate: f32) {
        self.shared
            .scratch_rate
            .store(rate.clamp(-8.0, 8.0).to_bits(), Ordering::Relaxed);
    }

    /// End scratching: playback resumes at normal rate from the read head.
    pub fn scratch_end(&self) {
        self.shared
            .scratch_rate
            .store(1.0f32.to_bits(), Ordering::Relaxed);
        self.shared.scratch.store(false, Ordering::Relaxed);
    }

    /// Enable canine-safe output: a treble cut + gentle soft-limiter.
    pub fn set_dog_safe(&self, on: bool) {
        self.shared.dog_safe.store(on, Ordering::Relaxed);
    }

    /// Enable the howl effect (pitch-wavering + reverb) on the current audio.
    pub fn set_howl(&self, on: bool) {
        self.shared.howl.store(on, Ordering::Relaxed);
    }

    /// Nap-timer fade level (1.0 = full, 0.0 = silent), applied on top of volume.
    pub fn set_fade(&self, f: f32) {
        self.shared.fade.store(f.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Play a provided in-memory PCM buffer (interleaved), starting at `at_secs`,
    /// preserving the current play/pause state. Used to swap between the original
    /// track and the AI-separated stems seamlessly at the current position.
    pub fn play_pcm(&mut self, samples: Arc<Vec<f32>>, channels: usize, src_rate: f64, at_secs: f64) {
        self.seq += 1;
        let _ = self.cmd_tx.send(Command::LoadPcm {
            seq: self.seq,
            samples,
            channels,
            src_rate,
            at_secs: at_secs.max(0.0),
        });
        self.shared.finished.store(false, Ordering::Relaxed);
    }
}

/// Decode an audio file fully to interleaved f32 PCM.
pub(crate) fn decode_pcm(path: &Path) -> Result<(Arc<Vec<f32>>, usize, f64)> {
    let file = File::open(path)?;
    let byte_len = file.metadata()?.len();
    let decoder = Decoder::builder()
        .with_data(BufReader::new(file))
        .with_byte_len(byte_len)
        .with_gapless(true)
        .build()
        .map_err(|e| anyhow!("decode {}: {e}", path.display()))?;
    let channels = decoder.channels().get() as usize;
    let src_rate = decoder.sample_rate().get() as f64;
    let samples: Vec<f32> = decoder.collect();
    if samples.is_empty() {
        return Err(anyhow!("no audio decoded from {}", path.display()));
    }
    Ok((Arc::new(samples), channels.max(1), src_rate))
}

// --- decks ------------------------------------------------------------------

/// One playing track: an owned PCM buffer read at a fractional frame position,
/// with a volume ramp and a bass-swap low-shelf for crossfading.
struct Deck {
    samples: Arc<Vec<f32>>,
    channels: usize,
    src_rate: f64,
    frames: f64,
    /// Fractional read head, in source frames.
    pos: f64,
    /// Base playback rate (1.0). Scratch overrides the *front* deck separately.
    gain: f32,
    gain_target: f32,
    gain_step: f32,
    /// Bass-swap low-shelf, in dB (0 = flat), one biquad per output channel.
    bass_db: f32,
    bass_target: f32,
    bass_step: f32,
    shelf: [Biquad; 2],
    shelf_dirty: bool,
    active: bool,
}

impl Deck {
    fn new(samples: Arc<Vec<f32>>, channels: usize, src_rate: f64) -> Self {
        let frames = (samples.len() / channels.max(1)) as f64;
        Deck {
            samples,
            channels: channels.max(1),
            src_rate,
            frames,
            pos: 0.0,
            gain: 1.0,
            gain_target: 1.0,
            gain_step: 0.0,
            bass_db: 0.0,
            bass_target: 0.0,
            bass_step: 0.0,
            shelf: [Biquad::identity(); 2],
            shelf_dirty: false,
            active: true,
        }
    }

    /// Ramp the volume toward `target` over `secs` at output rate `out_sr`.
    fn ramp_gain(&mut self, target: f32, secs: f64, out_sr: f64) {
        self.gain_target = target;
        let n = (secs * out_sr).max(1.0) as f32;
        self.gain_step = (target - self.gain) / n;
    }

    /// Ramp the bass shelf toward `target` dB over `secs`.
    fn ramp_bass(&mut self, target: f32, secs: f64, out_sr: f64) {
        self.bass_target = target;
        let n = (secs * out_sr).max(1.0) as f32;
        self.bass_step = (target - self.bass_db) / n;
        self.shelf_dirty = true;
    }

    /// Advance the per-sample ramps by one output frame.
    fn step_ramps(&mut self) {
        if (self.gain - self.gain_target).abs() > f32::EPSILON {
            self.gain += self.gain_step;
            if (self.gain_step > 0.0 && self.gain >= self.gain_target)
                || (self.gain_step < 0.0 && self.gain <= self.gain_target)
            {
                self.gain = self.gain_target;
            }
        }
        if (self.bass_db - self.bass_target).abs() > 1e-3 {
            self.bass_db += self.bass_step;
            if (self.bass_step > 0.0 && self.bass_db >= self.bass_target)
                || (self.bass_step < 0.0 && self.bass_db <= self.bass_target)
            {
                self.bass_db = self.bass_target;
            }
            self.shelf_dirty = true;
        }
    }

    fn refresh_shelf(&mut self) {
        if !self.shelf_dirty {
            return;
        }
        self.shelf_dirty = false;
        if self.bass_db.abs() < 1e-3 {
            self.shelf = [Biquad::identity(); 2];
            return;
        }
        let (b0, b1, b2, a0, a1, a2) =
            lowshelf(CROSSFADE_BASS_HZ, self.src_rate as f32, self.bass_db);
        for c in 0..2 {
            self.shelf[c].set(b0, b1, b2, a0, a1, a2);
        }
    }

    /// Read the interpolated stereo (l, r) at the current read head. Does not
    /// advance. Returns silence when the head is off the ends.
    fn sample(&mut self) -> (f32, f32) {
        let n = self.frames as isize;
        if n <= 0 {
            return (0.0, 0.0);
        }
        let i0 = self.pos.floor() as isize;
        if i0 < 0 || i0 >= n {
            return (0.0, 0.0);
        }
        let frac = (self.pos - i0 as f64) as f32;
        let i1 = (i0 + 1).min(n - 1);
        let ch = self.channels;
        let idx = |frame: isize, c: usize| self.samples[frame as usize * ch + c];
        let (mut l, mut r);
        if ch == 1 {
            let a = idx(i0, 0);
            let b = idx(i1, 0);
            l = a + (b - a) * frac;
            r = l;
        } else {
            let la = idx(i0, 0);
            let lb = idx(i1, 0);
            let ra = idx(i0, 1);
            let rb = idx(i1, 1);
            l = la + (lb - la) * frac;
            r = ra + (rb - ra) * frac;
        }
        if self.bass_db.abs() >= 1e-3 {
            l = self.shelf[0].process(l);
            r = self.shelf[1].process(r);
        }
        (l * self.gain, r * self.gain)
    }
}

// --- the engine source ------------------------------------------------------

/// Feeds the FFT analyzer and holds its rolling state.
struct Analyzer {
    fft: Arc<dyn Fft<f32>>,
    ring: Vec<f32>,
    pos: usize,
    since: usize,
    buf: Vec<Complex<f32>>,
    hann: Vec<f32>,
    prev_mag: Vec<f32>,
    flux_avg: f32,
    beat_count: u64,
    sample_rate: f32,
}

impl Analyzer {
    fn new(sample_rate: f32) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let hann: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                let x = std::f32::consts::PI * i as f32 / (FFT_SIZE as f32 - 1.0);
                x.sin().powi(2)
            })
            .collect();
        Analyzer {
            fft,
            ring: vec![0.0; FFT_SIZE],
            pos: 0,
            since: 0,
            buf: vec![Complex { re: 0.0, im: 0.0 }; FFT_SIZE],
            hann,
            prev_mag: vec![0.0; FFT_SIZE / 2],
            flux_avg: 0.0,
            beat_count: 0,
            sample_rate,
        }
    }

    #[inline]
    fn feed(&mut self, mono: f32, shared: &Shared) {
        self.ring[self.pos] = mono;
        self.pos = (self.pos + 1) % FFT_SIZE;
        self.since += 1;
        if self.since >= HOP {
            self.since = 0;
            self.compute(shared);
        }
    }

    fn compute(&mut self, shared: &Shared) {
        for i in 0..FFT_SIZE {
            let v = self.ring[(self.pos + i) % FFT_SIZE] * self.hann[i];
            self.buf[i] = Complex { re: v, im: 0.0 };
        }
        self.fft.process(&mut self.buf);

        let half = FFT_SIZE / 2;
        let norm = 1.0 / (FFT_SIZE as f32 * 0.5);

        let mut flux = 0.0;
        let mut mag = vec![0.0f32; half];
        for i in 0..half {
            let m = self.buf[i].norm() * norm;
            mag[i] = m;
            let d = m - self.prev_mag[i];
            if d > 0.0 {
                flux += d;
            }
            self.prev_mag[i] = m;
        }

        let mut spectrum = vec![0.0f32; BINS];
        let f_min = 40.0f32;
        let f_max = (self.sample_rate * 0.5).min(16000.0);
        for j in 0..BINS {
            let lo = f_min * (f_max / f_min).powf(j as f32 / BINS as f32);
            let hi = f_min * (f_max / f_min).powf((j + 1) as f32 / BINS as f32);
            let b0 = ((lo / self.sample_rate) * FFT_SIZE as f32) as usize;
            let b1 = (((hi / self.sample_rate) * FFT_SIZE as f32) as usize).max(b0 + 1);
            let mut sum = 0.0;
            let mut n = 0;
            let mut k = b0;
            while k < b1 && k < half {
                sum += mag[k];
                n += 1;
                k += 1;
            }
            let avg = if n > 0 { sum / n as f32 } else { 0.0 };
            spectrum[j] = (avg * 6.0).sqrt().clamp(0.0, 1.0);
        }

        let bass = spectrum[..5.min(BINS)].iter().copied().sum::<f32>() / 5.0;
        let rms = (self.ring.iter().map(|x| x * x).sum::<f32>() / FFT_SIZE as f32).sqrt();
        let level = (rms * 3.5).clamp(0.0, 1.0);

        self.flux_avg = self.flux_avg * 0.9 + flux * 0.1;
        let mut beat_strength = 0.0;
        if flux > self.flux_avg * 1.4 && flux > 0.15 {
            self.beat_count += 1;
            beat_strength = ((flux / (self.flux_avg + 1e-4)) - 1.0).clamp(0.0, 1.0);
        }

        if let Ok(mut a) = shared.analysis.lock() {
            a.spectrum = spectrum;
            a.level = level;
            a.bass = bass;
            a.beat_count = self.beat_count;
            if beat_strength > 0.0 {
                a.beat_strength = beat_strength;
            }
        }
    }
}

/// Turns a voice into a howl: a slow pitch-wavering vibrato (a modulated delay
/// line, which bends pitch without changing tempo) plus a distant reverb tail,
/// and a little darkening. Processes the mixed stereo output in place.
pub(crate) struct HowlFx {
    sr: f32,
    // Vibrato: a short delay whose length is swept by an LFO → wavering pitch.
    vib_l: Vec<f32>,
    vib_r: Vec<f32>,
    vib_w: usize,
    lfo: f32,
    lfo2: f32, // a second, slower wail → a pack-mate voice
    // Reverb: two feedback combs per channel for a rough outdoor tail.
    combs: [FeedbackComb; 4], // L1, L2, R1, R2
    // Darkening low-shelf-ish high cut.
    dark: [Biquad; 2],
}

struct FeedbackComb {
    buf: Vec<f32>,
    idx: usize,
    feedback: f32,
}

impl FeedbackComb {
    fn new(len: usize, feedback: f32) -> Self {
        FeedbackComb {
            buf: vec![0.0; len.max(1)],
            idx: 0,
            feedback,
        }
    }
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.buf[self.idx];
        self.buf[self.idx] = x + y * self.feedback;
        self.idx = (self.idx + 1) % self.buf.len();
        y
    }
}

impl HowlFx {
    pub(crate) fn new(sr: f32) -> Self {
        let vib_len = (sr * 0.25) as usize + 4; // ~250 ms, room for a pack-mate voice
        let mut dark = [Biquad::identity(); 2];
        let (b0, b1, b2, a0, a1, a2) = highshelf(2500.0, sr, -9.0);
        dark[0].set(b0, b1, b2, a0, a1, a2);
        dark[1].set(b0, b1, b2, a0, a1, a2);
        HowlFx {
            sr,
            vib_l: vec![0.0; vib_len],
            vib_r: vec![0.0; vib_len],
            vib_w: 0,
            lfo: 0.0,
            lfo2: 0.0,
            combs: [
                FeedbackComb::new((sr * 0.099) as usize, 0.55),
                FeedbackComb::new((sr * 0.131) as usize, 0.48),
                FeedbackComb::new((sr * 0.103) as usize, 0.55),
                FeedbackComb::new((sr * 0.127) as usize, 0.48),
            ],
            dark,
        }
    }

    #[inline]
    fn tap(buf: &[f32], w: usize, delay: f32) -> f32 {
        let n = buf.len();
        let read = w as f32 - delay;
        let read = if read < 0.0 { read + n as f32 } else { read };
        let i0 = read.floor() as usize % n;
        let i1 = (i0 + 1) % n;
        let frac = read - read.floor();
        buf[i0] * (1.0 - frac) + buf[i1] * frac
    }

    /// Process one stereo frame in place.
    #[inline]
    pub(crate) fn process(&mut self, l: &mut f32, r: &mut f32) {
        // Vibrato LFO (~4 Hz wail) sweeping the delay ±depth samples.
        self.lfo += std::f32::consts::TAU * 4.0 / self.sr;
        if self.lfo > std::f32::consts::TAU {
            self.lfo -= std::f32::consts::TAU;
        }
        let base = self.sr * 0.010; // 10 ms
        let depth = self.sr * 0.006; // ± → strong pitch waver
        let d_l = base + depth * self.lfo.sin();
        let d_r = base + depth * (self.lfo + 1.7).sin(); // detuned other side

        self.vib_l[self.vib_w] = *l;
        self.vib_r[self.vib_w] = *r;
        let mut wl = Self::tap(&self.vib_l, self.vib_w, d_l);
        let mut wr = Self::tap(&self.vib_r, self.vib_w, d_r);

        // Pack-mate: a second voice ~170 ms behind, wailing slower and detuned,
        // so it sounds like another dog howling along.
        self.lfo2 += std::f32::consts::TAU * 2.7 / self.sr;
        if self.lfo2 > std::f32::consts::TAU {
            self.lfo2 -= std::f32::consts::TAU;
        }
        let base2 = self.sr * 0.170;
        let depth2 = self.sr * 0.009;
        let p2_l = Self::tap(&self.vib_l, self.vib_w, base2 + depth2 * self.lfo2.sin());
        let p2_r = Self::tap(&self.vib_r, self.vib_w, base2 + depth2 * (self.lfo2 + 2.3).sin());
        wl = wl * 0.75 + p2_r * 0.5; // cross the pack-mate to the other side for width
        wr = wr * 0.75 + p2_l * 0.5;

        self.vib_w = (self.vib_w + 1) % self.vib_l.len();

        // Reverb tail (two combs summed per channel).
        let rev_l = self.combs[0].process(wl) + self.combs[1].process(wl);
        let rev_r = self.combs[2].process(wr) + self.combs[3].process(wr);
        wl += rev_l * 0.35;
        wr += rev_r * 0.35;

        // Darken, then blend heavily wet for the effect.
        wl = self.dark[0].process(wl);
        wr = self.dark[1].process(wr);
        *l = *l * 0.15 + wl * 0.85;
        *r = *r * 0.15 + wr * 0.85;
    }
}

/// The single persistent `Source` that mixes the decks and applies master EQ,
/// scratch, and volume — everything the app hears flows through here.
struct EngineSource {
    shared: Arc<Shared>,
    cmd_rx: Receiver<Command>,
    out_channels: usize,
    out_ch_nz: ChannelCount,
    out_sr_nz: SampleRate,
    out_sr: f64,

    decks: [Option<Deck>; 2],
    front: usize,

    /// Smoothed scratch rate, slewed toward the target to reduce zipper noise.
    scratch_cur: f64,

    /// Master 3-band DJ EQ (one biquad per band per channel).
    eq: [[Biquad; 2]; 3],
    eq_enabled: bool,
    eq_cache: ([f32; 3], [bool; 3]),
    eq_check: usize,

    /// Dog-safe treble-cut high-shelf, one biquad per channel.
    dog_shelf: [Biquad; 2],
    /// Howl effect (vibrato + reverb), applied when enabled.
    howl_fx: HowlFx,

    analyzer: Analyzer,

    /// Interleaved output frame buffer + cursor (one render per `out_channels`).
    frame: [f32; 8],
    cursor: usize,
}

impl EngineSource {
    fn new(
        shared: Arc<Shared>,
        cmd_rx: Receiver<Command>,
        out_ch: ChannelCount,
        out_sr: SampleRate,
    ) -> Self {
        let out_channels = out_ch.get() as usize;
        let out_sr_f = out_sr.get() as f64;
        EngineSource {
            shared,
            cmd_rx,
            out_channels,
            out_ch_nz: out_ch,
            out_sr_nz: out_sr,
            out_sr: out_sr_f,
            decks: [None, None],
            front: 0,
            scratch_cur: 1.0,
            eq: [[Biquad::identity(); 2]; 3],
            eq_enabled: false,
            eq_cache: ([999.0; 3], [false; 3]),
            eq_check: 0,
            dog_shelf: {
                let mut b = [Biquad::identity(); 2];
                let (b0, b1, b2, a0, a1, a2) = highshelf(5500.0, out_sr_f as f32, -14.0);
                b[0].set(b0, b1, b2, a0, a1, a2);
                b[1].set(b0, b1, b2, a0, a1, a2);
                b
            },
            howl_fx: HowlFx::new(out_sr_f as f32),
            analyzer: Analyzer::new(out_sr_f as f32),
            frame: [0.0; 8],
            cursor: 0,
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            match cmd {
                Command::Load {
                    seq,
                    samples,
                    channels,
                    src_rate,
                    crossfade,
                } => {
                    if seq < self.shared.applied_seq.load(Ordering::Relaxed) {
                        continue; // a newer track already superseded this one
                    }
                    self.shared.applied_seq.store(seq, Ordering::Relaxed);
                    let mut deck = Deck::new(samples, channels, src_rate);
                    let front_playing = self.decks[self.front]
                        .as_ref()
                        .map_or(false, |d| d.active);
                    if crossfade > 0.0 && front_playing {
                        // Fade the current front deck out (and roll its bass off);
                        // bring the new deck in from silence with its bass rolled
                        // off, ramping up to flat — the club bass-swap.
                        let out = self.front;
                        let inc = 1 - self.front;
                        if let Some(d) = self.decks[out].as_mut() {
                            d.ramp_gain(0.0, crossfade, self.out_sr);
                            d.ramp_bass(CROSSFADE_BASS_DB, crossfade, self.out_sr);
                        }
                        deck.gain = 0.0;
                        deck.ramp_gain(1.0, crossfade, self.out_sr);
                        deck.bass_db = CROSSFADE_BASS_DB;
                        deck.ramp_bass(0.0, crossfade, self.out_sr);
                        deck.shelf_dirty = true;
                        deck.refresh_shelf();
                        self.decks[inc] = Some(deck);
                        self.front = inc;
                    } else {
                        self.decks = [None, None];
                        self.front = 0;
                        self.decks[0] = Some(deck);
                    }
                    self.shared.has_source.store(true, Ordering::Relaxed);
                    self.shared.finished.store(false, Ordering::Relaxed);
                }
                Command::LoadPcm {
                    seq,
                    samples,
                    channels,
                    src_rate,
                    at_secs,
                } => {
                    if seq < self.shared.applied_seq.load(Ordering::Relaxed) {
                        continue;
                    }
                    self.shared.applied_seq.store(seq, Ordering::Relaxed);
                    let mut deck = Deck::new(samples, channels, src_rate);
                    deck.pos = (at_secs * src_rate).clamp(0.0, deck.frames.max(0.0));
                    self.decks = [None, None];
                    self.front = 0;
                    self.decks[0] = Some(deck);
                    self.shared.has_source.store(true, Ordering::Relaxed);
                    self.shared.finished.store(false, Ordering::Relaxed);
                }
                Command::Seek(secs) => {
                    if let Some(d) = self.decks[self.front].as_mut() {
                        d.pos = (secs * d.src_rate).clamp(0.0, d.frames.max(0.0));
                        d.active = true;
                        self.shared.finished.store(false, Ordering::Relaxed);
                        self.shared.has_source.store(true, Ordering::Relaxed);
                    }
                }
                Command::Stop => {
                    self.decks = [None, None];
                    self.front = 0;
                    self.shared.has_source.store(false, Ordering::Relaxed);
                    self.shared.finished.store(false, Ordering::Relaxed);
                    self.publish_position(0.0);
                }
            }
        }
    }

    fn refresh_eq(&mut self) {
        let (enabled, gains, kills) = self.shared.eq.snapshot();
        self.eq_enabled = enabled;
        if gains == self.eq_cache.0 && kills == self.eq_cache.1 {
            return;
        }
        self.eq_cache = (gains, kills);
        let fs = self.out_sr as f32;
        let g = |db: f32, kill: bool| if kill { -60.0 } else { db };
        let bands = [
            lowshelf(120.0, fs, g(gains[0], kills[0])),
            peaking(1000.0, fs, g(gains[1], kills[1]), 0.9),
            highshelf(3500.0, fs, g(gains[2], kills[2])),
        ];
        for (b, coeffs) in bands.iter().enumerate() {
            let (b0, b1, b2, a0, a1, a2) = *coeffs;
            for c in 0..2 {
                self.eq[b][c].set(b0, b1, b2, a0, a1, a2);
            }
        }
    }

    #[inline]
    fn publish_position(&self, secs: f64) {
        self.shared
            .position
            .store(secs.to_bits(), Ordering::Relaxed);
    }

    /// Render one output frame: mix decks, apply scratch to the front deck,
    /// advance ramps, apply master EQ + volume, and update feedback. Returns
    /// the frame as (left, right).
    fn render_frame(&mut self) -> (f32, f32) {
        self.drain_commands();

        self.eq_check += 1;
        if self.eq_check >= 64 {
            self.eq_check = 0;
            self.refresh_eq();
        }

        let paused = self.shared.paused.load(Ordering::Relaxed);
        let scratching = self.shared.scratch.load(Ordering::Relaxed);
        let scratch_target =
            f32::from_bits(self.shared.scratch_rate.load(Ordering::Relaxed)) as f64;

        // Slew the scratch rate a touch so hand movements don't click.
        if scratching {
            self.scratch_cur += (scratch_target - self.scratch_cur) * 0.35;
        } else {
            self.scratch_cur = 1.0;
        }

        let (mut l, mut r) = (0.0f32, 0.0f32);
        let front = self.front;

        for i in 0..2 {
            let is_front = i == front;
            // Compute this deck's advance rate before borrowing it mutably.
            let rate = if is_front {
                if scratching {
                    self.scratch_cur
                } else if paused {
                    0.0
                } else {
                    1.0
                }
            } else if paused && !scratching {
                // Outgoing deck also holds while paused (unless scratching).
                0.0
            } else {
                1.0
            };

            let out_sr = self.out_sr;
            let mut ended = false;
            if let Some(deck) = self.decks[i].as_mut() {
                if deck.active {
                    deck.refresh_shelf();
                    let (dl, dr) = deck.sample();
                    l += dl;
                    r += dr;

                    let step = rate * deck.src_rate / out_sr;
                    deck.pos += step;
                    deck.step_ramps();

                    // End / bounds handling.
                    if deck.pos >= deck.frames {
                        if is_front && !scratching {
                            deck.active = false;
                            ended = true;
                        } else {
                            deck.pos = deck.frames; // outgoing: just go silent
                        }
                    }
                    if deck.pos < 0.0 {
                        deck.pos = 0.0; // reversed past the start
                    }
                    // Retire a fully faded-out deck.
                    if !is_front && deck.gain <= 0.0005 && deck.gain_target <= 0.0 {
                        deck.active = false;
                    }
                }
            }
            if ended {
                self.shared.finished.store(true, Ordering::Relaxed);
                self.shared.has_source.store(false, Ordering::Relaxed);
            }
        }

        // Master 3-band DJ EQ.
        if self.eq_enabled {
            l = self.eq[0][0].process(l);
            l = self.eq[1][0].process(l);
            l = self.eq[2][0].process(l);
            r = self.eq[0][1].process(r);
            r = self.eq[1][1].process(r);
            r = self.eq[2][1].process(r);
        }

        // Feed the analyzer (mono) from the post-EQ, pre-volume signal, so the
        // visualizers react to the music itself, not the volume knob.
        if self.shared.analysis_enabled.load(Ordering::Relaxed) {
            let mono = 0.5 * (l + r);
            self.analyzer.feed(mono, &self.shared);
        }

        // Howl effect: wavering pitch + reverb, turning the acapella into a howl.
        if self.shared.howl.load(Ordering::Relaxed) {
            self.howl_fx.process(&mut l, &mut r);
        }

        let vol = f32::from_bits(self.shared.master_vol.load(Ordering::Relaxed))
            * f32::from_bits(self.shared.fade.load(Ordering::Relaxed));
        l *= vol;
        r *= vol;

        // Dog-safe: roll off harsh highs and soft-limit peaks (tanh) so nothing
        // is sharp or loud enough to hurt sensitive ears.
        if self.shared.dog_safe.load(Ordering::Relaxed) {
            l = (self.dog_shelf[0].process(l) * 0.85).tanh();
            r = (self.dog_shelf[1].process(r) * 0.85).tanh();
        }

        // Publish the front deck's position (in seconds).
        if let Some(d) = self.decks[front].as_ref() {
            if d.active {
                self.publish_position(d.pos / d.src_rate.max(1.0));
            }
        }

        (l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0))
    }
}

impl Iterator for EngineSource {
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<f32> {
        if self.cursor == 0 {
            let (l, r) = self.render_frame();
            self.frame[0] = l;
            if self.out_channels >= 2 {
                self.frame[1] = r;
                for c in 2..self.out_channels.min(8) {
                    self.frame[c] = 0.0;
                }
            }
        }
        let sample = if self.out_channels == 1 {
            0.5 * (self.frame[0] + self.frame.get(1).copied().unwrap_or(0.0))
        } else {
            self.frame[self.cursor.min(7)]
        };
        self.cursor = (self.cursor + 1) % self.out_channels;
        Some(sample) // infinite: never detaches from the mixer
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (usize::MAX, None)
    }
}

impl Source for EngineSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.out_ch_nz
    }
    fn sample_rate(&self) -> SampleRate {
        self.out_sr_nz
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
    fn try_seek(&mut self, _pos: Duration) -> Result<(), SeekError> {
        Err(SeekError::NotSupported {
            underlying_source: "EngineSource",
        })
    }
}

// --- 3-band DJ equalizer controls -------------------------------------------

/// Atomic, real-time-safe EQ controls shared with the audio thread.
struct EqControls {
    enabled: AtomicBool,
    low: AtomicU32,
    mid: AtomicU32,
    high: AtomicU32,
    kill_low: AtomicBool,
    kill_mid: AtomicBool,
    kill_high: AtomicBool,
}

impl Default for EqControls {
    fn default() -> Self {
        EqControls {
            enabled: AtomicBool::new(false),
            low: AtomicU32::new(0f32.to_bits()),
            mid: AtomicU32::new(0f32.to_bits()),
            high: AtomicU32::new(0f32.to_bits()),
            kill_low: AtomicBool::new(false),
            kill_mid: AtomicBool::new(false),
            kill_high: AtomicBool::new(false),
        }
    }
}

impl EqControls {
    fn set(&self, s: &EqSettings) {
        self.enabled.store(s.enabled, Ordering::Relaxed);
        self.low.store(s.low.to_bits(), Ordering::Relaxed);
        self.mid.store(s.mid.to_bits(), Ordering::Relaxed);
        self.high.store(s.high.to_bits(), Ordering::Relaxed);
        self.kill_low.store(s.kill_low, Ordering::Relaxed);
        self.kill_mid.store(s.kill_mid, Ordering::Relaxed);
        self.kill_high.store(s.kill_high, Ordering::Relaxed);
    }

    /// (enabled, gains[low,mid,high] dB, kills[low,mid,high]).
    fn snapshot(&self) -> (bool, [f32; 3], [bool; 3]) {
        (
            self.enabled.load(Ordering::Relaxed),
            [
                f32::from_bits(self.low.load(Ordering::Relaxed)),
                f32::from_bits(self.mid.load(Ordering::Relaxed)),
                f32::from_bits(self.high.load(Ordering::Relaxed)),
            ],
            [
                self.kill_low.load(Ordering::Relaxed),
                self.kill_mid.load(Ordering::Relaxed),
                self.kill_high.load(Ordering::Relaxed),
            ],
        )
    }
}

/// Transposed-direct-form-II biquad.
#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn identity() -> Self {
        Biquad {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn set(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        let inv = 1.0 / a0;
        self.b0 = b0 * inv;
        self.b1 = b1 * inv;
        self.b2 = b2 * inv;
        self.a1 = a1 * inv;
        self.a2 = a2 * inv;
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

// RBJ audio-EQ cookbook coefficients (unnormalized: b0,b1,b2,a0,a1,a2).
fn lowshelf(f0: f32, fs: f32, db: f32) -> (f32, f32, f32, f32, f32, f32) {
    let a = 10f32.powf(db / 40.0);
    let w0 = std::f32::consts::TAU * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / std::f32::consts::SQRT_2; // shelf slope S = 1
    let sa = 2.0 * a.sqrt() * alpha;
    (
        a * ((a + 1.0) - (a - 1.0) * cs + sa),
        2.0 * a * ((a - 1.0) - (a + 1.0) * cs),
        a * ((a + 1.0) - (a - 1.0) * cs - sa),
        (a + 1.0) + (a - 1.0) * cs + sa,
        -2.0 * ((a - 1.0) + (a + 1.0) * cs),
        (a + 1.0) + (a - 1.0) * cs - sa,
    )
}

fn highshelf(f0: f32, fs: f32, db: f32) -> (f32, f32, f32, f32, f32, f32) {
    let a = 10f32.powf(db / 40.0);
    let w0 = std::f32::consts::TAU * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / std::f32::consts::SQRT_2;
    let sa = 2.0 * a.sqrt() * alpha;
    (
        a * ((a + 1.0) + (a - 1.0) * cs + sa),
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cs),
        a * ((a + 1.0) + (a - 1.0) * cs - sa),
        (a + 1.0) - (a - 1.0) * cs + sa,
        2.0 * ((a - 1.0) - (a + 1.0) * cs),
        (a + 1.0) - (a - 1.0) * cs - sa,
    )
}

fn peaking(f0: f32, fs: f32, db: f32, q: f32) -> (f32, f32, f32, f32, f32, f32) {
    let a = 10f32.powf(db / 40.0);
    let w0 = std::f32::consts::TAU * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / (2.0 * q);
    (
        1.0 + alpha * a,
        -2.0 * cs,
        1.0 - alpha * a,
        1.0 + alpha / a,
        -2.0 * cs,
        1.0 - alpha / a,
    )
}

/// Used only by `--check`: decode the first track synchronously and report its
/// duration in seconds, proving the decode path works headlessly.
pub fn decode_check(path: &Path) -> Result<f64> {
    let (samples, channels, src_rate) = decode_pcm(path)?;
    let frames = (samples.len() / channels) as f64;
    Ok(frames / src_rate.max(1.0))
}


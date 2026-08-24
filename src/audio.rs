//! Playback (rodio 0.22 `Player`) plus a live audio-analysis tap that feeds the
//! visualizers with an FFT spectrum, level, bass, and beat detection.

use crate::library::EqSettings;
use anyhow::{anyhow, Result};
use rodio::source::SeekError;
use rodio::{ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Sample, SampleRate, Source};
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FFT_SIZE: usize = 1024;
const HOP: usize = 512;
/// Number of log-spaced spectrum bins exposed to the UI.
pub const BINS: usize = 48;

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

pub struct AudioPlayer {
    /// Keeps the OS output stream alive; dropping it stops all playback.
    _device: MixerDeviceSink,
    player: Player,
    volume: f32,
    analysis: Arc<Mutex<Analysis>>,
    analysis_enabled: Arc<AtomicBool>,
    eq: Arc<EqControls>,
}

impl AudioPlayer {
    pub fn new() -> Result<Self> {
        let mut device =
            DeviceSinkBuilder::open_default_sink().map_err(|e| anyhow!("audio output: {e}"))?;
        device.log_on_drop(false); // don't print rodio's shutdown notice
        let player = Player::connect_new(device.mixer());
        let volume = 0.8;
        player.set_volume(volume);
        Ok(Self {
            _device: device,
            player,
            volume,
            analysis: Arc::new(Mutex::new(Analysis::default())),
            analysis_enabled: Arc::new(AtomicBool::new(false)),
            eq: Arc::new(EqControls::default()),
        })
    }

    /// Push the current EQ settings to the audio thread.
    pub fn apply_eq(&self, s: &EqSettings) {
        self.eq.set(s);
    }

    /// Decode and start playing a file, replacing whatever was playing.
    pub fn play_file(&mut self, path: &Path) -> Result<()> {
        let file = File::open(path)?;
        let byte_len = file.metadata()?.len();
        let decoder = Decoder::builder()
            .with_data(BufReader::new(file))
            .with_byte_len(byte_len) // enables seeking + duration
            .with_gapless(true)
            .build()
            .map_err(|e| anyhow!("decode {}: {e}", path.display()))?;

        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let eq_source = EqSource::new(decoder, self.eq.clone());
        let source = AnalyzedSource::new(
            eq_source,
            fft,
            self.analysis.clone(),
            self.analysis_enabled.clone(),
        );

        self.player.clear(); // drop current source & queue
        self.player.append(source);
        self.player.set_volume(self.volume);
        self.player.play();
        Ok(())
    }

    /// A clone of the latest analysis snapshot.
    pub fn analysis(&self) -> Analysis {
        self.analysis
            .lock()
            .map(|a| a.clone())
            .unwrap_or_default()
    }

    /// Enable/disable analysis work in the audio thread (only on while a
    /// visualizer is showing, to save CPU).
    pub fn set_analysis_enabled(&self, on: bool) {
        self.analysis_enabled.store(on, Ordering::Relaxed);
    }

    pub fn toggle_pause(&self) {
        if self.player.is_paused() {
            self.player.play();
        } else {
            self.player.pause();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.player.is_paused()
    }

    /// True when nothing is queued (idle or the current track finished).
    pub fn is_empty(&self) -> bool {
        self.player.empty()
    }

    /// Playback position of the current track, in seconds.
    pub fn position(&self) -> f64 {
        self.player.get_pos().as_secs_f64()
    }

    pub fn seek(&self, secs: f64) {
        let _ = self
            .player
            .try_seek(Duration::from_secs_f64(secs.max(0.0)));
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn set_volume(&mut self, v: f32) {
        self.volume = v.clamp(0.0, 1.0);
        self.player.set_volume(self.volume);
    }

    pub fn stop(&self) {
        self.player.clear();
    }
}

/// A pass-through `Source` that inspects samples as they flow to the output and
/// publishes an FFT-based analysis to a shared `Analysis`.
struct AnalyzedSource<S> {
    inner: S,
    channels: usize,
    sample_rate: f32,

    ring: Vec<f32>,
    pos: usize,
    since: usize,
    frame_sum: f32,
    frame_ch: usize,

    fft: Arc<dyn Fft<f32>>,
    buf: Vec<Complex<f32>>,
    hann: Vec<f32>,
    prev_mag: Vec<f32>,
    flux_avg: f32,
    beat_count: u64,

    shared: Arc<Mutex<Analysis>>,
    enabled: Arc<AtomicBool>,
}

impl<S: Source> AnalyzedSource<S> {
    fn new(
        inner: S,
        fft: Arc<dyn Fft<f32>>,
        shared: Arc<Mutex<Analysis>>,
        enabled: Arc<AtomicBool>,
    ) -> Self {
        let channels = inner.channels().get() as usize;
        let sample_rate = inner.sample_rate().get() as f32;
        let hann: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                let x = std::f32::consts::PI * i as f32 / (FFT_SIZE as f32 - 1.0);
                x.sin().powi(2)
            })
            .collect();
        Self {
            inner,
            channels: channels.max(1),
            sample_rate,
            ring: vec![0.0; FFT_SIZE],
            pos: 0,
            since: 0,
            frame_sum: 0.0,
            frame_ch: 0,
            fft,
            buf: vec![Complex { re: 0.0, im: 0.0 }; FFT_SIZE],
            hann,
            prev_mag: vec![0.0; FFT_SIZE / 2],
            flux_avg: 0.0,
            beat_count: 0,
            shared,
            enabled,
        }
    }

    #[inline]
    fn feed(&mut self, s: f32) {
        self.frame_sum += s;
        self.frame_ch += 1;
        if self.frame_ch >= self.channels {
            let mono = self.frame_sum / self.channels as f32;
            self.frame_sum = 0.0;
            self.frame_ch = 0;
            self.ring[self.pos] = mono;
            self.pos = (self.pos + 1) % FFT_SIZE;
            self.since += 1;
            if self.since >= HOP {
                self.since = 0;
                self.compute();
            }
        }
    }

    fn compute(&mut self) {
        for i in 0..FFT_SIZE {
            let v = self.ring[(self.pos + i) % FFT_SIZE] * self.hann[i];
            self.buf[i] = Complex { re: v, im: 0.0 };
        }
        self.fft.process(&mut self.buf);

        let half = FFT_SIZE / 2;
        let norm = 1.0 / (FFT_SIZE as f32 * 0.5);

        // Spectral flux (onset detection) + magnitudes.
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

        // Log-spaced spectrum bins (~40 Hz .. ~16 kHz), perceptually scaled.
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
        let rms =
            (self.ring.iter().map(|x| x * x).sum::<f32>() / FFT_SIZE as f32).sqrt();
        let level = (rms * 3.5).clamp(0.0, 1.0);

        self.flux_avg = self.flux_avg * 0.9 + flux * 0.1;
        let mut beat_strength = 0.0;
        if flux > self.flux_avg * 1.4 && flux > 0.15 {
            self.beat_count += 1;
            beat_strength = ((flux / (self.flux_avg + 1e-4)) - 1.0).clamp(0.0, 1.0);
        }

        if let Ok(mut a) = self.shared.lock() {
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

impl<S: Source> Iterator for AnalyzedSource<S> {
    type Item = Sample;

    #[inline]
    fn next(&mut self) -> Option<Sample> {
        let s = self.inner.next()?;
        if self.enabled.load(Ordering::Relaxed) {
            self.feed(s);
        } else {
            self.frame_ch = 0;
            self.frame_sum = 0.0;
        }
        Some(s)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<S: Source> Source for AnalyzedSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)
    }
}

// --- 3-band DJ equalizer ----------------------------------------------------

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

/// A `Source` that applies the shared 3-band EQ to the audio as it flows.
struct EqSource<S> {
    inner: S,
    controls: Arc<EqControls>,
    channels: usize,
    sample_rate: f32,
    ch: usize,
    filt: [[Biquad; 2]; 3],
    enabled: bool,
    cache: ([f32; 3], [bool; 3]),
    check: usize,
}

impl<S: Source> EqSource<S> {
    fn new(inner: S, controls: Arc<EqControls>) -> Self {
        let channels = (inner.channels().get() as usize).max(1);
        let sample_rate = inner.sample_rate().get() as f32;
        let mut s = Self {
            inner,
            controls,
            channels,
            sample_rate,
            ch: 0,
            filt: [[Biquad::identity(); 2]; 3],
            enabled: false,
            cache: ([999.0; 3], [false; 3]),
            check: 0,
        };
        s.update();
        s
    }

    fn update(&mut self) {
        let (enabled, gains, kills) = self.controls.snapshot();
        self.enabled = enabled;
        if gains == self.cache.0 && kills == self.cache.1 {
            return;
        }
        self.cache = (gains, kills);
        let fs = self.sample_rate;
        let g = |db: f32, kill: bool| if kill { -60.0 } else { db };
        let bands = [
            lowshelf(120.0, fs, g(gains[0], kills[0])),
            peaking(1000.0, fs, g(gains[1], kills[1]), 0.9),
            highshelf(3500.0, fs, g(gains[2], kills[2])),
        ];
        for (b, coeffs) in bands.iter().enumerate() {
            let (b0, b1, b2, a0, a1, a2) = *coeffs;
            for c in 0..2 {
                self.filt[b][c].set(b0, b1, b2, a0, a1, a2);
            }
        }
    }
}

impl<S: Source> Iterator for EqSource<S> {
    type Item = Sample;

    #[inline]
    fn next(&mut self) -> Option<Sample> {
        let x = self.inner.next()?;
        self.check += 1;
        if self.check >= 64 {
            self.check = 0;
            self.update();
        }
        if !self.enabled {
            return Some(x);
        }
        let c = self.ch.min(1);
        let mut y = x;
        for band in 0..3 {
            y = self.filt[band][c].process(y);
        }
        self.ch = (self.ch + 1) % self.channels;
        Some(y)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<S: Source> Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.inner.try_seek(pos)
    }
}

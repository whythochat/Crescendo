//! Experimental "bark control": listen on the microphone and treat a sharp,
//! loud transient (a bark) as a play/pause command — hands-free transport for a
//! dog. Detection is a spike well above the running average level, with a long
//! debounce. NOTE: with speakers, loud music leaks into the mic and can false-
//! trigger; it works best on headphones or at low volume. Off by default.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// Owns the input stream and publishes a monotonically increasing bark counter.
pub struct BarkListener {
    _stream: cpal::Stream,
    barks: Arc<AtomicU64>,
    enabled: Arc<AtomicBool>,
}

impl BarkListener {
    /// Open the default input device and start listening. Returns an error if no
    /// input device is available or the OS denies mic access.
    pub fn new() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "no microphone found".to_string())?;
        let config = device
            .default_input_config()
            .map_err(|e| format!("mic config: {e}"))?;

        let barks = Arc::new(AtomicU64::new(0));
        let enabled = Arc::new(AtomicBool::new(true));
        let channels = config.channels() as usize;

        // Detector state (single-threaded inside the audio callback).
        let mut avg = 0.0f32; // running average frame energy
        let mut cooldown = 0u32; // callbacks to wait before the next bark
        let barks_cb = barks.clone();
        let enabled_cb = enabled.clone();
        let err_fn = |e| eprintln!("bark stream error: {e}");

        let stream = device
            .build_input_stream(
                &config.into(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    if !enabled_cb.load(Ordering::Relaxed) {
                        return;
                    }
                    let frames = (data.len() / channels.max(1)).max(1);
                    let energy = (data.iter().map(|x| x * x).sum::<f32>() / data.len() as f32).sqrt();
                    if cooldown > 0 {
                        cooldown -= 1;
                    }
                    // A bark is a sudden jump far above the ambient average and
                    // above an absolute floor (so silence noise doesn't count).
                    if cooldown == 0 && energy > 0.08 && energy > avg * 4.0 {
                        barks_cb.fetch_add(1, Ordering::Relaxed);
                        // ~1.2 s debounce, scaled by callback size.
                        cooldown = (1.2 * 44100.0 / frames as f32) as u32;
                    }
                    avg = avg * 0.95 + energy * 0.05;
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("open mic stream: {e}"))?;
        stream.play().map_err(|e| format!("start mic: {e}"))?;

        Ok(Self {
            _stream: stream,
            barks,
            enabled,
        })
    }

    /// The total bark count so far (increases by one per detected bark).
    pub fn count(&self) -> u64 {
        self.barks.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }
}

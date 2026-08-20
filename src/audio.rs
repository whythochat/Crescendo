//! Thin wrapper over rodio 0.22's `Player`, giving Crescendo a single object
//! that owns the output device and exposes the controls the UI needs.

use anyhow::{anyhow, Result};
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::time::Duration;

pub struct AudioPlayer {
    /// Keeps the OS output stream alive; dropping it stops all playback.
    _device: MixerDeviceSink,
    player: Player,
    volume: f32,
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
        })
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

        self.player.clear(); // drop current source & queue
        self.player.append(decoder);
        self.player.set_volume(self.volume);
        self.player.play();
        Ok(())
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

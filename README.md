# Crescendo

A minimal, fast, native music player. No Electron, no web view — pure Rust with
an immediate-mode [`egui`](https://github.com/emilk/egui) UI. Runs on macOS,
Windows, and Linux from a single codebase.

## Features

- **Folder library** — point it at one or more folders; it scans recursively,
  reads tags, and keeps a local index. Cold start is instant.
- **All major codecs** — MP3, AAC, ALAC, FLAC, WAV, AIFF, and OGG Vorbis, decoded
  in pure Rust via [Symphonia](https://github.com/pdeljanov/Symphonia). No system
  libraries to install.
- **Fast, quiet UI** — one window, bundled Roboto Serif font, and a virtualized
  track list that stays smooth with tens of thousands of tracks.
- **Customizable theme** — Options → Theme: separate light & dark palettes,
  a color picker per role, accent-based harmony suggestions, and Auto that
  follows the OS appearance.
- **Up Next queue** — a right-side sidebar. Drag songs in from the list, or
  right-click a track → *Play Next* / *Add to Queue*. Reorder queued items by
  dragging, remove with ✕, clear from the Options menu. The queue is persisted.
- **Playback** — double-click to play; play/pause, next/prev, seek, volume,
  shuffle & repeat, auto-advance (queue first, then the list), album art.
- **Custom in-memory engine** — each track is decoded to PCM and mixed by our own
  sample-accurate read/DSP loop (resampling done against the output rate), which is
  what makes scratch and crossfade possible and correct.
- **Turntable scratch** — in Now Playing, pick the *Spinning vinyl* visualizer and
  drag the record: spin it backward for reversed audio, hold it still to freeze,
  release to resume. A real variable-rate read of the audio buffer.
- **Club crossfade + bass-swap** — Now Playing → *Crossfade* (3–10 s). Tracks fade
  into each other on auto-advance and Next, with a low-shelf that rolls the bass off
  the outgoing track and brings it up on the incoming one.
- **AI karaoke** — Now Playing → *Karaoke* separates the track into stems with a
  neural model (UVR MDX-Net, run via ONNX Runtime), then plays the instrumental.
  Two checkboxes — *Music* and *Vocals* — let you hear the backing track, the
  isolated acapella, or both. The model downloads once (~64 MB) and each song is
  separated once (a few seconds to a minute, in the background) and cached.
- **Now Playing view** — large art, time-synced `.lrc` lyrics, and audio
  visualizers (spectrum bars, spinning vinyl, reactive orbs, beat particles) driven
  by a live FFT tap.
- **3-band DJ EQ** — Options → Equalizer: low-shelf / mid-peak / high-shelf with
  per-band kill switches and presets.
- **Listening stats** — a title-bar chip opens total time, play counts, top
  tracks/artists, streak, and a 7-day view.
- **Search** — filter by title, artist, or album as you type.
- **🐾 Dog Mode** — Options → *Dog Mode* reshapes the app for canine senses: a
  dichromatic blue/yellow, larger-type theme; canine-safe audio (a treble cut and
  soft-limiter for sensitive ears); paw-sized, wrapping transport controls; and a
  motion-forward *Wolf vision* visualizer. The Now Playing toolbar adds **🐺 Howl-along**
  (play the isolated vocal as a howling pack), **🦴 Fetch** (a random song), **⚡ Zoomies**,
  **🏠 Home Alone** (loop gently on shuffle), **🧘 Calm** (soothe the visuals), a **😴 Nap**
  timer (fade out and pause after 15/30/60 min), and experimental **🔊 Bark** control
  (bark to play/pause; two barks to skip).

## Controls

| Action            | How                                             |
|-------------------|-------------------------------------------------|
| Play a track      | Double-click it                                 |
| Queue a track     | Drag it into the sidebar, or right-click → menu |
| Reorder the queue | Drag items within the sidebar                   |
| Now Playing       | Click the artwork in the transport bar          |
| Scratch           | Now Playing → *Spinning vinyl*, then drag it    |
| Crossfade         | Now Playing → *Crossfade* menu                  |
| Karaoke           | Now Playing → *Karaoke*, then *Music* / *Vocals* |
| Play / pause      | Space (or F8)                                   |
| Seek ∓5 s         | ← / →                                           |
| Library actions   | **Options** menu (Add Folder, Rescan)           |
| Theme / EQ        | **Options** → *Theme* / *Equalizer*             |
| Show/hide queue   | **Options** → *Show queue*                      |
| Dog Mode          | **Options** → *🐾 Dog Mode*                      |

## Build & run

Requires a [Rust toolchain](https://rustup.rs) (1.97+). The first build fetches a
prebuilt ONNX Runtime for the `ort` crate (used by the AI karaoke feature); it's
statically linked, so the finished binary needs no separate runtime installed.

```bash
cargo run --release                 # launch, then "Add Folder"
cargo run --release -- ~/Music      # launch straight into a folder
```

Headless sanity check (scans a folder and decodes the first track, no window):

```bash
cargo run --release -- --check ~/Music
```

## macOS app bundle

To get a double-clickable `Crescendo.app`:

```bash
./bundle-macos.sh
open Crescendo.app
```

The script ad-hoc-signs the bundle so it runs locally without a Developer ID.
Drop an icon at `assets/Crescendo.icns` before running to embed one.

## Where data lives

The library index and remembered settings are one JSON file per platform:

- macOS: `~/Library/Application Support/Crescendo/library.json`
- Linux: `~/.local/share/Crescendo/library.json`
- Windows: `%APPDATA%\Crescendo\data\library.json`

The AI-karaoke model (downloaded on first use) and the separated-stem cache live
alongside it, in `models/` and `cache/` under the same directory.

## Layout

| File            | Responsibility                                   |
|-----------------|--------------------------------------------------|
| `src/main.rs`   | Entry point, CLI args, headless `--check`        |
| `src/app.rs`    | egui app: state, scanning, track list, transport |
| `src/audio.rs`  | In-memory PCM engine: decks, scratch, crossfade, EQ, FFT |
| `src/separate.rs`| AI vocal removal: MDX-Net via ONNX Runtime, STFT/ISTFT |
| `src/library.rs`| Track model, folder scan, metadata, persistence  |
| `src/viz.rs`    | Audio visualizers (bars, vinyl, orbs, particles, wolf) |
| `src/theme.rs`  | Runtime light/dark + Dog Mode palettes, fonts    |
| `src/menu.rs`   | Native macOS menu bar (muda)                     |
| `src/bark.rs`   | Dog Mode bark control (mic → transport)          |

## Notes on codecs

Symphonia covers every mainstream format. Truly niche ones (Opus, Monkey's Audio,
WavPack, DSD) are intentionally out of scope to keep the build dependency-free and
cross-platform-trivial. That fork can be revisited by adding an FFmpeg decode path.

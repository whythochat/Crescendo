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
  gapless-ready engine, auto-advance (queue first, then the list), album art.
- **Search** — filter by title, artist, or album as you type.

## Controls

| Action            | How                                             |
|-------------------|-------------------------------------------------|
| Play a track      | Double-click it                                 |
| Queue a track     | Drag it into the sidebar, or right-click → menu |
| Reorder the queue | Drag items within the sidebar                   |
| Library actions   | **Options** menu (Add Folder, Rescan)           |
| Show/hide queue   | **Options** → *Show queue*                      |

## Build & run

Requires a [Rust toolchain](https://rustup.rs) (1.97+).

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

The library index and remembered volume are stored per-platform:

- macOS: `~/Library/Application Support/Crescendo/library.json`
- Linux: `~/.local/share/Crescendo/library.json`
- Windows: `%APPDATA%\Crescendo\data\library.json`

## Layout

| File            | Responsibility                                   |
|-----------------|--------------------------------------------------|
| `src/main.rs`   | Entry point, CLI args, headless `--check`        |
| `src/app.rs`    | egui app: state, scanning, track list, transport |
| `src/audio.rs`  | Playback engine (rodio `Player`)                 |
| `src/library.rs`| Track model, folder scan, metadata, persistence  |
| `src/theme.rs`  | Minimal dark visual theme                        |

## Notes on codecs

Symphonia covers every mainstream format. Truly niche ones (Opus, Monkey's Audio,
WavPack, DSD) are intentionally out of scope to keep the build dependency-free and
cross-platform-trivial. That fork can be revisited by adding an FFmpeg decode path.

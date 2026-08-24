# Crescendo — working notes for Claude

A minimal, fast, native **Rust** music player (no Electron), targeting macOS + Windows + Linux.
UI: `egui`/`eframe` (immediate mode). Audio: `rodio` + Symphonia (pure-Rust decode).

Repo: https://github.com/whythochat/Crescendo (public). Branch `master`. Git author `whythochat`.

## Environment & toolchain (important)

- Built on macOS with **Homebrew Rust (`/opt/homebrew/bin`)** — put that on PATH in every Bash call:
  `export PATH="/opt/homebrew/bin:$PATH"`. `rustc`/`cargo` are ~1.97, **edition 2024**.
- There is **no full Xcode**, only Command Line Tools. That's fine — we use Cargo/SwiftPM-free.
  `swiftc` (from CLT) is available and is used only to generate the app icon (`assets/make_icon.swift`).
- The macOS build is packaged into a double-clickable app with `./bundle-macos.sh` (ad-hoc codesigned).
- **You cannot hear audio.** Verify audio features by: it compiles, runs, doesn't crash, position/UI
  behave, `--check` decodes. Sound *quality/correctness* (EQ curve, scratch feel, crossfade) must be
  judged by the user. Don't claim audio "works" by ear.

## Build / run / verify

```bash
export PATH="/opt/homebrew/bin:$PATH"
cargo build                       # debug, fast
cargo build --release             # optimized (deps cached; ~15-35s incremental)
./bundle-macos.sh                 # -> Crescendo.app (ad-hoc signed)
cargo run --release -- ~/Music    # launch straight into a folder
cargo run --release -- --check ~/Music   # headless: scan + decode first track, no window
```

Typical visual-verify loop (the user is on macOS, app runs on their screen):
```bash
pkill -x crescendo 2>/dev/null; sleep 1
open /Users/abrahamdaniel/Crescendo/Crescendo.app; sleep 2
```
Then use the **computer-use** MCP: `request_access ["Crescendo"]`, `open_application`, `computer_batch`
screenshots/clicks/zoom. First click on an unfocused window is often swallowed — click twice or click a
neutral spot first. The OS blocks clicks/drags that land on the desktop shell (dock/menubar edges);
the native app menu bar row is clickable (it belongs to the focused app).

## Data / persistence

Everything is one JSON file (serde): `~/Library/Application Support/Crescendo/library.json`
(Linux `~/.local/share/...`, Windows `%APPDATA%\Crescendo\data\...`). It stores folders, the track
index, volume, queue, `show_queue`, `now_playing`, `stats`, `theme`, and `eq`. Missing fields use
`#[serde(default)]`. **Never write test data here** — I once overwrote the user's real scan with
placeholder tracks; recover by re-registering their folder (`~/Documents/Music`) and rescanning.

## Module map (`src/`)

- `main.rs` — eframe entry, CLI args, `--check`, `mod` declarations.
- `app.rs` — the big one: `CrescendoApp` (egui `App`), all state + views (Songs/Albums/Artists,
  Now Playing, queue sidebar, transport), the Library/Theme/EQ windows, stats popover, sorting.
- `library.rs` — `Track`, `Library` (scan/persist), `Stats`, `ThemeConfig`/`Palette`/`ThemeMode`,
  `EqSettings`, `Lyrics` (.lrc + embedded), metadata via `lofty`, artwork extraction.
- `audio.rs` — `AudioPlayer` over rodio `Player`; `AnalyzedSource` (FFT tap) and `EqSource`
  (3-band biquad EQ) are pass-through `Source` wrappers in the decode chain.
- `viz.rs` — `Visualizer` + `VizKind` (AlbumArt/Bars/Vinyl/Orbs/Particles), all painter-drawn.
- `theme.rs` — runtime palette (thread-local `ACTIVE` `Colors`), `theme::accent()/text()/...`
  accessors, `apply(ctx, &ThemeConfig, system_dark)`, `install_fonts` (Roboto Serif).
- `menu.rs` — native macOS menu bar via `muda` (cfg(macos)); stub elsewhere.

## API-version gotchas (these are NOT the usual egui/rodio APIs — verify against vendored source!)

Read the crate source under `~/.cargo/registry/src/index.crates.io-*/<crate>-<ver>/` before assuming
an API. This egui/eframe is heavily reworked.

- **eframe 0.36 `App` trait**: implement `fn ui(&mut self, ui: &mut egui::Ui, frame)` (NOT `update`),
  and `fn on_exit(&mut self)` (no glow arg). Panels use `.show(ui, ...)` on a `Ui`.
- **egui 0.36 panels**: `TopBottomPanel`/`SidePanel` are gone — use unified `egui::Panel::top("id")`,
  `Panel::bottom`, `Panel::right(...).resizable(true).default_size(x)`. `CentralPanel::default()`.
- `Rounding` -> **`CornerRadius`** (fields `corner_radius`, `CornerRadius::same(u8)`).
- `Context::style_mut` -> **`all_styles_mut`** (applies to all themes); `set_visuals` sets only the
  *active* theme — that caused a Light-mode bug. We now apply visuals via `all_styles_mut` + pin
  `ctx.set_theme(Theme::Dark/Light)` based on `system_theme()`.
- `painter.rect_stroke(rect, cr, stroke, egui::StrokeKind::Inside)`; `Frame::NONE` base;
  `Margin::from(f32)` ok; `TextEdit::frame(egui::Frame::NONE)` (takes a Frame, not bool).
- Truncate text: `LayoutJob::simple_singleline` + `job.wrap = egui::text::TextWrapping{ max_width,
  max_rows:1, overflow_character:Some('…'), ..default }` then `painter.layout_job` + `painter.galley`.
- Separate windows: `ctx.show_viewport_immediate(ViewportId::from_hash_of("x"), ViewportBuilder..,
  |vctx,_| { CentralPanel::default().show(vctx, ..); if vctx.input(|i| i.viewport().close_requested()) {..} })`.
- macOS unified title bar: ViewportBuilder `with_fullsize_content_view(true)` +
  `with_titlebar_shown(false)` (=> transparent titlebar, content shows through; traffic lights stay) +
  `with_title_shown(false)`. `titlebar_shown(true)` = OPAQUE bar that washes out content (bug we hit).
  Drag the window via `ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag)` on the title-bar row.
- Color pickers: `ui.color_edit_button_srgb(&mut [u8;3])`. Harmony: `egui::epaint::Hsva::from_srgb` /
  `.to_srgb`, rotate `h`.
- Mesh (rotating vinyl): `egui::Mesh::with_texture(tex.id())`, push `egui::epaint::Vertex{pos,uv,color}`,
  `Shape::mesh(mesh)` (takes `impl Into<Arc<Mesh>>`).
- Drag & drop (queue): `ui.dnd_drag_source(id, payload, ..)`, `resp.dnd_set_drag_payload`,
  `resp.dnd_hover_payload::<T>()`, `resp.dnd_release_payload::<T>()`,
  `DragAndDrop::has_payload_of_type::<T>(ctx)`. Distinct payload types avoid cross-firing.
- **rodio 0.22**: `Sink` -> **`Player`** (`Player::connect_new(device.mixer())`,
  `DeviceSinkBuilder::open_default_sink() -> MixerDeviceSink`). `Decoder::builder().with_data(reader)
  .with_byte_len(len).with_gapless(true).build()`. Enable features `symphonia-all,playback`.
  `Source` trait requires `current_span_len/channels/sample_rate/total_duration` (+ delegate
  `try_seek`); `Sample = f32`, `ChannelCount/SampleRate = NonZero<u16>/<u32>`.
- `muda 0.19`: `Menu::new()`, `Submenu::new(text,true)`, `MenuItem::new(text,true,None)`,
  `CheckMenuItem::new(text,true,checked,None)`, `menu.init_for_nsapp()`. Route events with
  `MenuEvent::set_event_handler(Some(move |e| { queue.push(e.id); ctx.request_repaint(); }))`
  (setting a handler disables the default channel), drain the queue each frame.
- `rustfft 6`: `FftPlanner::<f32>::new().plan_fft_forward(1024)` -> `Arc<dyn Fft<f32>>`,
  `fft.process(&mut [Complex<f32>])`.

## Features implemented (all shipped & pushed)

Folder library (scan/index/persist), Songs/Albums/Artists views with cover-art grid + drill-in detail,
album-art thumbnails, search, **sort** (default Date-added; Title/Artist/Album/Duration/PlayCount/
RecentlyPlayed + asc/desc), **Up Next queue** (drag-in, right-click menu, grip-handle reorder with
edge auto-scroll, persisted), playback (play/pause/next/prev/seek/volume + **shuffle/loop icons** in
the transport, auto-advance), **Now Playing** view (large art + time-synced `.lrc` lyrics toggle),
**visualizers** (spectrum bars / spinning vinyl w/ circular art label / orbs / beat particles, driven
by an FFT analysis tap; dropdown, default album art), **listening stats** (title-bar chip + popover:
time, plays via the ≥50%/4-min rule, top tracks/artists, most/least album, streak, 7-day), **native
macOS menu bar** (Options: Library management, Theme, Equalizer, Rescan, Show/Clear queue),
**customizable theme** (Options→Theme: light+dark palettes, per-role pickers, accent harmony swatches,
Auto follows OS), **3-band DJ EQ** (Options→Equalizer: biquad low-shelf/mid-peak/high-shelf, kills,
presets, On toggle), Roboto Serif font, crescendo-hairpin wordmark, volume trailing-fill.

Palette (default): bg `#1D2128`, text `#F4F2F2`, components `#215E61` (teal), accent `#FF9E20` (orange).

## Open / pending work

- **Turntable scratch (buffer-based)** — ATTEMPTED and REVERTED (see commit history around `e6682d5`).
  A `ScratchSource` wrapper in the rodio chain caused a ~2× playback-speed regression via the
  resampler; couldn't validate without hearing it. The vinyl already spins at 33⅓ RPM from playback
  position (good foundation). **Correct approach:** a dedicated *in-memory* engine — decode the track to
  PCM (`Vec<f32>`), own the sample-read/mix/DSP loop, feed rodio one persistent `Source`. Then scratch =
  variable-rate/reverse read of the buffer; seek the read head on release. Higher risk; user must verify
  sound. A low-risk fallback the user offered as option 2: drag-to-**scrub** (seek back/forth), no true
  reversed audio.
- **Club crossfade + bass-swap** — NOT STARTED. Needs two tracks playing at once (two `Player`s on the
  same `device.mixer()`, or the in-memory engine) with volume ramps + per-track low-shelf EQ ramp
  (roll bass off outgoing, bring in on incoming) over an adjustable duration; apply on auto-advance and
  Next. Toggle lives in the Now Playing menu per the user's spec.
- Both of the above are the same "custom in-memory engine" investment — doing that engine once enables
  scratch AND crossfade cleanly.

## Conventions

- Match surrounding code style; comments explain *why*, not *what*.
- Commit only when asked. End commit messages with:
  `Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>`
- After edits, prefer one `cargo build` to catch errors; then release-build + bundle + relaunch to
  verify visually. Watch for warnings (we keep it warning-clean).
- The user likes to be asked about preferences on non-trivial features before building, and values
  honesty about what can't be verified here (audio).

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

The AI karaoke model lives in `…/Crescendo/models/` (downloaded on first use) and separated stems are
cached in `…/Crescendo/cache/` (one 16-bit file per karaoke'd track). Note the real data dir is
`~/Library/Application Support/com.Crescendo.Crescendo/` (ProjectDirs `com.Crescendo.Crescendo`); an
older stray `…/Crescendo/` dir may linger.

Everything else is one JSON file (serde): `~/Library/Application Support/Crescendo/library.json`
(Linux `~/.local/share/...`, Windows `%APPDATA%\Crescendo\data\...`). It stores folders, the track
index, volume, queue, `show_queue`, `now_playing`, `stats`, `theme`, `eq`, and `crossfade_secs`. Missing fields use
`#[serde(default)]`. **Never write test data here** — I once overwrote the user's real scan with
placeholder tracks; recover by re-registering their folder (`~/Documents/Music`) and rescanning.

## Module map (`src/`)

- `main.rs` — eframe entry, CLI args, `--check`, `mod` declarations.
- `app.rs` — the big one: `CrescendoApp` (egui `App`), all state + views (Songs/Albums/Artists,
  Now Playing, queue sidebar, transport), the Library/Theme/EQ windows, stats popover, sorting.
- `library.rs` — `Track`, `Library` (scan/persist), `Stats`, `ThemeConfig`/`Palette`/`ThemeMode`,
  `EqSettings`, `Lyrics` (.lrc + embedded), metadata via `lofty`, artwork extraction.
- `audio.rs` — **custom in-memory engine**. Each track is decoded fully to interleaved PCM
  (`Vec<f32>`) and played by a single persistent, infinite `EngineSource` added once to the device
  mixer (`device.mixer().add(engine)`; cpal pulls the mixer forever, silence when idle). The engine
  owns the whole read/mix/DSP loop: up to two `Deck`s (front + outgoing) read at a fractional frame
  head, **resampled against the output rate by us** (step = `rate·src_sr/out_sr`) — never rodio's
  resampler. Enables **scratch** (variable/negative rate reads of the buffer) and **crossfade +
  bass-swap** (two decks, per-deck gain + low-shelf ramps). UI↔engine: continuous controls (pause,
  volume, scratch rate, EQ) via atomics in `Shared`; discrete events carrying big data (Load a decoded
  track, Seek, Stop) via an mpsc `Command` channel drained once per frame; position + end-of-track
  published back through atomics. FFT `Analysis` tap + 3-band DJ `Biquad` EQ live inside the engine.
  `decode_check()` backs `--check` (headless decode, no device). `play_pcm()` +
  `Command::LoadPcm` load a provided in-memory buffer at a given position, preserving pause — the
  primitive that swaps between the original file and the AI-separated karaoke stems seamlessly.
- `separate.rs` — **AI vocal removal**. Runs a UVR MDX-Net instrumental model (`UVR-MDX-NET-Inst_HQ_3`,
  ~64 MB, downloaded once to `…/Crescendo/models/`) via **ONNX Runtime** (`ort`, statically linked —
  no dylib to bundle). `Separator` does the torch-matching STFT (n_fft 6144, hop 1024, Hann/periodic,
  center reflect-pad, first `dim_f` bins) → `[1,4,dim_f,dim_t]` (`[L_re,L_im,R_re,R_im]`) → ort →
  ISTFT (window² OLA norm), chunked (chunk `hop*(dim_t-1)`, `trim=n_fft/2`, `step=chunk-2*trim`). The
  ort output is the instrumental; vocals = original − instrumental. `to_model_stereo` resamples to
  44.1 kHz; `save_stems`/`load_stems` cache both stems 16-bit under `…/Crescendo/cache/`. Pipeline
  mirrors `seanghay/uvr-mdx-infer`. Phase cancellation was tried first and abandoned — it can't touch
  wide/decorrelated mixes (the whole library measured as such).
- `viz.rs` — `Visualizer` + `VizKind` (AlbumArt/Bars/Vinyl/Orbs/Particles), all painter-drawn.
- `theme.rs` — runtime palette (thread-local `ACTIVE` `Colors`), `theme::accent()/text()/...`
  accessors, `apply(ctx, &ThemeConfig, system_dark)`, `install_fonts` (Roboto Serif).
- `bark.rs` — **Dog Mode** experimental "bark control": a `cpal` input stream detects a loud
  transient (bark) above the running-average level and bumps an atomic counter; the app toggles
  play/pause on each new bark. Off by default (speaker feedback false-triggers it).
- `menu.rs` — native macOS menu bar via `muda` (cfg(macos)); stub elsewhere. Options → 🐾 Dog Mode.

**Dog Mode** (branch `dog-mode`, persisted `Library.dog_mode`): a dichromatic blue/yellow dog-vision
theme at 1.35× type (`theme::apply_dog`/`dog_palette`), canine-safe audio (a −14 dB high-shelf @ 5.5 kHz
+ tanh soft-limit, `AudioPlayer::set_dog_safe` → engine `dog_safe`), paw-sized transport (1.5×),
motion-forward default visualizer, **Howl-along** (karaoke vocals-only), **Home Alone** (loop-all +
shuffle + keep playing), and experimental **Bark** control. Toggle in the Options menu; the extras live
in the Now Playing control row.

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
presets, On toggle), **turntable scratch** (drag the vinyl visualizer), **club crossfade + bass-swap**
(Now Playing→Crossfade), **AI karaoke** (Now Playing→Karaoke: neural stem separation, Music/Vocals
checkboxes to play the instrumental, the acapella, or both), **keyboard transport** (Space/F8
play-pause, ←/→ seek ±5 s, F7/F9 prev/next when the OS sends them as F-keys), Roboto Serif font,
crescendo-hairpin wordmark, volume trailing-fill.

Palette (default): bg `#1D2128`, text `#F4F2F2`, components `#215E61` (teal), accent `#FF9E20` (orange).

## Open / pending work

- **Custom in-memory engine — DONE** (replaced the rodio `Player`/`Decoder` streaming chain). This is
  the "do the engine once" investment that unlocked both features below. See the `audio.rs` module-map
  entry. **Sound quality/correctness is user-verified only** (can't hear here): scratch feel, reverse
  audio, crossfade smoothness, bass-swap, EQ.
- **Turntable scratch — DONE.** Drag the spinning-vinyl visualizer (Now Playing → Visual: Spinning
  vinyl). `app::handle_scratch` maps the pointer's angular velocity around the record to a playback-rate
  multiplier (one 33⅓ rev ≈ 1.8 s ⇒ natural spin = 1.0×): drag backward → reverse, hold still → freeze.
  Engine side: `scratch_begin/set_scratch_rate/scratch_end` drive the front deck's read head (advances
  even while paused), lightly slewed to cut zipper noise. Release resumes normal playback from the head.
- **Club crossfade + bass-swap — DONE.** Now Playing → **Crossfade** menu (Off / 3 / 6 / 10 s, persisted
  as `Library.crossfade_secs`). Applies on auto-advance (pre-fired ~crossfade-secs before the end, once
  per track via `crossfade_fired`) and on the Next button; direct plays (double-click, album, prev) are
  hard cuts. Engine loads the incoming track into the other deck at gain 0 → 1 while the outgoing ramps
  1 → 0, with a per-deck low-shelf (`CROSSFADE_BASS_*`) rolling bass off the outgoing and in on the
  incoming. Position/now-playing switch to the incoming track when the fade starts (DJ-deck behaviour).
- **Possible follow-ups if the user dislikes the feel:** gains are *linear* (a mid-fade peak can clip →
  clamped) — switch to equal-power (sin/cos) curves if it sounds dippy/hot; decode is *synchronous* on
  the calling thread (~0.1–0.5 s UI hitch per track change; audio thread is unaffected so nothing
  glitches) — move to a background decode thread + the already-present Load `seq` guard if the hitch
  bothers; scratch rate mapping constant (1.8 s/rev) and slew factor (0.35) are tunable.

## Conventions

- Match surrounding code style; comments explain *why*, not *what*.
- Commit only when asked. End commit messages with:
  `Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>`
- After edits, prefer one `cargo build` to catch errors; then release-build + bundle + relaunch to
  verify visually. Watch for warnings (we keep it warning-clean).
- The user likes to be asked about preferences on non-trivial features before building, and values
  honesty about what can't be verified here (audio).

// Crescendo — a minimal, fast, native cross-platform music player.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod bark;
mod library;
mod menu;
mod separate;
mod theme;
mod viz;

use app::CrescendoApp;
use std::path::{Path, PathBuf};

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Headless smoke test: `crescendo --check <folder>` scans the folder and
    // decodes the first track, then exits. No window. Useful for CI / sanity.
    if args.get(1).map(|s| s.as_str()) == Some("--check") {
        std::process::exit(run_check(args.get(2).map(PathBuf::from)));
    }

    // `crescendo --howl <in.wav> <out.wav>` runs the howl effect over a file.
    if args.get(1).map(|s| s.as_str()) == Some("--howl") {
        std::process::exit(run_howl(
            args.get(2).map(PathBuf::from),
            args.get(3).map(PathBuf::from),
        ));
    }

    // `crescendo --separate <in> [out.wav]` runs AI vocal removal on one
    // file, writes the instrumental WAV, and prints a vocal-band energy check.
    if args.get(1).map(|s| s.as_str()) == Some("--separate") {
        std::process::exit(run_separate(
            args.get(2).map(PathBuf::from),
            args.get(3).map(PathBuf::from),
        ));
    }

    // Optional: `crescendo /path/to/music` scans that folder on startup,
    // skipping the picker. Handy for launching straight into a library.
    let initial_folder = args.get(1).map(PathBuf::from).filter(|p| p.is_dir());

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Crescendo")
        .with_inner_size([900.0, 620.0])
        .with_min_inner_size([560.0, 400.0])
        .with_app_id("com.crescendo.player")
        // Unified title bar: our content (incl. the Options button) draws into
        // the title bar area at full opacity. `titlebar_shown(false)` makes the
        // title bar transparent (not hidden) so our dark background shows through
        // instead of an opaque macOS bar washing it out; traffic lights still
        // float over it, and the title text is hidden.
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false);

    // Set the taskbar / window icon at runtime (crescendo symbol) so it's correct
    // on Windows and Linux and when run unbundled; on macOS the Dock icon still
    // comes from the .app bundle.
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Crescendo",
        options,
        Box::new(move |cc| Ok(Box::new(CrescendoApp::new(cc, initial_folder)))),
    )
}

fn run_separate(input: Option<PathBuf>, output: Option<PathBuf>) -> i32 {
    let Some(input) = input.filter(|p| p.is_file()) else {
        eprintln!("usage: crescendo --separate <in-audio> [out.wav]");
        return 2;
    };
    let out = output.unwrap_or_else(|| input.with_extension("instrumental.wav"));

    // Decode + resample to the model's 44.1 kHz stereo.
    let (samples, ch, rate) = match audio::decode_pcm(&input) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("decode failed: {e}");
            return 1;
        }
    };
    let stereo = separate::to_model_stereo(&samples, ch, rate);
    println!(
        "decoded {} ({ch}ch @ {rate:.0} Hz) → {:.1}s @ 44.1k",
        input.display(),
        (stereo.len() / 2) as f64 / separate::MODEL_SR as f64
    );

    // Ensure model, then separate.
    let model = match separate::ensure_model(|d, t| {
        if t > 0 {
            eprint!("\rdownloading model {:>3}%", d * 100 / t);
        }
    }) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("model: {e}");
            return 1;
        }
    };
    let mut sep = match separate::Separator::load(&model) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("model load: {e}");
            return 1;
        }
    };

    let t0 = std::time::Instant::now();
    let instrumental = match sep.separate(&stereo, |p| eprint!("\rseparating {:>3}%", (p * 100.0) as u32)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("\nseparation failed: {e}");
            return 1;
        }
    };
    eprintln!("\rseparated in {:.1}s          ", t0.elapsed().as_secs_f64());

    // Sanity metrics: original vs instrumental vs estimated vocals (orig-inst).
    let rms = |v: &[f32]| (v.iter().map(|x| (x * x) as f64).sum::<f64>() / v.len().max(1) as f64).sqrt();
    let vocals: Vec<f32> = stereo
        .iter()
        .zip(&instrumental)
        .map(|(o, i)| o - i)
        .collect();
    println!(
        "RMS  original {:.4}  instrumental {:.4}  vocals(orig-inst) {:.4}",
        rms(&stereo),
        rms(&instrumental),
        rms(&vocals)
    );

    if let Err(e) = write_wav_stereo(&out, &instrumental, separate::MODEL_SR as u32) {
        eprintln!("write {}: {e}", out.display());
        return 1;
    }
    let voc_path = out.with_extension("vocals.wav");
    let _ = write_wav_stereo(&voc_path, &vocals, separate::MODEL_SR as u32);
    println!("wrote {}\n      {}", out.display(), voc_path.display());
    0
}

fn run_howl(input: Option<PathBuf>, output: Option<PathBuf>) -> i32 {
    let (Some(input), Some(output)) = (input, output) else {
        eprintln!("usage: crescendo --howl <in.wav> <out.wav>");
        return 2;
    };
    let (samples, sr) = match read_wav_stereo(&input) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("read {}: {e}", input.display());
            return 1;
        }
    };
    let mut fx = audio::HowlFx::new(sr as f32);
    let mut out = samples.clone();
    let mut i = 0;
    while i + 1 < out.len() {
        let (mut l, mut r) = (out[i], out[i + 1]);
        fx.process(&mut l, &mut r);
        out[i] = l.clamp(-1.0, 1.0);
        out[i + 1] = r.clamp(-1.0, 1.0);
        i += 2;
    }
    if let Err(e) = write_wav_stereo(&output, &out, sr) {
        eprintln!("write {}: {e}", output.display());
        return 1;
    }
    println!("wrote {}", output.display());
    0
}

/// Minimal 16-bit PCM stereo WAV reader (matches `write_wav_stereo`).
fn read_wav_stereo(path: &Path) -> std::io::Result<(Vec<f32>, u32)> {
    let bytes = std::fs::read(path)?;
    let err = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(err("not a WAV"));
    }
    let sr = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    // Find the "data" chunk.
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let body = pos + 8;
        if id == b"data" {
            let end = (body + size).min(bytes.len());
            let mut out = Vec::with_capacity((end - body) / 2);
            let mut i = body;
            while i + 1 < end {
                out.push(i16::from_le_bytes([bytes[i], bytes[i + 1]]) as f32 / 32767.0);
                i += 2;
            }
            return Ok((out, sr));
        }
        pos = body + size + (size & 1);
    }
    Err(err("no data chunk"))
}

/// Minimal 16-bit PCM stereo WAV writer.
fn write_wav_stereo(path: &Path, interleaved: &[f32], sr: u32) -> std::io::Result<()> {
    use std::io::Write;
    let n = interleaved.len();
    let data_bytes = (n * 2) as u32; // 2 bytes/sample
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_bytes).to_le_bytes())?;
    f.write_all(b"WAVE")?;
    f.write_all(b"fmt ")?;
    f.write_all(&16u32.to_le_bytes())?; // PCM chunk size
    f.write_all(&1u16.to_le_bytes())?; // PCM
    f.write_all(&2u16.to_le_bytes())?; // stereo
    f.write_all(&sr.to_le_bytes())?;
    f.write_all(&(sr * 4).to_le_bytes())?; // byte rate = sr * ch * bytes
    f.write_all(&4u16.to_le_bytes())?; // block align = ch * bytes
    f.write_all(&16u16.to_le_bytes())?; // bits/sample
    f.write_all(b"data")?;
    f.write_all(&data_bytes.to_le_bytes())?;
    for &s in interleaved {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        f.write_all(&v.to_le_bytes())?;
    }
    f.flush()
}

fn run_check(folder: Option<PathBuf>) -> i32 {
    let Some(folder) = folder.filter(|p| p.is_dir()) else {
        eprintln!("usage: crescendo --check <folder>");
        return 2;
    };
    let tracks = library::scan_folder(&folder);
    println!("scanned {}: {} tracks", folder.display(), tracks.len());
    for t in &tracks {
        println!(
            "  {} — {} [{} / {:.1}s]",
            t.title, t.artist, t.album, t.duration
        );
    }
    let Some(first) = tracks.first() else {
        eprintln!("no audio files found");
        return 1;
    };
    // Decode the first track to PCM headlessly (no audio device needed).
    match audio::decode_check(&first.path) {
        Ok(dur) => {
            println!("decode OK: {} ({:.1}s of PCM)", first.path.display(), dur);
            0
        }
        Err(e) => {
            eprintln!("decode FAILED: {e}");
            1
        }
    }
}

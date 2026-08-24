// Crescendo — a minimal, fast, native cross-platform music player.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod library;
mod menu;
mod theme;
mod viz;

use app::CrescendoApp;
use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Headless smoke test: `crescendo --check <folder>` scans the folder and
    // decodes the first track, then exits. No window. Useful for CI / sanity.
    if args.get(1).map(|s| s.as_str()) == Some("--check") {
        std::process::exit(run_check(args.get(2).map(PathBuf::from)));
    }

    // Optional: `crescendo /path/to/music` scans that folder on startup,
    // skipping the picker. Handy for launching straight into a library.
    let initial_folder = args.get(1).map(PathBuf::from).filter(|p| p.is_dir());

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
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
            .with_title_shown(false),
        ..Default::default()
    };

    eframe::run_native(
        "Crescendo",
        options,
        Box::new(move |cc| Ok(Box::new(CrescendoApp::new(cc, initial_folder)))),
    )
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
    match audio::AudioPlayer::new() {
        Ok(mut player) => match player.play_file(&first.path) {
            Ok(()) => {
                std::thread::sleep(std::time::Duration::from_millis(400));
                println!("decode OK: {} (pos {:.2}s)", first.path.display(), player.position());
                0
            }
            Err(e) => {
                eprintln!("decode FAILED: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("audio init FAILED: {e}");
            1
        }
    }
}

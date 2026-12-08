#![forbid(unsafe_code)]

mod desktop;

use lanreading::{APP_ID, APP_NAME, comic::Comic, flatpak::in_application_sandbox};
use std::{ffi::OsStr, path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    if lanreading::process::disable_core_dumps().is_err() {
        eprintln!("Could not disable reader core dumps.");
        return ExitCode::FAILURE;
    }
    let mut args = std::env::args_os().skip(1);
    let mut first = args.next();
    if first.as_deref() == Some(OsStr::new("--benchmark-cache")) {
        let scenario = args
            .next()
            .as_deref()
            .and_then(desktop::CacheExperiment::parse);
        let path = args.next().map(PathBuf::from);
        let (Some(scenario), Some(path), None) = (scenario, path, args.next()) else {
            eprintln!("Usage: lanreading --benchmark-cache roundtrip|jumps COMIC");
            return ExitCode::from(2);
        };
        if let Err(error) = scenario.run(&path) {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if first.as_deref() == Some(OsStr::new("--check")) {
        let (Some(path), None) = (args.next(), args.next()) else {
            eprintln!("Usage: lanreading --check COMIC_OR_IMAGE_FOLDER");
            return ExitCode::from(2);
        };
        let comic = match Comic::open(&PathBuf::from(path)) {
            Ok(comic) => comic,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        };
        for index in 0..comic.page_count() {
            if let Err(error) = comic.read_page_fitted(index, [1; 2]) {
                eprintln!("Page {} — {error}", comic.source_page(index) + 1);
                return ExitCode::FAILURE;
            }
        }
        println!("Verified {} image pages.", comic.page_count());
        return ExitCode::SUCCESS;
    }
    if first.as_deref() == Some(OsStr::new("--version")) {
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if first.as_deref() == Some(OsStr::new("--help")) {
        println!(
            "{APP_NAME}\n\nUsage: lanreading [COMIC_OR_IMAGE_FOLDER]\n       lanreading --check COMIC_OR_IMAGE_FOLDER\n       lanreading --version\n\nStart the desktop reader through Flatpak.\nUse --check for automated tests or troubleshooting. Reader reports page failures as they occur.\nPrivate sessions are the default. No reading history or thumbnails are saved."
        );
        return ExitCode::SUCCESS;
    }
    if !in_application_sandbox() {
        eprintln!("Start the desktop reader with `flatpak run {APP_ID}`.");
        return ExitCode::FAILURE;
    }
    let cache_mode = match first.as_deref().and_then(|arg| arg.to_str()) {
        Some("--native-cache") => Some(desktop::CacheMode::Native),
        Some("--viewport-cache") => Some(desktop::CacheMode::Viewport),
        _ => None,
    };
    if cache_mode.is_some() {
        first = args.next();
    }
    let mut options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_decorations(false)
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([680.0, 420.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    // On GNOME this selects Mailbox, which avoids intermittent FIFO repaint stalls.
    options.wgpu_options.surface.present_mode = wgpu::PresentMode::AutoNoVsync;
    let result = eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            Ok(Box::new(desktop::ReaderApp::new(
                &cc.egui_ctx,
                first.map(PathBuf::from),
                cache_mode,
            )))
        }),
    );
    if let Err(error) = result {
        let message = match error {
            eframe::Error::Winit(_) | eframe::Error::WinitEventLoop(_) => {
                "Could not open the reader window. Start LANReading from a Wayland session."
            }
            eframe::Error::Wgpu(_) => "Could not initialize the Vulkan renderer.",
            _ => "Could not start the desktop reader.",
        };
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

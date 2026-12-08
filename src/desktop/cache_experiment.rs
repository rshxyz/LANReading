use super::{CacheMode, PAGE_CACHE_BYTES, Preload, ReaderApp, Rendered};
use eframe::egui::{self, Vec2};
use lanreading::{Error, comic::Comic};
use std::{
    ffi::OsStr,
    path::Path,
    thread,
    time::{Duration, Instant},
};

const VIEWPORT: Vec2 = Vec2::new(1600.0, 1024.0);
const TURN_INTERVAL: Duration = Duration::from_millis(250);
const MODES: [CacheMode; 2] = [CacheMode::Native, CacheMode::Viewport];

#[derive(Debug, thiserror::Error)]
pub enum BenchmarkError {
    #[error(transparent)]
    Comic(#[from] Error),
    #[error("Page {number} could not be rendered. {reason}")]
    Page { number: usize, reason: String },
    #[error("{0}")]
    Run(&'static str),
}

pub enum CacheExperiment {
    RoundTrip,
    Jumps,
}

impl CacheExperiment {
    pub fn parse(name: &OsStr) -> Option<Self> {
        match name.to_str()? {
            "roundtrip" => Some(Self::RoundTrip),
            "jumps" => Some(Self::Jumps),
            _ => None,
        }
    }

    pub fn run(&self, path: &Path) -> Result<(), BenchmarkError> {
        match self {
            Self::RoundTrip => roundtrip(path),
            Self::Jumps => jumps(path),
        }
    }
}

struct Trial {
    ctx: egui::Context,
    app: ReaderApp,
    pages: usize,
}

impl Trial {
    fn open(path: &Path, mode: CacheMode) -> Result<Self, BenchmarkError> {
        let comic = Comic::open(path)?;
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.library_view = false;
        app.cache_override = Some(mode);
        app.preload = Preload::EntireComic;
        app.skip_unsupported_media = true;
        let pages = comic.page_count();
        app.show_comic(comic);
        Ok(Self { ctx, app, pages })
    }

    fn frame(&mut self) {
        let mut output = self.ctx.run_ui(
            egui::RawInput {
                max_texture_side: Some(8192),
                ..Default::default()
            },
            |_| {
                self.app.poll_page(&self.ctx, PAGE_CACHE_BYTES);
                self.app.queue_pages(&self.ctx, VIEWPORT);
            },
        );
        output.textures_delta.clear();
    }

    fn ready(&self) -> Result<bool, BenchmarkError> {
        let index = self.app.position.page;
        match self.app.textures.get(&index) {
            Some(Rendered::Error(error)) => Err(BenchmarkError::Page {
                number: self
                    .app
                    .comic
                    .as_ref()
                    .map_or(index + 1, |comic| comic.source_page(index) + 1),
                reason: error.to_string(),
            }),
            Some(page) => Ok(page.fits(self.app.plan.target(index), false)),
            None => Ok(false),
        }
    }

    fn wait_for_sharp(&mut self) -> Result<(), BenchmarkError> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.ready()? {
            self.frame();
            if Instant::now() >= deadline {
                return Err(BenchmarkError::Run(
                    "Page did not reach reading resolution in time.",
                ));
            }
            thread::sleep(Duration::from_micros(900));
        }
        Ok(())
    }

    fn mib(&self) -> Result<f64, BenchmarkError> {
        let bytes = self.app.cached_page_bytes();
        if bytes > PAGE_CACHE_BYTES {
            return Err(BenchmarkError::Run(
                "The page cache exceeded its memory limit.",
            ));
        }
        Ok(bytes as f64 / 1_048_576.0)
    }

    fn pace(&mut self, until: Instant) {
        while Instant::now() < until && self.app.pages.is_some() {
            self.frame();
            thread::sleep(Duration::from_micros(900));
        }
        thread::sleep(until.saturating_duration_since(Instant::now()));
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn roundtrip(path: &Path) -> Result<(), BenchmarkError> {
    println!(
        "mode,trial,direction,pages,turns,immediate,first_image_ms,p95_wait_ms,peak_textures_mib"
    );
    for repeat in 0..3 {
        // Rotate the order to distribute environmental load across variants.
        for &mode in MODES.iter().cycle().skip(repeat).take(MODES.len()) {
            let mut trial = Trial::open(path, mode)?;
            if trial.pages < 2 {
                return Err(BenchmarkError::Run(
                    "The round-trip benchmark requires at least two pages.",
                ));
            }
            let began = Instant::now();
            trial.frame();
            trial.wait_for_sharp()?;
            let first = ms(began.elapsed());
            for forward in [true, false] {
                let direction = if forward { "forward" } else { "backward" };
                let mut hits = 0;
                let mut peak = trial.mib()?;
                let mut waits = Vec::with_capacity(trial.pages - 1);
                let mut turn_at = Instant::now();
                for distance in 1..trial.pages {
                    trial.pace(turn_at + TURN_INTERVAL);
                    turn_at = Instant::now();
                    trial.app.step(forward);
                    let expected = if forward {
                        distance
                    } else {
                        trial.pages - 1 - distance
                    };
                    if trial.app.position.page != expected {
                        return Err(BenchmarkError::Run(
                            "Could not turn to the expected benchmark page.",
                        ));
                    }
                    if trial.ready()? {
                        hits += 1;
                        waits.push(0.0);
                        trial.frame();
                    } else {
                        trial.wait_for_sharp()?;
                        waits.push(ms(turn_at.elapsed()));
                    }
                    peak = peak.max(trial.mib()?);
                }
                waits.sort_by(f64::total_cmp);
                let turns = waits.len();
                let p95 = waits[(turns * 95).div_ceil(100) - 1];
                println!(
                    "{mode:?},{},{direction},{},{turns},{hits},{first:.2},{p95:.2},{peak:.2}",
                    repeat + 1,
                    trial.pages
                );
            }
        }
    }
    Ok(())
}

fn jumps(path: &Path) -> Result<(), BenchmarkError> {
    println!("mode,pages,event,target,first_ms,sharp_ms,fill_s,sharp_count,sharp_mib");
    for mode in MODES {
        let mut trial = Trial::open(path, mode)?;
        let started = Instant::now();
        trial.frame();
        trial.wait_for_sharp()?;
        let first = ms(started.elapsed());
        let deadline = started + Duration::from_secs(1200);
        while trial.app.pages.is_some() {
            trial.frame();
            if Instant::now() >= deadline {
                return Err(BenchmarkError::Run(
                    "The page cache did not finish loading in time.",
                ));
            }
            thread::sleep(Duration::from_millis(1));
        }
        let fill_seconds = started.elapsed().as_secs_f64();
        let sharp = trial.mib()?;
        println!(
            "{mode:?},{},warm,1,{first:.2},{first:.2},{fill_seconds:.2},{},{sharp:.2}",
            trial.pages,
            trial.app.textures.len()
        );
        let last = trial.pages - 1;
        for page in [last * 7 / 10, last, last / 4, last / 2, 0] {
            let start = Instant::now();
            trial.app.set_page(page);
            trial.frame();
            let immediate = matches!(trial.app.textures.get(&page), Some(Rendered::Image(..)));
            trial.wait_for_sharp()?;
            let sharp_ms = ms(start.elapsed());
            let first_ms = if immediate { 0.0 } else { sharp_ms };
            let sharp = trial.mib()?;
            println!(
                "{mode:?},{},jump,{},{first_ms:.2},{sharp_ms:.2},,{},{sharp:.2}",
                trial.pages,
                page + 1,
                trial.app.textures.len()
            );
        }
        if mode != CacheMode::Native {
            let previous = trial.app.plan.bounds;
            trial.app.zoom = 2.0;
            let start = Instant::now();
            trial.frame();
            let immediate = matches!(trial.app.textures.get(&0), Some(Rendered::Image(..)));
            if trial.app.plan.bounds[1] <= previous[1] {
                return Err(BenchmarkError::Run(
                    "Zoom did not increase the benchmark render size.",
                ));
            }
            trial.wait_for_sharp()?;
            let sharp_ms = ms(start.elapsed());
            let first_ms = if immediate { 0.0 } else { sharp_ms };
            let sharp = trial.mib()?;
            println!(
                "{mode:?},{},zoom,1,{first_ms:.2},{sharp_ms:.2},,{},{sharp:.2}",
                trial.pages,
                trial.app.textures.len()
            );
        }
    }
    Ok(())
}

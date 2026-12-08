use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Align2, AtomExt, Button, CentralPanel, ColorImage, ComboBox, Key, Layout, Panel,
    RichText, ScrollArea, TextureHandle, TextureOptions, Vec2,
};
use lanreading::{
    APP_NAME, Error, Result,
    comic::{
        Comic, MAX_IMAGE_SIDE, MAX_RASTER_SIDE, PageRaster, RasterTarget, Scaler, fitted_dimensions,
    },
    decoder::DecoderLimit,
    library::{self, Entry, Folder, Scan, ScanScope, Sort},
    reading::Position,
    state::{self, LibraryIndex, ReadingProgress},
};
use rustix::rand::{GetRandomFlags, getrandom};
use serde::{Deserialize, Serialize};

mod cache_experiment;
mod file_picker;
mod library_view;
mod progress;
mod scaler_benchmark;
mod window_bar;
pub use cache_experiment::CacheExperiment;
use file_picker::FilePicker;
use library_view::{COVER_SIDE, LibraryColumn, LibraryView, default_columns};
use progress::ProgressWrite;
use scaler_benchmark::{BenchmarkSettings, ScalerBenchmark};

struct Job<T>(mpsc::Receiver<T>);

impl<T: Send + 'static> Job<T> {
    fn start(ctx: &egui::Context, f: impl FnOnce() -> T + Send + 'static) -> Self {
        let ctx = ctx.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
        Self(rx)
    }

    fn poll(slot: &mut Option<Self>) -> Option<Result<T>> {
        let result = slot.as_ref()?.ready()?;
        *slot = None;
        Some(result)
    }

    fn ready(&self) -> Option<Result<T>> {
        match self.0.try_recv() {
            Ok(value) => Some(Ok(value)),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(Error::Worker)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Fit {
    #[default]
    Page,
    Width,
    Actual,
}

impl Fit {
    fn label(self) -> &'static str {
        match self {
            Self::Page => "Fit page",
            Self::Width => "Fit width",
            Self::Actual => "Actual size",
        }
    }

    fn scale(self, view: Vec2, extent: Vec2, pixel_ratio: f32) -> f32 {
        let actual_size = pixel_ratio.recip();
        let scale = match self {
            Self::Page => (view.x / extent.x).min(view.y / extent.y),
            Self::Width => view.x / extent.x,
            Self::Actual => actual_size,
        };
        scale.min(actual_size)
    }
}

fn fit_combo(ui: &mut egui::Ui, id: &str, fit: &mut Fit) -> egui::Response {
    ComboBox::from_id_salt(id)
        .width(78.0)
        .selected_text(fit.label())
        .show_ui(ui, |ui| {
            for option in [Fit::Page, Fit::Width, Fit::Actual] {
                ui.selectable_value(fit, option, option.label());
            }
        })
        .response
}

fn page_jump(ui: &mut egui::Ui, page: &mut usize, count: usize) -> bool {
    // Keep short comics aligned with three-digit totals and grow only for longer comics.
    let digits = "8".repeat(count.max(999).ilog10() as usize + 1);
    let spacing = ui.spacing();
    let interact_size = spacing.interact_size;
    let padding = 2.0 * spacing.button_padding.x;
    let page_width = toolbar_text_width(
        ui,
        &format!("Page {digits}"),
        ui.style().drag_value_text_style.clone(),
    ) + padding;
    let page_size = egui::vec2(page_width.ceil().max(interact_size.x), interact_size.y);
    let total_width = toolbar_text_width(ui, &format!("of {digits}"), egui::TextStyle::Body);
    let total_size = egui::vec2(total_width.ceil(), interact_size.y);

    let changed = if count == 0 {
        ui.add_sized(page_size, egui::Label::new("Page —").halign(Align::Min));
        false
    } else {
        ui.add(
            egui::DragValue::new(page)
                .range(1..=count)
                .prefix("Page ".atom_grow(true).atom_align(Align2::LEFT_CENTER))
                .min_size(page_size)
                .clip_text(true),
        )
        .changed()
    };
    ui.allocate_ui_with_layout(total_size, Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_size(total_size);
        if count > 0 {
            ui.add(egui::Label::new(format!("of {count}")).extend());
        }
    });
    changed
}

const DEFAULT_ZOOM: f32 = 1.0;
const MISSING_PAGE_SIDE: f32 = 300.0;

fn zoom_in(zoom: f32) -> f32 {
    // The display caps zoom once it knows the page dimensions.
    (zoom * 1.2).min(MAX_IMAGE_SIDE as f32)
}

fn cap_zoom(ctx: &egui::Context, zoom: &mut f32, limit: f32) {
    if *zoom > limit {
        *zoom = limit;
        ctx.request_repaint();
    }
}

fn zoom_controls(ui: &mut egui::Ui, zoom: &mut f32) -> bool {
    let label = format!("{:.0}%", *zoom * 100.0);
    let width: f32 = ["−", &label, "+"]
        .into_iter()
        .map(|label| toolbar_text_width(ui, label, egui::TextStyle::Button))
        .sum();
    let spacing = ui.spacing();
    let width = width + 6.0 * spacing.button_padding.x + 2.0 * spacing.item_spacing.x;
    let size = egui::vec2(width, spacing.interact_size.y);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        if ui.button("−").on_hover_text("Zoom out").clicked() {
            *zoom = (*zoom / 1.2).max(0.25);
        }
        let reset = ui
            .button(format!("{:.0}%", *zoom * 100.0))
            .on_hover_text("Reset zoom")
            .clicked();
        if reset {
            *zoom = DEFAULT_ZOOM;
        }
        if ui.button("+").on_hover_text("Zoom in").clicked() {
            *zoom = zoom_in(*zoom);
        }
        reset
    })
    .inner
}

const SCALER_MENU_ORDER: [Scaler; Scaler::ALL.len()] = [
    Scaler::Lanczos3,
    Scaler::Triangle,
    Scaler::Hermite,
    Scaler::Mitchell,
    Scaler::CatmullRom,
];

fn scaler_combo(ui: &mut egui::Ui, id: &str, prefix: &str, scaler: &mut Scaler) -> egui::Response {
    ComboBox::from_id_salt(id)
        .selected_text(format!("{prefix}{}", scaler.label()))
        .show_ui(ui, |ui| {
            for option in SCALER_MENU_ORDER {
                ui.selectable_value(scaler, option, option.label());
            }
        })
        .response
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Preload {
    Off,
    Five,
    Ten,
    Twenty,
    #[default]
    EntireComic,
}

impl Preload {
    fn cached_range(self, visible: &Range<usize>, pages: usize) -> Range<usize> {
        let radius = match self {
            Self::Off => return visible.clone(),
            Self::Five => 5,
            Self::Ten => 10,
            Self::Twenty => 20,
            Self::EntireComic => return 0..pages,
        };
        visible.start.saturating_sub(radius)..(visible.end + radius).min(pages)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "Preload off",
            Self::Five => "Preload 5",
            Self::Ten => "Preload 10",
            Self::Twenty => "Preload 20",
            Self::EntireComic => "Full comic",
        }
    }
}

const PRELOAD_OPTIONS: [(Preload, &str); 5] = [
    (Preload::Off, "No preloading"),
    (Preload::Five, "5 pages each way"),
    (Preload::Ten, "10 pages each way"),
    (Preload::Twenty, "20 pages each way"),
    (Preload::EntireComic, "Full comic"),
];
const PAGE_CACHE_BYTES: usize = 512 * 1024 * 1024;
const TEXTURE_SETTLE_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMode {
    Native,
    Viewport,
}

impl CacheMode {
    fn uses_precise_viewport(self, fit: Fit) -> bool {
        self != Self::Native && fit != Fit::Actual
    }
}

#[derive(Clone, Copy, PartialEq)]
struct ReaderViewport {
    size: Vec2,
    pixel_ratio: f32,
    max_side: u32,
    mode: CacheMode,
}

struct HeaderLayout {
    title_height: f32,
    bars_visible: bool,
    benchmark_viewport: Option<ReaderViewport>,
}

impl ReaderViewport {
    fn new(ctx: &egui::Context, size: Vec2, mode: CacheMode) -> Self {
        Self {
            size: size.max(Vec2::splat(1.0)),
            pixel_ratio: ctx.pixels_per_point(),
            max_side: ctx
                .input(|input| input.max_texture_side)
                .clamp(1, MAX_RASTER_SIDE as usize) as u32,
            mode,
        }
    }

    fn limit(self, pixels: f32) -> u32 {
        (pixels.ceil() as u32).clamp(1, self.max_side)
    }

    fn bounds(self, fit: Fit, zoom: f32) -> [u32; 2] {
        let physical = reader_view_size(self.size) * (self.pixel_ratio * zoom);
        match (self.mode, fit) {
            (CacheMode::Native, _) | (_, Fit::Actual) => [self.max_side; 2],
            (_, Fit::Page) => [self.limit(physical.x), self.limit(physical.y)],
            (_, Fit::Width) => [self.limit(physical.x), self.max_side],
        }
    }

    fn spread_bounds(self, fit: Fit, zoom: f32, sizes: [Vec2; 2]) -> [[u32; 2]; 2] {
        let [first, second] = sizes;
        let extent = Vec2::new(first.x + second.x, first.y.max(second.y));
        let requested = zoom * fit.scale(reader_view_size(self.size), extent, self.pixel_ratio);
        let maximum = self.source_scale(first).min(self.source_scale(second));
        let scale = requested.min(maximum) * self.pixel_ratio;
        sizes.map(|size| [self.limit(size.x * scale), self.limit(size.y * scale)])
    }

    fn source_scale(self, original: Vec2) -> f32 {
        let [width, height] =
            fitted_dimensions([original.x as u32, original.y as u32], [self.max_side; 2]);
        texture_display_scale(
            Vec2::new(width as f32, height as f32),
            original,
            self.pixel_ratio,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PagePlan {
    bounds: [u32; 2],
    max_side: u32,
    scaler: Scaler,
    spread: Option<(usize, [[u32; 2]; 2])>,
}

impl PagePlan {
    fn target(self, index: usize) -> RasterTarget {
        let bounds = self
            .spread
            .and_then(|(start, targets)| targets.get(index.checked_sub(start)?).copied())
            .unwrap_or(self.bounds);
        RasterTarget::Viewport {
            bounds,
            max_side: self.max_side,
            scaler: self.scaler,
        }
    }
}

impl Default for PagePlan {
    fn default() -> Self {
        Self {
            bounds: [MAX_RASTER_SIDE; 2],
            max_side: MAX_RASTER_SIDE,
            scaler: Scaler::default(),
            spread: None,
        }
    }
}

fn preload_order(visible: &Range<usize>, cached: Range<usize>) -> impl Iterator<Item = usize> {
    let span = (visible.start - cached.start).max(cached.end - visible.end);
    let visible = visible.clone();
    visible.clone().chain(
        (0..span)
            .flat_map(move |distance| {
                let ahead = visible.end + distance;
                let behind = visible.start.checked_sub(distance + 1);
                [
                    (ahead < cached.end).then_some(ahead),
                    behind.filter(|page| *page >= cached.start),
                ]
            })
            .flatten(),
    )
}

fn preload_priority(visible: &Range<usize>, page: usize) -> (usize, bool) {
    if page < visible.start {
        (visible.start - page, true)
    } else {
        (page.saturating_sub(visible.end.saturating_sub(1)), false)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HiddenBars {
    navigation: bool,
    reader: bool,
    filename: bool,
}

impl HiddenBars {
    const ALL: Self = Self {
        navigation: true,
        reader: true,
        filename: true,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TopBar {
    Navigation,
    Reader,
    Filename,
}

impl TopBar {
    const ALL: [Self; 3] = [Self::Navigation, Self::Reader, Self::Filename];

    fn label(self) -> &'static str {
        match self {
            Self::Navigation => "Hide navigation bar in Reader",
            Self::Reader => "Hide Reader controls",
            Self::Filename => "Hide filename bar",
        }
    }

    fn hidden(self, bars: &mut HiddenBars) -> &mut bool {
        match self {
            Self::Navigation => &mut bars.navigation,
            Self::Reader => &mut bars.reader,
            Self::Filename => &mut bars.filename,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ReaderLayout {
    manga: bool,
    two_pages: bool,
    #[serde(rename = "fit")]
    default_fit: Fit,
    fullscreen: bool,
    hidden_bars: HiddenBars,
    preload: Preload,
    #[serde(rename = "scaler")]
    default_scaler: Scaler,
    source_sizing: bool,
    skip_unsupported_media: bool,
}

impl Default for ReaderLayout {
    fn default() -> Self {
        Self {
            manga: false,
            two_pages: false,
            default_fit: Fit::default(),
            fullscreen: false,
            hidden_bars: HiddenBars::default(),
            preload: Preload::default(),
            default_scaler: Scaler::Lanczos3,
            source_sizing: false,
            skip_unsupported_media: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    reader: ReaderLayout,
    library: LibrarySettings,
    privacy: PrivacySettings,
    benchmark: BenchmarkSettings,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LibrarySettings {
    sort: Sort,
    startup_folder: Option<PathBuf>,
    view: LibraryView,
    columns: BTreeSet<LibraryColumn>,
}

impl Default for LibrarySettings {
    fn default() -> Self {
        Self {
            sort: Sort::default(),
            startup_folder: None,
            view: LibraryView::List,
            columns: default_columns(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedData {
    Library,
    Progress,
}

impl SavedData {
    fn filename(self) -> &'static str {
        match self {
            Self::Library => "library.json",
            Self::Progress => "progress.json",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PrivacySettings {
    remember_library: bool,
    remember_reading_position: bool,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pending_cleanup: BTreeSet<SavedData>,
    thumbnail_view_enabled: bool,
    show_full_path: bool,
}

impl PrivacySettings {
    fn library_is_saved(&self) -> bool {
        self.remember_library && !self.pending_cleanup.contains(&SavedData::Library)
    }

    fn progress_is_saved(&self) -> bool {
        self.remember_reading_position && !self.pending_cleanup.contains(&SavedData::Progress)
    }
}

fn retry_saved_cleanup(
    locked: &state::SettingsLock,
    settings: &mut Settings,
    directory: Option<&Path>,
) -> Result<()> {
    let before = settings.privacy.pending_cleanup.len();
    if before == 0 {
        return Ok(());
    }
    let directory = directory.ok_or(Error::CleanupPending)?;
    settings
        .privacy
        .pending_cleanup
        .retain(|kind| state::remove(&directory.join(kind.filename())).is_err());
    if settings.privacy.pending_cleanup.len() < before {
        locked.save(settings).map_err(|_| Error::CleanupPending)?;
    }
    if settings.privacy.pending_cleanup.is_empty() {
        Ok(())
    } else {
        Err(Error::CleanupPending)
    }
}

fn finish_enabling_disk_saving(
    locked: &state::SettingsLock,
    settings: &mut Settings,
    kind: SavedData,
    path: &Path,
    data: &impl Serialize,
) -> Result<()> {
    // The committed settings still disable saving and schedule cleanup until this file is durable.
    state::save(path, data)?;
    settings.privacy.pending_cleanup.remove(&kind);
    locked.save(settings)
}

#[derive(Clone, Copy)]
enum Pick {
    Archive,
    ImageFolder,
    Library,
    Benchmark,
    BenchmarkFolder,
}

impl Pick {
    fn directory(self) -> bool {
        matches!(
            self,
            Self::ImageFolder | Self::Library | Self::BenchmarkFolder
        )
    }

    fn title(self) -> &'static str {
        match self {
            Self::Archive => "Open a comic",
            Self::ImageFolder => "Open a folder of images",
            Self::Library => "Add a library folder",
            Self::Benchmark => "Choose a comic to benchmark",
            Self::BenchmarkFolder => "Choose an image folder to benchmark",
        }
    }
}

#[derive(Clone)]
enum OpenSource {
    Selected(PathBuf),
    Library(Entry),
}

impl OpenSource {
    fn path(&self) -> &Path {
        match self {
            Self::Selected(path) => path,
            Self::Library(entry) => &entry.path,
        }
    }

    fn open(self) -> Result<Comic> {
        match self {
            Self::Selected(path) => Comic::open(&path),
            Self::Library(entry) => entry.open(),
        }
    }
}

enum Rendered {
    Image(RenderedPage),
    Error(Error),
}

struct RenderedPage {
    texture: TextureHandle,
    original: Vec2,
    requested_scaler: Scaler,
    downsampler: Option<Scaler>,
    elapsed: Duration,
}

impl Rendered {
    fn byte_size(&self) -> usize {
        match self {
            Self::Image(page) => page.texture.byte_size(),
            Self::Error(_) => 0,
        }
    }

    fn original_size(&self) -> Option<Vec2> {
        match self {
            Self::Image(page) => Some(page.original),
            Self::Error(_) => None,
        }
    }

    fn fits(&self, target: RasterTarget, exact: bool) -> bool {
        match self {
            Self::Image(page) => {
                let original = [page.original.x as u32, page.original.y as u32];
                let bounds = target.bounds_for(original);
                let wanted = fitted_dimensions(original, bounds).map(|side| side as usize);
                let minimum = page
                    .texture
                    .size()
                    .into_iter()
                    .zip(wanted)
                    .all(|(side, want)| side >= want && (!exact || side - want <= 2));
                minimum
                    && (page.downsampler.is_none()
                        || page.requested_scaler == target.scaler_for(original))
            }
            Self::Error(_) => true,
        }
    }

    fn details(&self) -> Option<String> {
        let Self::Image(page) = self else { return None };
        let [width, height] = page.texture.size();
        let ms = page.elapsed.as_secs_f64() * 1000.0;
        let downsampler = page.downsampler.map_or("Source", Scaler::label);
        Some(format!("{width} × {height} · {ms:.1} ms · {downsampler}"))
    }
}

struct PageImage {
    pixels: ColorImage,
    original: Vec2,
    downsampler: Option<Scaler>,
}

struct PageLoad {
    image: PageImage,
    elapsed: Duration,
}

impl PageLoad {
    fn read(comic: &Comic, page: usize, target: RasterTarget) -> Result<Self> {
        Self::decode(comic, page, target, false)
    }

    fn decode(comic: &Comic, page: usize, target: RasterTarget, retry: bool) -> Result<Self> {
        let start = Instant::now();
        let raster = if retry {
            comic.retry_page_raster(page, target)?
        } else {
            comic.read_page_raster(page, target)?
        };
        let elapsed = start.elapsed();
        Ok(Self {
            image: texture_from_raster(raster),
            elapsed,
        })
    }
}

type CoverResult = (u64, PathBuf, Result<PageImage>);

const COVER_CACHE_LIMIT: usize = 300;
const COVER_BATCH: usize = 10;

struct CoverJob {
    results: mpsc::Receiver<CoverResult>,
    stopped: Arc<AtomicBool>,
}

impl CoverJob {
    fn new(results: mpsc::Receiver<CoverResult>) -> Self {
        Self {
            results,
            stopped: Arc::new(AtomicBool::new(false)),
        }
    }

    fn start(ctx: &egui::Context, entries: Vec<Entry>, generation: u64) -> Self {
        let (sender, results) = mpsc::sync_channel(COVER_BATCH);
        let job = Self::new(results);
        let stopped = job.stopped.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            for entry in entries {
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
                let image = entry
                    .open()
                    .and_then(|comic| comic.read_page_fitted(0, [COVER_SIDE; 2]))
                    .map(texture_from_raster);
                if sender.send((generation, entry.path, image)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
            drop(sender);
            ctx.request_repaint();
        });
        job
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

impl Drop for CoverJob {
    fn drop(&mut self) {
        self.stop();
    }
}

fn cover_order<'a>(entries: &[&'a Entry], visible: Range<usize>) -> Vec<&'a Entry> {
    let visible = visible.start..visible.end.min(visible.start + COVER_CACHE_LIMIT);
    let before = (COVER_CACHE_LIMIT - visible.len()) / 2;
    let start = visible
        .start
        .saturating_sub(before)
        .min(entries.len().saturating_sub(COVER_CACHE_LIMIT));
    let end = (start + COVER_CACHE_LIMIT).min(entries.len());
    let mut order = entries[visible.clone()].to_vec();
    let mut next = entries[visible.end..end].iter();
    let mut previous = entries[start..visible.start].iter().rev();
    while order.len() < end - start {
        order.extend(next.next().copied());
        order.extend(previous.next().copied());
    }
    order
}

struct CachedCover {
    texture: Option<TextureHandle>,
    last_used: u64,
}

struct PageJob {
    generation: u64,
    index: usize,
    mode: CacheMode,
    target: RasterTarget,
    job: Job<Result<PageLoad>>,
}

struct LibraryScan {
    job: Job<Vec<(ScanScope, Result<Scan>)>>,
    forgotten_roots: BTreeSet<PathBuf>,
}

#[derive(Default)]
struct ScrollPageTurn {
    pending: Option<(bool, f64)>,
    swipe_counted: bool,
}

impl ScrollPageTurn {
    fn read(&mut self, input: &egui::InputState, allowed: [bool; 2]) -> Option<bool> {
        const DOUBLE_SCROLL_SECONDS: f64 = 0.9;
        if allowed == [false; 2] {
            self.pending = None;
        }
        let mut turn = None;
        for event in &input.events {
            let egui::Event::MouseWheel {
                unit,
                delta,
                phase,
                source,
                modifiers,
            } = event
            else {
                continue;
            };
            if *source == egui::MouseWheelSource::Momentum {
                continue;
            }
            let smooth = *unit == egui::MouseWheelUnit::Point;
            if smooth && *phase != egui::TouchPhase::Move {
                self.swipe_counted = false;
                if matches!(phase, egui::TouchPhase::End | egui::TouchPhase::Cancel) {
                    continue;
                }
            }
            if delta.y.abs() <= delta.x.abs() || (smooth && self.swipe_counted) {
                continue;
            }
            if smooth {
                self.swipe_counted = true;
            }
            let forward = delta.y < 0.0;
            let previous = self.pending.take();
            if turn.is_some()
                || *modifiers != egui::Modifiers::NONE
                || !allowed[usize::from(forward)]
            {
                continue;
            }
            if previous.is_some_and(|(direction, time)| {
                direction == forward && input.time - time <= DOUBLE_SCROLL_SECONDS
            }) {
                turn = Some(forward);
            } else {
                self.pending = Some((forward, input.time));
            }
        }
        turn
    }
}

pub struct ReaderApp {
    directory: Option<PathBuf>,
    settings_path: Option<PathBuf>,
    index: LibraryIndex,
    remember: bool,
    index_ok: bool,
    progress: Option<ReadingProgress>,
    session_positions: BTreeMap<PathBuf, usize>,
    progress_ok: bool,
    progress_due: Option<Instant>,
    pending_progress: BTreeMap<PathBuf, usize>,
    progress_write: Option<ProgressWrite>,
    cover_generation: u64,
    covers: BTreeMap<PathBuf, CachedCover>,
    cover_targets: Vec<Entry>,
    cover_job: Option<CoverJob>,
    entries: Vec<Entry>,
    roots: Vec<PathBuf>,
    snapshots: BTreeMap<PathBuf, Scan>,
    folders: Vec<Folder>,
    folder: Option<PathBuf>,
    startup_folder: Option<PathBuf>,
    query: String,
    sort: Sort,
    library_layout: LibraryView,
    thumbnail_view_enabled: bool,
    library_columns: BTreeSet<LibraryColumn>,
    library_view: bool,
    folders_dialog_open: bool,
    settings_open: bool,
    about: bool,
    benchmark: ScalerBenchmark,
    show_full_path: bool,
    confirm_clear: bool,
    notice: Option<String>,
    pending_scans: BTreeMap<PathBuf, PathBuf>,
    scan: Option<LibraryScan>,
    file_picker: Option<FilePicker>,
    comic: Option<Arc<Comic>>,
    open_source: Option<OpenSource>,
    reopen_page: Option<usize>,
    pending_open: Option<OpenSource>,
    opening: Option<PathBuf>,
    failed_open: Option<(PathBuf, Error)>,
    open: Option<Job<(u64, Result<Comic>)>>,
    generation: u64,
    pages: Option<PageJob>,
    page_failure: Option<(usize, Error)>,
    retry_page: Option<usize>,
    textures: BTreeMap<usize, Rendered>,
    cache_override: Option<CacheMode>,
    source_sizing: bool,
    skip_unsupported_media: bool,
    plan: PagePlan,
    plan_changed: Instant,
    preload: Preload,
    preload_blocked: Option<(usize, usize)>,
    position: Position,
    scroll_page_turn: ScrollPageTurn,
    jump: usize,
    manga: bool,
    default_fit: Fit,
    fit: Fit,
    default_scaler: Scaler,
    scaler: Scaler,
    zoom: f32,
    fullscreen: bool,
    hidden_bars: HiddenBars,
}

const TOOLBAR_SIDE_MARGIN: i8 = 8;
const TOOLBAR_VERTICAL_MARGIN: i8 = 3;
const TOOLBAR_ITEM_SPACING: f32 = 6.0;
const DIVIDER_SPACING: f32 = 1.0;
const SINGLE_ROW_TITLE_WIDTH: f32 = 1100.0;
const FOLDER_COMBO_WIDTH: f32 = 200.0;
const SAVE_LIBRARY_LABEL: &str = "Save library folders to disk";
const STARTUP_FOLDER_LABEL: &str = "Startup folder";
const HIDE_BENCHMARK_LABEL: &str = "Hide benchmark views";
const BENCHMARK_LIBRARY_LABEL: &str = "Benchmark Library";
const BENCHMARK_READER_LABEL: &str = "Benchmark Reader";

fn add_filename_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};

    let fonts: [(&str, &[u8]); 2] = [
        (
            "Noto Sans JP",
            include_bytes!("../assets/fonts/NotoSansJP-Regular.otf"),
        ),
        (
            "Noto Sans KR",
            include_bytes!("../assets/fonts/NotoSansKR-Regular.otf"),
        ),
    ];
    for (name, bytes) in fonts {
        let families = [FontFamily::Proportional, FontFamily::Monospace]
            .into_iter()
            .map(|family| InsertFontFamily {
                family,
                priority: FontPriority::Lowest,
            })
            .collect();
        ctx.add_font(FontInsert::new(
            name,
            FontData::from_static(bytes),
            families,
        ));
    }
}

impl ReaderApp {
    pub fn new(
        ctx: &egui::Context,
        startup: Option<PathBuf>,
        cache_override: Option<CacheMode>,
    ) -> Self {
        let settings_path = state::config_directory()
            .ok()
            .map(|path| path.join("settings.json"));
        let mut app = Self::with_storage(ctx, startup, state::data_directory().ok(), settings_path);
        app.cache_override = cache_override;
        app
    }

    fn with_storage(
        ctx: &egui::Context,
        startup: Option<PathBuf>,
        directory: Option<PathBuf>,
        settings_path: Option<PathBuf>,
    ) -> Self {
        add_filename_fonts(ctx);
        let locked = settings_path
            .as_deref()
            .map(|path| state::lock_settings(path, false))
            .transpose()
            .map(Option::flatten);
        let settings: Result<Settings> = match &locked {
            Ok(Some(locked)) => locked.load().map(Option::unwrap_or_default),
            Ok(None) => Ok(Settings::default()),
            Err(_) => Err(Error::State),
        };
        let mut notice = settings.as_ref().err().map(ToString::to_string);
        let mut settings = settings.unwrap_or_default();
        if let Ok(Some(locked)) = &locked
            && let Err(error) = retry_saved_cleanup(locked, &mut settings, directory.as_deref())
        {
            notice = Some(error.to_string());
        }
        let index = directory.as_ref().map(|p| {
            if !settings.privacy.library_is_saved() {
                return Ok(None);
            }
            let index =
                state::load_optional::<LibraryIndex>(&p.join(SavedData::Library.filename()))?;
            if let Some(index) = &index {
                library::check_root_count(&index.roots)?;
            }
            Ok::<_, Error>(index)
        });
        let index_ok = matches!(index, Some(Ok(_)));
        let progress = directory.as_ref().map(|p| {
            if !settings.privacy.progress_is_saved() {
                return Ok(None);
            }
            state::load_optional::<ReadingProgress>(&p.join(SavedData::Progress.filename()))
        });
        let progress_ok = matches!(progress, Some(Ok(_)));
        if let Some(error) = index
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .or_else(|| progress.as_ref().and_then(|result| result.as_ref().err()))
        {
            notice.get_or_insert_with(|| error.to_string());
        }
        drop(locked);
        let index = index.and_then(|s| s.ok()).flatten();
        let progress = progress.and_then(|s| s.ok()).flatten();
        let remember = index.is_some();
        let index = index.unwrap_or_default();
        let thumbnail_view_enabled = settings.privacy.thumbnail_view_enabled;
        let roots = index.roots.clone();
        let startup_folder = settings
            .library
            .startup_folder
            .filter(|folder| roots.iter().any(|root| folder.starts_with(root)));
        let mut app = Self {
            directory,
            settings_path,
            remember,
            index_ok,
            index,
            progress,
            session_positions: BTreeMap::new(),
            progress_ok,
            progress_due: None,
            pending_progress: BTreeMap::new(),
            progress_write: None,
            cover_generation: 0,
            covers: BTreeMap::new(),
            cover_targets: Vec::new(),
            cover_job: None,
            entries: Vec::new(),
            roots,
            snapshots: BTreeMap::new(),
            folders: Vec::new(),
            folder: startup_folder.clone(),
            startup_folder,
            query: String::new(),
            sort: settings.library.sort,
            library_layout: if thumbnail_view_enabled {
                settings.library.view
            } else {
                LibraryView::List
            },
            thumbnail_view_enabled,
            library_columns: if settings.library.columns.is_empty() {
                default_columns()
            } else {
                settings.library.columns
            },
            library_view: true,
            folders_dialog_open: false,
            settings_open: false,
            about: false,
            benchmark: ScalerBenchmark::new(settings.benchmark),
            show_full_path: settings.privacy.show_full_path,
            confirm_clear: false,
            notice,
            pending_scans: BTreeMap::new(),
            scan: None,
            file_picker: None,
            comic: None,
            open_source: None,
            reopen_page: None,
            pending_open: None,
            opening: None,
            failed_open: None,
            open: None,
            generation: 0,
            pages: None,
            page_failure: None,
            retry_page: None,
            textures: BTreeMap::new(),
            cache_override: None,
            source_sizing: settings.reader.source_sizing,
            skip_unsupported_media: settings.reader.skip_unsupported_media,
            plan: PagePlan::default(),
            plan_changed: Instant::now(),
            preload: settings.reader.preload,
            preload_blocked: None,
            position: Position {
                double: settings.reader.two_pages,
                ..Position::default()
            },
            scroll_page_turn: ScrollPageTurn::default(),
            jump: 1,
            manga: settings.reader.manga,
            default_fit: settings.reader.default_fit,
            fit: settings.reader.default_fit,
            default_scaler: settings.reader.default_scaler,
            scaler: settings.reader.default_scaler,
            zoom: DEFAULT_ZOOM,
            fullscreen: settings.reader.fullscreen,
            hidden_bars: settings.reader.hidden_bars,
        };
        if !app.roots.is_empty() {
            app.refresh_all(ctx);
        }
        if let Some(path) = startup {
            app.open(ctx, OpenSource::Selected(path));
        }
        app
    }

    fn picking_path(&self) -> bool {
        self.file_picker.is_some()
    }

    fn pick(&mut self, ctx: &egui::Context, purpose: Pick) {
        if self.picking_path() {
            return;
        }
        self.notice = None;
        self.file_picker = Some(FilePicker::new(
            ctx,
            purpose,
            std::env::home_dir().unwrap_or_default(),
        ));
    }

    fn file_dialog(&mut self, ctx: &egui::Context) {
        let Some(picker) = self.file_picker.as_mut() else {
            return;
        };
        match picker.show(ctx) {
            Some(file_picker::Action::Browse(path)) => picker.browse(ctx, path),
            Some(file_picker::Action::Locations) => picker.show_locations(),
            Some(file_picker::Action::Select(path)) => {
                let purpose = picker.purpose;
                self.file_picker = None;
                self.select_path(ctx, purpose, path);
            }
            Some(file_picker::Action::Cancel) => self.file_picker = None,
            None => {}
        }
    }

    fn select_path(&mut self, ctx: &egui::Context, purpose: Pick, path: PathBuf) {
        match purpose {
            Pick::Library => match library::canonical_root(&path) {
                Ok(path)
                    if self.roots.len() >= library::MAX_LIBRARY_ROOTS
                        && !self.roots.contains(&path) =>
                {
                    self.report(Error::Limit("more than 64 library folders"));
                }
                Ok(path) => {
                    if !self.roots.contains(&path) {
                        self.roots.push(path.clone());
                        if self.remember
                            && let Err(error) = self.update_index()
                        {
                            self.report(error);
                        }
                    }
                    self.folders_dialog_open = false;
                    self.set_library_view(ctx, true);
                    self.queue_scan(&path, &path);
                    self.start_scan(ctx);
                }
                Err(error) => self.report(error),
            },
            Pick::Benchmark | Pick::BenchmarkFolder => {
                if !self.benchmark.settings.disabled {
                    self.benchmark.load(
                        ctx,
                        OpenSource::Selected(path),
                        self.skip_unsupported_media,
                    );
                }
            }
            Pick::Archive | Pick::ImageFolder => self.open(ctx, OpenSource::Selected(path)),
        }
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.folder.clone() {
            let roots = self.roots.clone();
            for root in roots {
                if path.starts_with(&root) {
                    self.queue_scan(&root, &path);
                } else if root.starts_with(&path) {
                    self.queue_scan(&root, &root);
                }
            }
            self.start_scan(ctx);
        } else {
            self.refresh_all(ctx);
        }
    }

    fn refresh_all(&mut self, ctx: &egui::Context) {
        for root in &self.roots {
            self.pending_scans.insert(root.clone(), root.clone());
        }
        self.start_scan(ctx);
    }

    fn queue_scan(&mut self, root: &Path, path: &Path) {
        let queued = self
            .pending_scans
            .entry(root.to_path_buf())
            .or_insert_with(|| path.to_path_buf());
        if !path.starts_with(&*queued) {
            *queued = if queued.starts_with(path) { path } else { root }.to_path_buf();
        }
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        if self.scan.is_none() && !self.pending_scans.is_empty() {
            let scopes = std::mem::take(&mut self.pending_scans)
                .into_iter()
                .map(|(root, path)| ScanScope { root, path })
                .collect();
            self.scan = Some(LibraryScan {
                job: Job::start(ctx, move || library::scan_scopes(scopes)),
                forgotten_roots: BTreeSet::new(),
            });
        }
    }

    fn update_library_view(&mut self) {
        let mut view = Scan::default();
        for root in &self.roots {
            if let Some(snapshot) = self.snapshots.get(root) {
                view.entries.extend(snapshot.entries.iter().cloned());
                view.folders.extend(snapshot.folders.iter().cloned());
            }
        }
        view.finish();
        library::sort(&mut view.entries, self.sort);
        let previous: BTreeMap<_, _> = self
            .entries
            .iter()
            .map(|entry| (&entry.path, entry))
            .collect();
        let current: BTreeMap<_, _> = view
            .entries
            .iter()
            .map(|entry| (&entry.path, entry))
            .collect();
        self.covers.retain(|path, cover| {
            cover.texture.is_some()
                && previous
                    .get(path)
                    .zip(current.get(path))
                    .is_some_and(|(old, new)| old.same_cover(new))
        });
        self.entries = view.entries;
        self.folders = view.folders;
        if self
            .folder
            .as_ref()
            .is_some_and(|path| !self.folders.iter().any(|folder| &folder.path == path))
        {
            self.folder = None;
        }
        self.reset_cover_queue();
    }

    fn poll_scan(&mut self, ctx: &egui::Context) {
        let Some(result) = self.scan.as_ref().and_then(|scan| scan.job.ready()) else {
            return;
        };
        let Some(active) = self.scan.take() else {
            return;
        };
        match result {
            Ok(scans) => {
                let mut skipped = 0;
                let mut incomplete = false;
                let mut error = None;
                let mut updated = false;
                let mut unavailable = Vec::new();
                for (scope, result) in scans {
                    if active.forgotten_roots.contains(&scope.root)
                        || !self.roots.contains(&scope.root)
                    {
                        continue;
                    }
                    let fresh = match result {
                        Ok(fresh) => fresh,
                        Err(failure) => {
                            error = Some(failure);
                            continue;
                        }
                    };
                    skipped += fresh.skipped;
                    incomplete |= fresh.incomplete();
                    if fresh.unavailable_roots != 0 {
                        unavailable.push(scope.root.clone());
                    }
                    let mut snapshot = self.snapshots.get(&scope.root).cloned().unwrap_or_default();
                    snapshot.merge(&scope.path, fresh);
                    let (entries, folders) = self
                        .snapshots
                        .iter()
                        .filter(|(root, _)| *root != &scope.root)
                        .fold(
                            (snapshot.entries.len(), snapshot.folders.len()),
                            |(entries, folders), (_, other)| {
                                (entries + other.entries.len(), folders + other.folders.len())
                            },
                        );
                    if entries > library::MAX_LIBRARY_COMICS || folders > library::MAX_SCAN_ENTRIES
                    {
                        error = Some(Error::Limit("total library size"));
                        continue;
                    }
                    self.snapshots.insert(scope.root, snapshot);
                    updated = true;
                }
                for root in &unavailable {
                    for (ancestor, snapshot) in &mut self.snapshots {
                        if ancestor != root && root.starts_with(ancestor) {
                            snapshot
                                .entries
                                .retain(|entry| !entry.path.starts_with(root));
                            snapshot
                                .folders
                                .retain(|folder| !folder.path.starts_with(root));
                        }
                    }
                }
                if updated {
                    self.update_library_view();
                    self.notice = if !unavailable.is_empty() {
                        Some("Some library folders are unavailable. Check Folders and refresh All folders after restoring access.".into())
                    } else if incomplete {
                        Some("Library refresh was incomplete. Previously listed entries in unreadable locations were kept.".into())
                    } else if skipped > 0 {
                        Some(format!(
                            "Skipped {skipped} inaccessible or unsupported entries."
                        ))
                    } else {
                        None
                    };
                }
                if let Some(error) = error {
                    self.report(error);
                }
            }
            Err(error) => self.report(error),
        }
        self.start_scan(ctx);
    }

    fn update_index(&mut self) -> Result<()> {
        if !self.index_ok {
            return Err(Error::State);
        }
        library::check_root_count(&self.roots)?;
        let revision = state::revision()?;
        let path = self.data_path(SavedData::Library.filename())?;
        let mut updated = None;
        let mut startup_folder = None;
        let result = self.edit_settings(|settings| {
            if !settings.privacy.library_is_saved() {
                return Err(Error::PreferencesChanged);
            }
            updated = state::update(&path, false, |current: &mut Option<LibraryIndex>| {
                let Some(index) = current
                    .as_mut()
                    .filter(|index| index.revision == self.index.revision)
                else {
                    return false;
                };
                index.revision = revision;
                index.roots.clone_from(&self.roots);
                true
            })?
            .filter(|index| index.revision == revision);
            if updated.is_none() {
                return Err(Error::PreferencesChanged);
            }
            settings.library.startup_folder = settings
                .library
                .startup_folder
                .take()
                .filter(|path| self.roots.iter().any(|root| path.starts_with(root)));
            startup_folder = settings.library.startup_folder.clone();
            Ok(())
        });
        if let Some(index) = updated {
            self.index = index;
            self.startup_folder = startup_folder;
        } else if matches!(result, Err(Error::PreferencesChanged)) {
            self.remember = false;
            self.index = LibraryIndex::default();
            self.startup_folder = None;
        }
        result
    }

    fn toggle_remember(&mut self, value: bool) {
        let result = (|| {
            let kind = SavedData::Library;
            let path = self.data_path(kind.filename())?;
            let index = if value {
                library::check_root_count(&self.roots)?;
                Some(LibraryIndex {
                    roots: self.roots.clone(),
                    revision: state::revision()?,
                })
            } else {
                None
            };
            let locked = self.lock_settings()?;
            let mut settings: Settings = locked.load()?.unwrap_or_default();
            settings.privacy.remember_library = false;
            settings.library.startup_folder = None;
            settings.privacy.pending_cleanup.insert(kind);
            locked.save(&settings)?;
            self.index = LibraryIndex::default();
            self.startup_folder = None;
            self.remember = false;
            if let Some(index) = index {
                settings.privacy.remember_library = true;
                finish_enabling_disk_saving(&locked, &mut settings, kind, &path, &index)?;
                self.index = index;
                self.index_ok = true;
                self.remember = true;
            }
            retry_saved_cleanup(&locked, &mut settings, self.directory.as_deref())
        })();
        if let Err(error) = result {
            self.report(error);
        }
    }

    fn set_startup_folder(&mut self, folder: Option<PathBuf>) -> Result<()> {
        let path = self.data_path(SavedData::Library.filename())?;
        self.edit_settings(|settings| {
            if !settings.privacy.library_is_saved()
                || !state::load_optional::<LibraryIndex>(&path)?.is_some_and(|index| {
                    index.revision == self.index.revision
                        && folder.as_ref().is_none_or(|folder| {
                            index.roots.iter().any(|root| folder.starts_with(root))
                        })
                })
            {
                return Err(Error::PreferencesChanged);
            }
            settings.library.startup_folder.clone_from(&folder);
            Ok(())
        })?;
        self.startup_folder.clone_from(&folder);
        self.folder = folder;
        Ok(())
    }

    fn forget_folder(&mut self, ctx: &egui::Context, root: &Path) {
        self.roots.retain(|path| path != root);
        self.snapshots.remove(root);
        self.pending_scans.remove(root);
        if let Some(scan) = &mut self.scan {
            scan.forgotten_roots.insert(root.to_path_buf());
        }
        let covered = |path: &Path| self.roots.iter().any(|root| path.starts_with(root));
        if self.folder.as_ref().is_some_and(|path| !covered(path)) {
            self.folder = None;
        }
        if self
            .startup_folder
            .as_ref()
            .is_some_and(|path| !covered(path))
        {
            self.startup_folder = None;
        }
        if self.remember
            && let Err(error) = self.update_index()
        {
            self.report(error);
        }
        self.update_library_view();
        ctx.request_repaint();
    }

    fn data_path(&self, filename: &str) -> Result<PathBuf> {
        self.directory
            .as_ref()
            .map(|dir| dir.join(filename))
            .ok_or(Error::State)
    }

    fn report(&mut self, error: Error) {
        self.notice = Some(error.to_string());
    }

    fn report_open_failure(&mut self, error: Error) {
        if let Some(path) = self.opening.take() {
            self.failed_open = Some((path, error));
        } else {
            self.report(error);
        }
    }

    fn open(&mut self, ctx: &egui::Context, source: OpenSource) {
        self.generation = self.generation.wrapping_add(1);
        self.comic = None;
        self.open_source = Some(source.clone());
        self.reopen_page = None;
        self.page_failure = None;
        self.retry_page = None;
        self.textures.clear();
        self.plan = PagePlan::default();
        self.preload_blocked = None;
        self.scroll_page_turn.pending = None;
        self.opening = Some(source.path().to_path_buf());
        self.pending_open = Some(source);
        self.set_library_view(ctx, false);
        self.failed_open = None;
        self.notice = None;
        self.start_open(ctx);
    }

    fn reopen(&mut self, ctx: &egui::Context) {
        if let Some(source) = self.open_source.clone() {
            let page = self.reopen_page.or_else(|| {
                self.comic
                    .as_ref()
                    .filter(|comic| !comic.changes_page_list(self.skip_unsupported_media))
                    .map(|comic| comic.source_page(self.position.page))
            });
            self.open(ctx, source);
            self.reopen_page = page;
        }
    }

    fn start_open(&mut self, ctx: &egui::Context) {
        if self.open.is_none()
            && let Some(source) = self.pending_open.take()
        {
            let generation = self.generation;
            self.open = Some(Job::start(ctx, move || (generation, source.open())));
        }
    }

    fn open_adjacent_comic(&mut self, ctx: &egui::Context, next: bool) {
        let Some(comic) = &self.comic else {
            return;
        };
        let entries = filtered_library_entries(&self.entries, self.folder.as_deref(), &self.query);
        let other_comic = |entry: &&Entry| entry.path != comic.path;
        let adjacent = if next {
            entries.skip_while(other_comic).nth(1)
        } else {
            entries.rev().skip_while(other_comic).nth(1)
        };
        if let Some(entry) = adjacent.cloned() {
            self.open(ctx, OpenSource::Library(entry));
        }
    }

    fn open_random_comic(&mut self, ctx: &egui::Context) {
        if self.opening.is_some() {
            return;
        }
        let current = self.comic.as_ref().map(|comic| comic.path.as_path());
        let candidates: Vec<_> =
            filtered_library_entries(&self.entries, self.folder.as_deref(), "")
                .filter(|entry| Some(entry.path.as_path()) != current)
                .collect();
        let Some(count) = NonZeroUsize::new(candidates.len()) else {
            self.notice = Some("No other comics in the selected library folders.".into());
            return;
        };
        let Some(index) = random_index(count) else {
            self.notice = Some("Could not choose a random comic.".into());
            return;
        };
        self.open(ctx, OpenSource::Library(candidates[index].clone()));
    }

    fn set_page(&mut self, page: usize) {
        self.scroll_page_turn.pending = None;
        if let Some(comic) = &self.comic {
            let previous = self.position.page;
            self.position.set(page, comic.page_count());
            self.jump = comic.source_page(self.position.page) + 1;
            if self.position.page != previous {
                self.record_progress();
            }
        }
    }

    fn step(&mut self, next: bool) {
        self.scroll_page_turn.pending = None;
        if let Some(comic) = &self.comic {
            let previous = self.position.page;
            if next {
                self.position.next(comic.page_count());
            } else {
                self.position.previous(comic.page_count());
            }
            self.jump = comic.source_page(self.position.page) + 1;
            if self.position.page != previous {
                self.record_progress();
            }
        }
    }

    fn progress_page(&self, comic: &Comic) -> usize {
        if comic.changes_page_list(self.skip_unsupported_media) {
            // The next open restarts the comic. Page turns in the old layout
            // must preserve that starting position.
            0
        } else {
            comic.saved_page(self.position.page)
        }
    }

    fn record_progress(&mut self) {
        if let Some(comic) = &self.comic {
            let page = self.progress_page(comic);
            self.session_positions.insert(comic.path.clone(), page);
            if self.progress.is_some() {
                self.pending_progress.insert(comic.path.clone(), page);
                self.progress_due = Some(Instant::now() + Duration::from_millis(350));
            }
        }
    }

    fn last_page(&self, comic: &Path) -> Option<usize> {
        self.pending_progress
            .get(comic)
            .or_else(|| {
                self.progress_write
                    .as_ref()
                    .filter(|write| {
                        self.progress
                            .as_ref()
                            .is_some_and(|p| p.revision == write.revision)
                    })
                    .and_then(|write| write.edits.get(comic))
            })
            .or_else(|| self.progress.as_ref()?.pages.get(comic))
            .or_else(|| self.session_positions.get(comic))
            .copied()
    }

    fn saved_page_shortcut(&self) -> Option<(usize, usize)> {
        let comic = self.comic.as_ref()?;
        if comic.changes_page_list(self.skip_unsupported_media)
            || self.pending_progress.contains_key(&comic.path)
        {
            return None;
        }
        let saved = self.last_page(&comic.path)?;
        // A placeholder saves the next readable page, or the last readable page.
        if saved == comic.saved_page(self.position.page) {
            return None;
        }
        let mut target = self.position;
        target.set(comic.index_for_saved_page(saved), comic.page_count());
        (target.page != self.position.page)
            .then(|| (target.page, comic.source_page(target.page) + 1))
    }

    fn toggle_progress(&mut self, enable: bool) -> Result<()> {
        let kind = SavedData::Progress;
        let path = self.data_path(kind.filename())?;
        let progress = if enable {
            let mut progress = ReadingProgress {
                revision: state::revision()?,
                ..ReadingProgress::default()
            };
            if let Some(comic) = &self.comic {
                progress
                    .pages
                    .insert(comic.path.clone(), self.progress_page(comic));
            }
            Some(progress)
        } else {
            None
        };
        let locked = self.lock_settings()?;
        let mut settings: Settings = locked.load()?.unwrap_or_default();
        settings.privacy.remember_reading_position = false;
        settings.privacy.pending_cleanup.insert(kind);
        locked.save(&settings)?;
        self.progress = None;
        if let Some(comic) = &self.comic {
            let page = self.progress_page(comic);
            self.session_positions.insert(comic.path.clone(), page);
        }
        self.pending_progress.clear();
        self.progress_due = None;
        if let Some(progress) = progress {
            settings.privacy.remember_reading_position = true;
            finish_enabling_disk_saving(&locked, &mut settings, kind, &path, &progress)?;
            self.progress_ok = true;
            self.progress = Some(progress);
        }
        retry_saved_cleanup(&locked, &mut settings, self.directory.as_deref())
    }

    fn invalidate_covers(&mut self) {
        self.covers.clear();
        self.reset_cover_queue();
    }

    fn reset_cover_queue(&mut self) {
        self.cover_generation = self.cover_generation.wrapping_add(1);
        self.cover_targets.clear();
        self.stop_cover_batch();
    }

    fn stop_cover_batch(&self) {
        if let Some(job) = &self.cover_job {
            job.stop();
        }
    }

    fn toggle_thumbnail_view(&mut self, enabled: bool) -> Result<()> {
        let view = if enabled {
            self.library_layout
        } else {
            LibraryView::List
        };
        self.edit_settings(|settings| {
            settings.privacy.thumbnail_view_enabled = enabled;
            settings.library.view = view;
            Ok(())
        })?;
        self.thumbnail_view_enabled = enabled;
        self.library_layout = view;
        if !enabled {
            self.invalidate_covers();
        }
        Ok(())
    }

    fn reader_layout(&self) -> ReaderLayout {
        ReaderLayout {
            manga: self.manga,
            two_pages: self.position.double,
            default_fit: self.default_fit,
            fullscreen: self.fullscreen,
            hidden_bars: self.hidden_bars,
            preload: self.preload,
            default_scaler: self.default_scaler,
            source_sizing: self.source_sizing,
            skip_unsupported_media: self.skip_unsupported_media,
        }
    }

    #[cfg(test)]
    fn settings(&self) -> Result<Settings> {
        state::load(self.settings_path.as_deref().ok_or(Error::State)?)
    }

    fn lock_settings(&self) -> Result<state::SettingsLock> {
        state::lock_settings(self.settings_path.as_deref().ok_or(Error::State)?, true)?
            .ok_or(Error::State)
    }

    fn edit_settings(&self, edit: impl FnOnce(&mut Settings) -> Result<()>) -> Result<()> {
        let path = self.settings_path.as_deref().ok_or(Error::State)?;
        state::update_settings(path, |current: &mut Option<Settings>| {
            let saved = current.get_or_insert_default();
            let previous = saved.clone();
            edit(saved)?;
            Ok(*saved != previous)
        })?;
        Ok(())
    }

    fn set_default_fit(&mut self, fit: Fit) -> Result<()> {
        self.edit_settings(|settings| {
            settings.reader.default_fit = fit;
            Ok(())
        })?;
        self.default_fit = fit;
        Ok(())
    }

    fn set_default_scaler(&mut self, scaler: Scaler) -> Result<()> {
        self.edit_settings(|settings| {
            settings.reader.default_scaler = scaler;
            Ok(())
        })?;
        self.default_scaler = scaler;
        self.scaler = scaler;
        Ok(())
    }

    fn set_benchmark_disabled(&mut self, ctx: &egui::Context, disabled: bool) -> Result<()> {
        self.edit_settings(|settings| {
            settings.benchmark.disabled = disabled;
            Ok(())
        })?;
        self.benchmark.settings.disabled = disabled;
        if disabled {
            if self.benchmark.is_open() {
                self.set_library_view(ctx, true);
            }
            self.benchmark = ScalerBenchmark::new(self.benchmark.settings);
        }
        Ok(())
    }

    fn save_benchmark_settings(&self, previous: BenchmarkSettings) -> Result<()> {
        let current = self.benchmark.settings;
        if previous == current {
            return Ok(());
        }
        self.edit_settings(|settings| {
            if previous.middle != current.middle {
                settings.benchmark.middle = current.middle;
            }
            if previous.right != current.right {
                settings.benchmark.right = current.right;
            }
            Ok(())
        })
    }

    fn save_layout_changes(&mut self, previous: ReaderLayout) {
        let layout = self.reader_layout();
        if previous == layout {
            return;
        }
        if let Err(error) = self.edit_settings(|settings| {
            let saved = &mut settings.reader;
            if previous.manga != layout.manga {
                saved.manga = layout.manga;
            }
            if previous.two_pages != layout.two_pages {
                saved.two_pages = layout.two_pages;
            }
            if previous.fullscreen != layout.fullscreen {
                saved.fullscreen = layout.fullscreen;
            }
            if previous.preload != layout.preload {
                saved.preload = layout.preload;
            }
            Ok(())
        }) {
            self.report(error);
        }
    }

    fn update_hidden_bars(&mut self, edit: impl Fn(&mut HiddenBars)) {
        let previous = self.hidden_bars;
        edit(&mut self.hidden_bars);
        if self.hidden_bars != previous
            && let Err(error) = self.edit_settings(|settings| {
                edit(&mut settings.reader.hidden_bars);
                Ok(())
            })
        {
            self.report(error);
        }
    }

    fn set_all_bars_hidden(&mut self, hidden: bool) {
        self.update_hidden_bars(|bars| {
            *bars = if hidden {
                HiddenBars::ALL
            } else {
                HiddenBars::default()
            };
        });
    }

    fn reader_bar_hidden(&self) -> bool {
        let bars = self.hidden_bars;
        bars.navigation || bars.reader || (self.active_comic_path().is_some() && bars.filename)
    }

    fn fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn set_library_view(&mut self, ctx: &egui::Context, show: bool) {
        let leaving_benchmark = self.benchmark.is_open();
        if leaving_benchmark {
            self.benchmark.deactivate();
        }
        if self.library_view != show || leaving_benchmark {
            self.scroll_page_turn.pending = None;
            self.library_view = show;
            if self.fullscreen || leaving_benchmark {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen && !show));
            }
        }
    }

    fn library_active(&self) -> bool {
        self.library_view && !self.benchmark.is_open()
    }

    fn library_browser_active(&self) -> bool {
        self.library_active() || self.benchmark.is_browsing()
    }

    fn browse_benchmark(&mut self, ctx: &egui::Context) {
        if ctx.input(|input| input.viewport().fullscreen == Some(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.scroll_page_turn.pending = None;
        self.benchmark.browse();
        ctx.request_repaint();
    }

    fn pick_comic(&mut self, ctx: &egui::Context) {
        let purpose = if self.benchmark.is_open() {
            Pick::Benchmark
        } else {
            Pick::Archive
        };
        self.pick(ctx, purpose);
    }

    fn clear_saved(&mut self) -> Result<()> {
        let locked = self.lock_settings()?;
        let mut settings: Settings = locked.load()?.unwrap_or_default();
        settings.privacy = PrivacySettings {
            pending_cleanup: BTreeSet::from([SavedData::Library, SavedData::Progress]),
            ..PrivacySettings::default()
        };
        settings.library.startup_folder = None;
        settings.library.view = LibraryView::List;
        locked.save(&settings)?;
        self.remember = false;
        self.index_ok = true;
        self.index = LibraryIndex::default();
        self.startup_folder = None;
        self.progress = None;
        self.session_positions.clear();
        self.pending_progress.clear();
        self.progress_due = None;
        self.progress_ok = true;
        self.show_full_path = false;
        self.thumbnail_view_enabled = false;
        self.library_layout = LibraryView::List;
        self.invalidate_covers();
        retry_saved_cleanup(&locked, &mut settings, self.directory.as_deref())?;
        self.notice = Some("Saved library data and reading positions cleared.".to_owned());
        Ok(())
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.poll_scan(ctx);
        if let Some(result) = Job::poll(&mut self.open) {
            match result {
                Ok((generation, result)) if generation == self.generation => match result {
                    Ok(comic) => {
                        self.opening = None;
                        self.show_comic(comic);
                    }
                    Err(error) => self.report_open_failure(error),
                },
                Err(error) if self.pending_open.is_none() => self.report_open_failure(error),
                _ => {}
            }
            self.start_open(ctx);
        }
        self.benchmark.poll(ctx);
        self.poll_page(ctx, PAGE_CACHE_BYTES);
        self.enforce_texture_budget(PAGE_CACHE_BYTES);
    }

    fn show_comic(&mut self, mut comic: Comic) {
        self.reload_saved_progress();
        comic.set_skip_unsupported_media(self.skip_unsupported_media);
        let page = self
            .reopen_page
            .take()
            .map(|page| comic.index_for_source_page(page))
            .or_else(|| {
                self.last_page(&comic.path)
                    .map(|page| comic.index_for_saved_page(page))
            })
            .unwrap_or_default();
        self.position.set(page, comic.page_count());
        self.jump = comic.source_page(self.position.page) + 1;
        self.comic = Some(Arc::new(comic));
    }

    fn reload_saved_progress(&mut self) {
        if self.progress_write.is_some() || !self.pending_progress.is_empty() {
            return;
        }
        if let Some(revision) = self.progress.as_ref().map(|progress| progress.revision) {
            let latest = (|| {
                let locked = self.lock_settings()?;
                let settings: Settings = locked.load()?.unwrap_or_default();
                if !settings.privacy.progress_is_saved() {
                    return Ok(None);
                }
                let path = self.data_path(SavedData::Progress.filename())?;
                let progress = state::load_optional::<ReadingProgress>(&path)?
                    .filter(|progress| progress.revision == revision);
                Ok(progress)
            })();
            self.progress = match latest {
                Ok(latest) => latest,
                Err(error) => {
                    self.report(error);
                    None
                }
            };
        }
    }

    fn poll_covers(&mut self, ctx: &egui::Context) {
        while let Some(job) = &self.cover_job {
            let (generation, path, image) = match job.results.try_recv() {
                Ok(cover) => cover,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.cover_job = None;
                    break;
                }
            };
            if !self.thumbnail_view_enabled || generation != self.cover_generation {
                continue;
            }
            if self.covers.len() >= COVER_CACHE_LIMIT && !self.covers.contains_key(&path) {
                let targets: BTreeSet<_> = self
                    .cover_targets
                    .iter()
                    .map(|entry| entry.path.as_path())
                    .collect();
                if !targets.is_empty() && !targets.contains(path.as_path()) {
                    continue;
                }
                if let Some(oldest) = self
                    .covers
                    .iter()
                    .min_by_key(|(path, cover)| (targets.contains(path.as_path()), cover.last_used))
                    .map(|(path, _)| path.clone())
                {
                    self.covers.remove(&oldest);
                }
            }
            let texture = image.ok().map(|cover| {
                ctx.load_texture("cover preview", cover.pixels, TextureOptions::LINEAR)
            });
            self.covers.insert(
                path,
                CachedCover {
                    texture,
                    last_used: ctx.cumulative_frame_nr(),
                },
            );
        }
    }

    fn advance_covers(&mut self, ctx: &egui::Context) {
        self.poll_covers(ctx);
        if !self.thumbnail_view_enabled || self.benchmark.is_comparing() {
            self.stop_cover_batch();
            return;
        }
        if self.cover_targets.is_empty() {
            self.cover_targets =
                filtered_library_entries(&self.entries, self.folder.as_deref(), &self.query)
                    .take(COVER_CACHE_LIMIT)
                    .cloned()
                    .collect();
        }
        if self.cover_job.is_none() {
            let entries: Vec<_> = self
                .cover_targets
                .iter()
                .filter(|entry| !self.covers.contains_key(&entry.path))
                .take(COVER_BATCH)
                .cloned()
                .collect();
            if !entries.is_empty() {
                self.cover_job = Some(CoverJob::start(ctx, entries, self.cover_generation));
            }
        }
    }

    fn visible_pages(&self) -> Vec<usize> {
        self.comic
            .as_ref()
            .map_or_else(Vec::new, |comic| self.position.pages(comic.page_count()))
    }

    fn cached_page_bytes(&self) -> usize {
        self.textures.values().map(Rendered::byte_size).sum()
    }

    fn enforce_texture_budget(&mut self, budget: usize) {
        let benchmark = self.benchmark.texture_bytes();
        let mut reader = self.cached_page_bytes();
        if reader + benchmark <= budget {
            return;
        }
        if !self.benchmark.is_comparing() {
            self.benchmark.release_textures();
            return;
        }
        let visible = self
            .position
            .page_range(self.comic.as_ref().map_or(0, |comic| comic.page_count()));
        let mut evict: Vec<_> = self.textures.keys().copied().collect();
        evict.sort_unstable_by_key(|&page| Reverse(preload_priority(&visible, page)));
        for page in evict {
            if let Some(texture) = self.textures.remove(&page) {
                reader -= texture.byte_size();
            }
            if reader + benchmark <= budget {
                break;
            }
        }
    }

    fn farther_pages(
        &self,
        visible: Range<usize>,
        index: usize,
    ) -> impl Iterator<Item = (usize, usize)> {
        let priority = preload_priority(&visible, index);
        self.textures.iter().filter_map(move |(&page, rendered)| {
            let bytes = rendered.byte_size();
            (bytes > 0 && preload_priority(&visible, page) > priority).then_some((page, bytes))
        })
    }

    fn filename_details(&self) -> Option<(String, &'static str)> {
        if self.benchmark.is_open() {
            return None;
        }
        Some((
            self.textures.get(&self.position.page)?.details()?,
            "Texture resolution and decode and resize time for the current page. In a spread, details are for the first page in reading order.",
        ))
    }

    fn cache_mode(&self) -> CacheMode {
        self.cache_override.unwrap_or(if self.source_sizing {
            CacheMode::Native
        } else {
            CacheMode::Viewport
        })
    }

    fn set_source_sizing(&mut self, enabled: bool) -> Result<()> {
        self.edit_settings(|settings| {
            settings.reader.source_sizing = enabled;
            Ok(())
        })?;
        let previous = self.cache_mode();
        self.source_sizing = enabled;
        if self.cache_mode() != previous {
            self.textures.clear();
            self.plan = PagePlan::default();
            self.preload_blocked = None;
        }
        Ok(())
    }

    fn set_skip_unsupported_media(&mut self, skip: bool) -> Result<()> {
        self.edit_settings(|settings| {
            settings.reader.skip_unsupported_media = skip;
            Ok(())
        })?;
        let previous = std::mem::replace(&mut self.skip_unsupported_media, skip);
        if previous != skip
            && self.comic.as_ref().is_some_and(|comic| {
                comic.changes_page_list(previous) || comic.changes_page_list(skip)
            })
        {
            self.record_progress();
        }
        Ok(())
    }

    fn page_plan(&self, ctx: &egui::Context, viewport: Vec2, count: usize) -> PagePlan {
        let mode = self.cache_mode();
        let viewport = ReaderViewport::new(ctx, viewport, mode);
        let max_side = viewport.max_side;
        let bounds = viewport.bounds(self.fit, self.zoom);
        let spread = if self.precise_viewport() {
            let visible = self.position.page_range(count);
            self.spread_sizes(&visible).map(|sizes| {
                (
                    visible.start,
                    viewport.spread_bounds(self.fit, self.zoom, sizes),
                )
            })
        } else {
            None
        };
        PagePlan {
            bounds,
            max_side,
            scaler: self.scaler,
            spread,
        }
    }

    fn precise_viewport(&self) -> bool {
        self.cache_mode().uses_precise_viewport(self.fit)
    }

    fn spread_sizes(&self, visible: &Range<usize>) -> Option<[Vec2; 2]> {
        if visible.len() != 2 {
            return None;
        }
        Some([
            self.textures.get(&visible.start)?.original_size()?,
            self.textures.get(&(visible.start + 1))?.original_size()?,
        ])
    }

    fn poll_page(&mut self, ctx: &egui::Context, budget: usize) {
        let Some(job) = &self.pages else { return };
        let Some(result) = job.job.ready() else {
            return;
        };
        let (generation, index, mode, target) = (job.generation, job.index, job.mode, job.target);
        self.pages = None;
        if generation != self.generation
            || self.library_view
            || self.benchmark.is_open()
            || mode != self.cache_mode()
        {
            return;
        }
        let Some(comic) = &self.comic else { return };
        let count = comic.page_count();
        let visible = self.position.page_range(count);
        let result = result.and_then(|result| result);
        if let Err(
            error @ (Error::DecoderReply
            | Error::DecoderLaunch
            | Error::DecoderStartup
            | Error::Sandbox
            | Error::SourceChanged),
        ) = result
        {
            self.page_failure = Some((index, error));
            return;
        }
        if !self.preload.cached_range(&visible, count).contains(&index) {
            return;
        }
        if self.preload_blocked.is_some_and(|(page, _)| page == index) {
            self.preload_blocked = None;
        }
        let page = match result {
            Ok(load) => {
                let bytes = load.image.pixels.pixels.len() * std::mem::size_of::<egui::Color32>();
                let mut available = self.cache_available(budget, index);
                if bytes > available {
                    let mut evict: Vec<_> = self.farther_pages(visible.clone(), index).collect();
                    let reclaimable: usize = evict.iter().map(|&(_, bytes)| bytes).sum();
                    if bytes <= available + reclaimable {
                        evict.sort_unstable_by_key(|&(page, _)| {
                            Reverse(preload_priority(&visible, page))
                        });
                        for (page, old_bytes) in evict {
                            self.textures.remove(&page);
                            available += old_bytes;
                            if bytes <= available {
                                break;
                            }
                        }
                    }
                }
                if bytes > available {
                    if !visible.contains(&index) {
                        self.preload_blocked = Some((index, bytes));
                        return;
                    }
                    Rendered::Error(Error::Limit("page texture memory"))
                } else {
                    rendered_texture(ctx, load, target)
                }
            }
            Err(error) => Rendered::Error(error),
        };
        self.textures.insert(index, page);
    }

    fn cache_available(&self, budget: usize, index: usize) -> usize {
        let replaced = self.textures.get(&index).map_or(0, Rendered::byte_size);
        budget.saturating_sub(self.cached_page_bytes() - replaced)
    }

    fn queue_pages(&mut self, ctx: &egui::Context, viewport: Vec2) {
        let Some(comic) = self.comic.clone().filter(|_| !self.library_view) else {
            return;
        };
        let count = comic.page_count();
        let visible = self.position.page_range(count);
        let plan = self.page_plan(ctx, viewport, count);
        if plan != self.plan {
            self.preload_blocked = None;
            self.plan_changed = Instant::now();
        }
        self.plan = plan;
        let cached = self.preload.cached_range(&visible, count);
        self.textures.retain(|index, _| cached.contains(index));
        if self.pages.is_some() || self.page_failure.is_some() {
            return;
        }
        let exact = self.precise_viewport() && (visible.len() == 1 || plan.spread.is_some());
        let retry = self.retry_page;
        let Some(index) = retry.or_else(|| {
            preload_order(&visible, cached).find(|&page| {
                !self.textures.get(&page).is_some_and(|image| {
                    image.fits(plan.target(page), exact && visible.contains(&page))
                })
            })
        }) else {
            self.preload_blocked = None;
            return;
        };
        // Keep displaying the last texture while the window or zoom is changing.
        if retry.is_none()
            && exact
            && visible.contains(&index)
            && self.textures.contains_key(&index)
        {
            let delay = TEXTURE_SETTLE_DELAY.saturating_sub(self.plan_changed.elapsed());
            if !delay.is_zero() {
                ctx.request_repaint_after(delay);
                return;
            }
        }
        if retry.is_none()
            && let Some((blocked, bytes)) = self.preload_blocked
            && index == blocked
            && !visible.contains(&index)
        {
            let available = self.cache_available(PAGE_CACHE_BYTES, index);
            let reclaimable: usize = self
                .farther_pages(visible, index)
                .map(|(_, size)| size)
                .sum();
            if bytes > available + reclaimable {
                return;
            }
        }
        let target = plan.target(index);
        let retry = self.retry_page.take().is_some();
        self.pages = Some(PageJob {
            generation: self.generation,
            index,
            mode: self.cache_mode(),
            target,
            job: Job::start(ctx, move || PageLoad::decode(&comic, index, target, retry)),
        });
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.picking_path() || self.settings_open || self.about {
            return;
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::O)) {
            self.pick_comic(ctx);
            return;
        }
        if ctx.egui_wants_keyboard_input()
            || self.library_browser_active()
            || egui::Popup::is_any_open(ctx)
        {
            return;
        }
        let hidden = self.reader_bar_hidden();
        if ctx.input(|input| input.key_pressed(Key::H)) {
            self.set_all_bars_hidden(!hidden);
            return;
        }
        let escape = ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: Key::Escape,
                        pressed: true,
                        repeat: false,
                        ..
                    }
                )
            })
        });
        if hidden && escape {
            self.set_all_bars_hidden(false);
            return;
        }
        if self.benchmark.is_comparing() {
            if self.benchmark.shortcuts(ctx) {
                self.browse_benchmark(ctx);
            }
            return;
        }
        let previous_layout = self.reader_layout();
        if escape {
            if self.fullscreen {
                self.fullscreen(ctx);
                self.save_layout_changes(previous_layout);
            } else {
                self.set_library_view(ctx, true);
            }
            return;
        }
        if ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: Key::R,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                        ..
                    }
                )
            })
        }) {
            self.open_random_comic(ctx);
            return;
        }
        let comic_direction = ctx.input_mut(|input| {
            if input.consume_key(egui::Modifiers::CTRL, Key::ArrowRight) {
                Some(true)
            } else if input.consume_key(egui::Modifiers::CTRL, Key::ArrowLeft) {
                Some(false)
            } else {
                None
            }
        });
        if let Some(next) = comic_direction {
            self.open_adjacent_comic(ctx, next);
            return;
        }
        let (left, right, previous, next, first, last, full, plus, minus, reset) = ctx.input(|i| {
            (
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::PageUp),
                i.key_pressed(Key::PageDown) || i.key_pressed(Key::Space),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::End),
                i.key_pressed(Key::F11),
                i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals),
                i.key_pressed(Key::Minus),
                i.key_pressed(Key::Num0),
            )
        });
        if next || if self.manga { left } else { right } {
            self.step(true);
        } else if previous || if self.manga { right } else { left } {
            self.step(false);
        }
        if first {
            self.set_page(0);
        }
        if last {
            self.set_page(usize::MAX);
        }
        if full {
            self.fullscreen(ctx);
        }
        if plus {
            self.zoom = zoom_in(self.zoom);
        }
        if minus {
            self.zoom = (self.zoom / 1.2).max(0.25);
        }
        if reset {
            self.zoom = DEFAULT_ZOOM;
        }
        self.save_layout_changes(previous_layout);
    }

    fn header(&mut self, ui: &mut egui::Ui) -> HeaderLayout {
        let navigation = self.library_browser_active() || !self.hidden_bars.navigation;
        let divider = self.benchmark.is_browsing()
            || (!self.library_active()
                && self.hidden_bars.reader
                && (self.hidden_bars.filename || self.active_comic_path().is_none()));
        let custom_title = window_bar::visible(ui);
        let title_height = if custom_title {
            let narrow = ui.available_width() < SINGLE_ROW_TITLE_WIDTH;
            let height = window_bar::show(ui, navigation && !narrow && divider, |ui| {
                if navigation {
                    if narrow {
                        ui.horizontal_wrapped(|ui| self.navigation_primary(ui));
                    } else {
                        self.navigation_bar(ui, Self::navigation_controls);
                    }
                }
            });
            if navigation && narrow {
                top_bar(ui, "navigation-overflow", divider, |ui| {
                    self.navigation_bar(ui, Self::navigation_secondary);
                });
            }
            height
        } else {
            if navigation {
                top_bar(ui, "navigation-bar", divider, |ui| {
                    self.navigation_bar(ui, Self::navigation_controls);
                });
            }
            0.0
        };
        let browsing = self.library_browser_active();
        let controls = self.library_active() || (!browsing && !self.hidden_bars.reader);
        let mut reader_height_adjustment = 0.0;
        if self.library_active() {
            top_bar(ui, "library-bar", true, |ui| {
                ui.horizontal_wrapped(|ui| self.library_controls(ui));
            });
        } else if controls {
            let reveal = self.reader_bar_hidden() && !navigation;
            if self.benchmark.is_comparing() {
                reader_height_adjustment = top_bar(ui, "benchmark-bar", true, |ui| {
                    let reader_height = self.measure_reader_bar(ui, reveal);
                    self.bar_contents(ui, TopBar::Reader, reveal, Self::benchmark_controls);
                    ui.min_size().y - reader_height
                });
            } else {
                top_bar(ui, "reader-bar", true, |ui| {
                    self.bar_contents(ui, TopBar::Reader, reveal, Self::reader_controls);
                });
            }
        }
        let filename = (!browsing && !self.hidden_bars.filename)
            .then(|| self.file_label())
            .flatten();
        if let Some(filename) = filename.as_deref() {
            let details = self.filename_details();
            top_bar(ui, "filename-bar", true, |ui| {
                self.bar_contents(ui, TopBar::Filename, !navigation && !controls, |_, ui| {
                    let display_filename = |ui: &mut egui::Ui| {
                        inset_label(ui, egui::Label::new(filename).truncate())
                            .on_hover_text(filename);
                    };
                    if let Some((label, hint)) = details {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(label).on_hover_text(hint);
                            ui.with_layout(Layout::left_to_right(Align::Center), display_filename);
                        });
                    } else {
                        display_filename(ui);
                    }
                });
            });
        }
        let reader_active = !browsing && !self.benchmark.is_open();
        let open_failed = reader_active && self.failed_open.is_some();
        if reader_active {
            self.reader_errors(ui);
        } else if self.benchmark.is_comparing()
            && let Some((path, page, error)) = self.benchmark.comic_error()
        {
            top_bar(ui, "reader-errors", true, |ui| {
                let label = comic_error_label(ui, &path, page, error);
                inset_label(ui, label);
            });
        }
        if !open_failed && let Some(message) = self.notice.as_ref() {
            let dismiss = top_bar(ui, "status-bar", true, |ui| {
                ui.horizontal_wrapped(|ui| {
                    inset_label(ui, egui::Label::new(message));
                    let dismiss = ui.small_button("Dismiss");
                    dismiss.clicked() && !dismiss.double_clicked()
                })
                .inner
            });
            if dismiss {
                self.notice = None;
            }
        }
        HeaderLayout {
            title_height,
            bars_visible: navigation || controls || filename.is_some(),
            benchmark_viewport: self.benchmark.is_comparing().then(|| {
                let size = ui.available_size() + Vec2::new(0.0, reader_height_adjustment);
                ReaderViewport::new(ui.ctx(), size, self.cache_mode())
            }),
        }
    }

    fn reader_errors(&mut self, ui: &mut egui::Ui) {
        if let Some((path, error)) = &self.failed_open {
            let mut reopen = false;
            let dismiss = top_bar(ui, "reader-errors", true, |ui| {
                let label = comic_error_label(ui, path, None, error);
                inset_label(ui, label);
                if matches!(
                    error,
                    Error::SourceChanged
                        | Error::DecoderReply
                        | Error::DecoderLaunch
                        | Error::DecoderStartup
                ) {
                    reopen = ui.small_button("Reopen comic").clicked();
                }
                let dismiss = ui.small_button("Dismiss");
                dismiss.clicked() && !dismiss.double_clicked()
            });
            if reopen {
                self.reopen(ui.ctx());
            } else if dismiss {
                self.failed_open = None;
            }
        } else if let Some(comic) = &self.comic {
            let mut recovery = None;
            let mut errors = self
                .visible_pages()
                .into_iter()
                .filter_map(|page| match self.textures.get(&page) {
                    Some(Rendered::Error(error)) => Some((page, error)),
                    _ => None,
                })
                .peekable();
            if self.page_failure.is_some() || errors.peek().is_some() {
                top_bar(ui, "reader-errors", true, |ui| {
                    if let Some((page, error)) = &self.page_failure {
                        let label = comic_error_label(
                            ui,
                            &comic.page_file_path(*page),
                            Some(comic.source_page(*page)),
                            error,
                        );
                        inset_label(ui, label);
                        let changed = matches!(error, Error::SourceChanged);
                        let action = if changed {
                            "Reopen comic"
                        } else {
                            "Retry page"
                        };
                        if !matches!(error, Error::Sandbox) && ui.small_button(action).clicked() {
                            recovery = Some((changed, *page));
                        }
                    }
                    for (page, error) in errors {
                        let label = comic_error_label(
                            ui,
                            &comic.page_file_path(page),
                            Some(comic.source_page(page)),
                            error,
                        );
                        inset_label(ui, label);
                    }
                });
            }
            match recovery {
                Some((true, _)) => self.reopen(ui.ctx()),
                Some((false, page)) => {
                    self.page_failure = None;
                    self.retry_page = Some(page);
                }
                None => {}
            }
        }
    }

    fn navigation_bar(&mut self, ui: &mut egui::Ui, controls: fn(&mut Self, &mut egui::Ui)) {
        if self.library_browser_active() {
            ui.horizontal_wrapped(|ui| controls(self, ui));
        } else {
            let reveal = self.reader_bar_hidden();
            self.bar_contents(ui, TopBar::Navigation, reveal, controls);
        }
    }

    fn measure_reader_bar(&mut self, ui: &mut egui::Ui, reveal: bool) -> f32 {
        // Lay out the real Reader controls in an invisible, disabled child because
        // wrapping can differ between the Reader and Benchmark at the same width.
        let (comic, page, fit, zoom) = self.benchmark.reader_reference();
        let saved = (
            self.comic.take(),
            self.position,
            self.jump,
            self.fit,
            self.zoom,
        );
        if let Some(comic) = &comic {
            self.position.set(page, comic.page_count());
        }
        self.jump = comic
            .as_ref()
            .map_or(1, |comic| comic.source_page(self.position.page) + 1);
        self.comic = comic;
        self.fit = fit;
        self.zoom = zoom;
        let mut reference = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("reader-bar-reference")
                .invisible(),
        );
        self.bar_contents(
            &mut reference,
            TopBar::Reader,
            reveal,
            Self::reader_controls,
        );
        (self.comic, self.position, self.jump, self.fit, self.zoom) = saved;
        reference.min_size().y
    }

    fn bar_contents(
        &mut self,
        ui: &mut egui::Ui,
        bar: TopBar,
        reveal: bool,
        contents: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if reveal {
                    self.show_bars_button(ui);
                }
                if ui.button("Hide").on_hover_text(bar.label()).clicked() {
                    self.update_hidden_bars(|bars| *bar.hidden(bars) = true);
                }
                if bar == TopBar::Navigation
                    && ui
                        .button("Hide all")
                        .on_hover_text("Hide all top bars (H)")
                        .clicked()
                {
                    self.set_all_bars_hidden(true);
                }
                ui.with_layout(
                    Layout::left_to_right(Align::Center).with_main_wrap(true),
                    |ui| {
                        contents(self, ui);
                    },
                );
            });
        });
    }

    fn show_bars_button(&mut self, ui: &mut egui::Ui) {
        if ui
            .button("Show bars")
            .on_hover_text("Show all top bars (H or Esc)")
            .clicked()
        {
            self.set_all_bars_hidden(false);
        }
    }

    fn navigation_controls(&mut self, ui: &mut egui::Ui) {
        self.navigation_primary(ui);
        self.navigation_secondary(ui);
    }

    fn navigation_primary(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        self.title_button(ui);
        ui.separator();
        if ui
            .selectable_label(self.library_active(), "Library")
            .clicked()
        {
            self.set_library_view(ui.ctx(), true);
        }
        if ui
            .selectable_label(!self.library_view && !self.benchmark.is_open(), "Reader")
            .clicked()
        {
            self.set_library_view(ui.ctx(), false);
        }
        ui.separator();
        if ui
            .add_enabled(!self.picking_path(), Button::new("Open comic…"))
            .clicked()
        {
            self.pick_comic(ui.ctx());
        }
        if ui
            .add_enabled(!self.picking_path(), Button::new("Open image folder…"))
            .clicked()
        {
            let purpose = if self.benchmark.is_open() {
                Pick::BenchmarkFolder
            } else {
                Pick::ImageFolder
            };
            self.pick(ui.ctx(), purpose);
        }
    }

    fn title_button(&mut self, ui: &mut egui::Ui) {
        if ui.button(RichText::new(APP_NAME).strong()).clicked() {
            self.set_library_view(ui.ctx(), true);
        }
    }

    fn navigation_secondary(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        if ui.button("Settings").clicked() {
            self.settings_open = true;
            self.confirm_clear = false;
        }
        if ui.button("About").clicked() {
            self.about = true;
        }
        if self.benchmark.settings.disabled {
            return;
        }
        let width = [BENCHMARK_LIBRARY_LABEL, BENCHMARK_READER_LABEL]
            .map(|label| toolbar_text_width(ui, label, egui::TextStyle::Button))
            .iter()
            .sum::<f32>();
        let spacing = ui.spacing();
        let size = egui::vec2(
            width + spacing.button_padding.x * 4.0 + spacing.item_spacing.x,
            spacing.interact_size.y,
        );
        ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
            if ui
                .add_enabled(
                    !self.picking_path(),
                    Button::new(BENCHMARK_LIBRARY_LABEL).selected(self.benchmark.is_browsing()),
                )
                .clicked()
                && !self.benchmark.is_browsing()
            {
                self.browse_benchmark(ui.ctx());
            }
            if ui
                .add_enabled(
                    !self.picking_path(),
                    Button::new(BENCHMARK_READER_LABEL).selected(self.benchmark.is_comparing()),
                )
                .clicked()
            {
                self.benchmark.compare();
            }
        });
    }

    fn active_comic_path(&self) -> Option<&Path> {
        if self.benchmark.is_browsing() {
            None
        } else if self.benchmark.is_comparing() {
            self.benchmark.path()
        } else {
            self.comic
                .as_ref()
                .map(|comic| comic.path.as_path())
                .or_else(|| self.failed_open.as_ref().map(|(path, _)| path.as_path()))
        }
    }

    fn file_label(&self) -> Option<String> {
        self.active_comic_path().map(|path| self.path_label(path))
    }

    fn path_label(&self, path: &Path) -> String {
        if self.show_full_path {
            path.to_string_lossy().into_owned()
        } else {
            display_name(path)
        }
    }

    fn benchmark_controls(&mut self, ui: &mut egui::Ui) {
        self.benchmark.controls(ui);
    }

    fn library_controls(&mut self, ui: &mut egui::Ui) {
        if ui
            .add_enabled(!self.picking_path(), Button::new("Add library folder…"))
            .clicked()
        {
            self.pick(ui.ctx(), Pick::Library);
        }
        if ui
            .add_enabled(
                !self.roots.is_empty() && self.scan.is_none(),
                Button::new("Refresh"),
            )
            .clicked()
        {
            self.notice = None;
            self.refresh(ui.ctx());
        }
        if self.scan.is_some() {
            ui.spinner();
        }
        if ui.button("Folders").clicked() {
            self.folders_dialog_open = true;
        }
        if self.folders.is_empty() && self.startup_folder.is_none() {
            self.library_saving_checkbox(ui);
            return;
        }
        // Wrap the checkbox and startup control together so their order is clear.
        let labels = toolbar_text_width(ui, SAVE_LIBRARY_LABEL, egui::TextStyle::Body)
            + toolbar_text_width(ui, STARTUP_FOLDER_LABEL, egui::TextStyle::Body);
        let spacing = ui.spacing();
        let size = egui::vec2(
            labels
                + FOLDER_COMBO_WIDTH
                + spacing.icon_width
                + spacing.icon_spacing
                + spacing.button_padding.x * 2.0
                + spacing.item_spacing.x * 2.0,
            spacing.interact_size.y,
        );
        ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
            self.library_saving_checkbox(ui);
            ui.label(STARTUP_FOLDER_LABEL);
            let mut startup = self.startup_folder.clone();
            ui.add_enabled_ui(self.remember && self.scan.is_none(), |ui| {
                folder_combo(
                    ui,
                    "startup-folder",
                    &self.folders,
                    self.entries.len(),
                    &mut startup,
                );
            });
            if startup != self.startup_folder
                && let Err(error) = self.set_startup_folder(startup)
            {
                self.report(error);
            }
        });
    }

    fn library_saving_checkbox(&mut self, ui: &mut egui::Ui) {
        let mut remember = self.remember;
        if ui
            .add_enabled(
                self.index_ok && self.scan.is_none(),
                egui::Checkbox::new(&mut remember, SAVE_LIBRARY_LABEL),
            )
            .on_hover_text("Keep the selected folders across launches. Turning this off clears the saved folder list.")
            .changed()
        {
            self.toggle_remember(remember);
        }
    }

    fn library(&mut self, ui: &mut egui::Ui) {
        let benchmarking = self.benchmark.is_browsing();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = TOOLBAR_ITEM_SPACING;
            inset_label(ui, egui::Label::new("Search"));
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Filename or folder")
                    .desired_width(200.0),
            );
            if !self.folders.is_empty() {
                inset_label(ui, egui::Label::new("Browse"));
                folder_combo(
                    ui,
                    "folder-filter",
                    &self.folders,
                    self.entries.len(),
                    &mut self.folder,
                );
            }
            self.library_view_controls(ui);
            if benchmarking && self.scan.is_some() {
                ui.spinner();
            }
        });
        panel_separator(ui);
        if self.entries.is_empty() {
            if self.scan.is_none() {
                let text = if self.roots.is_empty() {
                    if benchmarking {
                        "Add a folder in Library or use Open comic to start a comparison."
                    } else {
                        "Add a library folder to browse your comics."
                    }
                } else if self.folders.is_empty() {
                    "Library folders are unavailable."
                } else {
                    "No CBZ/ZIP comics or image folders found."
                };
                inset_label(ui, egui::Label::new(text));
            }
            return;
        }
        let filtered: Vec<_> =
            filtered_library_entries(&self.entries, self.folder.as_deref(), &self.query).collect();
        if filtered.is_empty() {
            self.cover_targets.clear();
            self.stop_cover_batch();
            inset_label(ui, egui::Label::new("No matching comics."));
            return;
        }
        let items = self.library_items(ui, &filtered);
        if let Some(sort) = items.sort {
            self.set_library_sort(sort);
            ui.ctx().request_repaint();
            return;
        }
        if let Some(entry) = items.open.cloned() {
            let source = OpenSource::Library(entry);
            if benchmarking {
                self.stop_cover_batch();
                self.benchmark
                    .load(ui.ctx(), source, self.skip_unsupported_media);
            } else {
                self.open(ui.ctx(), source);
            }
            return;
        }
        if !self.thumbnail_view_enabled {
            return;
        }
        let candidates = cover_order(&filtered, items.visible_covers);
        if !candidates
            .iter()
            .map(|entry| &entry.path)
            .eq(self.cover_targets.iter().map(|entry| &entry.path))
        {
            self.cover_targets = candidates.into_iter().cloned().collect();
            self.stop_cover_batch();
            let frame = ui.ctx().cumulative_frame_nr();
            for entry in &self.cover_targets {
                if let Some(cover) = self.covers.get_mut(&entry.path) {
                    cover.last_used = frame;
                }
            }
            ui.ctx().request_repaint();
        }
    }

    fn set_library_sort(&mut self, sort: Sort) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        library::sort(&mut self.entries, sort);
        if let Err(error) = self.edit_settings(|settings| {
            settings.library.sort = sort;
            Ok(())
        }) {
            self.report(error);
        }
    }

    fn reader_controls(&mut self, ui: &mut egui::Ui) {
        let previous_layout = self.reader_layout();
        let count = self.comic.as_ref().map_or(0, |comic| comic.page_count());

        ui.horizontal(|ui| {
            if ui
                .add_enabled(count > 0 && self.position.page > 0, Button::new("Previous"))
                .clicked()
            {
                self.step(false);
            }
            if ui
                .add_enabled(
                    count > 0
                        && self
                            .position
                            .pages(count)
                            .last()
                            .is_some_and(|last| last + 1 < count),
                    Button::new("Next"),
                )
                .clicked()
            {
                self.step(true);
            }
            let source_count = self
                .comic
                .as_ref()
                .map_or(0, |comic| comic.source_page_count());
            if page_jump(ui, &mut self.jump, source_count)
                && let Some(comic) = &self.comic
            {
                self.set_page(comic.index_for_source_page(self.jump.saturating_sub(1)));
            }
        });
        let previous_fit = self.fit;
        fit_combo(ui, "fit", &mut self.fit);
        if self.fit != previous_fit {
            self.zoom = DEFAULT_ZOOM;
        }
        ComboBox::from_id_salt("preload")
            .width(84.0)
            .selected_text(self.preload.label())
            .show_ui(ui, |ui| {
                for (option, label) in PRELOAD_OPTIONS {
                    ui.selectable_value(&mut self.preload, option, label);
                }
            })
            .response
            .on_hover_text("Preload pages before and after the current view, up to 512 MiB.");
        if previous_layout.preload != self.preload {
            self.preload_blocked = None;
        }
        if ui
            .checkbox(&mut self.position.double, "Two pages")
            .changed()
        {
            self.set_page(self.position.page);
        }
        ui.checkbox(&mut self.manga, "Manga")
            .on_hover_text("Read right to left");
        zoom_controls(ui, &mut self.zoom);
        let fullscreen_label = if self.fullscreen {
            "Exit fullscreen"
        } else {
            "Fullscreen"
        };
        {
            // Wrap the two controls together when there is no room on this row.
            let font = egui::TextStyle::Button.resolve(ui.style());
            let scaler_label = format!("Downsampler: {}", self.scaler.label());
            let [fullscreen_width, scaler_width] = ui.fonts_mut(|fonts| {
                [fullscreen_label, &scaler_label].map(|label| {
                    fonts
                        .layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::WHITE)
                        .size()
                        .x
                })
            });
            let spacing = ui.spacing();
            let padding = 2.0 * spacing.button_padding.x;
            let combo = (scaler_width + spacing.icon_width + spacing.item_spacing.x + padding)
                .max(spacing.combo_width);
            let size = egui::vec2(
                fullscreen_width + padding + spacing.item_spacing.x + combo,
                spacing.interact_size.y,
            );
            ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
                if ui.button(fullscreen_label).clicked() {
                    self.fullscreen(ui.ctx());
                }
                scaler_combo(ui, "page-scaler", "Downsampler: ", &mut self.scaler);
            });
        }
        if let Some((_, number)) = self.saved_page_shortcut()
            && ui.button(format!("Go to saved page {number}")).clicked()
        {
            self.reload_saved_progress();
            if let Some((page, _)) = self.saved_page_shortcut() {
                self.set_page(page);
            }
        }
        self.save_layout_changes(previous_layout);
    }

    fn reader(&mut self, ui: &mut egui::Ui) {
        let Some(comic) = &self.comic else {
            ui.centered_and_justified(|ui| {
                if self.opening.is_some() {
                    ui.spinner();
                } else {
                    let open = ui
                        .add_enabled(
                            !self.picking_path(),
                            Button::new(RichText::new("Open comic…").heading()).frame(false),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if open.clicked() && !open.double_clicked() && !open.triple_clicked() {
                        self.pick(ui.ctx(), Pick::Archive);
                    }
                }
            });
            return;
        };
        let page_count = comic.page_count();
        let viewport = ReaderViewport::new(ui.ctx(), ui.available_size(), self.cache_mode());
        self.queue_pages(ui.ctx(), viewport.size);
        let mut pages = self.visible_pages();
        let first_page = pages.contains(&0);
        let last_page = pages.contains(&(page_count - 1));
        let pages_ready = pages.iter().all(|page| self.textures.contains_key(page));
        if self.manga {
            pages.reverse();
        }
        let mut source_scale = viewport.pixel_ratio.recip();
        let mut ready_scale = source_scale;
        let extent = pages.iter().fold(Vec2::new(0.0, 1.0), |extent, &index| {
            let size = match self.textures.get(&index) {
                Some(Rendered::Image(page)) => {
                    source_scale = source_scale.min(viewport.source_scale(page.original));
                    ready_scale = ready_scale.min(texture_display_scale(
                        page.texture.size_vec2(),
                        page.original,
                        viewport.pixel_ratio,
                    ));
                    page.original
                }
                _ => Vec2::splat(MISSING_PAGE_SIDE),
            };
            Vec2::new(extent.x + size.x, extent.y.max(size.y))
        });
        let view = reader_view_size(viewport.size);
        let base_scale = self.fit.scale(view, extent, viewport.pixel_ratio);
        if pages_ready {
            cap_zoom(ui.ctx(), &mut self.zoom, source_scale / base_scale);
        }
        let scale = (self.zoom * base_scale).min(ready_scale);
        let drawn = extent * scale;
        let mut click = None;
        let scrollable = drawn.x > view.x + 0.5 || drawn.y > view.y + 0.5;
        let scroll = ScrollArea::both()
            .id_salt((self.generation, self.position.page, self.position.double))
            .auto_shrink([false; 2])
            .show_viewport(ui, |ui, visible| {
                let content = drawn + Vec2::splat(4.0);
                let canvas = viewport.size.max(content);
                let (rect, response) = ui.allocate_exact_size(canvas, egui::Sense::click());
                let mut x = rect.left() + ((canvas.x - content.x) * 0.5).max(0.0);
                let y = rect.top() + 2.0;
                for index in pages {
                    match self.textures.get(&index) {
                        Some(Rendered::Image(page)) => {
                            let size = page.original * scale;
                            let image_rect = page_image_rect(
                                egui::pos2(x, y),
                                size,
                                page.texture.size_vec2(),
                                viewport.pixel_ratio,
                            );
                            ui.painter().image(
                                page.texture.id(),
                                image_rect,
                                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                                egui::Color32::WHITE,
                            );
                            x = image_rect.right();
                        }
                        Some(Rendered::Error(_)) => {
                            x += MISSING_PAGE_SIDE * scale;
                        }
                        None => {
                            if self.page_failure.is_none() {
                                ui.put(
                                    egui::Rect::from_min_size(egui::pos2(x, y), Vec2::splat(28.0)),
                                    egui::Spinner::new(),
                                );
                            }
                            x += MISSING_PAGE_SIDE * scale;
                        }
                    }
                }
                if !scrollable
                    && response.clicked()
                    && let Some(pointer) = response.interact_pointer_pos()
                {
                    click = Some((pointer.x > rect.center().x) != self.manga);
                }
                visible.min.y
            });
        let mut allowed = [false; 2];
        let max_offset = (scroll.content_size.y - scroll.inner_rect.height()).max(0.0);
        if pages_ready
            && !self.settings_open
            && !self.about
            && !self.picking_path()
            && ui.rect_contains_pointer(scroll.inner_rect)
            && ui.ctx().dragged_id().is_none()
        {
            // Check where the view was before this frame's wheel input.
            allowed = [
                !first_page && scroll.inner <= 1.0,
                !last_page && scroll.inner >= max_offset - 1.0,
            ];
        }
        let wheel = ui.input(|input| self.scroll_page_turn.read(input, allowed));
        if let Some(next) = click.or(wheel) {
            self.step(next);
        }
    }

    fn folders_dialog(&mut self, ctx: &egui::Context) {
        if !self.folders_dialog_open {
            return;
        }
        let mut forget = None;
        let modal = egui::Modal::new(egui::Id::unique("folders-dialog")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Folders");
            if self.roots.is_empty() {
                ui.label("No library folders");
            } else {
                ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 150.0).clamp(80.0, 320.0))
                    .show(ui, |ui| {
                        for root in &self.roots {
                            ui.push_id(root, |ui| {
                                ui.horizontal(|ui| {
                                    let width = (ui.available_width() - 152.0).max(1.0);
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(width, ui.spacing().interact_size.y),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(display_name(root)).strong(),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                    let count = self
                                        .folders
                                        .iter()
                                        .find(|folder| &folder.path == root)
                                        .map(|folder| folder.comic_count);
                                    let status = if self.snapshots.get(root).is_some_and(|scan| scan.unavailable_roots != 0) {
                                        "Unavailable".to_owned()
                                    } else if let Some(count) = count {
                                        comic_count_label(count)
                                    } else if self.scan.is_some() {
                                        "Scanning…".to_owned()
                                    } else {
                                        "Not scanned".to_owned()
                                    };
                                    ui.weak(status);
                                    if ui
                                        .small_button("Forget")
                                        .on_hover_text("Remove this folder from the library. The desktop manages file access separately.")
                                        .clicked()
                                    {
                                        forget = Some(root.clone());
                                    }
                                });
                                ui.add(
                                    egui::Label::new(RichText::new(root.to_string_lossy()).weak())
                                        .wrap()
                                        .selectable(true),
                                );
                                ui.add_space(6.0);
                            });
                        }
                    });
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.picking_path(), Button::new("Add library folder…"))
                    .clicked()
                {
                    self.pick(ctx, Pick::Library);
                }
                ui.button("Done").clicked()
            })
            .inner
        });
        if let Some(root) = forget {
            self.forget_folder(ctx, &root);
        }
        if modal.inner || modal.should_close() {
            self.folders_dialog_open = false;
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("reader-settings")).show(ctx, |ui| {
            ui.set_width(365.0);
            ui.heading("Settings");
            ui.weak("Preferences are saved to disk when changed. Library folders and reading positions stay in memory for this session by default.");
            ui.add_space(6.0);
            let mut thumbnails = self.thumbnail_view_enabled;
            if ui.checkbox(&mut thumbnails, "Enable thumbnail view")
                .on_hover_text(format!("Preload covers and keep up to {COVER_CACHE_LIMIT} thumbnails in memory for this session."))
                .changed() && let Err(error) = self.toggle_thumbnail_view(thumbnails) {
                self.report(error);
            }

            if !self.benchmark.is_open() {
                self.library_saving_checkbox(ui);
            }
            let mut keep_progress = self.progress.is_some();
            if ui.add_enabled(
                self.progress_ok,
                egui::Checkbox::new(&mut keep_progress, "Save reading positions to disk"),
            ).on_hover_text("Reopen comics at your last page after a restart. Turning this off deletes saved positions.")
                .changed()
                && let Err(error) = self.toggle_progress(keep_progress)
            {
                self.report(error);
            }

            let mut show_full_path = self.show_full_path;
            if ui.checkbox(&mut show_full_path, "Show full file path in reader").changed() {
                match self.edit_settings(|settings| {
                    settings.privacy.show_full_path = show_full_path;
                    Ok(())
                }) {
                    Ok(()) => self.show_full_path = show_full_path,
                    Err(error) => self.report(error),
                }
            }
            let mut original_size = self.source_sizing;
            if ui
                .add_enabled(
                    self.cache_override.is_none(),
                    egui::Checkbox::new(&mut original_size, "Load pages at source file resolution"),
                )
                .on_hover_text("Keep the image's original detail up to the graphics size limit. By default, comic and manga pages fit the window to use less memory.")
                .changed()
                && let Err(error) = self.set_source_sizing(original_size)
            {
                self.report(error);
            }
            let mut skip_media = self.skip_unsupported_media;
            if ui
                .checkbox(&mut skip_media, "Skip unsupported media")
                .on_hover_text("Changing this restarts the open mixed-media comic at its first supported page the next time you open it.")
                .changed()
                && let Err(error) = self.set_skip_unsupported_media(skip_media)
            {
                self.report(error);
            }
            let mut bars = self.hidden_bars;
            for bar in TopBar::ALL {
                let hidden = bar.hidden(&mut bars);
                if ui.checkbox(hidden, bar.label())
                    .on_hover_text("Press H or Esc to show hidden bars.")
                    .changed()
                {
                    self.update_hidden_bars(|bars| *bar.hidden(bars) = *hidden);
                }
            }
            let mut hide_benchmark = self.benchmark.settings.disabled;
            if ui.checkbox(&mut hide_benchmark, HIDE_BENCHMARK_LABEL).changed()
                && let Err(error) = self.set_benchmark_disabled(ctx, hide_benchmark)
            {
                self.report(error);
            }
            ui.weak("Page images and thumbnails stay in memory.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Startup fit");
                let mut fit = self.default_fit;
                fit_combo(ui, "startup-fit", &mut fit)
                    .on_hover_text("Choose how the reader fits pages on launch. Zoom starts at 100%.");
                if fit != self.default_fit && let Err(error) = self.set_default_fit(fit) {
                    self.report(error);
                }
            });
            ui.horizontal(|ui| {
                ui.label("Default downsampler");
                let mut scaler = self.default_scaler;
                scaler_combo(ui, "default-scaler", "", &mut scaler);
                if scaler != self.default_scaler
                    && let Err(error) = self.set_default_scaler(scaler)
                {
                    self.report(error);
                }
            });
            ui.add_space(6.0);
            if self.confirm_clear && !self.benchmark.is_open() {
                ui.label("Delete saved library data and reading positions, and reset privacy settings?");
                ui.horizontal(|ui| {
                    if ui.button("Clear saved data").clicked() {
                        if let Err(error) = self.clear_saved() {
                            self.report(error);
                        }
                        self.confirm_clear = false;
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_clear = false;
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    if ui.button("Done").clicked() {
                        self.settings_open = false;
                    }
                    if !self.benchmark.is_open() && ui.button("Clear saved data…").clicked() {
                        self.confirm_clear = true;
                    }
                });
            }
        });
        if modal.should_close() {
            self.settings_open = false;
            self.confirm_clear = false;
        }
    }

    fn about_dialog(&mut self, ctx: &egui::Context) {
        if !self.about {
            return;
        }
        const DEPENDENCIES: &str =
            include_str!(concat!(env!("OUT_DIR"), "/about-dependencies.txt"));
        let modal = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading(APP_NAME);
            ui.weak(concat!("Version ", env!("CARGO_PKG_VERSION"), " · ", env!("CARGO_PKG_LICENSE")));
            ui.label(env!("CARGO_PKG_DESCRIPTION"));
            ui.weak("Renderer · wgpu (Vulkan)");
            ui.add_space(6.0);
            ui.strong("Security");
            ui.label("The Flatpak can read your configured Documents directory by default. The file browser and library only open items on read-only mounts. An isolated Landlock and seccomp decoder accepts only read-only regular files and enforces archive and image limits.");
            ui.add_space(6.0);
            ui.strong("Privacy");
            ui.label("Saving library folders and reading positions is opt-in. Pages and cover previews stay in memory. The app uses no network or telemetry.");
            ui.add_space(6.0);
            ui.weak("No warranty. See COPYING.txt and NOTICE for license terms and credits.");
            ui.add(egui::Separator::default().spacing(DIVIDER_SPACING));
            ui.collapsing("Direct dependencies", |ui| {
                ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 265.0).clamp(90.0, 310.0))
                    .show(ui, |ui| {
                        egui::Grid::new("about-dependencies")
                            .striped(true)
                            .spacing([32.0, 4.0])
                            .show(ui, |ui| {
                                ui.strong("Crate");
                                ui.strong("Version");
                                ui.end_row();
                                for (name, version) in DEPENDENCIES
                                    .lines()
                                    .filter_map(|line| line.split_once('\t'))
                                {
                                    ui.monospace(name);
                                    ui.label(version);
                                    ui.end_row();
                                }
                            });
                    });
            });
            ui.button("Close").clicked()
        });
        if modal.inner || modal.should_close() {
            self.about = false;
        }
    }

    fn show_content(&mut self, ui: &mut egui::Ui, benchmark_viewport: Option<ReaderViewport>) {
        let previous = self.benchmark.settings;
        let mut panel = CentralPanel::default();
        if self.library_active() || self.benchmark.is_open() {
            panel = panel
                .frame(egui::Frame::central_panel(ui.style()).inner_margin(TOOLBAR_SIDE_MARGIN));
        } else if self.comic.is_some() {
            panel = panel.frame(egui::Frame::new().fill(ui.visuals().panel_fill));
        }
        let choose = panel
            .show(ui, |ui| {
                if self.benchmark.is_browsing() {
                    ui.push_id("benchmark-library", |ui| self.library(ui));
                    false
                } else if let Some(viewport) = benchmark_viewport {
                    self.benchmark.show(
                        ui,
                        viewport,
                        self.position.double,
                        !self.hidden_bars.reader,
                        !self.picking_path(),
                    )
                } else {
                    if self.library_active() {
                        self.library(ui);
                    } else {
                        self.reader(ui);
                    }
                    false
                }
            })
            .inner;
        if let Err(error) = self.save_benchmark_settings(previous) {
            self.benchmark.settings = previous;
            self.benchmark.report(error);
        }
        if choose {
            self.pick(ui.ctx(), Pick::Benchmark);
        }
    }
}

fn top_bar<R>(
    ui: &mut egui::Ui,
    id: &'static str,
    divider: bool,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let frame = egui::Frame::new()
        .fill(ui.visuals().panel_fill)
        .inner_margin(egui::Margin::symmetric(
            TOOLBAR_SIDE_MARGIN,
            TOOLBAR_VERTICAL_MARGIN,
        ));
    Panel::top(id)
        .frame(frame)
        .show_separator_line(divider)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = TOOLBAR_ITEM_SPACING;
            contents(ui)
        })
        .inner
}

fn inset_label(ui: &mut egui::Ui, label: egui::Label) -> egui::Response {
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: ui.spacing().button_padding.x.round() as i8,
            ..egui::Margin::ZERO
        })
        .show(ui, |ui| ui.add(label))
        .inner
}

fn comic_error_label(
    ui: &egui::Ui,
    path: &Path,
    page: Option<usize>,
    error: &Error,
) -> egui::Label {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let message = match page {
        Some(page) => format!("Page {} — {error}\n{}", page + 1, path.display()),
        None => format!("{error}\n{}", path.display()),
    };
    let visuals = ui.visuals();
    let color = match (page, error) {
        (Some(_), Error::UnsupportedPage) => {
            if visuals.dark_mode {
                egui::Color32::from_rgb(255, 160, 64)
            } else {
                egui::Color32::from_rgb(156, 65, 0)
            }
        }
        (
            Some(_),
            Error::DecoderLimit(
                DecoderLimit::PageBytes { .. }
                | DecoderLimit::CompressedPageBytes { .. }
                | DecoderLimit::ImageDimensions { .. }
                | DecoderLimit::ImageDimensionsUnknown
                | DecoderLimit::ImageMemory
                | DecoderLimit::LargeImageMemory
                | DecoderLimit::PageStreamBytes,
            ),
        ) => {
            if visuals.dark_mode {
                egui::Color32::from_rgb(255, 216, 64)
            } else {
                egui::Color32::from_rgb(128, 95, 0)
            }
        }
        _ => visuals.error_fg_color,
    };
    egui::Label::new(RichText::new(message).color(color)).wrap()
}

fn toolbar_text_width(ui: &mut egui::Ui, label: &str, style: egui::TextStyle) -> f32 {
    let font = style.resolve(ui.style());
    ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(label.to_owned(), font, egui::Color32::WHITE)
            .size()
            .x
    })
}

fn panel_separator(ui: &mut egui::Ui) {
    let content = ui.available_rect_before_wrap();
    let panel = ui.clip_rect();
    let margin = (content.left() - panel.left())
        .max(panel.right() - content.right())
        .max(0.0);
    ui.add(
        egui::Separator::default()
            .horizontal()
            .spacing(DIVIDER_SPACING)
            .grow(margin),
    );
}

fn comic_count_label(count: usize) -> String {
    format!("{count} {}", if count == 1 { "comic" } else { "comics" })
}

fn filtered_library_entries<'a>(
    entries: &'a [Entry],
    folder: Option<&'a Path>,
    query: &str,
) -> impl DoubleEndedIterator<Item = &'a Entry> {
    let query = query.trim().to_lowercase();
    entries.iter().filter(move |entry| {
        folder.is_none_or(|folder| entry.path.starts_with(folder))
            && (query.is_empty()
                || entry.name.to_lowercase().contains(&query)
                || entry.folder.to_lowercase().contains(&query))
    })
}

fn random_index(count: NonZeroUsize) -> Option<usize> {
    let count = count.get();
    // Use a multiple of the count so each index has the same chance.
    let cutoff = usize::MAX - usize::MAX % count;
    let mut bytes = [0; size_of::<usize>()];
    loop {
        if getrandom(&mut bytes[..], GetRandomFlags::empty()).ok()? != bytes.len() {
            return None;
        }
        let value = usize::from_ne_bytes(bytes);
        if value < cutoff {
            return Some(value % count);
        }
    }
}

fn folder_combo(
    ui: &mut egui::Ui,
    id: &str,
    folders: &[Folder],
    total: usize,
    selected: &mut Option<PathBuf>,
) {
    let all = format!("All folders · {}", comic_count_label(total));
    let folder_label = |folder: &Folder| {
        format!(
            "{} · {}",
            folder.label,
            comic_count_label(folder.comic_count)
        )
    };
    let label = match selected {
        None => all.clone(),
        Some(path) => folders
            .iter()
            .find(|folder| &folder.path == path)
            .map_or_else(|| "Saved folder unavailable".to_owned(), folder_label),
    };
    ComboBox::from_id_salt(id)
        .width(FOLDER_COMBO_WIDTH)
        .wrap_mode(egui::TextWrapMode::Truncate)
        .selected_text(label)
        .show_ui(ui, |ui| {
            ui.selectable_value(selected, None, all);
            ScrollArea::vertical().max_height(240.0).show_rows(
                ui,
                ui.spacing().interact_size.y,
                folders.len(),
                |ui, rows| {
                    for row in rows {
                        let folder = &folders[row];
                        if ui
                            .push_id(&folder.path, |ui| {
                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                    ui.add(
                                        Button::selectable(
                                            selected.as_ref() == Some(&folder.path),
                                            folder_label(folder),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Truncate),
                                    )
                                    .on_hover_text(folder.path.to_string_lossy())
                                    .clicked()
                                })
                                .inner
                            })
                            .inner
                        {
                            *selected = Some(folder.path.clone());
                            ui.close();
                        }
                    }
                },
            );
        });
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
fn make_texture(image: image::RgbaImage, max_side: u32) -> PageImage {
    let original = [image.width(), image.height()];
    texture_from_raster(PageRaster {
        pixels: lanreading::comic::scale_to_max_side(image, max_side),
        original,
        downsampler: (original[0].max(original[1]) > max_side).then_some(Scaler::Triangle),
    })
}

fn reader_view_size(viewport: Vec2) -> Vec2 {
    (viewport - Vec2::splat(4.0)).max(Vec2::splat(1.0))
}

fn texture_display_scale(texture: Vec2, original: Vec2, pixel_ratio: f32) -> f32 {
    (texture.x / original.x).min(texture.y / original.y) / pixel_ratio
}

fn page_image_rect(origin: egui::Pos2, size: Vec2, texture: Vec2, pixel_ratio: f32) -> egui::Rect {
    let pixels = (size * pixel_ratio)
        .round()
        .clamp(Vec2::splat(1.0), texture);
    let origin = ((origin.to_vec2() * pixel_ratio).round() / pixel_ratio).to_pos2();
    egui::Rect::from_min_size(origin, pixels / pixel_ratio)
}

fn rendered_texture(ctx: &egui::Context, load: PageLoad, target: RasterTarget) -> Rendered {
    let PageLoad { image, elapsed } = load;
    Rendered::Image(RenderedPage {
        texture: ctx.load_texture("comic page", image.pixels, TextureOptions::LINEAR),
        original: image.original,
        requested_scaler: target.scaler_for([image.original.x as u32, image.original.y as u32]),
        downsampler: image.downsampler,
        elapsed,
    })
}

fn texture_from_raster(raster: PageRaster) -> PageImage {
    let image = raster.pixels;
    let pixels = ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    );
    PageImage {
        pixels,
        original: Vec2::new(raster.original[0] as f32, raster.original[1] as f32),
        downsampler: raster.downsampler,
    }
}

impl eframe::App for ReaderApp {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        self.advance_covers(ctx);
        self.poll_progress(ctx);
        self.shortcuts(ctx);
        let path = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .next()
        });
        if let Some(path) = path {
            if self.benchmark.is_open() {
                self.benchmark
                    .load(ctx, OpenSource::Selected(path), self.skip_unsupported_media);
            } else {
                self.open(ctx, OpenSource::Selected(path));
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let header = self.header(ui);
        self.show_content(ui, header.benchmark_viewport);

        if !header.bars_visible {
            let ctx = ui.ctx();
            if ctx.input(|input| {
                input.pointer.hover_pos().is_some_and(|pos| {
                    let top = input.viewport_rect().top() + header.title_height;
                    (top..top + 48.0).contains(&pos.y)
                })
            }) {
                egui::Area::new(egui::Id::unique("reveal-top-bars"))
                    .anchor(Align2::RIGHT_TOP, [-8.0, header.title_height + 5.0])
                    .show(ctx, |ui| self.show_bars_button(ui));
            }
        }
        self.folders_dialog(ui.ctx());
        self.settings_dialog(ui.ctx());
        self.about_dialog(ui.ctx());
        self.file_dialog(ui.ctx());
        window_bar::resize(ui.ctx());
        self.schedule_progress_repaint(ui.ctx());
    }

    fn on_exit(&mut self) {
        if self.flush_progress().is_err() {
            eprintln!("Could not save reading positions.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lanreading::comic::MAX_PAGES;

    #[test]
    fn bundled_fonts_cover_japanese_and_korean_filenames() {
        let ctx = egui::Context::default();
        let _app = ReaderApp::with_storage(&ctx, None, None, None);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.fonts_mut(|fonts| {
                for font in [
                    egui::FontId::proportional(14.0),
                    egui::FontId::monospace(14.0),
                ] {
                    for name in [
                        "漫画・第01巻 カタカナ ひらがな.cbz",
                        "만화 제1권.cbz",
                        "Vol. 01 — 日本語 한국어.zip",
                    ] {
                        assert!(fonts.has_glyphs(&font, name), "missing glyph in {name}");
                    }
                }
            });
            ui.label("Vol. 01 — 日本語 한국어.zip");
        });
        output.textures_delta.clear();
    }

    #[test]
    fn page_jump_keeps_toolbar_text_in_place_across_digit_counts() {
        let ctx = egui::Context::default();
        let mut positions = BTreeMap::new();
        for (mut page, count, digits) in [
            (1, 9, 3),
            (9, 99, 3),
            (10, 99, 3),
            (99, 999, 3),
            (100, 999, 3),
            (953, 953, 3),
            (990, 999, 3),
            (999, 1_000, 4),
            (1_000, 1_000, 4),
            (8_888, MAX_PAGES, 5),
            (MAX_PAGES, MAX_PAGES, 5),
        ] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.spacing_mut().item_spacing.x = TOOLBAR_ITEM_SPACING;
                ui.horizontal(|ui| {
                    assert!(!page_jump(ui, &mut page, count));
                    let mut fit = Fit::Page;
                    fit_combo(ui, "test-fit", &mut fit);
                });
            });
            output.textures_delta.clear();
            let text_rect = |label: &str| {
                output
                    .shapes
                    .iter()
                    .find_map(|entry| {
                        let egui::Shape::Text(text) = &entry.shape else {
                            return None;
                        };
                        (text.galley.job.text.trim() == label).then(|| text.visual_bounding_rect())
                    })
                    .expect("toolbar label is visible")
            };
            let prefix = text_rect("Page");
            let total = text_rect(&format!("of {count}"));
            let fit = text_rect("Fit page");
            let number = text_rect(&page.to_string());
            assert!(prefix.right() < number.left() && number.right() < total.left());
            assert!(total.right() < fit.left());
            let anchors = [prefix.min, total.min, fit.min];
            assert_eq!(
                anchors,
                *positions.entry(digits).or_insert(anchors),
                "{page}/{count}"
            );
            if count == 953 {
                let gap = fit.left() - total.right();
                assert!(gap <= 16.0, "extra space after the total: {gap}");
            }
        }
        assert!(positions[&3][1].x < positions[&4][1].x);
        assert!(positions[&3][2].x < positions[&4][2].x);
        assert!(positions[&4][2].x < positions[&5][2].x);
    }

    #[test]
    fn escape_returns_to_library_after_revealing_bars_and_exiting_fullscreen() {
        let root = tempfile::tempdir().expect("temporary comic and settings");
        for name in ["1.png", "2.png"] {
            std::fs::write(root.path().join(name), []).expect("indexable page name");
        }
        let ctx = egui::Context::default();
        let mut app =
            ReaderApp::with_storage(&ctx, None, None, Some(root.path().join("settings.json")));
        app.set_library_view(&ctx, false);
        app.show_comic(Comic::open(root.path()).expect("open comic"));
        app.set_page(1);
        app.hidden_bars = HiddenBars::ALL;
        app.fullscreen = true;
        let escape = |app: &mut ReaderApp| {
            let events = [true, false]
                .into_iter()
                .map(|pressed| egui::Event::Key {
                    key: Key::Escape,
                    physical_key: Some(Key::Escape),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .collect();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| app.shortcuts(ui.ctx()),
            );
            output.textures_delta.clear();
        };
        escape(&mut app);
        assert_eq!(app.hidden_bars, HiddenBars::default());
        assert!(app.fullscreen && !app.library_active());
        escape(&mut app);
        assert!(!app.fullscreen && !app.library_active());
        escape(&mut app);
        assert!(app.library_active());
        assert_eq!(app.position.page, 1);
        assert!(app.comic.is_some());
    }

    #[test]
    fn typing_a_page_number_does_not_flash_the_previous_position() {
        let folder = tempfile::tempdir().expect("temporary comic");
        for page in 1..=3 {
            std::fs::write(folder.path().join(format!("{page}.png")), [])
                .expect("indexable page name");
        }
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.show_comic(Comic::open(folder.path()).expect("index test comic"));
        app.set_page(1);
        let render = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| app.reader_controls(ui),
            );
            output.textures_delta.clear();
            output
        };
        let toolbar = render(&mut app, Vec::new());
        let page_box = toolbar
            .shapes
            .iter()
            .find_map(|entry| {
                let egui::Shape::Text(text) = &entry.shape else {
                    return None;
                };
                (text.galley.job.text.trim() == "Page")
                    .then(|| text.visual_bounding_rect().center())
            })
            .expect("page field is visible");
        let mut click = vec![egui::Event::PointerMoved(page_box)];
        click.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos: page_box,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        render(&mut app, click);
        let frame = render(&mut app, vec![egui::Event::Text("3".into())]);
        assert_eq!(app.position.page, 2, "typing jumps to page 3");
        assert!(!frame.shapes.iter().any(|entry| {
            matches!(&entry.shape, egui::Shape::Text(text) if text.galley.job.text.starts_with("Go to saved page"))
        }));
    }

    fn full_width_dividers(
        output: &egui::FullOutput,
        width: f32,
    ) -> impl Iterator<Item = f32> + '_ {
        output.shapes.iter().filter_map(move |entry| {
            let egui::Shape::LineSegment { points, .. } = &entry.shape else {
                return None;
            };
            (points[0].y == points[1].y
                && points[0].x.max(entry.clip_rect.left()) <= 0.5
                && points[1].x.min(entry.clip_rect.right()) >= width - 0.5)
                .then_some(points[0].y)
        })
    }

    #[test]
    fn reader_wheel_requires_two_fresh_scrolls_at_the_edge() {
        use egui::{MouseWheelSource, MouseWheelUnit, TouchPhase};

        let directory = tempfile::tempdir().expect("temporary comic");
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.library_view = false;
        app.fit = Fit::Actual;
        app.preload = Preload::EntireComic;
        for (index, height) in [80, 720, 80].into_iter().enumerate() {
            std::fs::write(directory.path().join(format!("{index}.png")), [])
                .expect("indexable image name");
            let texture = make_texture(image::RgbaImage::new(48, height), 8192);
            app.textures.insert(
                index,
                rendered_texture(
                    &ctx,
                    PageLoad {
                        image: texture,
                        elapsed: Duration::ZERO,
                    },
                    RasterTarget::Fit([8192; 2]),
                ),
            );
        }
        app.show_comic(Comic::open(directory.path()).expect("index test comic"));

        let mut time = 0.0;
        let mut render = |app: &mut ReaderApp, wheel: Option<egui::Event>| {
            time += 0.05;
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(640.0, 400.0));
            let events = std::iter::once(egui::Event::PointerMoved(screen.center()))
                .chain(wheel)
                .collect();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    CentralPanel::default().show(ui, |ui| app.reader(ui));
                },
            );
            output.textures_delta.clear();
        };
        let scroll = |delta, unit, phase, source| {
            Some(egui::Event::MouseWheel {
                unit,
                delta: Vec2::new(0.0, delta),
                phase,
                source,
                modifiers: egui::Modifiers::NONE,
            })
        };
        let swipe = |delta, phase| {
            scroll(
                delta,
                MouseWheelUnit::Point,
                phase,
                MouseWheelSource::Unknown,
            )
        };
        let notch = |delta| {
            scroll(
                delta,
                MouseWheelUnit::Line,
                TouchPhase::Move,
                MouseWheelSource::Wheel,
            )
        };

        render(&mut app, None);
        render(&mut app, None);
        render(&mut app, swipe(-30.0, TouchPhase::Start));
        render(&mut app, swipe(-30.0, TouchPhase::Move));
        assert_eq!(app.position.page, 0);
        render(&mut app, swipe(0.0, TouchPhase::End));
        render(&mut app, swipe(-30.0, TouchPhase::Start));
        assert_eq!(app.position.page, 1);
        render(&mut app, swipe(0.0, TouchPhase::End));

        render(&mut app, notch(-40.0));
        for _ in 0..12 {
            render(&mut app, None);
        }
        assert_eq!(
            app.position.page, 1,
            "reaching the bottom keeps this page open"
        );
        render(&mut app, notch(-1.0));
        assert_eq!(
            app.position.page, 1,
            "the first scroll at the bottom arms the turn"
        );
        render(&mut app, notch(-1.0));
        assert_eq!(app.position.page, 2);

        render(&mut app, notch(1.0));
        assert_eq!(app.position.page, 2);
        render(&mut app, notch(1.0));
        assert_eq!(app.position.page, 1);
        render(&mut app, notch(40.0));
        for _ in 0..12 {
            render(&mut app, None);
        }
        assert_eq!(
            app.position.page, 1,
            "reaching the top keeps this page open"
        );
        render(&mut app, notch(1.0));
        assert_eq!(
            app.position.page, 1,
            "the first scroll at the top arms the turn"
        );
        render(&mut app, notch(1.0));
        assert_eq!(app.position.page, 0);
    }

    #[test]
    fn ctrl_arrows_follow_filtered_library_order_and_restore_progress() {
        let directory = tempfile::tempdir().expect("temporary library");
        let shelf = directory.path().join("shelf");
        let other_shelf = directory.path().join("other shelf");
        let earlier = shelf.join("01 Match");
        let later = shelf.join("04 Match");
        for comic in [
            &earlier,
            &shelf.join("02 Other"),
            &other_shelf.join("03 Match"),
            &later,
        ] {
            std::fs::create_dir_all(comic).expect("create image comic");
            for page in 1..=3 {
                std::fs::write(comic.join(format!("{page}.png")), []).expect("indexable page");
            }
        }
        let ctx = egui::Context::default();
        let config = directory.path().join("settings.json");
        let mut app = ReaderApp::with_storage(&ctx, None, None, Some(config));
        app.entries = library::scan(&[shelf.clone(), other_shelf])
            .expect("scan both shelves")
            .entries;
        app.set_library_sort(Sort::NameDescending);
        app.folder = Some(shelf);
        app.query = "MATCH".into();
        app.manga = true;
        app.set_library_view(&ctx, false);
        app.show_comic(Comic::open(&later).expect("open starting comic"));
        app.set_page(1);

        let press = |app: &mut ReaderApp, key, modifiers| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: [true, false]
                        .map(|pressed| egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers,
                        })
                        .to_vec(),
                    ..Default::default()
                },
                |ui| app.shortcuts(ui.ctx()),
            );
            output.textures_delta.clear();
        };
        let finish_open = |app: &mut ReaderApp| {
            let result = app
                .open
                .as_ref()
                .expect("shortcut starts opening a comic")
                .0
                .recv_timeout(Duration::from_secs(2))
                .expect("neighbor opened");
            let (tx, rx) = mpsc::channel();
            tx.send(result).expect("requeue completed open");
            app.open = Some(Job(rx));
            app.poll(&ctx);
        };

        press(&mut app, Key::ArrowLeft, egui::Modifiers::CTRL);
        assert!(app.open.is_none());
        assert_eq!(app.position.page, 1);

        press(&mut app, Key::ArrowRight, egui::Modifiers::CTRL);
        finish_open(&mut app);
        assert_eq!(app.comic.as_ref().expect("next comic").path, earlier);
        assert_eq!(app.position.page, 0);

        press(&mut app, Key::ArrowLeft, egui::Modifiers::NONE);
        assert_eq!(app.position.page, 1);
        press(&mut app, Key::ArrowRight, egui::Modifiers::CTRL);
        assert!(app.open.is_none());
        assert_eq!(app.position.page, 1);

        press(&mut app, Key::ArrowLeft, egui::Modifiers::CTRL);
        finish_open(&mut app);
        assert_eq!(app.comic.as_ref().expect("previous comic").path, later);
        assert_eq!(app.position.page, 1);
    }

    #[test]
    fn random_comic_shortcut_uses_the_folder_and_excludes_search_and_current_comic() {
        let directory = tempfile::tempdir().expect("temporary library");
        let shelf = directory.path().join("Shelf");
        let current = shelf.join("Current comic");
        let nested = shelf.join("Series");
        let next = nested.join("Issue 10.zip");
        let other = directory.path().join("Other shelf");
        let across = other.join("Issue 100.cbz");
        for folder in [&current, &nested, &other] {
            std::fs::create_dir_all(folder).expect("create library fixtures");
        }
        for path in [current.join("1.png"), next.clone(), across.clone()] {
            std::fs::write(path, []).expect("write indexable comic or page");
        }
        let entries = library::scan(&[shelf.clone(), other])
            .expect("scan both shelves")
            .entries;
        let ctx = egui::Context::default();
        let new_reader = || {
            let mut app = ReaderApp::with_storage(&ctx, None, None, None);
            app.entries.clone_from(&entries);
            app.query = "current comic".into();
            app.set_library_view(&ctx, false);
            app.show_comic(Comic::open(&current).expect("open current comic"));
            app
        };
        let press_r = |app: &mut ReaderApp, modifiers| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: [true, false]
                        .map(|pressed| egui::Event::Key {
                            key: Key::R,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers,
                        })
                        .to_vec(),
                    ..Default::default()
                },
                |ui| app.shortcuts(ui.ctx()),
            );
            output.textures_delta.clear();
        };

        let mut selected = new_reader();
        selected.folder = Some(current.clone());
        press_r(&mut selected, egui::Modifiers::NONE);
        assert!(selected.opening.is_none());
        assert_eq!(selected.comic.as_ref().expect("still open").path, current);
        assert_eq!(
            selected.notice.as_deref(),
            Some("No other comics in the selected library folders.")
        );

        selected.folder = Some(shelf);
        press_r(&mut selected, egui::Modifiers::CTRL);
        assert!(selected.opening.is_none());
        press_r(&mut selected, egui::Modifiers::NONE);
        assert_eq!(selected.opening.as_deref(), Some(next.as_path()));

        let mut all_folders = new_reader();
        all_folders.entries.retain(|entry| entry.path != next);
        all_folders.set_library_view(&ctx, true);
        press_r(&mut all_folders, egui::Modifiers::NONE);
        assert!(all_folders.opening.is_none());
        all_folders.set_library_view(&ctx, false);
        press_r(&mut all_folders, egui::Modifiers::NONE);
        assert_eq!(all_folders.opening.as_deref(), Some(across.as_path()));
    }

    #[test]
    fn saved_library_reopens_after_reselecting_an_unavailable_folder() {
        let directory = tempfile::tempdir().expect("temporary library");
        let root = directory.path().join("Comics");
        let inaccessible = directory.path().join("Moved");
        let other_root = directory.path().join("Other comics");
        std::fs::create_dir(&root).expect("create library folder");
        std::fs::create_dir(&other_root).expect("create second library folder");
        std::fs::write(root.join("Issue.cbz"), []).expect("add indexable comic");
        let other_comic = other_root.join("Other issue.cbz");
        std::fs::write(&other_comic, []).expect("add another indexable comic");

        let ctx = egui::Context::default();
        let storage = directory.path().join("data");
        let settings = directory.path().join("config/settings.json");
        let new_app =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(settings.clone()));
        let mut first = new_app();
        first.roots = vec![root.clone(), other_root.clone()];
        first.toggle_remember(true);
        let revision = first.index.revision;
        std::fs::rename(&root, &inaccessible).expect("make the saved folder unavailable");

        let mut reopened = new_app();
        finish_library_scan(&ctx, &mut reopened);
        assert_eq!(reopened.roots, [root.clone(), other_root.clone()]);
        assert_eq!(reopened.entries.len(), 1);
        assert_eq!(reopened.entries[0].path, other_comic);
        assert!(
            reopened
                .notice
                .as_deref()
                .expect("access notice")
                .contains("library folders are unavailable")
        );

        std::fs::rename(&inaccessible, &root).expect("restore folder access");
        reopened.select_path(&ctx, Pick::Library, root.clone());
        finish_library_scan(&ctx, &mut reopened);
        assert_eq!(reopened.entries.len(), 2);
        assert_eq!(reopened.roots, [root, other_root]);
        assert_eq!(reopened.index.revision, revision);
    }

    #[test]
    fn library_list_columns_and_thumbnail_rows_are_configurable() {
        let directory = tempfile::tempdir().expect("temporary library");
        let root = directory.path().join("Comics shelf");
        let series = root.join("Series");
        std::fs::create_dir_all(&series).expect("create nested shelf");
        for number in 1..=5 {
            let comic = series.join(format!("Issue {number}"));
            std::fs::create_dir(&comic).expect("create image comic");
            let page = comic.join("page.png");
            image::RgbaImage::from_pixel(12, 18, image::Rgba([64, 60, 96, 255]))
                .save(&page)
                .expect("write comic cover");
            std::fs::File::open(&page)
                .expect("open cover fixture")
                .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
                .expect("set cover timestamp");
        }
        let ctx = egui::Context::default();
        let path = directory.path().join("settings.json");
        let start = || ReaderApp::with_storage(&ctx, None, None, Some(path.clone()));
        let mut app = start();

        let width = 680.0;
        let pointer_button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let render_frame = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(width, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    CentralPanel::default().show(ui, |ui| app.library(ui));
                },
            );
            output.textures_delta.clear();
            let list_header = app.library_layout == LibraryView::List && !app.entries.is_empty();
            assert_eq!(
                full_width_dividers(&output, width).count(),
                1 + usize::from(list_header),
                "library dividers must span the window"
            );
            output
        };
        let render = |app: &mut ReaderApp, click: Option<egui::Pos2>| {
            let events = click.map_or_else(Vec::new, |pos| {
                vec![
                    egui::Event::PointerMoved(pos),
                    pointer_button(pos, true),
                    pointer_button(pos, false),
                ]
            });
            render_frame(app, events)
                .shapes
                .into_iter()
                .filter_map(|entry| {
                    let egui::Shape::Text(text) = entry.shape else {
                        return None;
                    };
                    Some((text.galley.job.text.clone(), text.visual_bounding_rect()))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let chevron_points_up = |app: &mut ReaderApp, heading: egui::Rect| {
            render_frame(app, Vec::new())
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Path(path) = &entry.shape else {
                        return None;
                    };
                    let [left, tip, right] = path.points.as_slice() else {
                        return None;
                    };
                    (!path.closed
                        && left.y == right.y
                        && left.x < tip.x
                        && tip.x < right.x
                        && (0.0..=10.0).contains(&(left.x - heading.right()))
                        && (tip.y - heading.center().y).abs() < 8.0
                        && path.points.iter().all(|pos| entry.clip_rect.contains(*pos)))
                    .then_some(tip.y < left.y)
                })
                .expect("visible sort chevron beside the active heading")
        };

        let _ = render(&mut app, None);
        app.entries = library::scan(&[root]).expect("scan fixtures").entries;
        library::sort(&mut app.entries, Sort::Name);
        let labels = render(&mut app, None);
        assert_eq!(app.library_columns, default_columns());
        assert!(labels["Thumbnails"].right() < labels["Name A–Z"].left());
        assert!(labels["Name A–Z"].right() < labels["Columns"].left());
        assert!(labels["Name"].left() < labels["Library"].left());
        assert!((130.0..134.0).contains(&(labels["File size"].left() - labels["Library"].left())));
        assert!(labels["File size"].left() < labels["Last modified"].left());
        assert!(labels.contains_key(&library::size_label(app.entries[0].size)));
        assert!(labels["1970-01-01 00:00 UTC"].right() < width);
        assert!(labels["Issue 1"].left() < labels["Comics shelf"].left());
        assert!((labels["Name"].left() - labels["Issue 1"].left()).abs() < 2.0);
        assert!(!labels.contains_key("Folder"));
        assert!(app.cover_job.is_none());

        assert!(chevron_points_up(&mut app, labels["Name"]));
        let _ = render(&mut app, Some(labels["Name"].center()));
        let labels = render(&mut app, None);
        assert!(!chevron_points_up(&mut app, labels["Name"]));
        assert!(labels.contains_key("Name Z–A"));
        assert!(labels["Issue 5"].top() < labels["Issue 1"].top());
        assert_eq!(start().sort, Sort::NameDescending);
        let _ = render(&mut app, Some(labels["Last modified"].center()));
        let labels = render(&mut app, None);
        assert_eq!(app.sort, Sort::ModifiedNewest);
        assert!(labels["Last modified (newest first)"].right() < labels["Columns"].left());
        let _ = render(&mut app, Some(labels["Last modified"].center()));
        let labels = render(&mut app, None);
        assert_eq!(start().sort, Sort::ModifiedOldest);
        assert!(chevron_points_up(&mut app, labels["Last modified"]));
        let _ = render(&mut app, Some(labels["File size"].center()));
        let labels = render(&mut app, None);
        assert_eq!(app.sort, Sort::Smallest);
        let _ = render(&mut app, Some(labels["File size"].center()));
        let labels = render(&mut app, None);
        assert_eq!(start().sort, Sort::Largest);
        let _ = render(&mut app, Some(labels["Largest file first"].center()));
        let labels = render(&mut app, None);
        let _ = render(&mut app, Some(labels["Comic title A–Z"].center()));
        let labels = render(&mut app, None);
        assert_eq!(start().sort, Sort::ComicTitle);
        assert!(labels["Comic title A–Z"].right() < labels["Columns"].left());
        let _ = render(&mut app, Some(labels["Name"].center()));
        let labels = render(&mut app, None);
        assert_eq!(start().sort, Sort::Name);
        assert!(chevron_points_up(&mut app, labels["Name"]));

        let _ = render(&mut app, Some(labels["Thumbnails"].center()));
        assert_eq!(app.library_layout, LibraryView::List);
        assert!(app.cover_job.is_none());

        let _ = render(&mut app, Some(labels["Columns"].center()));
        let labels = render(&mut app, None);
        assert!(!labels.contains_key("Folder"));
        let _ = render(&mut app, Some(labels["Library"].center()));
        let _ = render(&mut app, None);
        assert!(!app.library_columns.contains(&LibraryColumn::Library));
        assert!(!start().library_columns.contains(&LibraryColumn::Library));

        app.toggle_thumbnail_view(true)
            .expect("enable thumbnail view");
        assert_eq!(app.library_layout, LibraryView::List);
        assert!(app.cover_job.is_none());
        let labels = render(&mut app, None);
        assert!(
            !app.cover_targets.is_empty(),
            "enabling thumbnails prepares a preload plan"
        );
        assert!(
            app.cover_job.is_none(),
            "drawing only queues thumbnail work"
        );
        app.advance_covers(&ctx);
        assert!(app.cover_job.is_some(), "logic starts preparing covers");

        for entry in 0..app.entries.len() {
            let (tx, rx) = mpsc::channel();
            tx.send((
                app.cover_generation,
                app.entries[entry].path.clone(),
                Ok(make_texture(image::RgbaImage::new(12, 18), COVER_SIDE)),
            ))
            .expect("send completed thumbnail");
            drop(tx);
            app.cover_job = Some(CoverJob::new(rx));
            app.poll_covers(&ctx);
        }
        let cover_path = app.entries[0].path.clone();
        let cover = app.covers[&cover_path]
            .texture
            .as_ref()
            .expect("cover is ready in List");
        assert_eq!(cover.size(), [12, 18]);
        let cover_id = cover.id();

        let _ = render(&mut app, Some(labels["Thumbnails"].center()));
        let mut labels = render(&mut app, None);
        assert_eq!(app.library_layout, LibraryView::Thumbnails);
        assert!(labels.contains_key("Name A–Z"));
        assert!(!labels.contains_key("File size"));
        assert!(labels["Issue 1"].left() < labels["Issue 2"].left());
        assert_eq!(labels["Issue 1"].top(), labels["Issue 2"].top());
        assert!(labels["Issue 1"].top() < labels["Issue 5"].top());
        assert_eq!(start().library_layout, LibraryView::Thumbnails);

        for _ in 0..3 {
            let _ = render(&mut app, Some(labels["List"].center()));
            assert_eq!(app.library_layout, LibraryView::List);
            let list = render(&mut app, None);
            let _ = render(&mut app, Some(list["Thumbnails"].center()));
            assert_eq!(app.library_layout, LibraryView::Thumbnails);
            labels = render(&mut app, None);
            assert!(app.cover_job.is_none());
            assert_eq!(
                app.covers[&cover_path]
                    .texture
                    .as_ref()
                    .map(TextureHandle::id),
                Some(cover_id)
            );
        }
        app.browse_benchmark(&ctx);
        let _ = render(&mut app, None);
        app.advance_covers(&ctx);
        assert!(app.cover_job.is_none());
        assert_eq!(
            app.covers[&cover_path]
                .texture
                .as_ref()
                .map(TextureHandle::id),
            Some(cover_id),
        );
        app.set_library_view(&ctx, true);
        labels = render(&mut app, None);
        let (pending_cover, results) = mpsc::channel();
        let cover_job = CoverJob::new(results);
        let cover_stopped = cover_job.stopped.clone();
        app.cover_job = Some(cover_job);
        let _ = render(&mut app, Some(labels["Issue 2"].center()));
        assert!(app.pending_open.is_some() || app.open.is_some());
        assert!(!app.library_view);
        assert!(!cover_stopped.load(Ordering::Relaxed));
        pending_cover
            .send((
                app.cover_generation,
                cover_path.clone(),
                Ok(make_texture(image::RgbaImage::new(18, 24), COVER_SIDE)),
            ))
            .expect("finish a cover while Reader is open");
        app.advance_covers(&ctx);
        let texture = app.covers[&cover_path]
            .texture
            .as_ref()
            .expect("ready cover");
        assert_eq!(texture.size(), [18, 24]);
        app.toggle_thumbnail_view(false)
            .expect("disable thumbnail view");
        assert!(cover_stopped.load(Ordering::Relaxed));
        assert!(app.covers.is_empty());
        assert_eq!(start().library_layout, LibraryView::List);
    }

    #[test]
    fn superseded_comic_open_cannot_replace_the_latest_selection() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().expect("temporary comics");
        let earlier = directory.path().join("Earlier");
        let latest = directory.path().join("Latest");
        for path in [&earlier, &latest] {
            std::fs::create_dir(path).expect("create image folder");
            std::fs::write(path.join("page.png"), []).expect("indexable page");
        }

        for old_reply in [
            Some(Ok(Comic::open(&earlier).expect("open earlier comic"))),
            Some(Err(Error::Archive)),
            None,
        ] {
            let mut app = ReaderApp::with_storage(&ctx, None, None, None);
            let (finish_old, old) = mpsc::channel();
            let old_generation = app.generation;
            app.opening = Some(earlier.clone());
            app.open = Some(Job(old));

            app.open(&ctx, OpenSource::Selected(latest.clone()));
            assert!(app.pending_open.is_some());
            assert!(!app.library_view);
            if let Some(reply) = old_reply {
                finish_old
                    .send((old_generation, reply))
                    .expect("finish superseded open");
            }
            drop(finish_old);
            app.poll(&ctx);

            assert!(app.pending_open.is_none());
            assert_eq!(app.opening.as_deref(), Some(latest.as_path()));
            assert!(app.comic.is_none() && app.failed_open.is_none() && app.notice.is_none());
            let reply = app
                .open
                .take()
                .expect("the latest selection started")
                .0
                .recv_timeout(Duration::from_secs(2))
                .expect("latest open completed");
            let (finish_new, new) = mpsc::channel();
            finish_new.send(reply).expect("deliver the latest result");
            app.open = Some(Job(new));
            app.poll(&ctx);

            assert!(app.open.is_none() && app.opening.is_none() && app.failed_open.is_none());
            assert_eq!(
                app.comic.as_ref().map(|comic| comic.path.as_path()),
                Some(latest.as_path())
            );
        }
    }

    fn finish_library_scan(ctx: &egui::Context, app: &mut ReaderApp) {
        while let Some(mut scan) = app.scan.take() {
            let result = scan
                .job
                .0
                .recv_timeout(Duration::from_secs(5))
                .expect("scan completed");
            let (tx, rx) = mpsc::channel();
            tx.send(result).expect("deliver scan result");
            scan.job = Job(rx);
            app.scan = Some(scan);
            app.poll(ctx);
        }
    }

    #[test]
    fn selected_refresh_replaces_its_subtree_and_preserves_other_covers() {
        let ctx = egui::Context::default();
        let temporary = tempfile::tempdir().expect("library fixtures");
        let shelf = temporary.path().join("Shelf");
        let series = shelf.join("Series");
        let extra = series.join("Extras");
        let other = temporary.path().join("Other");
        std::fs::create_dir_all(&extra).expect("series subtree");
        std::fs::create_dir(&other).expect("other root");
        let changed = extra.join("Changed.cbz");
        let removed = series.join("Removed.cbz");
        let added = series.join("Added.cbz");
        let sibling = shelf.join("Sibling.cbz");
        let unrelated = other.join("Unrelated.cbz");
        for file in [&changed, &removed, &sibling, &unrelated] {
            std::fs::write(file, [1]).expect("indexable comic");
        }
        let fixed_time = std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH);
        std::fs::File::open(&changed)
            .expect("open comic fixture")
            .set_times(fixed_time)
            .expect("set its original modification time");

        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.roots.push(shelf.clone());
        app.refresh_all(&ctx);
        finish_library_scan(&ctx, &mut app);
        let cover = || CachedCover {
            texture: Some(ctx.load_texture(
                "test cover",
                ColorImage::filled([1, 1], egui::Color32::BLACK),
                TextureOptions::LINEAR,
            )),
            last_used: 1,
        };
        app.covers
            .extend([&changed, &removed, &sibling].map(|path| (path.clone(), cover())));
        std::fs::write(&sibling, [2, 3]).expect("change an unselected sibling");
        app.select_path(&ctx, Pick::Library, other.clone());
        finish_library_scan(&ctx, &mut app);
        let size = |app: &ReaderApp, path: &Path| {
            app.entries
                .iter()
                .find(|entry| entry.path == path)
                .expect("find the indexed comic")
                .size
        };
        assert_eq!(
            size(&app, &sibling),
            1,
            "adding a folder must not scan the earlier root"
        );
        app.covers.insert(unrelated.clone(), cover());

        std::fs::write(&unrelated, [4, 5]).expect("change a different root");
        std::fs::write(&changed, [6]).expect("same-size update");
        std::fs::File::open(&changed)
            .expect("open the updated comic")
            .set_times(fixed_time)
            .expect("restore the modification time");
        std::fs::remove_file(&removed).expect("remove an indexed comic");
        std::fs::write(&added, [7]).expect("add a comic to the series");
        app.folder = Some(series.clone());
        app.refresh(&ctx);
        finish_library_scan(&ctx, &mut app);

        assert_eq!(app.folder.as_deref(), Some(series.as_path()));
        assert_eq!(size(&app, &sibling), 1);
        assert_eq!(size(&app, &unrelated), 1);
        assert_eq!(size(&app, &added), 1);
        assert!(!app.entries.iter().any(|entry| entry.path == removed));
        assert!(!app.covers.contains_key(&changed));
        assert!(!app.covers.contains_key(&removed));
        assert!(app.covers.contains_key(&sibling));
        assert!(app.covers.contains_key(&unrelated));
        assert_eq!(
            app.folders
                .iter()
                .find(|folder| folder.path == series)
                .expect("the series is still indexed")
                .comic_count,
            2
        );

        app.folder = None;
        app.refresh(&ctx);
        finish_library_scan(&ctx, &mut app);
        assert_eq!(size(&app, &sibling), 2);
        assert_eq!(size(&app, &unrelated), 2);
    }

    #[test]
    fn unplugged_library_releases_entries_and_ignores_late_covers_until_refresh() {
        let ctx = egui::Context::default();
        let temporary = tempfile::tempdir().expect("library fixtures");
        let root = temporary.path().join("Shelf");
        let unplugged = temporary.path().join("Unplugged");
        std::fs::create_dir(&root).expect("initial library");
        let comic = root.join("Issue.cbz");
        std::fs::write(&comic, []).expect("indexable comic");
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.thumbnail_view_enabled = true;
        app.select_path(&ctx, Pick::Library, root.clone());
        finish_library_scan(&ctx, &mut app);
        app.covers.insert(
            comic.clone(),
            CachedCover {
                texture: None,
                last_used: 1,
            },
        );
        let generation = app.cover_generation;
        let (finish_cover, results) = mpsc::channel();
        app.cover_job = Some(CoverJob::new(results));
        std::fs::rename(&root, &unplugged).expect("unplug library");
        app.folder = Some(root.clone());
        app.refresh(&ctx);
        finish_library_scan(&ctx, &mut app);

        assert_eq!(app.roots.as_slice(), std::slice::from_ref(&root));
        assert_eq!(app.snapshots[&root].unavailable_roots, 1);
        assert!(app.snapshots[&root].entries.is_empty());
        assert!(app.entries.is_empty() && app.covers.is_empty() && app.folders.is_empty());
        assert!(app.folder.is_none());
        finish_cover
            .send((generation, comic.clone(), Err(Error::Image)))
            .expect("late cover result");
        app.poll_covers(&ctx);
        assert!(app.covers.is_empty());
        app.folders_dialog_open = true;
        let render = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(720.0, 480.0),
            )),
            ..Default::default()
        };
        let mut warmup = ctx.run_ui(render(), |ui| app.folders_dialog(ui.ctx()));
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(render(), |ui| app.folders_dialog(ui.ctx()));
        output.textures_delta.clear();
        text_shape(&output, "Unavailable");

        std::fs::rename(&unplugged, &root).expect("restore library access");
        app.poll(&ctx);
        assert!(app.entries.is_empty());
        app.refresh(&ctx);
        finish_library_scan(&ctx, &mut app);
        assert_eq!(app.entries[0].path, comic);
        assert_eq!(app.snapshots[&root].unavailable_roots, 0);
    }

    #[test]
    fn an_in_flight_scan_cannot_restore_a_forgotten_library_folder() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().expect("temporary library");
        let root = directory.path().to_path_buf();
        std::fs::write(root.join("sample.cbz"), []).expect("indexable comic");

        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.roots.push(root.clone());
        app.folder = Some(root.clone());
        let old_scan = library::scan(&app.roots).expect("scan the original library");
        assert_eq!(old_scan.entries.len(), 1);
        let (finish_scan, scan) = mpsc::channel();
        app.scan = Some(LibraryScan {
            job: Job(scan),
            forgotten_roots: BTreeSet::new(),
        });
        app.forget_folder(&ctx, &root);
        assert!(app.roots.is_empty() && app.folder.is_none());

        assert!(
            finish_scan
                .send(vec![(
                    ScanScope {
                        root: root.clone(),
                        path: root
                    },
                    Ok(old_scan)
                )])
                .is_ok()
        );
        app.poll(&ctx);
        assert!(app.scan.is_none() && app.pending_scans.is_empty());
        assert!(app.roots.is_empty() && app.entries.is_empty() && app.folders.is_empty());
        assert!(app.notice.is_none());
    }

    #[test]
    fn failed_open_reports_its_filename_and_ignores_the_second_click() {
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        let position = egui::pos2(440.0, 280.0);
        let time = std::cell::Cell::new(0.0);
        let frame = |app: &mut ReaderApp, events| {
            time.set(time.get() + 0.02);
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(880.0, 550.0),
                    )),
                    time: Some(time.get()),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if app.library_view {
                        ui.centered_and_justified(|ui| {
                            if ui.button("Open test comic").clicked() {
                                app.set_library_view(&ctx, false);
                                app.opening = Some(PathBuf::from("/private/example/oversize.cbz"));
                                app.report_open_failure(Error::Empty);
                            }
                        });
                    } else {
                        let header = app.header(ui);
                        app.show_content(ui, header.benchmark_viewport);
                    }
                },
            );
            output.textures_delta.clear();
            output
        };
        let press = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let click = || {
            vec![
                egui::Event::PointerMoved(position),
                press(true),
                press(false),
            ]
        };
        let _ = frame(&mut app, vec![]);
        let _ = frame(&mut app, click());
        assert!(!app.library_view);
        let output = frame(&mut app, vec![]);
        let filename = text_shape(&output, "oversize.cbz");
        let error = text_shape(&output, &Error::Empty.to_string());
        assert!(
            error
                .galley
                .job
                .text
                .contains("/private/example/oversize.cbz")
        );
        assert_eq!(
            error.galley.job.sections[0].format.color,
            ctx.style_of(ctx.theme()).visuals.error_fg_color
        );
        assert!(filename.visual_bounding_rect().bottom() < error.visual_bounding_rect().top());
        let _ = frame(&mut app, click());
        assert!(
            !app.picking_path(),
            "second click must stay part of the original open"
        );
        time.set(time.get() + 0.5);
        let _ = frame(&mut app, click());
        assert!(app.picking_path(), "a later click still opens the picker");
    }

    fn text_shape<'a>(output: &'a egui::FullOutput, text: &str) -> &'a egui::epaint::TextShape {
        output
            .shapes
            .iter()
            .find_map(|entry| match &entry.shape {
                egui::Shape::Text(shape) if shape.galley.job.text.contains(text) => Some(shape),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text {text}"))
    }

    #[test]
    fn a_decoder_failure_pauses_preload_until_the_page_is_retried() {
        let folder = tempfile::tempdir().expect("temporary image folder");
        for name in ["01.png", "02.png"] {
            image::RgbaImage::from_pixel(12, 18, image::Rgba([64, 60, 96, 255]))
                .save(folder.path().join(name))
                .expect("write image");
        }
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.set_library_view(&ctx, false);
        app.show_comic(Comic::open(folder.path()).expect("open test comic"));
        app.set_page(1);
        app.zoom = 1.4;
        let (tx, rx) = mpsc::channel();
        tx.send(Err(Error::DecoderReply))
            .expect("simulate decoder loss");
        app.pages = Some(PageJob {
            generation: app.generation,
            index: 1,
            target: RasterTarget::Fit([200, 200]),
            mode: app.cache_mode(),
            job: Job(rx),
        });
        app.poll(&ctx);
        let viewport = egui::vec2(900.0, 640.0);
        app.queue_pages(&ctx, viewport);
        assert!(app.pages.is_none(), "preload must wait for explicit retry");

        let frame = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, viewport)),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.header(ui);
                },
            );
            output.textures_delta.clear();
            output
        };
        frame(&mut app, Vec::new());
        let position = text_shape(&frame(&mut app, Vec::new()), "Retry page")
            .visual_bounding_rect()
            .center();
        let click = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(
            &mut app,
            vec![
                egui::Event::PointerMoved(position),
                click(true),
                click(false),
            ],
        );
        assert_eq!(app.retry_page, Some(1));
        assert!(app.page_failure.is_none());
        app.queue_pages(&ctx, viewport);
        let mut retry = app.pages.take().expect("the retry was queued");
        assert_eq!(retry.index, 1);
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(PageLoad {
            image: PageImage {
                pixels: ColorImage::filled([12, 18], egui::Color32::BLACK),
                original: egui::vec2(12.0, 18.0),
                downsampler: None,
            },
            elapsed: Duration::ZERO,
        }))
        .expect("deliver successful retry result");
        retry.job = Job(rx);
        app.pages = Some(retry);
        app.poll(&ctx);
        assert!(matches!(app.textures.get(&1), Some(Rendered::Image(_))));
        assert_eq!(app.position.page, 1);
        assert!((app.zoom - 1.4).abs() < f32::EPSILON);
    }

    #[test]
    fn image_limit_shows_its_full_path_in_yellow_below_the_filename() {
        let folder = tempfile::tempdir().expect("temporary image folder");
        let page = folder.path().join("01.png");
        std::fs::write(&page, []).expect("indexable page");
        let ctx = egui::Context::default();
        ctx.set_theme(egui::Theme::Dark);
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.set_library_view(&ctx, false);
        app.show_comic(Comic::open(folder.path()).expect("open test comic"));
        let error = Error::from(lanreading::decoder::DecoderLimit::ImageDimensions {
            width: 9_001,
            height: 13_500,
        });
        app.textures.insert(0, Rendered::Error(error));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(680.0, 420.0),
                )),
                ..Default::default()
            },
            |ui| {
                app.header(ui);
            },
        );
        output.textures_delta.clear();
        let name = display_name(folder.path());
        let filename = text_shape(&output, &name);
        let error = text_shape(&output, "Page 1 — A safety limit");
        assert!(error.galley.job.text.contains(
            "Image (9,001 × 13,500 px) contains 121,513,500 pixels > 121,500,000 pixel limit."
        ));
        assert!(
            error
                .galley
                .job
                .text
                .contains(page.to_str().expect("fixture path is UTF-8"))
        );
        assert_eq!(
            error.galley.job.sections[0].format.color,
            egui::Color32::from_rgb(255, 216, 64)
        );
        assert!(filename.visual_bounding_rect().bottom() < error.visual_bounding_rect().top());
        assert!(!app.show_full_path);
    }

    #[test]
    fn skipping_media_changes_page_turns_but_preserves_counter_spacing() {
        let root = tempfile::tempdir().expect("temporary settings and images");
        let settings_path = root.path().join("settings.json");
        for name in ["1.png", "2.gif", "3.png", "4.png"] {
            std::fs::write(root.path().join(name), []).expect("indexable file");
        }
        let ctx = egui::Context::default();
        let new_app = || ReaderApp::with_storage(&ctx, None, None, Some(settings_path.clone()));
        let open = || Comic::open(root.path()).expect("open mixed-media folder");
        let toolbar = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1400.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| app.reader_controls(ui),
            );
            output.textures_delta.clear();
            output
        };
        let assert_no_saved_shortcut = |output: &egui::FullOutput| {
            assert!(!output.shapes.iter().any(|entry| {
                matches!(&entry.shape, egui::Shape::Text(text) if text.galley.job.text.starts_with("Go to saved page"))
            }));
        };
        let mut app = new_app();
        app.show_comic(open());
        app.step(true);
        assert_eq!(app.jump, 2, "the default shows the unsupported page");
        assert_no_saved_shortcut(&toolbar(&mut app, Vec::new()));
        app.step(true);
        assert_eq!(app.jump, 3);
        assert_no_saved_shortcut(&toolbar(&mut app, Vec::new()));

        app.reopen_page = Some(0);
        app.show_comic(open());
        let output = toolbar(&mut app, Vec::new());
        let button = text_shape(&output, "Go to saved page 3")
            .visual_bounding_rect()
            .center();
        let mut click = vec![egui::Event::PointerMoved(button)];
        click.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos: button,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        let _ = toolbar(&mut app, click);
        assert_eq!(app.jump, 3);
        assert_no_saved_shortcut(&toolbar(&mut app, Vec::new()));

        app.set_skip_unsupported_media(true)
            .expect("save media preference");

        let mut restarted = new_app();
        restarted.show_comic(open());
        let anchors = |output: &egui::FullOutput| {
            assert_no_saved_shortcut(output);
            [
                text_shape(output, "of 4").visual_bounding_rect().min,
                text_shape(output, "Fit page").visual_bounding_rect().min,
            ]
        };
        assert_eq!(restarted.jump, 1);
        let initial = anchors(&toolbar(&mut restarted, Vec::new()));
        restarted.step(true);
        assert_eq!(restarted.jump, 3);
        assert_eq!(anchors(&toolbar(&mut restarted, Vec::new())), initial);
        restarted.step(false);
        assert_eq!(restarted.jump, 1);
    }

    #[test]
    fn changing_media_filter_restarts_the_open_comic_on_its_next_open() {
        for remember in [false, true] {
            let root = tempfile::tempdir().expect("temporary profile and comic");
            let pages = root.path().join("images");
            std::fs::create_dir(&pages).expect("create image folder");
            for name in ["01.png", "02.png", "10.png"] {
                std::fs::write(pages.join(name), []).expect("indexable image");
            }
            for page in 3..=9 {
                std::fs::write(pages.join(format!("{page:02}.gif")), [])
                    .expect("indexable unsupported page");
            }
            let ctx = egui::Context::default();
            let new_app = || {
                ReaderApp::with_storage(
                    &ctx,
                    None,
                    Some(root.path().join("data")),
                    Some(root.path().join("settings.json")),
                )
            };
            let open = || Comic::open(&pages).expect("open mixed-media folder");
            let mut app = new_app();
            if remember {
                app.toggle_progress(true).expect("enable disk saving");
            }
            app.show_comic(open());
            app.set_page(6);
            assert_eq!(app.jump, 7);
            assert_eq!(app.last_page(&pages), Some(2), "page 10 is next supported");
            app.flush_progress().expect("save existing position");

            app.set_skip_unsupported_media(true)
                .expect("enable skipping");
            assert_eq!(app.jump, 7, "the open view keeps its old page list");
            assert!(app.saved_page_shortcut().is_none());
            app.step(true);
            assert_eq!(app.last_page(&pages), Some(0));
            app.flush_progress()
                .expect("save the new starting position");
            if remember {
                app = new_app();
            }
            app.show_comic(open());
            assert_eq!(app.jump, 1);
            app.set_page(2);
            assert_eq!(app.jump, 10);
            app.show_comic(open());
            assert_eq!(app.jump, 10, "resume works after restarting the comic");
        }
    }

    #[test]
    fn unsupported_page_placeholder_uses_orange_in_both_themes() {
        for (theme, orange) in [
            (egui::Theme::Dark, egui::Color32::from_rgb(255, 160, 64)),
            (egui::Theme::Light, egui::Color32::from_rgb(156, 65, 0)),
        ] {
            let ctx = egui::Context::default();
            ctx.set_theme(theme);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.add(comic_error_label(
                    ui,
                    Path::new("/example/mixed.zip"),
                    Some(1),
                    &Error::UnsupportedPage,
                ));
            });
            output.textures_delta.clear();
            let warning = text_shape(&output, "Page 2 — This page uses an unsupported");
            assert_eq!(warning.galley.job.sections[0].format.color, orange);
        }
    }

    #[test]
    fn thumbnail_preloading_continues_in_reader() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().expect("temporary library");
        let count = COVER_BATCH + 2;
        for index in 0..count {
            let comic = dir.path().join(format!("comic-{index:02}"));
            std::fs::create_dir(&comic).expect("create image folder");
            std::fs::write(comic.join("01.png"), []).expect("create indexable page");
        }
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.entries = library::scan(&[dir.path().to_path_buf()])
            .expect("scan library")
            .entries;
        app.thumbnail_view_enabled = true;
        app.advance_covers(&ctx);
        assert!(app.cover_job.is_some());
        let source = OpenSource::Library(app.entries[0].clone());
        app.open(&ctx, source);
        assert!(!app.library_view);

        let deadline = Instant::now() + Duration::from_secs(3);
        while app.comic.is_none() || app.covers.len() < count {
            assert!(
                Instant::now() < deadline,
                "Reader did not finish loading covers"
            );
            app.poll(&ctx);
            app.advance_covers(&ctx);
            thread::sleep(Duration::from_millis(5));
        }
        app.set_library_view(&ctx, true);
        assert_eq!(app.covers.len(), count);
    }

    #[test]
    fn cover_cache_evicts_old_entries_and_discards_invalidated_results() {
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.thumbnail_view_enabled = true;
        for number in 0..COVER_CACHE_LIMIT {
            app.covers.insert(
                PathBuf::from(format!("comic-{number}.cbz")),
                CachedCover {
                    texture: None,
                    last_used: number as u64,
                },
            );
        }
        let complete_cover = |app: &mut ReaderApp, filename: &str, generation| {
            let (tx, rx) = mpsc::channel();
            tx.send((generation, PathBuf::from(filename), Err(Error::Archive)))
                .expect("send completed cover attempt");
            drop(tx);
            app.cover_job = Some(CoverJob::new(rx));
            app.poll_covers(&ctx);
        };
        let generation = app.cover_generation;
        complete_cover(&mut app, "new.cbz", generation);
        assert_eq!(app.covers.len(), COVER_CACHE_LIMIT);
        assert!(!app.covers.contains_key(Path::new("comic-0.cbz")));
        assert!(app.covers.contains_key(Path::new("new.cbz")));
        app.invalidate_covers();
        complete_cover(&mut app, "stale.cbz", generation);
        assert!(app.covers.is_empty());
    }

    #[test]
    fn fresh_profiles_show_all_columns_and_saved_choices_are_preserved() {
        let directory = tempfile::tempdir().expect("temporary settings");
        let path = directory.path().join("settings.json");
        let ctx = egui::Context::default();
        let start = || ReaderApp::with_storage(&ctx, None, None, Some(path.clone()));
        assert_eq!(start().library_columns, default_columns());
        std::fs::write(
            &path,
            br#"{"library":{"sort":"modified_oldest","columns":["name","library","size"]}}"#,
        )
        .expect("write selected columns");
        let app = start();
        assert_eq!(
            app.library_columns,
            BTreeSet::from([
                LibraryColumn::Name,
                LibraryColumn::Library,
                LibraryColumn::Size
            ])
        );
        assert_eq!(app.sort, Sort::ModifiedOldest);

        app.edit_settings(|settings| {
            assert!(settings.library.columns.remove(&LibraryColumn::Size));
            Ok(())
        })
        .expect("hide the size column");
        let reopened = start();
        assert_eq!(
            reopened.library_columns,
            BTreeSet::from([LibraryColumn::Name, LibraryColumn::Library])
        );
        assert_eq!(reopened.sort, Sort::ModifiedOldest);
        std::fs::write(
            &path,
            br#"{"library":{"columns":[],"sort":"library_descending"}}"#,
        )
        .expect("write an empty column selection");
        let app = start();
        assert_eq!(app.library_columns, default_columns());
        assert_eq!(app.sort, Sort::LibraryDescending);
    }

    #[test]
    fn viewport_pages_and_full_comic_are_defaults() {
        let root = tempfile::tempdir().expect("temporary config");
        let path = root.path().join("settings.json");
        let ctx = egui::Context::default();
        let start = || {
            ReaderApp::with_storage(
                &ctx,
                None,
                Some(root.path().join("data")),
                Some(path.clone()),
            )
        };
        let initial = start();
        assert_eq!(initial.cache_mode(), CacheMode::Viewport);
        assert_eq!(initial.preload, Preload::EntireComic);
        assert_eq!(initial.scaler, Scaler::Lanczos3);
        assert!(!path.exists());

        std::fs::write(
            &path,
            r#"{"privacy":{"show_full_path":true},"library":{"view":"thumbnails"}}"#,
        )
        .expect("save preferences");
        let mut app = start();
        assert_eq!(app.cache_mode(), CacheMode::Viewport);
        assert_eq!(app.scaler, Scaler::Lanczos3);
        assert!(app.show_full_path);
        assert_eq!(app.library_layout, LibraryView::List);
        assert!(!app.thumbnail_view_enabled);
        app.set_source_sizing(true)
            .expect("select original-size textures");
        let mut restarted = start();
        assert_eq!(restarted.cache_mode(), CacheMode::Native);
        assert!(restarted.show_full_path);
        restarted
            .set_source_sizing(false)
            .expect("restore viewport sizing");
        assert_eq!(start().cache_mode(), CacheMode::Viewport);
    }

    #[test]
    fn settings_reject_unknown_fields_and_invalid_values() {
        let directory = tempfile::tempdir().expect("temporary preferences");
        let path = directory.path().join("settings.json");
        let ctx = egui::Context::default();
        for invalid in [
            r#"{"unexpected":true}"#,
            r#"{"reader":{"unexpected":true}}"#,
            r#"{"reader":{"source_sizing":"native"}}"#,
            r#"{"reader":{"hidden_bars":true}}"#,
            r#"{"reader":{"preload":"invalid"}}"#,
            r#"{"reader":{"scaler":"invalid"}}"#,
            r#"{"library":{"columns":["invalid"]}}"#,
            r#"{"privacy":{"unexpected":true}}"#,
            r#"{"benchmark":{"middle":null}}"#,
        ] {
            std::fs::write(&path, invalid).expect("write invalid preferences");
            let mut app = ReaderApp::with_storage(&ctx, None, None, Some(path.clone()));
            assert_eq!(app.notice, Some(Error::State.to_string()), "{invalid}");
            assert_eq!(app.cache_mode(), CacheMode::Viewport);
            assert!(matches!(app.set_default_fit(Fit::Width), Err(Error::State)));
            assert_eq!(
                std::fs::read_to_string(&path).expect("read settings"),
                invalid
            );
        }
    }

    #[test]
    fn viewport_targets_the_drawn_size_of_each_page_in_a_spread() {
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.position = Position {
            page: 1,
            double: true,
        };
        app.scaler = Scaler::Hermite;
        for (index, width) in [(1, 600), (2, 400)] {
            let image = make_texture(image::RgbaImage::new(width, 800), 800);
            app.textures.insert(
                index,
                rendered_texture(
                    &ctx,
                    PageLoad {
                        image,
                        elapsed: Duration::ZERO,
                    },
                    RasterTarget::Fit([800; 2]),
                ),
            );
        }
        let mut output = ctx.run_ui(
            egui::RawInput {
                max_texture_side: Some(8192),
                ..Default::default()
            },
            |ui| {
                let plan = app.page_plan(ui.ctx(), Vec2::new(504.0, 604.0), 3);
                for (index, width, height) in [(1, 600, 400), (2, 400, 400)] {
                    let target = plan.target(index);
                    assert_eq!(target.scaler_for([width, 800]), Scaler::Hermite);
                    assert_eq!(target.bounds_for([width, 800]), [width / 2, height]);
                    assert!(app.textures[&index].fits(target, false));
                    assert!(!app.textures[&index].fits(target, true));
                }

                for fit in [Fit::Page, Fit::Width] {
                    app.fit = fit;
                    let large_view = app.page_plan(ui.ctx(), Vec2::new(2004.0, 1604.0), 3);
                    for (index, width) in [(1, 600), (2, 400)] {
                        let target = large_view.target(index);
                        assert_eq!(target.bounds_for([width, 800]), [width, 800]);
                    }
                }
            },
        );
        output.textures_delta.clear();
    }

    #[test]
    fn zoom_waits_for_the_texture_target_to_settle() {
        let folder = tempfile::tempdir().expect("temporary comic");
        std::fs::write(folder.path().join("page.png"), []).expect("indexable image name");
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.library_view = false;
        app.show_comic(Comic::open(folder.path()).expect("index test comic"));
        app.textures.insert(
            0,
            rendered_texture(
                &ctx,
                PageLoad {
                    image: make_texture(image::RgbaImage::new(400, 600), 300),
                    elapsed: Duration::ZERO,
                },
                RasterTarget::Fit([300; 2]),
            ),
        );
        let mut output = ctx.run_ui(
            egui::RawInput {
                max_texture_side: Some(8192),
                ..Default::default()
            },
            |ui| {
                let viewport = Vec2::new(404.0, 304.0);
                app.plan = app.page_plan(ui.ctx(), viewport, 1);
                app.plan_changed = Instant::now() - TEXTURE_SETTLE_DELAY;
                app.zoom = 2.0;
                app.queue_pages(ui.ctx(), viewport);
                assert!(app.pages.is_none(), "zoom is still settling");

                app.plan_changed = Instant::now() - TEXTURE_SETTLE_DELAY;
                app.queue_pages(ui.ctx(), viewport);
                let job = app
                    .pages
                    .as_ref()
                    .expect("zoom queues the sharper page after settling");
                assert_eq!(job.target.bounds_for([400, 600]), [800, 600]);
            },
        );
        output.textures_delta.clear();
    }

    #[test]
    fn fit_and_manual_zoom_never_exceed_source_pixels() {
        let ctx = egui::Context::default();
        let physical_view = Vec2::new(1200.0, 900.0);
        for (fit, extent, fitted) in [
            (Fit::Page, [600.0, 450.0], [600.0, 450.0]),
            (Fit::Width, [600.0, 450.0], [600.0, 450.0]),
            (Fit::Page, [600.0, 1200.0], [450.0, 900.0]),
            (Fit::Width, [600.0, 1200.0], [600.0, 1200.0]),
            (Fit::Page, [2400.0, 1000.0], [1200.0, 500.0]),
            (Fit::Width, [2400.0, 1000.0], [1200.0, 500.0]),
            (Fit::Actual, [2400.0, 1000.0], [2400.0, 1000.0]),
        ] {
            let extent = Vec2::from(extent);
            let fitted = Vec2::from(fitted);
            for pixel_ratio in [1.0, 1.25, 2.0] {
                let viewport = ReaderViewport {
                    size: physical_view / pixel_ratio,
                    pixel_ratio,
                    max_side: 8192,
                    mode: CacheMode::Viewport,
                };
                let base = fit.scale(viewport.size, extent, pixel_ratio);
                for requested_zoom in [0.5, DEFAULT_ZOOM, 1.5, 8.0] {
                    let mut zoom = requested_zoom;
                    cap_zoom(&ctx, &mut zoom, viewport.source_scale(extent) / base);
                    let drawn = extent * (zoom * base * pixel_ratio);
                    let expected = (fitted * requested_zoom).min(extent);
                    assert!(
                        (drawn - expected).length() < 0.01,
                        "{fit:?} at {pixel_ratio}x and {requested_zoom} zoom drew {drawn:?}, expected {expected:?}"
                    );
                }
            }
        }
        assert!(zoom_in(4.0) > 4.0);

        let texture = Vec2::new(600.0, 900.0);
        let ratio = 1.25;
        let origin = egui::pos2(5.1, 7.3);
        let rect = page_image_rect(origin, texture / ratio, texture, ratio);
        assert!((rect.size() * ratio - texture).length() < 0.001);
        let physical_origin = rect.min.to_vec2() * ratio;
        assert!((physical_origin - physical_origin.round()).length() < 0.001);
    }

    #[test]
    fn reader_aligns_single_pages_and_spreads_on_fractional_displays() {
        let folder = tempfile::tempdir().expect("test comic folder");
        for name in ["0.png", "1.png", "2.png"] {
            std::fs::write(folder.path().join(name), []).expect("indexable test page");
        }
        for pixel_ratio in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut app = ReaderApp::with_storage(&ctx, None, None, None);
            app.show_comic(Comic::open(folder.path()).expect("test comic"));
            app.library_view = false;
            app.position.page = 1;
            let (_pending, rx) = std::sync::mpsc::channel();
            app.pages = Some(PageJob {
                generation: app.generation,
                index: 0,
                mode: app.cache_mode(),
                target: RasterTarget::Fit([8192; 2]),
                job: Job(rx),
            });
            let pages = [
                (1, [271, 360], [441.0, 590.0]),
                (2, [278, 360], [459.0, 593.0]),
            ];
            let textures = pages.map(|(index, size, original)| {
                let texture = ctx.load_texture(
                    "test page",
                    ColorImage::filled(size, egui::Color32::WHITE),
                    TextureOptions::LINEAR,
                );
                let id = texture.id();
                app.textures.insert(
                    index,
                    Rendered::Image(RenderedPage {
                        texture,
                        original: Vec2::from(original),
                        requested_scaler: app.scaler,
                        downsampler: Some(app.scaler),
                        elapsed: Duration::ZERO,
                    }),
                );
                (id, egui::vec2(size[0] as f32, size[1] as f32))
            });
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(683.0, 421.0),
                )),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(pixel_ratio);

            for (double, manga) in [(false, false), (true, false), (true, true)] {
                app.position.double = double;
                app.manga = manga;
                let mut render = || {
                    let mut output = ctx.run_ui(input.clone(), |ui| {
                        egui::CentralPanel::default().show(ui, |ui| app.reader(ui));
                    });
                    output.textures_delta.clear();
                    output
                };
                let _ = render();
                let output = render();
                assert_eq!(output.pixels_per_point, pixel_ratio);
                let meshes = ctx.tessellate(output.shapes, pixel_ratio);
                let rects = textures.map(|(id, size)| {
                    meshes.iter().find_map(|item| {
                        let egui::epaint::Primitive::Mesh(mesh) = &item.primitive else {
                            return None;
                        };
                        if mesh.texture_id != id {
                            return None;
                        }
                        let rect = mesh.calc_bounds();
                        for corner in [rect.min, rect.max] {
                            let pixels = corner.to_vec2() * pixel_ratio;
                            assert!(
                                (pixels - pixels.round()).length() < 0.001,
                                "scale {pixel_ratio}, spread {double}, corner {pixels:?}"
                            );
                        }
                        let extent = rect.size() * pixel_ratio;
                        assert!(extent.x <= size.x + 0.001 && extent.y <= size.y + 0.001);
                        Some(rect)
                    })
                });
                let first = rects[0].expect("first page painted");
                if double {
                    let second = rects[1].expect("second page painted");
                    let (left, right) = if manga {
                        (second, first)
                    } else {
                        (first, second)
                    };
                    assert!((left.right() - right.left()).abs() < 0.001);
                    assert!((left.top() - right.top()).abs() < 0.001);
                } else {
                    assert!(rects[1].is_none());
                }
            }
        }
    }

    #[test]
    fn preload_starts_at_the_visible_pages_and_expands_in_both_directions() {
        assert_eq!(Preload::Off.cached_range(&(39..40), 100), 39..40);
        for (mode, radius) in [
            (Preload::Five, 5),
            (Preload::Ten, 10),
            (Preload::Twenty, 20),
        ] {
            assert_eq!(mode.cached_range(&(39..40), 100), 39 - radius..40 + radius);
            assert_eq!(mode.cached_range(&(0..1), 100), 0..1 + radius);
            assert_eq!(mode.cached_range(&(98..100), 100), 98 - radius..100);
        }
        assert_eq!(Preload::EntireComic.cached_range(&(39..40), 100), 0..100);
        let visible = 39..41;
        let cached = Preload::Five.cached_range(&visible, 100);
        assert_eq!(
            preload_order(&visible, cached).collect::<Vec<_>>(),
            [39, 40, 41, 38, 42, 37, 43, 36, 44, 35, 45, 34]
        );
    }

    #[test]
    fn preload_evicts_farther_pages_and_keeps_visible_pages_at_the_limit() {
        let directory = tempfile::tempdir().expect("temporary comic");
        for page in 1..=4 {
            std::fs::write(directory.path().join(format!("{page}.png")), [])
                .expect("indexable page name");
        }
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.library_view = false;
        app.preload = Preload::EntireComic;
        app.show_comic(Comic::open(directory.path()).expect("index test comic"));

        let complete_page = |app: &mut ReaderApp, index| {
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(PageLoad {
                image: make_texture(image::RgbaImage::new(1, 1), 1),
                elapsed: Duration::from_millis(index as u64 + 1),
            }))
            .expect("send decoded image");
            app.pages = Some(PageJob {
                generation: app.generation,
                index,
                mode: app.cache_mode(),
                target: RasterTarget::Fit([1; 2]),
                job: Job(rx),
            });
            app.poll_page(&ctx, 8);
        };

        for index in 0..3 {
            complete_page(&mut app, index);
        }
        assert_eq!(
            app.filename_details().expect("page details").0,
            "1 × 1 · 1.0 ms · Source"
        );
        assert_eq!(app.cached_page_bytes(), 8);
        assert_eq!(app.textures.keys().copied().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(app.preload_blocked, Some((2, 4)));
        let mut toolbar = ctx.run_ui(egui::RawInput::default(), |ui| app.reader_controls(ui));
        toolbar.textures_delta.clear();
        assert!(toolbar.shapes.iter().any(|entry| {
            matches!(&entry.shape, egui::Shape::Text(text) if text.galley.job.text == "Full comic")
        }));

        app.set_page(1);
        complete_page(&mut app, 2);
        assert_eq!(app.cached_page_bytes(), 8);
        assert_eq!(app.textures.keys().copied().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(app.preload_blocked, None);
        assert_eq!(
            app.filename_details().expect("page details").0,
            "1 × 1 · 2.0 ms · Source"
        );

        app.set_page(0);
        complete_page(&mut app, 0);
        assert_eq!(app.cached_page_bytes(), 8);
        assert_eq!(app.textures.keys().copied().collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn library_reader_and_settings_controls_work_without_an_open_comic() {
        let directory = tempfile::tempdir().expect("temporary library");
        let storage = directory.path().join("state");
        let books = directory.path().join("Comics folder");
        std::fs::create_dir(&books).expect("create library folder");
        let ctx = egui::Context::default();
        let settings_path = directory.path().join("config/settings.json");
        let mut app = ReaderApp::with_storage(
            &ctx,
            None,
            Some(storage.clone()),
            Some(settings_path.clone()),
        );
        app.roots.push(books.clone());
        std::fs::write(books.join("Issue.cbz"), []).expect("indexable comic file");
        app.folders = library::scan(&app.roots).expect("scan folders").folders;

        let render = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(680.0, 420.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.shortcuts(ui.ctx());
                    app.header(ui);
                    CentralPanel::default().show(ui, |ui| {
                        if app.library_view {
                            app.library(ui);
                        } else {
                            app.reader(ui);
                        }
                    });
                    app.folders_dialog(ui.ctx());
                    app.settings_dialog(ui.ctx());
                },
            );
            output.textures_delta.clear();
            output
                .shapes
                .into_iter()
                .filter_map(|entry| {
                    let egui::Shape::Text(text) = entry.shape else {
                        return None;
                    };
                    Some((
                        text.galley.job.text.clone(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                    ))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let click = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        let _ = render(&mut app, Vec::new());
        let labels = render(&mut app, Vec::new());
        assert!(!settings_path.exists());
        assert!(!storage.exists());
        let remember = "Save library folders to disk";
        let _ = render(&mut app, click(labels[remember].center()));
        assert!(app.remember);
        let index_path = storage.join("library.json");
        let saved = state::load::<LibraryIndex>(&index_path).expect("load saved folders");
        assert_eq!(saved.roots, app.roots);
        let labels = render(&mut app, Vec::new());
        let _ = render(&mut app, click(labels[remember].center()));
        assert!(!app.remember);
        assert!(!index_path.exists());
        let labels = render(&mut app, Vec::new());
        let _ = render(&mut app, click(labels["Folders"].center()));
        let labels = render(&mut app, Vec::new());
        assert!(app.folders_dialog_open);
        assert!(labels.contains_key("Comics folder"));
        assert!(labels.contains_key(books.to_string_lossy().as_ref()));
        assert!(labels.contains_key("1 comic"));
        assert!(
            (labels["Comics folder"].left() - labels[books.to_string_lossy().as_ref()].left())
                .abs()
                < 2.0
        );
        let _ = render(&mut app, click(labels["Forget"].center()));
        let labels = render(&mut app, Vec::new());
        assert!(app.roots.is_empty());
        assert!(books.exists());
        assert!(labels.contains_key("No library folders"));
        let _ = render(&mut app, click(labels["Done"].center()));
        let labels = render(&mut app, Vec::new());
        assert!(!app.folders_dialog_open);
        let library_spacing = labels["Add library folder…"].top() - labels[APP_NAME].top();

        app.folders_dialog_open = true;
        app.select_path(&ctx, Pick::Library, books.clone());
        assert!(!app.folders_dialog_open);
        assert!(app.library_view);
        assert_eq!(app.roots, [books]);
        finish_library_scan(&ctx, &mut app);
        assert_eq!(app.entries.len(), 1);
        assert_eq!(app.entries[0].path, app.roots[0].join("Issue.cbz"));
        let labels = render(&mut app, Vec::new());

        let _ = render(&mut app, click(labels["Reader"].center()));
        let labels = render(&mut app, Vec::new());
        assert!(!app.library_view);
        assert!(app.comic.is_none());
        for control in [
            "Previous",
            "Next",
            "Page —",
            "Fit page",
            "Full comic",
            "Two pages",
            "Manga",
            "100%",
            "Fullscreen",
            "Hide",
        ] {
            assert!(labels.contains_key(control), "missing {control}");
        }
        let reader_spacing = labels["Previous"].top() - labels[APP_NAME].top();
        assert_eq!(library_spacing, reader_spacing, "reader labels: {labels:?}");
        assert!(labels["Open comic…"].center().y > 100.0);

        let labels = render(&mut app, click(labels["Manga"].center()));
        let _ = render(&mut app, click(labels["Two pages"].center()));
        let layout = state::load::<Settings>(&settings_path)
            .expect("load settings")
            .reader;
        assert!(layout.manga && layout.two_pages);
        assert!(!index_path.exists());

        let labels = render(&mut app, Vec::new());
        let _ = render(&mut app, click(labels["Settings"].center()));
        let labels = render(&mut app, Vec::new());
        let thumbnails = labels["Enable thumbnail view"];
        let save_positions = labels["Save reading positions to disk"];
        assert!(!labels.contains_key("Open comics where I left off"));
        assert!(thumbnails.top() < labels[remember].top());
        assert!(labels[remember].top() < save_positions.top());
        assert!(labels["Done"].left() < labels["Clear saved data…"].left());

        let _ = render(&mut app, click(save_positions.center()));
        assert!(app.progress.is_some());
        let _ = render(&mut app, click(labels[remember].center()));
        assert!(app.remember);
        let saved =
            state::load::<LibraryIndex>(&index_path).expect("load folders saved in Settings");
        assert_eq!(saved.roots, app.roots);
        assert!(labels.contains_key("Startup fit"));
        let _ = render(&mut app, click(labels["Fit page"].center()));
        let menu = render(&mut app, Vec::new());
        let _ = render(&mut app, click(menu["Actual size"].center()));
        assert_eq!(
            app.settings().expect("save startup fit").reader.default_fit,
            Fit::Actual
        );
        assert_eq!(app.fit, Fit::Page);
        let labels = render(&mut app, Vec::new());
        let resolution = labels["Load pages at source file resolution"];
        for bar in TopBar::ALL {
            assert!(labels[bar.label()].top() > resolution.top());
        }
        assert!(labels[HIDE_BENCHMARK_LABEL].top() > labels[TopBar::Filename.label()].bottom());
        let _ = render(&mut app, click(labels[TopBar::Reader.label()].center()));
        assert!(app.hidden_bars.reader);
        assert!(
            app.settings()
                .expect("saved toolbar preferences")
                .reader
                .hidden_bars
                .reader
        );
        let labels = render(&mut app, Vec::new());
        let _ = render(&mut app, click(labels["Done"].center()));
        assert!(!app.settings_open);
        let labels = render(&mut app, Vec::new());
        let _ = render(&mut app, click(labels["Settings"].center()));
        let dialog = render(&mut app, Vec::new());
        let _ = render(&mut app, click(dialog["Clear saved data…"].center()));
        assert!(app.confirm_clear);
        let _ = render(&mut app, Vec::new());
        let _ = render(&mut app, click(egui::pos2(12.0, 200.0)));
        assert!(!app.settings_open);
        assert!(!app.confirm_clear && app.remember && index_path.exists());
        let labels = render(&mut app, Vec::new());
        assert!(!labels.contains_key("Next"));
        let _ = render(&mut app, click(labels["Show bars"].center()));
        let labels = render(&mut app, Vec::new());
        assert!(labels.contains_key("Next"));
        let _ = render(&mut app, click(labels["Hide all"].center()));
        assert_eq!(app.hidden_bars, HiddenBars::ALL);
        assert_eq!(
            app.settings().expect("save hide all").reader.hidden_bars,
            HiddenBars::ALL
        );
        let labels = render(&mut app, Vec::new());
        assert!(!labels.contains_key("Settings") && !labels.contains_key("Next"));
        app.set_library_view(&ctx, true);
        let labels = render(&mut app, Vec::new());
        assert!(labels.contains_key("Settings") && labels.contains_key("Refresh"));
        for button in ["Hide", "Hide all", "Show bars"] {
            assert!(!labels.contains_key(button));
        }
        assert_eq!(app.hidden_bars, HiddenBars::ALL);
        app.set_library_view(&ctx, false);
        let labels = render(
            &mut app,
            vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(app.hidden_bars, HiddenBars::default());
        assert!(labels.contains_key("Settings") && labels.contains_key("Next"));
    }

    #[test]
    fn reader_layout_merges_window_changes_and_applies_to_new_comics() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let storage = directory.path().join("data");
        let settings_path = directory.path().join("config/settings.json");
        let ctx = egui::Context::default();
        let new_app = || {
            ReaderApp::with_storage(
                &ctx,
                None,
                Some(storage.clone()),
                Some(settings_path.clone()),
            )
        };
        let mut first = new_app();
        let mut second = new_app();
        let before = first.reader_layout();
        first.manga = true;
        first.save_layout_changes(before);
        first.set_default_fit(Fit::Width).expect("save startup fit");
        first
            .set_default_scaler(Scaler::Mitchell)
            .expect("save default scaler");
        let before = second.reader_layout();
        second.position.double = true;
        second.fit = Fit::Actual;
        second.zoom = 1.2;
        second.fullscreen = true;
        second.update_hidden_bars(|bars| bars.reader = true);
        second.preload = Preload::Twenty;
        second.scaler = Scaler::Hermite;
        second.save_layout_changes(before);

        let mut restarted = new_app();
        let expected = ReaderLayout {
            manga: true,
            two_pages: true,
            default_fit: Fit::Width,
            fullscreen: true,
            hidden_bars: HiddenBars {
                reader: true,
                ..HiddenBars::default()
            },
            preload: Preload::Twenty,
            default_scaler: Scaler::Mitchell,
            source_sizing: false,
            skip_unsupported_media: false,
        };
        assert_eq!(restarted.reader_layout(), expected);
        assert_eq!(restarted.fit, Fit::Width);
        assert_eq!(restarted.zoom, 1.0);
        assert_eq!(restarted.scaler, Scaler::Mitchell);
        restarted.fit = Fit::Actual;
        restarted.zoom = 1.2;
        let folder = directory.path().join("comic");
        std::fs::create_dir(&folder).expect("create comic folder");
        std::fs::write(folder.join("page.png"), []).expect("indexable image page");
        restarted.show_comic(Comic::open(&folder).expect("open test comic"));
        assert_eq!(restarted.reader_layout(), expected);
        assert_eq!(restarted.fit, Fit::Actual);
        assert_eq!(restarted.zoom, 1.2);
        assert!(!storage.exists());
    }

    #[test]
    fn benchmark_choices_are_saved_without_writing_reading_data() {
        let directory = tempfile::tempdir().expect("temporary profile");
        let path = directory.path().join("config/settings.json");
        let storage = directory.path().join("data");
        let ctx = egui::Context::default();
        let start =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(path.clone()));
        let mut app = start();
        let defaults = app.benchmark.settings;
        assert_eq!(app.default_scaler, Scaler::Lanczos3);
        assert_eq!(defaults.middle, Scaler::Triangle);
        assert_eq!(defaults.right, Scaler::Lanczos3);
        assert!(!path.exists());
        let mut other = start();
        app.benchmark.settings.middle = Scaler::Hermite;
        app.save_benchmark_settings(defaults)
            .expect("save middle scaler");
        other.benchmark.settings.right = Scaler::CatmullRom;
        other
            .save_benchmark_settings(defaults)
            .expect("save right scaler");

        let saved = start().benchmark.settings;
        assert_eq!(saved.middle, Scaler::Hermite);
        assert_eq!(saved.right, Scaler::CatmullRom);
        assert!(!storage.exists());
    }

    #[test]
    fn scaler_menu_lists_supported_choices_in_order() {
        assert_eq!(
            SCALER_MENU_ORDER,
            [
                Scaler::Lanczos3,
                Scaler::Triangle,
                Scaler::Hermite,
                Scaler::Mitchell,
                Scaler::CatmullRom,
            ]
        );
    }

    #[test]
    fn changing_fit_in_the_toolbar_resets_zoom_without_saving() {
        let directory = tempfile::tempdir().expect("temporary settings");
        let path = directory.path().join("settings.json");
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, Some(path.clone()));
        app.fit = Fit::Actual;

        let render = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    CentralPanel::default().show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| app.reader_controls(ui));
                    });
                },
            );
            output.textures_delta.clear();
            output
        };
        let click = |pos| {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            events.extend([true, false].map(|pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }));
            events
        };
        let choose_position = |output: &egui::FullOutput, name: &str| {
            output
                .shapes
                .iter()
                .rev()
                .find_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    (text.galley.job.text == name).then(|| text.visual_bounding_rect().center())
                })
                .expect("fit control is visible")
        };

        for (current, label, target) in [
            ("Actual size", "Fit page", Fit::Page),
            ("Fit page", "Fit width", Fit::Width),
            ("Fit width", "Actual size", Fit::Actual),
        ] {
            app.zoom = 0.58;
            let toolbar = render(&mut app, Vec::new());
            render(&mut app, click(choose_position(&toolbar, current)));
            let menu = render(&mut app, Vec::new());
            render(&mut app, click(choose_position(&menu, label)));
            assert_eq!(app.fit, target);
            assert_eq!(app.zoom, 1.0);
            assert!(!path.exists());
        }
    }

    #[test]
    fn reader_toolbar_fits_and_puts_the_private_filename_below_controls() {
        let directory = tempfile::tempdir().expect("temporary test directory");
        let folder = directory.path().join("Test comic");
        let storage = directory.path().join("state");
        std::fs::create_dir(&folder).expect("create test comic");
        std::fs::write(folder.join("page.png"), []).expect("indexable image");
        let comic = || Comic::open(&folder).expect("open test comic");

        for width in [680.0, 900.0, 1100.0, 1350.0] {
            let ctx = egui::Context::default();
            let mut app = ReaderApp::with_storage(&ctx, None, Some(storage.clone()), None);
            app.library_view = false;
            app.show_comic(comic());
            assert_eq!(app.file_label().as_deref(), Some("Test comic"));
            let elapsed = Duration::from_millis(12);
            app.textures.insert(
                0,
                rendered_texture(
                    &ctx,
                    PageLoad {
                        image: make_texture(image::RgbaImage::new(1200, 1600), 800),
                        elapsed,
                    },
                    RasterTarget::Fit([800; 2]),
                ),
            );
            let title_height = std::cell::Cell::new(0.0);
            let time = std::cell::Cell::new(0.0);
            let maximized = std::cell::Cell::new(false);

            let render = |app: &mut ReaderApp, events| {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 420.0),
                    )),
                    time: Some(time.get()),
                    events,
                    ..Default::default()
                };
                time.set(time.get() + 1.0 / 60.0);
                input
                    .viewports
                    .entry(egui::ViewportId::ROOT)
                    .or_default()
                    .maximized = Some(maximized.get());
                let mut output = ctx.run_ui(input, |ui| {
                    title_height.set(app.header(ui).title_height);
                    app.about_dialog(ui.ctx());
                });
                output.textures_delta.clear();
                output
            };
            // The panel uses the previous frame's height to clip its contents.
            let _ = render(&mut app, Vec::new());
            let output = render(&mut app, Vec::new());
            let labels: BTreeMap<_, _> = output
                .shapes
                .iter()
                .filter_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    Some((text.galley.job.text.as_str(), text.visual_bounding_rect()))
                })
                .collect();
            let file_row = labels.get("Test comic").expect("filename shown");
            let load = labels["600 × 800 · 12.0 ms · Triangle"];
            assert!(file_row.right() < load.left() && load.right() <= width);
            assert!((file_row.center().y - load.center().y).abs() < 2.0);
            assert!(labels["Settings"].right() < labels["About"].left());
            assert_eq!(title_height.get(), 28.0);
            assert!(labels[APP_NAME].bottom() <= title_height.get());
            let scaler = labels["Downsampler: Lanczos3"];
            let benchmark_library = labels[BENCHMARK_LIBRARY_LABEL];
            let benchmark_reader = labels[BENCHMARK_READER_LABEL];
            assert!(
                scaler.right() <= width && scaler.bottom() <= file_row.top(),
                "width {width}, reader labels: {labels:?}"
            );
            assert!(
                benchmark_reader.right() <= width && benchmark_reader.bottom() <= file_row.top()
            );
            assert!(
                labels["Fullscreen"].right() < scaler.left(),
                "scaler position at width {width}"
            );
            assert!((scaler.center().y - labels["Fullscreen"].center().y).abs() < 2.0);
            assert!(benchmark_library.right() < benchmark_reader.left());
            assert!((benchmark_library.center().y - benchmark_reader.center().y).abs() < 2.0);
            if width >= 1100.0 {
                assert!(
                    (labels[APP_NAME].center().y - benchmark_reader.center().y).abs() < 2.0,
                    "default-width title bar labels: {labels:?}"
                );
            }
            assert!(
                full_width_dividers(&output, width).any(|y| y < file_row.top()),
                "filename divider does not span width {width}"
            );
            for control in [
                APP_NAME,
                "Open comic…",
                "Open image folder…",
                "Settings",
                "About",
                "Previous",
                "Next",
                "of 1",
                "Fit page",
                "Full comic",
                "Two pages",
                "Manga",
                "100%",
                "Fullscreen",
                "Hide all",
            ] {
                let rect = labels.get(control).unwrap_or_else(|| {
                    panic!("missing control {control} at width {width}, labels {labels:?}")
                });
                assert!(rect.right() <= width, "{control} clipped at width {width}");
                assert!(rect.bottom() <= file_row.top(), "{control} below filename");
            }
            let hide_buttons: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    (text.galley.job.text == "Hide").then(|| text.visual_bounding_rect())
                })
                .collect();
            assert_eq!(hide_buttons.len(), 3, "each row has a hide button");
            let hide_all = labels["Hide all"];
            assert!(hide_buttons.iter().any(|hide| {
                (hide.center().y - hide_all.center().y).abs() < 1.0
                    && hide.left() > hide_all.right()
                    && hide.left() - hide_all.right() < 30.0
            }));

            app.show_full_path = true;
            assert_eq!(
                app.file_label(),
                Some(folder.to_string_lossy().into_owned())
            );
            assert!(!storage.exists());

            let press = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let click = |pos| {
                vec![
                    egui::Event::PointerMoved(pos),
                    press(pos, true),
                    press(pos, false),
                ]
            };
            let title = labels[APP_NAME].center();
            let _ = render(
                &mut app,
                vec![egui::Event::PointerMoved(title), press(title, true)],
            );
            let moved = title + egui::vec2(20.0, 0.0);
            let dragging = render(&mut app, vec![egui::Event::PointerMoved(moved)]);
            assert!(
                dragging.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&egui::ViewportCommand::StartDrag)
            );
            let _ = render(&mut app, vec![press(moved, false)]);
            assert!(
                !app.library_view,
                "dragging the title keeps the current view"
            );
            for zoomed in [false, true] {
                maximized.set(zoomed);
                let offset = if width < SINGLE_ROW_TITLE_WIDTH {
                    120.0
                } else {
                    220.0
                };
                let blank = egui::pos2(width - offset, title.y);
                let _ = render(&mut app, click(blank));
                assert!(!app.library_view);
                let double_click = render(&mut app, click(blank));
                assert!(
                    double_click.viewport_output[&egui::ViewportId::ROOT]
                        .commands
                        .contains(&egui::ViewportCommand::Maximized(!zoomed))
                );
                time.set(time.get() + 0.35);
                let _ = render(&mut app, Vec::new());
                assert!(!app.library_view, "double-clicking keeps the current view");
            }
            maximized.set(false);
            let _ = render(&mut app, click(title));
            assert!(app.library_view, "clicking the title opens Library");
            let double_click = render(&mut app, click(title));
            assert!(
                !double_click.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .iter()
                    .any(|command| matches!(command, egui::ViewportCommand::Maximized(_)))
            );
            assert!(app.comic.is_some());
            let library = render(&mut app, Vec::new());
            assert!(!library.shapes.iter().any(|entry| {
                matches!(&entry.shape, egui::Shape::Text(text) if text.galley.job.text.starts_with("Downsampler:"))
            }));
            let about_pos = library
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    (text.galley.job.text == "About").then(|| text.visual_bounding_rect().center())
                })
                .expect("Library About button");
            let _ = render(&mut app, click(about_pos));
            assert!(app.about, "clicking About opens the dialog");
            assert!(app.library_view);
            let _ = render(&mut app, Vec::new());
            let about = render(&mut app, Vec::new());
            let labels: BTreeSet<_> = about
                .shapes
                .iter()
                .filter_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    Some(text.galley.job.text.as_str())
                })
                .collect();
            for label in ["Security", "Privacy", "Direct dependencies", "Close"] {
                assert!(labels.contains(label), "missing About label {label}");
            }
            assert!(!labels.contains("eframe"), "dependencies start collapsed");
        }
    }

    #[test]
    fn library_and_reader_controls_have_matching_divider_and_button_spacing() {
        let directory = tempfile::tempdir().expect("temporary comic");
        for page in ["one.png", "two.png"] {
            std::fs::write(directory.path().join(page), []).expect("indexable image");
        }
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.roots.push(directory.path().to_path_buf());
        app.show_comic(Comic::open(directory.path()).expect("index fixture"));

        let draw = |app: &mut ReaderApp| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 760.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    app.header(ui);
                },
            );
            output.textures_delta.clear();
            output
        };
        let text = |output: &egui::FullOutput, name: &str| {
            output
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    (text.galley.job.text == name)
                        .then(|| text.galley.rect.translate(text.pos.to_vec2()))
                })
                .expect("toolbar text")
        };
        let button = |output: &egui::FullOutput, label: egui::Rect| {
            output
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Rect(frame) = &entry.shape else {
                        return None;
                    };
                    (frame.rect.height() < 28.0
                        && frame.rect.width() < 160.0
                        && frame.rect.contains_rect(label))
                    .then_some(frame.rect)
                })
                .expect("rounded button containing text")
        };
        let gap = |output: &egui::FullOutput, name: &str| {
            let label = text(output, name);
            let line = full_width_dividers(output, 1100.0)
                .filter(|&y| y > label.bottom())
                .min_by(f32::total_cmp)
                .expect("toolbar bottom divider");
            line - label.bottom()
        };

        app.library_view = true;
        let _ = draw(&mut app);
        let library = draw(&mut app);
        app.library_view = false;
        let _ = draw(&mut app);
        let reader = draw(&mut app);
        assert!((gap(&library, "Refresh") - gap(&reader, "Next")).abs() <= 1.0);

        let padding = |output: &egui::FullOutput, name: &str| {
            let label = text(output, name);
            label.top() - button(output, label).top()
        };
        assert!((padding(&reader, "About") - padding(&reader, "Settings")).abs() <= 1.0);
        assert!((padding(&reader, "Next") - padding(&library, "Refresh")).abs() <= 1.0);
    }

    #[test]
    fn reader_and_library_share_text_insets_and_navigation_divider_gaps() {
        let library = tempfile::tempdir().expect("temporary library");
        let books = library.path().join("Comics shelf");
        let manga = library.path().join("Manga shelf");
        let comic = books.join("Sample comic");
        std::fs::create_dir_all(&comic).expect("fixture folder");
        std::fs::create_dir(&manga).expect("second library folder");
        std::fs::write(comic.join("page.png"), []).expect("indexable fixture page");
        for index in 1..=7 {
            let root = if index < 4 { &books } else { &manga };
            std::fs::write(root.join(format!("Issue {index}.cbz")), [])
                .expect("indexable fixture comic");
        }
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.roots = vec![books, manga];
        let scan = library::scan(&app.roots).expect("index fixture library");
        app.entries = scan.entries;
        app.folders = scan.folders;
        app.show_comic(Comic::open(&comic).expect("index fixture comic"));

        let render = |app: &mut ReaderApp, width, pixel_ratio| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 760.0),
                )),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(pixel_ratio);
            let mut output = ctx.run_ui(input, |ui| {
                app.header(ui);
                if app.library_view {
                    CentralPanel::default().show(ui, |ui| app.library(ui));
                }
            });
            output.textures_delta.clear();
            output
        };
        let text_below = |output: &egui::FullOutput, name: &str, top: f32| {
            output
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    (text.galley.job.text == name && bounds.top() >= top).then_some(bounds)
                })
                .unwrap_or_else(|| panic!("missing label {name} below {top}"))
        };
        let text = |output: &egui::FullOutput, name: &str| {
            output
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Text(text) = &entry.shape else {
                        return None;
                    };
                    (text.galley.job.text == name)
                        .then(|| text.galley.rect.translate(text.pos.to_vec2()))
                })
                .unwrap_or_else(|| panic!("missing label {name}"))
        };
        let divider_gaps = |output: &egui::FullOutput| {
            let dividers: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|entry| {
                    let egui::Shape::LineSegment {
                        points: [start, end],
                        ..
                    } = &entry.shape
                    else {
                        return None;
                    };
                    (start.x == end.x && start.y != end.y).then_some(start.x)
                })
                .collect();
            let [before_library, after_reader] = dividers.as_slice() else {
                panic!("expected two navigation dividers, got {dividers:?}");
            };
            [
                before_library - text(output, APP_NAME).right(),
                text(output, "Library").left() - before_library,
                after_reader - text(output, "Reader").right(),
                text(output, "Open comic…").left() - after_reader,
            ]
        };

        for (width, pixel_ratio) in [(680.0, 1.0), (760.0, 1.25), (1100.0, 2.0)] {
            app.library_view = true;
            let _ = render(&mut app, width, pixel_ratio);
            let library = render(&mut app, width, pixel_ratio);
            app.library_view = false;
            let _ = render(&mut app, width, pixel_ratio);
            let reader = render(&mut app, width, pixel_ratio);

            let inset = text(&reader, "Previous").left();
            let save = text(&library, SAVE_LIBRARY_LABEL);
            let startup = text(&library, STARTUP_FOLDER_LABEL);
            let startup_selection = text(&library, "All folders · 8 comics");
            assert!(save.right() < startup.left() && startup.right() < startup_selection.left());
            assert!((save.center().y - startup.center().y).abs() < 1.0);
            assert!((startup.center().y - startup_selection.center().y).abs() < 1.0);
            let search = text(&library, "Search");
            let search_field = text(&library, "Filename or folder");
            let browse = text(&library, "Browse");
            let filter = text_below(&library, "All folders · 8 comics", startup.bottom());
            assert!(startup.bottom() < search.top());
            assert!(search_field.right() < browse.left() && browse.right() < filter.left());
            assert!((search.center().y - filter.center().y).abs() < 1.0);
            assert!(!library.shapes.iter().any(|entry| {
                matches!(&entry.shape, egui::Shape::Text(text) if text.galley.job.text == "8 comics")
            }));
            for (output, label) in [
                (&library, "Add library folder…"),
                (&library, "Search"),
                (&reader, "Previous"),
                (&reader, "Sample comic"),
            ] {
                let actual = text(output, label).left();
                assert!(
                    (actual - inset).abs() < 1.0,
                    "{label} starts at {actual}, expected {inset} at width {width}"
                );
            }
            let results_top = full_width_dividers(&library, width)
                .find(|&y| y > filter.bottom())
                .expect("library results divider");
            let name = text_below(&library, "Name", results_top);
            let library_heading = text_below(&library, "Library", results_top);
            assert!((name.left() - inset).abs() < 1.0);
            for entry in &app.entries {
                let filename = text_below(&library, &entry.name, name.bottom());
                assert!((filename.left() - name.left()).abs() < 1.0);
                let shelf = text_below(&library, &entry.library_name(), filename.top() - 0.5);
                assert!((shelf.left() - library_heading.left()).abs() < 1.0);
                assert!((shelf.center().y - filename.center().y).abs() < 1.0);
            }
            let gaps = divider_gaps(&reader);
            for gap in gaps.into_iter().chain(divider_gaps(&library)) {
                assert!(
                    (gap - gaps[0]).abs() < 1.0,
                    "navigation gap is {gap}, expected {} at width {width}",
                    gaps[0]
                );
            }
        }
    }

    #[test]
    fn reading_position_resumes_in_memory_and_disk_saving_is_optional() {
        let root = tempfile::tempdir().expect("temporary comic and app data");
        let storage = root.path().join("state");
        let book = root.path().join("book");
        std::fs::create_dir(&book).expect("create image folder");
        for page in 1..=4 {
            std::fs::write(book.join(format!("{page}.png")), []).expect("indexable page");
        }
        let ctx = egui::Context::default();
        let settings = root.path().join("config/settings.json");
        let new_app =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(settings.clone()));
        let open_comic = || Comic::open(&book).expect("index image folder");

        let mut app = new_app();
        app.show_comic(open_comic());
        app.set_page(1);
        app.show_comic(open_comic());
        assert_eq!(app.position.page, 1);
        app.flush_progress().expect("default session can exit");
        assert!(!storage.exists());
        assert!(!settings.exists());
        let mut restarted = new_app();
        restarted.show_comic(open_comic());
        assert_eq!(restarted.position.page, 0);

        app.toggle_progress(true).expect("enable position saving");
        app.set_page(2);
        app.flush_progress().expect("write reading progress");
        app = new_app();
        app.show_comic(open_comic());
        assert_eq!(app.position.page, 2);

        app.toggle_progress(false)
            .expect("disable and erase progress");
        app.set_page(1);
        app.show_comic(open_comic());
        assert_eq!(app.position.page, 1);
        app.flush_progress().expect("private session can exit");
        assert!(!storage.join("progress.json").exists());
        let mut restarted = new_app();
        restarted.show_comic(open_comic());
        assert_eq!(restarted.position.page, 0);
        assert_eq!(
            app.settings().expect("read config").privacy,
            PrivacySettings::default()
        );
    }

    #[test]
    fn windows_merge_progress_and_discard_writes_after_opt_out() {
        let root = tempfile::tempdir().expect("temporary comics and app data");
        let storage = root.path().join("state");
        let books = ["first", "second"].map(|name| {
            let path = root.path().join(name);
            std::fs::create_dir(&path).expect("create comic");
            for number in 1..=3 {
                std::fs::write(path.join(format!("{number}.png")), []).expect("indexable page");
            }
            path
        });
        let ctx = egui::Context::default();
        let settings = root.path().join("config/settings.json");
        let new_app =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(settings.clone()));
        let mut first = new_app();
        first.toggle_progress(true).expect("enable reading history");
        let mut second = new_app();
        first.show_comic(Comic::open(&books[0]).expect("first comic"));
        second.show_comic(Comic::open(&books[1]).expect("second comic"));
        first.set_page(1);
        second.set_page(2);
        first.flush_progress().expect("save first position");
        second.flush_progress().expect("save second position");
        let path = storage.join("progress.json");
        let positions = state::load::<ReadingProgress>(&path).expect("read both positions");
        assert_eq!(positions.pages[&books[0]], 1);
        assert_eq!(positions.pages[&books[1]], 2);

        first.set_page(2);
        second
            .clear_saved()
            .expect("clear saved data in second window");
        first.flush_progress().expect("discard stale write");
        assert!(!path.exists());
        assert_eq!(
            second.settings().expect("read config").privacy,
            PrivacySettings::default()
        );
        first.show_comic(Comic::open(&books[0]).expect("first comic"));
        assert_eq!(first.position.page, 2);
        let mut restarted = new_app();
        restarted.show_comic(Comic::open(&books[0]).expect("first comic"));
        assert_eq!(restarted.position.page, 0);

        first.toggle_progress(true).expect("enable reading history");
        let mut second = new_app();
        first.set_page(1);
        second.toggle_progress(false).expect("erase history");
        second.toggle_progress(true).expect("start fresh history");
        first.flush_progress().expect("discard previous opt-in");
        assert!(
            state::load::<ReadingProgress>(&path)
                .expect("fresh file")
                .pages
                .is_empty()
        );
    }

    #[test]
    fn stale_library_window_cannot_restore_saved_folders() {
        let root = tempfile::tempdir().expect("temporary library");
        let storage = root.path().join("state");
        let books = root.path().join("Comics");
        std::fs::create_dir(&books).expect("create library");
        let ctx = egui::Context::default();
        let settings = root.path().join("config/settings.json");
        let new_app =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(settings.clone()));
        let mut first = new_app();
        first.roots.push(books.clone());
        first.toggle_remember(true);
        let mut second = new_app();
        let mut stale = new_app();
        second.toggle_remember(false);
        assert!(matches!(
            first.update_index(),
            Err(Error::PreferencesChanged)
        ));
        assert!(!storage.join("library.json").exists());
        assert!(!first.remember);

        second.roots.clear();
        second.toggle_remember(true);
        assert!(second.remember);
        assert!(matches!(
            stale.set_startup_folder(Some(books)),
            Err(Error::PreferencesChanged)
        ));
        assert!(matches!(
            stale.update_index(),
            Err(Error::PreferencesChanged)
        ));
        let reopened = new_app();
        assert!(reopened.remember);
        assert!(reopened.roots.is_empty());
        assert!(reopened.startup_folder.is_none());
    }

    #[test]
    fn selected_startup_folder_is_restored_and_cleared_when_forgotten() {
        let root = tempfile::tempdir().expect("temporary library");
        let storage = root.path().join("state");
        let library_root = root.path().join("Library");
        let comics = library_root.join("Comics");
        std::fs::create_dir_all(&comics).expect("create chosen folder");
        let ctx = egui::Context::default();
        let settings = root.path().join("config/settings.json");
        let new_app =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(settings.clone()));
        let mut app = new_app();
        app.roots.push(library_root.clone());
        app.toggle_remember(true);
        app.set_startup_folder(Some(comics.clone()))
            .expect("save startup folder");
        app = new_app();
        assert_eq!(app.folder.as_deref(), Some(comics.as_path()));
        app.forget_folder(&ctx, &library_root);
        assert_eq!(app.folder, None);
        assert_eq!(
            app.settings().expect("read config").library.startup_folder,
            None
        );
    }

    #[test]
    fn saved_activity_requires_settings_opt_in() {
        let root = tempfile::tempdir().expect("temporary settings and app data");
        let storage = root.path().join("data");
        let path = storage.join("settings.json");
        let books = root.path().join("books");
        std::fs::create_dir(&books).expect("create library folder");
        let layout = ReaderLayout {
            manga: true,
            source_sizing: true,
            ..ReaderLayout::default()
        };
        state::save(
            &storage.join("library.json"),
            &LibraryIndex {
                roots: vec![books],
                ..LibraryIndex::default()
            },
        )
        .expect("save library data");
        state::save(&storage.join("progress.json"), &ReadingProgress::default())
            .expect("save progress data");

        let ctx = egui::Context::default();
        let new_app =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(path.clone()));
        let app = new_app();
        let saved = app.settings().expect("read default settings");
        assert_eq!(saved.reader, ReaderLayout::default());
        assert_eq!(saved.library.startup_folder, None);
        assert_eq!(saved.privacy, PrivacySettings::default());
        assert!(app.roots.is_empty());
        assert!(app.progress.is_none());
        assert!(storage.join("library.json").exists());
        assert!(storage.join("progress.json").exists());
        assert!(!path.exists());

        app.edit_settings(|settings| {
            settings.reader = layout;
            settings.privacy.show_full_path = true;
            settings.library.sort = Sort::ModifiedNewest;
            Ok(())
        })
        .expect("save other settings");
        let mut app = new_app();
        assert!(app.source_sizing && app.show_full_path);
        assert_eq!(app.sort, Sort::ModifiedNewest);
        app.clear_saved()
            .expect("clear activity and privacy choices");
        let saved = app.settings().expect("read cleared settings");
        assert_eq!(saved.privacy, PrivacySettings::default());
        assert_eq!(saved.library.startup_folder, None);
        assert_eq!(saved.library.sort, Sort::ModifiedNewest);
        assert_eq!(saved.reader, layout);
        assert_eq!(app.cache_mode(), CacheMode::Native);
        assert_eq!(new_app().cache_mode(), CacheMode::Native);
    }

    #[test]
    fn failed_settings_commit_does_not_write_progress() {
        let root = tempfile::tempdir().expect("temporary settings");
        let storage = root.path().join("data");
        let path = root.path().join("config/settings.json");
        let mut settings = Settings::default();
        settings.library.startup_folder = Some(PathBuf::from(""));
        let overhead = serde_json::to_vec(&settings)
            .expect("encode settings")
            .len();
        settings.library.startup_folder = Some(PathBuf::from(
            "p".repeat(state::MAX_STATE_BYTES as usize - overhead),
        ));
        state::save(&path, &settings).expect("write settings at the size limit");
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(path));
        assert!(matches!(app.toggle_progress(true), Err(Error::Limit(_))));
        assert!(app.progress.is_none());
        assert!(
            !storage.exists(),
            "the cleanup marker must be committed before any data write"
        );
    }

    #[test]
    fn interrupted_opt_in_stays_off_and_discards_uncommitted_files() {
        let root = tempfile::tempdir().expect("temporary profile");
        let storage = root.path().join("data");
        let config = root.path().join("config/settings.json");
        let library = storage.join(SavedData::Library.filename());
        let progress = storage.join(SavedData::Progress.filename());
        let ctx = egui::Context::default();
        let start =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(config.clone()));
        let mut app = start();
        std::fs::create_dir_all(&library).expect("block library file creation");
        std::fs::create_dir(&progress).expect("block progress file creation");
        app.toggle_remember(true);
        assert!(app.toggle_progress(true).is_err());
        assert!(!app.remember && app.progress.is_none());
        let settings = app.settings().expect("read settings after failed saves");
        assert!(!settings.privacy.remember_library && !settings.privacy.remember_reading_position);
        assert_eq!(
            settings.privacy.pending_cleanup,
            BTreeSet::from([SavedData::Library, SavedData::Progress])
        );

        // Simulate the files being written before an interruption prevented the settings commit.
        std::fs::remove_dir(&library).expect("unblock library file creation");
        std::fs::remove_dir(&progress).expect("unblock progress file creation");
        state::save(&library, &LibraryIndex::default()).expect("write uncommitted library");
        state::save(&progress, &ReadingProgress::default()).expect("write uncommitted progress");
        let mut reopened = start();
        assert!(!reopened.remember && reopened.progress.is_none());
        assert!(!library.exists() && !progress.exists());
        assert_eq!(
            reopened.settings().expect("read cleaned settings").privacy,
            PrivacySettings::default()
        );

        reopened.toggle_remember(true);
        reopened
            .toggle_progress(true)
            .expect("retry progress saving");
        let restarted = start();
        assert!(restarted.remember && restarted.progress.is_some());
        let settings: serde_json::Value = state::load(&config).expect("read finished settings");
        let privacy = settings["privacy"].as_object().expect("privacy settings");
        assert!(!privacy.contains_key("pending_cleanup"));
    }

    #[test]
    fn failed_clear_leaves_disk_saving_off_and_retries_on_launch() {
        let root = tempfile::tempdir().expect("temporary profile");
        let storage = root.path().join("data");
        let config = root.path().join("config/settings.json");
        let ctx = egui::Context::default();
        let start =
            || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(config.clone()));
        let mut app = start();
        app.toggle_remember(true);
        app.toggle_progress(true).expect("enable progress saving");
        let mut stale = start();
        let progress = storage.join("progress.json");
        let old_progress = std::fs::read(&progress).expect("read saved progress");
        std::fs::remove_file(&progress).expect("replace progress file temporarily");
        std::fs::create_dir(&progress).expect("prevent file deletion");
        assert!(matches!(app.clear_saved(), Err(Error::CleanupPending)));
        assert!(!app.remember && app.progress.is_none());
        assert!(!storage.join("library.json").exists());
        assert_eq!(
            app.settings()
                .expect("read saved opt-out")
                .privacy
                .pending_cleanup,
            BTreeSet::from([SavedData::Progress])
        );
        stale.save_progress().expect("discard stale write");
        assert!(stale.progress.is_none());
        std::fs::remove_dir(&progress).expect("remove deletion obstacle");
        std::fs::write(&progress, old_progress).expect("restore stale data fixture");
        let reopened = start();
        assert!(reopened.progress.is_none());
        assert!(!progress.exists());
        assert_eq!(
            reopened.settings().expect("read cleaned settings").privacy,
            PrivacySettings::default()
        );
    }

    #[test]
    fn restored_library_respects_the_folder_limit() {
        let root = tempfile::tempdir().expect("temporary profile");
        let storage = root.path().join("data");
        let path = root.path().join("config/settings.json");
        let settings = Settings {
            privacy: PrivacySettings {
                remember_library: true,
                ..PrivacySettings::default()
            },
            ..Settings::default()
        };
        state::save(&path, &settings).expect("save explicit opt-in");
        let index = LibraryIndex {
            roots: vec![root.path().join("folder"); library::MAX_LIBRARY_ROOTS + 1],
            ..LibraryIndex::default()
        };
        state::save(&storage.join("library.json"), &index).expect("save oversized root list");
        let ctx = egui::Context::default();
        let app = ReaderApp::with_storage(&ctx, None, Some(storage), Some(path));
        assert!(app.roots.is_empty());
        assert!(app.scan.is_none());
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("more than 64 library folders"))
        );
    }
}

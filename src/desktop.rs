use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, VecDeque},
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
    decoder::{DecoderLimit, PageCancel},
    library::{self, Entry, Folder, Scan, ScanScope, Sort},
    reading::Position,
    state::{self, LibraryIndex, ReadingProgress},
};
use rustix::rand::{GetRandomFlags, getrandom};
use serde::{Deserialize, Serialize};

mod cache_experiment;
mod conversion;
mod file_picker;
mod library_view;
mod page_cache;
mod persistence;
mod progress;
mod scaler_benchmark;
mod session;
mod window_bar;
pub use cache_experiment::CacheExperiment;
use file_picker::FilePicker;
use library_view::{LibraryColumn, LibraryView, default_columns};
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

// Source changes the requested texture size. Only real filters go to the decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ReaderScaler {
    #[serde(rename = "source")]
    Source,
    #[serde(untagged)]
    Filter(Scaler),
}

impl Default for ReaderScaler {
    fn default() -> Self {
        Self::Filter(Scaler::Lanczos3)
    }
}

impl ReaderScaler {
    fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Filter(scaler) => scaler.label(),
        }
    }

    fn filter(self) -> Scaler {
        match self {
            Self::Source => Scaler::Lanczos3, // Used if --viewport-cache forces resizing.
            Self::Filter(scaler) => scaler,
        }
    }

    fn mode(self) -> CacheMode {
        match self {
            Self::Source => CacheMode::Native,
            Self::Filter(_) => CacheMode::Viewport,
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui, forced: Option<CacheMode>) {
        for choice in std::iter::once(Self::Source).chain(SCALER_MENU_ORDER.map(Self::Filter)) {
            ui.add_enabled_ui(forced.is_none_or(|mode| mode == choice.mode()), |ui| {
                ui.selectable_value(self, choice, choice.label());
            });
        }
    }
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    default_scaler: ReaderScaler,
    skip_unsupported_media: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    reader: ReaderLayout,
    library: LibrarySettings,
    privacy: PrivacySettings,
    benchmark: BenchmarkSettings,
    conversion: ConversionSettings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConversionSettings {
    disabled: bool,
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
    Conversion,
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
            Self::Conversion => "Choose a CBR or RAR file",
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

const RANDOM_HISTORY_LIMIT: usize = 5;

struct RandomVisit {
    path: PathBuf,
    page: usize,
    from_library: bool,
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
                    .resolution()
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
        let [width, height] = page.texture.resolution();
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
        Self::timed(|| comic.read_page_raster(page, target))
    }

    fn timed(read: impl FnOnce() -> Result<PageRaster>) -> Result<Self> {
        let start = Instant::now();
        let raster = read()?;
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
                    .and_then(|comic| comic.read_cover())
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

enum CoverImage {
    Ready(TextureHandle),
    NeedsLargeDecoder,
    Failed,
}

impl CoverImage {
    fn from_result(ctx: &egui::Context, result: Result<PageImage>) -> Self {
        match result {
            Ok(image) => {
                Self::Ready(ctx.load_texture("cover preview", image.pixels, TextureOptions::LINEAR))
            }
            Err(Error::LargeImage) => Self::NeedsLargeDecoder,
            Err(_) => Self::Failed,
        }
    }
}

struct CachedCover {
    image: CoverImage,
    last_used: u64,
}

impl CachedCover {
    fn texture(&self) -> Option<&TextureHandle> {
        match &self.image {
            CoverImage::Ready(texture) => Some(texture),
            _ => None,
        }
    }
}

struct LargeCoverJob {
    path: PathBuf,
    cancel: Arc<PageCancel>,
    job: Job<Result<PageImage>>,
}

impl LargeCoverJob {
    fn start(ctx: &egui::Context, entry: Entry) -> Self {
        let cancel = Arc::new(PageCancel::default());
        let token = cancel.clone();
        Self {
            path: entry.path.clone(),
            cancel,
            job: Job::start(ctx, move || {
                entry
                    .open()?
                    .read_visible_cover(&token)
                    .map(texture_from_raster)
            }),
        }
    }
}

impl Drop for LargeCoverJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct PageJob {
    allow_large: bool,
    cancel: Arc<PageCancel>,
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
    warned_unsavable_path: bool,
    restart_on_open: bool,
    progress_due: Option<Instant>,
    pending_progress: BTreeMap<PathBuf, usize>,
    progress_write: Option<ProgressWrite>,
    cover_generation: u64,
    covers: BTreeMap<PathBuf, CachedCover>,
    cover_targets: Vec<Entry>,
    cover_job: Option<CoverJob>,
    large_cover: Option<LargeCoverJob>,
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
    confirm_forget: Option<PathBuf>,
    settings_open: bool,
    about: bool,
    benchmark: ScalerBenchmark,
    conversion: conversion::Conversion,
    show_full_path: bool,
    confirm_clear: bool,
    notice: Option<String>,
    pending_scans: BTreeMap<PathBuf, PathBuf>,
    scan: Option<LibraryScan>,
    file_picker: Option<FilePicker>,
    comic: Option<Arc<Comic>>,
    open_source: Option<OpenSource>,
    random_history: VecDeque<RandomVisit>,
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
    skip_unsupported_media: bool,
    plan: PagePlan,
    plan_changed: Instant,
    preload: Preload,
    preload_blocked: Option<(usize, usize)>,
    deferred_pages: BTreeSet<usize>,
    position: Position,
    scroll_page_turn: ScrollPageTurn,
    jump: usize,
    manga: bool,
    default_fit: Fit,
    fit: Fit,
    default_scaler: ReaderScaler,
    scaler: ReaderScaler,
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
const HIDE_CONVERSION_LABEL: &str = "Hide conversion view";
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
        let mut notice = settings.as_ref().err().map(|_| {
            "Could not read settings.json. Using defaults. The file is unchanged. To start over, choose Clear saved data in Settings.".to_owned()
        });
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
            warned_unsavable_path: false,
            restart_on_open: false,
            progress_due: None,
            pending_progress: BTreeMap::new(),
            progress_write: None,
            cover_generation: 0,
            covers: BTreeMap::new(),
            cover_targets: Vec::new(),
            cover_job: None,
            large_cover: None,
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
            confirm_forget: None,
            settings_open: false,
            about: false,
            benchmark: ScalerBenchmark::new(settings.benchmark),
            conversion: conversion::Conversion::new(settings.conversion),
            show_full_path: settings.privacy.show_full_path,
            confirm_clear: false,
            notice,
            pending_scans: BTreeMap::new(),
            scan: None,
            file_picker: None,
            comic: None,
            open_source: None,
            random_history: VecDeque::new(),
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
            skip_unsupported_media: settings.reader.skip_unsupported_media,
            plan: PagePlan::default(),
            plan_changed: Instant::now(),
            preload: settings.reader.preload,
            preload_blocked: None,
            deferred_pages: BTreeSet::new(),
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
            Pick::Conversion => self.conversion.select(path),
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
                    self.stop_cover_batch();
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
            cover.texture().is_some()
                && previous
                    .get(path)
                    .zip(current.get(path))
                    .is_some_and(|(old, new)| old.same_cover(new))
        });
        self.random_history
            .retain(|visit| !visit.from_library || current.contains_key(&visit.path));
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

    fn forget_folder(&mut self, ctx: &egui::Context, root: &Path) {
        self.roots.retain(|path| path != root);
        self.snapshots.remove(root);
        self.pending_scans.remove(root);
        if let Some(scan) = &mut self.scan {
            scan.forgotten_roots.insert(root.to_path_buf());
        }
        let covered = |path: &Path| self.roots.iter().any(|root| path.starts_with(root));
        self.random_history
            .retain(|visit| !visit.path.starts_with(root) || covered(&visit.path));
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
        self.cancel_large_cover();
        self.stop_regular_covers();
    }

    fn cancel_large_cover(&self) {
        if let Some(active) = &self.large_cover {
            active.cancel.cancel();
        }
    }

    fn stop_regular_covers(&self) {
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

    fn set_default_scaler(&mut self, scaler: ReaderScaler) -> Result<()> {
        self.edit_settings(|settings| {
            settings.reader.default_scaler = scaler;
            Ok(())
        })?;
        self.default_scaler = scaler;
        self.select_scaler(scaler);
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

    fn poll_covers(&mut self, ctx: &egui::Context) {
        if let Some(active) = &self.large_cover
            && let Some(result) = active.job.ready()
        {
            // Cancelled or evicted covers must not replace newer cache entries.
            if !active.cancel.is_cancelled()
                && let Some(cover) = self.covers.get_mut(&active.path)
                && matches!(cover.image, CoverImage::NeedsLargeDecoder)
            {
                cover.image = CoverImage::from_result(ctx, result.flatten());
                cover.last_used = ctx.cumulative_frame_nr();
            }
            self.large_cover = None;
        }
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
            self.covers.insert(
                path,
                CachedCover {
                    image: CoverImage::from_result(ctx, image),
                    last_used: ctx.cumulative_frame_nr(),
                },
            );
        }
    }

    fn update_large_cover(&mut self, ctx: &egui::Context, visible_count: usize) {
        if ctx.input(|i| i.viewport().visible() == Some(false)) {
            self.cancel_large_cover();
            return;
        }
        // cover_order puts the visible cells first. Never promote nearby
        // preloads to the large decoder, even if their size is already known.
        let visible = &self.cover_targets[..visible_count.min(self.cover_targets.len())];
        if let Some(active) = &self.large_cover {
            if !visible.iter().any(|entry| entry.path == active.path) {
                active.cancel.cancel();
            }
            // Wait for cancellation to finish before starting another job.
            return;
        }
        if let Some(entry) = visible.iter().find(|entry| {
            self.covers
                .get(&entry.path)
                .is_some_and(|cover| matches!(cover.image, CoverImage::NeedsLargeDecoder))
        }) {
            self.large_cover = Some(LargeCoverJob::start(ctx, entry.clone()));
        }
    }

    fn foreground_decode_pending(&self) -> bool {
        if self.benchmark.is_comparing() {
            return true;
        }
        if self.library_browser_active() || self.page_failure.is_some() {
            return false;
        }
        self.opening.is_some()
            || self.retry_page.is_some()
            || self.comic.as_ref().is_some_and(|comic| {
                self.position.page_range(comic.page_count()).any(|index| {
                    !self.textures.contains_key(&index)
                        || self.pages.as_ref().is_some_and(|job| job.index == index)
                })
            })
    }

    fn advance_covers(&mut self, ctx: &egui::Context) {
        if self.conversion.active
            || !self.library_browser_active()
            || ctx.input(|i| i.viewport().visible() == Some(false))
        {
            self.cancel_large_cover();
        }
        self.poll_covers(ctx);
        if self.conversion.running()
            || !self.thumbnail_view_enabled
            || self.foreground_decode_pending()
        {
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

    fn active_scaler(&self) -> ReaderScaler {
        // Benchmark measures the Reader bar, but always compares at viewport size.
        let selected = if self.benchmark.is_open() {
            ReaderScaler::Filter(self.default_scaler.filter())
        } else {
            self.scaler
        };
        match self.cache_override {
            Some(CacheMode::Native) => ReaderScaler::Source,
            Some(CacheMode::Viewport) => ReaderScaler::Filter(selected.filter()),
            None => selected,
        }
    }

    fn cache_mode(&self) -> CacheMode {
        self.active_scaler().mode()
    }

    fn select_scaler(&mut self, scaler: ReaderScaler) {
        let previous = std::mem::replace(&mut self.scaler, scaler);
        if previous.mode() != scaler.mode() {
            self.cancel_page_job();
            self.textures.clear();
            self.plan = PagePlan::default();
            self.preload_blocked = None;
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) -> HeaderLayout {
        let navigation = self.library_browser_active() || !self.hidden_bars.navigation;
        let divider = self.conversion.active
            || self.benchmark.is_browsing()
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
                        // Leave the window drag area and all three caption buttons intact.
                        if ui.available_width() < 1070.0 {
                            ui.spacing_mut().button_padding.x = 3.0;
                        }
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
        if !self.benchmark.settings.disabled {
            self.benchmark_buttons(ui);
        }
        if !self.conversion.settings.disabled
            && ui
                .add_enabled(
                    !self.picking_path(),
                    Button::new("Conversion").selected(self.conversion.active),
                )
                .clicked()
        {
            self.open_conversion(ui.ctx());
        }
    }

    fn benchmark_buttons(&mut self, ui: &mut egui::Ui) {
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
                self.cancel_page_job();
                self.stop_cover_batch();
                self.conversion.active = false;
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
            self.confirm_forget = None;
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
                        "Share a read-only folder using Flatseal or the Flatpak CLI, then click Add library folder."
                    }
                } else if self.folders.is_empty() {
                    "Library folders are unavailable."
                } else {
                    "No CBZ, ZIP, CBR, RAR or image folders found."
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
        let visible_count = items.visible_covers.len();
        let candidates = cover_order(&filtered, items.visible_covers);
        if !candidates
            .iter()
            .map(|entry| &entry.path)
            .eq(self.cover_targets.iter().map(|entry| &entry.path))
        {
            self.cover_targets = candidates.into_iter().cloned().collect();
            self.stop_regular_covers();
            let frame = ui.ctx().cumulative_frame_nr();
            for entry in &self.cover_targets {
                if let Some(cover) = self.covers.get_mut(&entry.path) {
                    cover.last_used = frame;
                }
            }
            ui.ctx().request_repaint();
        }
        self.update_large_cover(ui.ctx(), visible_count);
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
            let selected = self.active_scaler();
            let scaler_label = format!("Downsampler: {}", selected.label());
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
                let mut choice = selected;
                ComboBox::from_id_salt("page-scaler")
                    .selected_text(scaler_label)
                    .show_ui(ui, |ui| choice.menu(ui, self.cache_override));
                if choice != selected {
                    self.select_scaler(choice);
                }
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
                        page.texture.resolution_vec2(),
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
                let canvas = viewport.size.max(drawn + Vec2::splat(4.0));
                let (rect, response) = ui.allocate_exact_size(canvas, egui::Sense::click());
                // Center the whole spread. Oversized pages start at the canvas padding.
                let mut origin = rect.center() - drawn * 0.5;
                for index in pages {
                    match self.textures.get(&index) {
                        Some(Rendered::Image(page)) => {
                            let size = page.original * scale;
                            let image_rect = page_image_rect(
                                origin,
                                size,
                                page.texture.resolution_vec2(),
                                viewport.pixel_ratio,
                            );
                            ui.painter().image(
                                page.texture.id(),
                                image_rect,
                                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                                egui::Color32::WHITE,
                            );
                            origin.x = image_rect.right();
                        }
                        Some(Rendered::Error(_)) => {
                            origin.x += MISSING_PAGE_SIDE * scale;
                        }
                        None => {
                            if self.page_failure.is_none() {
                                ui.put(
                                    egui::Rect::from_min_size(origin, Vec2::splat(28.0)),
                                    egui::Spinner::new(),
                                );
                            }
                            origin.x += MISSING_PAGE_SIDE * scale;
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
                                        .small_button("Forget…")
                                        .on_hover_text("Remove this folder from the library. The desktop manages file access separately.")
                                        .clicked()
                                    {
                                        self.confirm_forget = Some(root.clone());
                                    }
                                });
                                ui.add(
                                    egui::Label::new(RichText::new(root.to_string_lossy()).weak())
                                        .wrap()
                                        .selectable(true),
                                );
                                if self.confirm_forget.as_ref() == Some(root) {
                                    ui.label("Erase reading positions too? Comics in other library folders keep their positions. File access stays unchanged.");
                                    ui.horizontal_wrapped(|ui| {
                                        if ui.button("Forget folder").clicked() {
                                            forget = Some((root.clone(), false));
                                        }
                                        if ui.button("Forget and erase positions").clicked() {
                                            forget = Some((root.clone(), true));
                                        }
                                        if ui.button("Cancel").clicked() {
                                            self.confirm_forget = None;
                                        }
                                    });
                                }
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
        if let Some((root, erase)) = forget {
            self.confirm_forget = None;
            if erase && let Err(error) = self.erase_folder_positions(&root) {
                self.report(error);
                self.folders_dialog_open = false;
                return;
            }
            self.forget_folder(ctx, &root);
        }
        if modal.inner || modal.should_close() {
            self.folders_dialog_open = false;
        }
    }

    fn confirm_clear_dialog(&mut self, ui: &mut egui::Ui) {
        ui.heading("Clear saved data?");
        ui.label("This resets all preferences and erases the saved folder list and reading positions. Your comics and Flatpak permissions stay unchanged.");
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                self.confirm_clear = false;
            }
            if ui.button("Clear saved data").clicked() {
                self.settings_open = false;
                self.confirm_clear = false;
                self.notice = Some(match self.clear_saved(ui.ctx()) {
                    Ok(()) => "All preferences reset. Saved folder list and reading positions cleared.".to_owned(),
                    Err(Error::CleanupPending) => Error::CleanupPending.to_string(),
                    Err(_) => "Could not reset settings. The saved folder list and reading positions are unchanged.".to_owned(),
                });
            }
        });
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("reader-settings")).show(ctx, |ui| {
            ui.set_width(365.0);
            if self.confirm_clear && !self.benchmark.is_open() {
                return self.confirm_clear_dialog(ui);
            }
            ui.heading("Settings");
            ui.weak("Preferences are saved automatically. Folders and reading positions stay in memory unless you enable saving.");
            ui.add_space(6.0);
            let mut thumbnails = self.thumbnail_view_enabled;
            if ui.checkbox(&mut thumbnails, "Enable thumbnail view")
                .on_hover_text(format!("Keep up to {COVER_CACHE_LIMIT} thumbnails in memory. Oversized covers load one at a time while visible."))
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
            let mut hide_conversion = self.conversion.settings.disabled;
            if ui.checkbox(&mut hide_conversion, HIDE_CONVERSION_LABEL).changed()
                && let Err(error) = self.set_conversion_disabled(ctx, hide_conversion)
            {
                self.report(error);
            }
            ui.weak(if self.conversion.running() {
                "Hiding Conversion lets the current job finish."
            } else {
                "Page images and thumbnails stay in memory."
            });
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
                ComboBox::from_id_salt("default-scaler")
                    .selected_text(scaler.label())
                    .show_ui(ui, |ui| scaler.menu(ui, None));
                if scaler != self.default_scaler
                    && let Err(error) = self.set_default_scaler(scaler)
                {
                    self.report(error);
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Done").clicked() {
                    self.settings_open = false;
                }
                if !self.benchmark.is_open() && ui.button("Clear saved data…").clicked() {
                    self.confirm_clear = true;
                }
            });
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
            ui.weak("CBR and RAR · libarchive (Flatpak runtime)");
            ui.add_space(6.0);
            ui.strong("Security");
            ui.label("Share a comics folder read-only using Flatseal or the Flatpak CLI. No library folders are shared by default. An isolated Landlock and seccomp decoder accepts only read-only regular files and enforces archive and image limits. Conversion uses a separate sandbox and requires a writable output folder.");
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
        if self.library_browser_active() || self.benchmark.is_open() {
            panel = panel
                .frame(egui::Frame::central_panel(ui.style()).inner_margin(TOOLBAR_SIDE_MARGIN));
        } else if self.comic.is_some() {
            panel = panel.frame(egui::Frame::new().fill(ui.visuals().panel_fill));
        }
        let choose = panel
            .show(ui, |ui| {
                if self.conversion.active {
                    self.conversion_view(ui);
                    false
                } else if self.benchmark.is_browsing() {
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
            if self.conversion.active {
                self.conversion.select(path);
            } else if self.benchmark.is_open() {
                self.stop_cover_batch();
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
        self.conversion.cancel();
        self.cancel_page_job();
        if self.flush_progress().is_err() {
            eprintln!("Could not save reading positions.");
        }
    }
}

#[cfg(test)]
mod tests;

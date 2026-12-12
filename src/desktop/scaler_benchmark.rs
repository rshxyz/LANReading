use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use eframe::egui::{self, Align, Align2, Button, Key, Layout, Vec2, ViewportCommand};
use lanreading::{
    Error, Result,
    comic::{Comic, RasterTarget, Scaler, fitted_dimensions},
    reading::Position,
};
use serde::{Deserialize, Serialize};

use super::{
    DEFAULT_ZOOM, Fit, Job, MISSING_PAGE_SIDE, OpenSource, PAGE_CACHE_BYTES, PageLoad,
    ReaderViewport, cap_zoom, comic_error_label, fit_combo, page_image_rect, page_jump,
    reader_view_size, scaler_combo, texture_display_scale, zoom_controls, zoom_in,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BenchmarkSettings {
    pub(super) disabled: bool,
    pub(super) middle: Scaler,
    pub(super) right: Scaler,
}

impl Default for BenchmarkSettings {
    fn default() -> Self {
        Self {
            disabled: false,
            middle: Scaler::Triangle,
            right: Scaler::Lanczos3,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Spread {
    viewport: ReaderViewport,
    fit: Fit,
    zoom: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct Request {
    page: usize,
    bounds: [u32; 2],
    max_side: u32,
    scalers: [Scaler; 2],
    sibling: Option<usize>,
    spread: Option<Spread>,
}

impl Request {
    fn same_source(self, other: Self) -> bool {
        self.page == other.page && self.sibling == other.sibling && self.max_side == other.max_side
    }

    fn comparison_bounds(self, original: Vec2, sibling: Option<Vec2>) -> [u32; 2] {
        self.spread
            .zip(sibling)
            .map_or(self.bounds, |(spread, sibling)| {
                spread
                    .viewport
                    .spread_bounds(spread.fit, spread.zoom, [original, sibling])[0]
            })
    }

    fn scaled_target(self, bounds: [u32; 2], scaler: Scaler) -> RasterTarget {
        RasterTarget::Viewport {
            bounds,
            max_side: self.max_side,
            scaler,
        }
    }
}

struct Panel {
    texture: egui::TextureHandle,
    elapsed: Duration,
}

impl Panel {
    fn upload(ctx: &egui::Context, sample: PageLoad) -> Self {
        Self {
            texture: ctx.load_texture(
                "scaler comparison",
                sample.image.pixels,
                egui::TextureOptions::LINEAR,
            ),
            elapsed: sample.elapsed,
        }
    }
}

struct ScaledPanel {
    bounds: [u32; 2],
    panel: Result<Panel>,
}

impl ScaledPanel {
    fn bytes(&self) -> usize {
        self.panel
            .as_ref()
            .map_or(0, |panel| panel.texture.byte_size())
    }
}

struct Comparison {
    source: Panel,
    original: Vec2,
    sibling: Option<Vec2>,
    scaled: [Option<ScaledPanel>; Scaler::ALL.len()],
}

impl Comparison {
    fn extent(&self, request: Request) -> Vec2 {
        if request.sibling.is_none() {
            return self.original;
        }
        let sibling = self.sibling.unwrap_or(Vec2::splat(MISSING_PAGE_SIDE));
        Vec2::new(self.original.x + sibling.x, self.original.y.max(sibling.y))
    }

    fn dimensions(&self, target: RasterTarget) -> [usize; 2] {
        let original = [self.original.x as u32, self.original.y as u32];
        let bounds = target.bounds_for(original);
        fitted_dimensions(original, bounds).map(|side| side as usize)
    }

    fn uses_source(&self, target: RasterTarget) -> bool {
        let original = [self.original.x as u32, self.original.y as u32];
        let dimensions = self.dimensions(target);
        dimensions == original.map(|side| side as usize)
            || (target.scaler_for(original) == Scaler::Triangle
                && dimensions == self.source.texture.size())
    }

    fn needs_scaler(&self, request: Request, bounds: [u32; 2], scaler: Scaler) -> bool {
        let target = request.scaled_target(bounds, scaler);
        !self.uses_source(target)
            && self.scaled[scaler as usize]
                .as_ref()
                .is_none_or(|sample| sample.bounds != bounds)
    }

    fn bytes(&self) -> usize {
        self.source.texture.byte_size()
            + self
                .scaled
                .iter()
                .flatten()
                .map(ScaledPanel::bytes)
                .sum::<usize>()
    }

    fn next_scaler(&mut self, request: Request, bounds: [u32; 2]) -> Option<Scaler> {
        let bytes = self
            .dimensions(request.scaled_target(bounds, Scaler::Triangle))
            .iter()
            .product::<usize>()
            * std::mem::size_of::<egui::Color32>();
        // Foreground choices have priority. Each page is bounded by the decoder,
        // so the source and the two selected textures fit in this cache together.
        if let Some(scaler) = request
            .scalers
            .into_iter()
            .find(|&scaler| self.needs_scaler(request, bounds, scaler))
        {
            let mut remaining = PAGE_CACHE_BYTES.saturating_sub(self.bytes());
            for (scaler, sample) in Scaler::ALL.into_iter().zip(&mut self.scaled) {
                if remaining >= bytes {
                    break;
                }
                if !request.scalers.contains(&scaler)
                    || sample
                        .as_ref()
                        .is_some_and(|sample| sample.bounds != bounds)
                {
                    remaining += sample.take().map_or(0, |sample| sample.bytes());
                }
            }
            return Some(scaler);
        }
        // Reclaim textures from an earlier viewport before warming the other choices.
        for sample in &mut self.scaled {
            if sample
                .as_ref()
                .is_some_and(|sample| sample.bounds != bounds)
            {
                *sample = None;
            }
        }
        let remaining = PAGE_CACHE_BYTES.saturating_sub(self.bytes());
        if bytes > remaining {
            return None;
        }
        Scaler::ALL
            .into_iter()
            .find(|&scaler| self.needs_scaler(request, bounds, scaler))
    }

    fn panels(&self, request: Request) -> [PanelView<'_>; 3] {
        let bounds = request.comparison_bounds(self.original, self.sibling);
        let source = PanelView {
            panel: Some(Ok(&self.source)),
            updating: false,
        };
        let [middle, right] = request.scalers.map(|scaler| {
            if self.uses_source(request.scaled_target(bounds, scaler)) {
                source
            } else {
                let sample = self.scaled[scaler as usize].as_ref();
                PanelView {
                    panel: sample.map(|sample| sample.panel.as_ref()),
                    updating: sample.is_none_or(|sample| sample.bounds != bounds),
                }
            }
        });
        [source, middle, right]
    }
}

#[derive(Clone, Copy, Default)]
struct PanelView<'a> {
    panel: Option<std::result::Result<&'a Panel, &'a Error>>,
    updating: bool,
}

enum Output {
    Opened(Comic),
    Source(Request, Result<(PageLoad, Option<Vec2>)>),
    Scaled(Request, [u32; 2], Scaler, Result<PageLoad>),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BenchmarkView {
    #[default]
    Closed,
    Browser,
    Comparison,
}

#[derive(Default)]
pub(super) struct ScalerBenchmark {
    pub(super) settings: BenchmarkSettings,
    view: BenchmarkView,
    revision: u64,
    pending: Option<(OpenSource, bool)>,
    opening: Option<PathBuf>,
    job: Option<Job<(u64, Result<Output>)>>,
    comic: Option<Arc<Comic>>,
    page: usize,
    fit: Fit,
    zoom: f32,
    pan: Vec2,
    shown: Option<(Request, Result<Comparison>)>,
    error: Option<Error>,
}

impl ScalerBenchmark {
    pub(super) fn new(settings: BenchmarkSettings) -> Self {
        Self {
            settings,
            zoom: DEFAULT_ZOOM,
            ..Self::default()
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.view != BenchmarkView::Closed
    }

    pub(super) fn is_browsing(&self) -> bool {
        self.view == BenchmarkView::Browser
    }

    pub(super) fn is_comparing(&self) -> bool {
        self.view == BenchmarkView::Comparison
    }

    pub(super) fn texture_bytes(&self) -> usize {
        self.shown
            .as_ref()
            .and_then(|(_, result)| result.as_ref().ok())
            .map_or(0, Comparison::bytes)
    }

    pub(super) fn release_textures(&mut self) {
        self.shown = None;
    }

    pub(super) fn browse(&mut self) {
        self.view = BenchmarkView::Browser;
    }

    pub(super) fn compare(&mut self) {
        self.view = BenchmarkView::Comparison;
    }

    pub(super) fn deactivate(&mut self) {
        self.view = BenchmarkView::Closed;
    }

    pub(super) fn path(&self) -> Option<&Path> {
        self.comic
            .as_ref()
            .map(|comic| comic.path.as_path())
            .or_else(|| {
                self.error.as_ref()?;
                self.opening.as_deref()
            })
    }

    pub(super) fn comic_error(&self) -> Option<(Cow<'_, Path>, Option<usize>, &Error)> {
        if let (Some(path), Some(error)) = (&self.opening, &self.error) {
            return Some((Cow::Borrowed(path), None, error));
        }
        let comic = self.comic.as_ref()?;
        let (request, shown) = self.shown.as_ref()?;
        if request.page != self.page {
            return None;
        }
        Some((
            comic.page_file_path(self.page),
            Some(comic.source_page(self.page)),
            shown.as_ref().err()?,
        ))
    }

    pub(super) fn reader_reference(&self) -> (Option<Arc<Comic>>, usize, Fit, f32) {
        (self.comic.clone(), self.page, self.fit, self.zoom)
    }

    pub(super) fn load(&mut self, ctx: &egui::Context, source: OpenSource, skip_media: bool) {
        self.reset_comic();
        self.opening = Some(source.path().to_path_buf());
        self.pending = Some((source, skip_media));
        if self.is_open() {
            self.compare();
        }
        ctx.request_repaint();
    }

    pub(super) fn report(&mut self, error: Error) {
        self.error = Some(error);
    }

    fn reset_zoom(&mut self) {
        self.zoom = DEFAULT_ZOOM;
        self.pan = Vec2::ZERO;
    }

    fn reset_comic(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.comic = None;
        self.page = 0;
        self.reset_zoom();
        self.shown = None;
        self.error = None;
    }

    fn set_page(&mut self, page: usize) {
        if let Some(comic) = &self.comic {
            let page = page.min(comic.page_count() - 1);
            if self.page != page {
                self.page = page;
                self.pan = Vec2::ZERO;
                self.shown = None;
                self.error = None;
            }
        }
    }

    pub(super) fn shortcuts(&mut self, ctx: &egui::Context, escape: bool) -> bool {
        let key = |key| ctx.input(|input| input.key_pressed(key));
        let fullscreen = ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
        if escape {
            if fullscreen {
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            } else {
                return true;
            }
        } else if key(Key::F11) {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
        }
        if key(Key::ArrowRight) || key(Key::PageDown) || key(Key::Space) {
            self.set_page(self.page + 1);
        } else if key(Key::ArrowLeft) || key(Key::PageUp) {
            self.set_page(self.page.saturating_sub(1));
        } else if key(Key::Home) {
            self.set_page(0);
        } else if key(Key::End) {
            self.set_page(usize::MAX);
        }
        if key(Key::Plus) || key(Key::Equals) {
            self.zoom = zoom_in(self.zoom);
        } else if key(Key::Minus) {
            self.zoom = (self.zoom / 1.2).max(0.25);
        } else if key(Key::Num0) {
            self.reset_zoom();
        }
        false
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = Job::poll(&mut self.job) {
            match result {
                Ok((revision, result)) if revision == self.revision => match result {
                    Ok(Output::Opened(comic)) => {
                        self.opening = None;
                        self.comic = Some(Arc::new(comic));
                    }
                    Ok(Output::Source(request, source))
                        if self.is_comparing() && request.page == self.page =>
                    {
                        self.shown = Some((
                            request,
                            source.map(|(sample, sibling)| Comparison {
                                original: sample.image.original,
                                source: Panel::upload(ctx, sample),
                                sibling,
                                scaled: Default::default(),
                            }),
                        ));
                    }
                    Ok(Output::Scaled(request, bounds, scaler, sample)) => {
                        if self.is_comparing()
                            && let Some((key, Ok(comparison))) = &mut self.shown
                            && key.same_source(request)
                        {
                            comparison.scaled[scaler as usize] = None;
                            let panel = sample.and_then(|sample| {
                                let bytes = sample.image.pixels.pixels.len()
                                    * std::mem::size_of::<egui::Color32>();
                                if bytes > PAGE_CACHE_BYTES.saturating_sub(comparison.bytes()) {
                                    return Err(Error::Limit("benchmark texture memory"));
                                }
                                Ok(Panel::upload(ctx, sample))
                            });
                            comparison.scaled[scaler as usize] =
                                Some(ScaledPanel { bounds, panel });
                        }
                    }
                    Err(error) => self.report(error),
                    _ => {}
                },
                Err(error) if self.pending.is_none() => self.report(error),
                _ => {}
            }
        }
        if self.job.is_none()
            && let Some((source, skip_media)) = self.pending.take()
        {
            let revision = self.revision;
            self.job = Some(Job::start(ctx, move || {
                let result = source.open().map(|mut comic| {
                    comic.set_skip_unsupported_media(skip_media);
                    Output::Opened(comic)
                });
                (revision, result)
            }));
        }
    }

    fn queue(&mut self, ctx: &egui::Context, request: Request) {
        if self.job.is_some() {
            return;
        }
        let Some(comic) = self.comic.clone() else {
            return;
        };
        let revision = self.revision;
        let shown = self
            .shown
            .as_mut()
            .filter(|(key, _)| key.same_source(request));
        self.job = match shown {
            Some((_, Ok(comparison))) => {
                let bounds = request.comparison_bounds(comparison.original, comparison.sibling);
                comparison.next_scaler(request, bounds).map(|scaler| {
                    Job::start(ctx, move || {
                        let target = request.scaled_target(bounds, scaler);
                        let sample = PageLoad::read(&comic, request.page, target);
                        (
                            revision,
                            Ok(Output::Scaled(request, bounds, scaler, sample)),
                        )
                    })
                })
            }
            Some((_, Err(_))) => None,
            None => {
                self.shown = None;
                Some(Job::start(ctx, move || {
                    let target = RasterTarget::Fit([request.max_side; 2]);
                    let source = PageLoad::read(&comic, request.page, target).map(|sample| {
                        let sibling = request.sibling.and_then(|index| {
                            let [width, height] =
                                comic.read_page_fitted(index, [1; 2]).ok()?.original;
                            Some(Vec2::new(width as f32, height as f32))
                        });
                        (sample, sibling)
                    });
                    (revision, Ok(Output::Source(request, source)))
                }))
            }
        };
    }

    pub(super) fn controls(&mut self, ui: &mut egui::Ui) {
        let pages = self.comic.as_ref().map_or(0, |comic| comic.page_count());
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.page > 0, Button::new("Previous"))
                .clicked()
            {
                self.set_page(self.page.saturating_sub(1));
            }
            if ui
                .add_enabled(self.page + 1 < pages, Button::new("Next"))
                .clicked()
            {
                self.set_page(self.page + 1);
            }
            let (mut page, source_pages) = self.comic.as_ref().map_or((1, 0), |comic| {
                (comic.source_page(self.page) + 1, comic.source_page_count())
            });
            if page_jump(ui, &mut page, source_pages)
                && let Some(comic) = &self.comic
            {
                self.set_page(comic.index_for_source_page(page.saturating_sub(1)));
            }
        });
        let previous_fit = self.fit;
        fit_combo(ui, "benchmark-fit", &mut self.fit);
        if self.fit != previous_fit {
            self.reset_zoom();
        }
        if zoom_controls(ui, &mut self.zoom) {
            self.pan = Vec2::ZERO;
        }
        let fullscreen = ui.input(|input| input.viewport().fullscreen.unwrap_or(false));
        if ui
            .button(if fullscreen {
                "Exit fullscreen"
            } else {
                "Fullscreen"
            })
            .clicked()
        {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
        }
        if ui
            .add_enabled(pages > 0 && self.shown.is_some(), Button::new("Run again"))
            .clicked()
        {
            self.revision = self.revision.wrapping_add(1);
            self.shown = None;
            self.error = None;
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        viewport: ReaderViewport,
        two_pages: bool,
        show_details: bool,
        picker_enabled: bool,
    ) -> bool {
        if self.opening.is_none()
            && let Some(error) = &self.error
        {
            ui.colored_label(ui.visuals().error_fg_color, error.to_string());
        }
        if self.comic.is_none() {
            return ui
                .centered_and_justified(|ui| {
                    if self.pending.is_some() || self.job.is_some() {
                        ui.spinner();
                        false
                    } else {
                        ui.add_enabled(
                            picker_enabled,
                            Button::new(egui::RichText::new("Open comic…").heading()).frame(false),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    }
                })
                .inner;
        }
        self.columns(ui, viewport, two_pages, show_details);
        false
    }

    fn sample_request(&self, viewport: ReaderViewport, two_pages: bool) -> Request {
        let sibling = self.comic.as_ref().filter(|_| two_pages).and_then(|comic| {
            let count = comic.page_count();
            let mut position = Position {
                page: self.page,
                double: true,
            };
            position.set(self.page, count);
            position.page_range(count).find(|&index| index != self.page)
        });
        let spread =
            (sibling.is_some() && viewport.mode.uses_precise_viewport(self.fit)).then(|| {
                let mut viewport = viewport;
                if self.fit == Fit::Width {
                    viewport.size.y = 1.0;
                }
                Spread {
                    viewport,
                    fit: self.fit,
                    zoom: self.zoom,
                }
            });
        Request {
            page: self.page,
            bounds: viewport.bounds(self.fit, self.zoom),
            max_side: viewport.max_side,
            scalers: [self.settings.middle, self.settings.right],
            sibling,
            spread,
        }
    }

    fn columns(
        &mut self,
        ui: &mut egui::Ui,
        viewport: ReaderViewport,
        two_pages: bool,
        show_details: bool,
    ) {
        ui.columns_const::<3, _>(|columns| {
            if show_details {
                let request = self.sample_request(viewport, two_pages);
                let panels = self
                    .shown
                    .as_ref()
                    .filter(|(key, _)| key.same_source(request))
                    .and_then(|(_, comparison)| comparison.as_ref().ok())
                    .map(|comparison| comparison.panels(request))
                    .unwrap_or_default();

                comparison_heading(&mut columns[0], panels[0], |ui| {
                    ui.strong("Source resolution").on_hover_text(
                        "Source image up to the graphics size limit, fitted on screen.",
                    );
                });
                comparison_heading(&mut columns[1], panels[1], |ui| {
                    let selected = self.settings.middle.label();
                    scaler_combo(ui, "benchmark-middle", "", &mut self.settings.middle)
                        .on_hover_text(selected);
                });
                comparison_heading(&mut columns[2], panels[2], |ui| {
                    let selected = self.settings.right.label();
                    scaler_combo(ui, "benchmark-right", "", &mut self.settings.right)
                        .on_hover_text(selected);
                });
            }

            let ctx = columns[0].ctx().clone();
            let width = columns[0].available_width().max(1.0);
            let available_height = columns
                .iter()
                .map(egui::Ui::available_height)
                .fold(f32::INFINITY, f32::min);
            let size = Vec2::new(width, available_height.max(1.0));
            let request = self.sample_request(viewport, two_pages);
            self.queue(&ctx, request);
            let comparison = self
                .shown
                .as_ref()
                .filter(|(key, _)| key.same_source(request))
                .map(|(_, comparison)| comparison.as_ref());
            let panels = comparison
                .and_then(|result| result.ok())
                .map(|comparison| comparison.panels(request))
                .unwrap_or_default();
            let drawn = comparison
                .and_then(|comparison| comparison.ok())
                .map(|comparison| {
                    let view = reader_view_size(viewport.size);
                    let base =
                        self.fit
                            .scale(view, comparison.extent(request), viewport.pixel_ratio);
                    let mut maximum = viewport.source_scale(comparison.original);
                    if let Some(sibling) = comparison.sibling {
                        maximum = maximum.min(viewport.source_scale(sibling));
                    }
                    cap_zoom(&ctx, &mut self.zoom, maximum / base);
                    let mut scale = self.zoom * base;
                    for panel in panels
                        .iter()
                        .filter_map(|view| view.panel.and_then(|panel| panel.ok()))
                    {
                        scale = scale.min(texture_display_scale(
                            panel.texture.size_vec2(),
                            comparison.original,
                            viewport.pixel_ratio,
                        ));
                    }
                    comparison.original * scale
                });
            let slots = columns
                .each_mut()
                .map(|ui| ui.allocate_exact_size(size, egui::Sense::drag()));
            if let Some(drawn) = drawn {
                if let Some((_, response)) = slots.iter().find(|(_, response)| response.dragged()) {
                    self.pan += response.drag_delta();
                }
                let limit = (drawn - size).max(Vec2::ZERO) * 0.5;
                self.pan = self.pan.clamp(-limit, limit);
            }
            for ((ui, (rect, _)), panel) in columns.iter_mut().zip(slots).zip(panels) {
                let painter = ui.painter().with_clip_rect(rect);
                painter.rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
                match (panel.panel, drawn) {
                    (Some(Ok(panel)), Some(drawn)) => {
                        let origin = rect.center() + self.pan - drawn * 0.5;
                        let area = page_image_rect(
                            origin,
                            drawn,
                            panel.texture.size_vec2(),
                            viewport.pixel_ratio,
                        );
                        painter.image(
                            panel.texture.id(),
                            area,
                            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                    }
                    (Some(Err(error)), _) => {
                        if let Some(comic) = &self.comic {
                            let label = comic_error_label(
                                ui,
                                &comic.page_file_path(request.page),
                                Some(comic.source_page(request.page)),
                                error,
                            );
                            ui.put(rect, label);
                        }
                    }
                    (None, _) if self.job.is_some() || self.pending.is_some() => {
                        ui.put(rect, egui::Spinner::new());
                    }
                    _ if !comparison.is_some_and(|result| result.is_err()) => {
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "No page",
                            egui::TextStyle::Body.resolve(ui.style()),
                            ui.visuals().weak_text_color(),
                        );
                    }
                    _ => {}
                }
            }
        });
    }
}

fn comparison_heading(
    ui: &mut egui::Ui,
    view: PanelView<'_>,
    contents: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(Ok(panel)) = view.panel {
                let [width, height] = panel.texture.size();
                let ms = panel.elapsed.as_secs_f64() * 1000.0;
                ui.label(format!("{width} × {height} · {ms:.1} ms"))
                    .on_hover_text("Decode and resize time. Drag any page to pan all three.");
                if view.updating {
                    ui.add(egui::Spinner::new().size(10.0))
                        .on_hover_text("Updating comparison");
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let width = ui.available_width().clamp(1.0, 160.0);
                ui.set_max_width(width);
                ui.spacing_mut().combo_width = width;
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                contents(ui);
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::{CacheMode, HiddenBars, ReaderApp};
    use super::*;

    fn test_panel(ctx: &egui::Context, size: [usize; 2], ms: u64) -> Panel {
        Panel {
            texture: ctx.load_texture(
                "test comparison",
                egui::ColorImage::filled(size, egui::Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
            elapsed: Duration::from_millis(ms),
        }
    }

    #[test]
    fn shared_budget_preserves_the_foreground_cache_and_the_benchmark_comic() {
        use super::super::{Rendered, RenderedPage};

        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().expect("temporary comic");
        for name in ["1.png", "2.png", "3.png"] {
            std::fs::write(directory.path().join(name), []).expect("indexable page");
        }
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.show_comic(Comic::open(directory.path()).expect("open reader fixture"));
        app.benchmark.comic = app.comic.clone();
        app.benchmark.page = 1;
        app.benchmark.compare();
        let viewport = ReaderViewport::new(&ctx, Vec2::new(800.0, 600.0), CacheMode::Viewport);
        let request = app.benchmark.sample_request(viewport, false);
        app.benchmark.shown = Some((
            request,
            Ok(Comparison {
                source: test_panel(&ctx, [1, 1], 1),
                original: Vec2::splat(1.0),
                sibling: None,
                scaled: Default::default(),
            }),
        ));
        let reader_page = || {
            Rendered::Image(RenderedPage {
                texture: test_panel(&ctx, [1, 1], 1).texture,
                original: Vec2::splat(1.0),
                requested_scaler: Scaler::Triangle,
                downsampler: None,
                elapsed: Duration::ZERO,
            })
        };
        app.textures.insert(0, reader_page());
        app.textures.insert(2, reader_page());

        app.enforce_texture_budget(8);
        assert_eq!(app.benchmark.texture_bytes(), 4);
        assert_eq!(app.cached_page_bytes(), 4);
        assert!(app.textures.contains_key(&0));

        app.benchmark.deactivate();
        app.textures.insert(1, reader_page());
        app.enforce_texture_budget(8);
        assert_eq!(app.cached_page_bytes(), 8);
        assert_eq!(app.benchmark.texture_bytes(), 0);
        assert!(app.benchmark.comic.is_some());
        assert_eq!(app.benchmark.page, 1);
    }

    #[test]
    fn benchmark_panels_share_the_screen_pixel_grid_at_fractional_fit_sizes() {
        for pixel_ratio in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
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
            let mut benchmark = ScalerBenchmark::new(BenchmarkSettings::default());
            let mut textures = None;
            let mut render = || {
                let mut output = ctx.run_ui(input.clone(), |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let viewport =
                            ReaderViewport::new(ui.ctx(), ui.available_size(), CacheMode::Viewport);
                        if benchmark.shown.is_none() {
                            let request = benchmark.sample_request(viewport, false);
                            let source = test_panel(ui.ctx(), [643, 771], 1);
                            let original = source.texture.size_vec2();
                            let mut scaled = std::array::from_fn(|_| None);
                            let ids = request.scalers.map(|scaler| {
                                // The decoder rounds the fitted dimensions to whole pixels.
                                let panel = test_panel(ui.ctx(), [77, 92], 1);
                                let id = panel.texture.id();
                                scaled[scaler as usize] = Some(ScaledPanel {
                                    bounds: request.bounds,
                                    panel: Ok(panel),
                                });
                                id
                            });
                            textures = Some([source.texture.id(), ids[0], ids[1]]);
                            benchmark.shown = Some((
                                request,
                                Ok(Comparison {
                                    source,
                                    original,
                                    sibling: None,
                                    scaled,
                                }),
                            ));
                        }
                        benchmark.columns(ui, viewport, false, true);
                    });
                });
                output.textures_delta.clear();
                output
            };
            let _ = render();
            let output = render();
            assert_eq!(output.pixels_per_point, pixel_ratio);
            let meshes = ctx.tessellate(output.shapes, pixel_ratio);
            let [source, middle, right] = textures.expect("comparison textures").map(|id| {
                meshes
                    .iter()
                    .find_map(|item| match &item.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id => {
                            Some(mesh.calc_bounds())
                        }
                        _ => None,
                    })
                    .expect("painted comparison panel")
            });
            for rect in [source, middle, right] {
                let origin = rect.min.to_vec2() * pixel_ratio;
                assert!(
                    (origin - origin.round()).length() < 0.001,
                    "scale {pixel_ratio}, origin {origin:?}"
                );
                assert!((rect.size() - source.size()).length() < 0.001);
            }
        }
    }

    #[test]
    fn benchmark_defaults_and_explicit_choices_are_kept() {
        for (json, middle, right) in [
            (r#"{}"#, Scaler::Triangle, Scaler::Lanczos3),
            (
                r#"{"right":"mitchell"}"#,
                Scaler::Triangle,
                Scaler::Mitchell,
            ),
            (
                r#"{"middle":"lanczos3","right":"triangle"}"#,
                Scaler::Lanczos3,
                Scaler::Triangle,
            ),
            (
                r#"{"middle":"lanczos3","right":"lanczos3"}"#,
                Scaler::Lanczos3,
                Scaler::Lanczos3,
            ),
        ] {
            let settings: BenchmarkSettings =
                serde_json::from_str(json).expect("load benchmark settings");
            assert_eq!(
                settings,
                BenchmarkSettings {
                    middle,
                    right,
                    ..BenchmarkSettings::default()
                }
            );
        }
    }

    #[test]
    fn benchmark_visibility_defaults_to_shown_and_saves_disabled() {
        for (json, disabled) in [
            (r#"{}"#, false),
            (r#"{"disabled":true}"#, true),
            (r#"{"disabled":false}"#, false),
        ] {
            let settings: BenchmarkSettings =
                serde_json::from_str(json).expect("load benchmark visibility");
            assert_eq!(settings.disabled, disabled);
            let saved = serde_json::to_value(settings).expect("save benchmark visibility");
            assert_eq!(saved["disabled"], disabled);
        }
    }

    #[test]
    fn benchmark_primes_selected_scalers_and_reuses_cached_images_on_swap() {
        let ctx = egui::Context::default();
        let benchmark = ScalerBenchmark::new(BenchmarkSettings::default());
        let viewport = ReaderViewport::new(&ctx, Vec2::new(900.0, 750.0), CacheMode::Viewport);
        let mut request = benchmark.sample_request(viewport, false);
        let mut comparison = Comparison {
            source: test_panel(&ctx, [8, 8], 1),
            original: Vec2::new(2400.0, 2400.0),
            sibling: None,
            scaled: Default::default(),
        };
        let mut warmed = Vec::new();
        while let Some(scaler) = comparison.next_scaler(request, request.bounds) {
            let slot = &mut comparison.scaled[scaler as usize];
            assert!(slot.is_none(), "repeated work for {scaler:?}");
            *slot = Some(ScaledPanel {
                bounds: request.bounds,
                panel: Ok(test_panel(&ctx, [4, 4], 2)),
            });
            warmed.push(scaler);
        }
        assert_eq!(&warmed[..2], &request.scalers);
        assert_eq!(warmed.len(), Scaler::ALL.len());
        let ids = |request| {
            comparison.panels(request).map(|view| {
                assert!(!view.updating);
                view.panel
                    .expect("warm panel")
                    .expect("loaded texture")
                    .texture
                    .id()
            })
        };
        let [source, middle, right] = ids(request);
        request.scalers[0] = Scaler::Mitchell;
        let [new_source, new_middle, new_right] = ids(request);
        assert_eq!(new_source, source);
        assert_eq!(new_right, right);
        assert_ne!(new_middle, middle);
        assert!(comparison.next_scaler(request, request.bounds).is_none());

        request.bounds = [2400, 2400];
        assert!(comparison.next_scaler(request, request.bounds).is_none());
        assert!(comparison.panels(request).iter().all(|view| {
            view.panel
                .expect("source panel")
                .expect("loaded texture")
                .texture
                .id()
                == source
        }));
    }

    #[test]
    fn benchmark_places_the_source_and_scalers_in_order() {
        let ctx = egui::Context::default();
        let mut benchmark = ScalerBenchmark::new(BenchmarkSettings::default());
        let mut render = || {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(680.0, 420.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let viewport =
                            ReaderViewport::new(ui.ctx(), ui.available_size(), CacheMode::Viewport);
                        if benchmark.shown.is_none() {
                            let request = benchmark.sample_request(viewport, false);
                            let mut scaled = std::array::from_fn(|_| None);
                            for (scaler, size, ms) in [
                                (Scaler::Lanczos3, [1000, 900], 23),
                                (Scaler::Triangle, [1000, 800], 1045),
                            ] {
                                scaled[scaler as usize] = Some(ScaledPanel {
                                    bounds: request.bounds,
                                    panel: Ok(test_panel(ui.ctx(), size, ms)),
                                });
                            }
                            benchmark.shown = Some((
                                request,
                                Ok(Comparison {
                                    source: test_panel(ui.ctx(), [1800, 1600], 1),
                                    original: Vec2::new(1800.0, 1600.0),
                                    sibling: None,
                                    scaled,
                                }),
                            ));
                        }
                        benchmark.columns(ui, viewport, false, true);
                    });
                },
            );
            output.textures_delta.clear();
            output
        };
        let _ = render();
        let output = render();
        let text_bounds = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|clipped| {
                    let egui::Shape::Text(text) = &clipped.shape else {
                        return None;
                    };
                    (text.galley.job.text == label).then(|| {
                        if label.ends_with(" ms") {
                            assert!(!text.galley.elided, "clipped readout: {label}");
                        }
                        text.visual_bounding_rect()
                    })
                })
                .expect("benchmark column is visible")
        };
        let headings = ["Source resolution", "Triangle", "Lanczos3"].map(text_bounds);
        let metrics = [
            "1800 × 1600 · 1.0 ms",
            "1000 × 800 · 1045.0 ms",
            "1000 × 900 · 23.0 ms",
        ]
        .map(text_bounds);
        assert!(metrics[0].right() < headings[1].left());
        assert!(metrics[1].right() < headings[2].left());
        assert!(metrics[2].right() <= 680.0 - 8.0);
        for (heading, readout) in headings.into_iter().zip(metrics) {
            assert!(heading.right() < readout.left());
            assert!((heading.center().y - readout.center().y).abs() < 2.0);
        }
        assert_eq!(benchmark.zoom, DEFAULT_ZOOM);
    }

    #[test]
    fn benchmark_matches_the_reader_at_100_percent_and_keeps_its_session() {
        let profile = tempfile::tempdir().expect("isolated profile");
        let reader = profile.path().join("Reader comic");
        let comparison = profile.path().join("Comparison comic");
        for path in [&reader, &comparison] {
            std::fs::create_dir(path).expect("image folder");
            std::fs::write(path.join("page.png"), []).expect("indexable page");
        }
        std::fs::write(comparison.join("page2.png"), []).expect("second comparison page");
        let ctx = egui::Context::default();
        let mut app =
            ReaderApp::with_storage(&ctx, None, None, Some(profile.path().join("settings.json")));
        app.show_comic(Comic::open(&reader).expect("reader comic"));
        app.library_view = false;
        let original = Vec2::new(900.0, 1200.0);
        let reader_texture = ctx.load_texture(
            "test reader page",
            egui::ColorImage::filled([900, 1200], egui::Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        let reader_id = reader_texture.id();
        app.textures.insert(
            0,
            super::super::Rendered::Image(super::super::RenderedPage {
                texture: reader_texture,
                original,
                requested_scaler: Scaler::Triangle,
                downsampler: None,
                elapsed: Duration::ZERO,
            }),
        );
        let (_reader_pending, rx) = std::sync::mpsc::channel();
        app.pages = Some(super::super::PageJob {
            allow_large: true,
            cancel: Default::default(),
            generation: app.generation,
            index: 0,
            mode: app.cache_mode(),
            target: RasterTarget::Fit([8192; 2]),
            job: Job(rx),
        });
        app.benchmark.compare();
        app.benchmark.comic = Some(Arc::new(
            Comic::open(&comparison).expect("comparison comic"),
        ));
        app.benchmark.set_page(1);
        let (_benchmark_pending, rx) = std::sync::mpsc::channel();
        app.benchmark.job = Some(Job(rx));
        let reader_viewport = std::cell::Cell::new(None);

        let render = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 760.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.poll(ui.ctx());
                    app.shortcuts(ui.ctx());
                    let header = app.header(ui);
                    reader_viewport.set(header.benchmark_viewport);
                    app.show_content(ui, header.benchmark_viewport);
                },
            );
            output.textures_delta.clear();
            output
        };
        let label_pos = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|entry| {
                let egui::Shape::Text(text) = &entry.shape else {
                    return None;
                };
                (text.galley.job.text == label).then(|| text.visual_bounding_rect().center())
            })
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
        let _ = render(&mut app, Vec::new());
        assert!(ctx.memory(|memory| memory.top_modal_layer().is_none()));
        let viewport = reader_viewport.get().expect("visible Reader viewport");
        let request = app.benchmark.sample_request(viewport, false);
        app.benchmark.pan.x = 24.0;
        let mut scaled = std::array::from_fn(|_| None);
        for scaler in request.scalers {
            scaled[scaler as usize] = Some(ScaledPanel {
                bounds: request.bounds,
                panel: Ok(test_panel(&ctx, [600, 800], 1)),
            });
        }
        app.benchmark.shown = Some((
            request,
            Ok(Comparison {
                source: test_panel(&ctx, [900, 1200], 1),
                original,
                sibling: None,
                scaled,
            }),
        ));
        let visible = render(&mut app, Vec::new());
        for label in [
            "Previous",
            "Next",
            "Fit page",
            "100%",
            "Fullscreen",
            "Comparison comic",
        ] {
            assert!(label_pos(&visible, label).is_some(), "missing {label}");
        }
        assert!(label_pos(&visible, "Back").is_none());
        assert!(label_pos(&visible, "Browse comics").is_none());
        assert!(label_pos(&visible, "Downsampler: Lanczos3").is_none());
        app.fit = Fit::Page;
        assert_eq!(
            request.scaled_target(request.bounds, app.scaler),
            app.page_plan(&ctx, viewport.size, 1).target(0)
        );
        let (_, comparison) = app.benchmark.shown.as_ref().expect("rendered comparison");
        let ids = comparison
            .as_ref()
            .expect("rendered panels")
            .panels(request)
            .map(|view| {
                view.panel
                    .expect("visible panel")
                    .expect("valid panel")
                    .texture
                    .id()
            });
        let drawn_sizes = |output: egui::FullOutput, ids: &[egui::TextureId]| {
            let meshes = ctx.tessellate(output.shapes, output.pixels_per_point);
            ids.iter()
                .map(|&id| {
                    meshes
                        .iter()
                        .find_map(|item| {
                            let egui::epaint::Primitive::Mesh(mesh) = &item.primitive else {
                                return None;
                            };
                            (mesh.texture_id == id).then(|| mesh.calc_bounds().size())
                        })
                        .expect("page painted with the expected texture")
                })
                .collect::<Vec<_>>()
        };
        let hide = label_pos(&visible, "Hide all").expect("main navigation hide control");
        let visible_sizes = drawn_sizes(visible, &ids);
        app.benchmark.deactivate();
        let _ = render(&mut app, Vec::new());
        let reader_size = drawn_sizes(render(&mut app, Vec::new()), &[reader_id])[0];
        assert!(reader_size.x > 1100.0 / 3.0);
        for size in &visible_sizes {
            assert!((*size - reader_size).length() < 0.01);
        }
        app.benchmark.compare();
        let _ = render(&mut app, Vec::new());
        let (_pending, rx) = std::sync::mpsc::channel();
        app.benchmark.job = Some(Job(rx));
        let _ = render(&mut app, click(hide));
        let hidden = render(&mut app, Vec::new());
        assert_eq!(app.hidden_bars, HiddenBars::ALL);
        assert!(label_pos(&hidden, "Previous").is_none());
        assert!(label_pos(&hidden, "Source resolution").is_none());
        let hidden_sizes = drawn_sizes(hidden, &ids);
        let hidden_viewport = reader_viewport.get().expect("hidden-bars Reader viewport");
        let hidden_request = app.benchmark.sample_request(hidden_viewport, false);
        assert_eq!(hidden_request.bounds[0], request.bounds[0]);
        assert!(hidden_request.bounds[1] > request.bounds[1]);
        assert_eq!(
            hidden_request.scaled_target(hidden_request.bounds, app.scaler),
            app.page_plan(&ctx, hidden_viewport.size, 1).target(0),
        );
        app.benchmark.fit = Fit::Width;
        assert!(
            app.benchmark.sample_request(viewport, false)
                == app.benchmark.sample_request(hidden_viewport, false)
        );
        app.benchmark.fit = Fit::Page;
        assert_eq!(app.benchmark.pan.x, 24.0);
        app.benchmark.deactivate();
        let _ = render(&mut app, Vec::new());
        let hidden_reader = drawn_sizes(render(&mut app, Vec::new()), &[reader_id])[0];
        assert!(hidden_reader.y > reader_size.y);
        for size in hidden_sizes {
            assert!((size - hidden_reader).length() < 0.01);
        }
        app.benchmark.compare();

        let shown = render(
            &mut app,
            vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for (before, after) in visible_sizes.iter().zip(drawn_sizes(shown, &ids)) {
            assert!((*before - after).length() < 0.01);
        }
        for tab in ["Reader", "Library"] {
            let controls = render(&mut app, Vec::new());
            let nav = label_pos(&controls, tab).expect("navigation tab");
            let _ = render(&mut app, click(nav));
            assert!(!app.benchmark.is_open());
            assert_eq!(app.library_active(), tab == "Library");
            assert_eq!(app.file_label().as_deref(), Some("Reader comic"));
            let controls = render(&mut app, Vec::new());
            let benchmark =
                label_pos(&controls, "Benchmark Library").expect("Benchmark Library tab");
            let _ = render(&mut app, click(benchmark));
            assert!(app.benchmark.is_browsing());
            let browser = render(&mut app, Vec::new());
            let resume = label_pos(&browser, "Benchmark Reader").expect("Benchmark Reader tab");
            let _ = render(&mut app, click(resume));
            assert!(app.benchmark.is_comparing());
            assert!(
                !app.picking_path(),
                "resuming Benchmark opened a file picker"
            );
            assert_eq!(app.file_label().as_deref(), Some("Comparison comic"));
            assert_eq!(app.benchmark.page, 1);
            assert_eq!(app.benchmark.zoom, DEFAULT_ZOOM);
            assert_eq!(app.benchmark.pan.x, 24.0);
            let resumed = render(&mut app, Vec::new());
            for (before, after) in visible_sizes.iter().zip(drawn_sizes(resumed, &ids)) {
                assert!((*before - after).length() < 0.01);
            }
        }

        app.benchmark.zoom = 1.6;
        let loading = render(&mut app, Vec::new());
        for size in drawn_sizes(loading, &ids) {
            assert!((size - Vec2::new(600.0, 800.0)).length() < 0.01);
        }
        app.benchmark.zoom = 8.0;
        let native = render(&mut app, Vec::new());
        assert!((drawn_sizes(native, &ids[..1])[0] - original).length() < 0.01);
        assert!(app.benchmark.zoom < 8.0);

        app.library_view = false;
        app.benchmark.deactivate();
        app.zoom = 8.0;
        let native_reader = render(&mut app, Vec::new());
        assert!((drawn_sizes(native_reader, &[reader_id])[0] - original).length() < 0.01);
        assert!(app.zoom < 8.0);
    }

    #[test]
    fn a_pending_comparison_opens_even_while_another_view_is_active() {
        let folder = tempfile::tempdir().expect("benchmark fixture");
        std::fs::write(folder.path().join("page.png"), []).expect("indexable page");
        let ctx = egui::Context::default();
        let mut benchmark = ScalerBenchmark::new(BenchmarkSettings::default());
        benchmark.browse();
        benchmark.load(
            &ctx,
            OpenSource::Selected(folder.path().to_path_buf()),
            false,
        );
        assert!(benchmark.is_comparing());
        benchmark.deactivate();

        let deadline = Instant::now() + Duration::from_secs(3);
        while benchmark.path().is_none() {
            benchmark.poll(&ctx);
            assert!(Instant::now() < deadline, "pending comic never opened");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!benchmark.is_open());
        benchmark.compare();
        assert!(benchmark.is_comparing());
        assert_eq!(benchmark.path(), Some(folder.path()));
    }

    #[test]
    fn benchmark_opens_library_entries_without_folder_management() {
        use super::super::{
            BENCHMARK_LIBRARY_LABEL, BENCHMARK_READER_LABEL, HIDE_BENCHMARK_LABEL, LibraryView,
        };

        let fixture = tempfile::tempdir().expect("test library");
        let root = fixture.path().join("Library folder");
        let book = root.join("Benchmark book");
        std::fs::create_dir_all(&book).expect("image folder");
        std::fs::write(book.join("one.png"), []).expect("indexable page");
        let reader = fixture.path().join("Reader book");
        std::fs::create_dir(&reader).expect("reader image folder");
        std::fs::write(reader.join("one.png"), []).expect("indexable reader page");
        let ctx = egui::Context::default();
        let settings_path = fixture.path().join("settings.json");
        let reopen = || ReaderApp::with_storage(&ctx, None, None, Some(settings_path.clone()));
        let mut app = reopen();
        app.edit_settings(|settings| {
            settings.benchmark.middle = Scaler::Mitchell;
            Ok(())
        })
        .expect("store a comparison downsampler");
        app.show_comic(Comic::open(&reader).expect("reader book"));
        app.roots.push(root);
        let scan = lanreading::library::scan(&app.roots).expect("index the library");
        app.entries = scan.entries;
        app.folders = scan.folders;
        assert_eq!(app.entries.len(), 1);
        app.thumbnail_view_enabled = true;
        // Keep the test focused on browse and open. The row click works with a pending cover.
        let (_cover_pending, rx) = std::sync::mpsc::channel();
        app.cover_job = Some(crate::desktop::CoverJob::new(rx));

        let draw = |app: &mut ReaderApp, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 760.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let header = app.header(ui);
                    app.show_content(ui, header.benchmark_viewport);
                    app.settings_dialog(ui.ctx());
                },
            );
            output.textures_delta.clear();
            output
        };
        let position = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| {
                if let egui::Shape::Text(text) = &shape.shape
                    && text.galley.job.text == label
                {
                    return Some(text.visual_bounding_rect().center());
                }
                None
            })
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

        let _ = draw(&mut app, Vec::new());
        let home = draw(&mut app, Vec::new());
        assert!(position(&home, BENCHMARK_LIBRARY_LABEL).is_some());
        assert!(position(&home, BENCHMARK_READER_LABEL).is_some());

        for view in [LibraryView::List, LibraryView::Thumbnails] {
            app.library_layout = view;
            app.benchmark.deactivate();
            let _ = draw(&mut app, Vec::new());
            if app.benchmark.path().is_none() {
                let normal = draw(&mut app, Vec::new());
                let reader =
                    position(&normal, BENCHMARK_READER_LABEL).expect("Benchmark Reader tab");
                let _ = draw(&mut app, click(reader));
                assert!(app.benchmark.is_comparing() && !app.picking_path());
                let empty = draw(&mut app, Vec::new());
                assert!(position(&empty, "Open comic…").is_some());
                assert!(position(&empty, "Browse comics").is_none());
            }
            let normal = draw(&mut app, Vec::new());
            let benchmark =
                position(&normal, BENCHMARK_LIBRARY_LABEL).expect("Benchmark Library tab");
            let _ = draw(&mut app, click(benchmark));
            assert!(app.benchmark.is_browsing() && !app.picking_path());
            let browser = draw(&mut app, Vec::new());
            for label in ["Search", "Browse", "List", "Thumbnails"] {
                assert!(position(&browser, label).is_some(), "missing {label}");
            }
            for label in [
                "Add library folder…",
                "Refresh",
                "Folders",
                "Save library folders to disk",
                "Startup folder",
            ] {
                assert!(
                    position(&browser, label).is_none(),
                    "management control {label}"
                );
            }
            let entry = position(&browser, "Benchmark book").expect("library entry");
            let _ = draw(&mut app, click(entry));
            assert!(app.benchmark.is_comparing());
            assert!(app.opening.is_none() && !app.picking_path());
            let deadline = Instant::now() + Duration::from_secs(3);
            while app.benchmark.path().is_none() {
                app.benchmark.poll(&ctx);
                assert!(Instant::now() < deadline, "comparison never opened");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(app.benchmark.path(), Some(book.as_path()));
            assert_eq!(
                app.comic.as_ref().map(|comic| comic.path.as_path()),
                Some(reader.as_path())
            );
        }

        let comparison = draw(&mut app, Vec::new());
        let _ = draw(
            &mut app,
            click(position(&comparison, "Settings").expect("Settings")),
        );
        let settings = draw(&mut app, Vec::new());
        let hide_tabs = position(&settings, HIDE_BENCHMARK_LABEL).expect("benchmark setting");
        let _ = draw(&mut app, click(hide_tabs));
        assert!(app.library_active());
        assert!(app.benchmark.path().is_none());
        let saved = reopen().benchmark.settings;
        assert!(saved.disabled);
        assert_eq!(saved.middle, Scaler::Mitchell);
        let settings = draw(&mut app, Vec::new());
        let _ = draw(&mut app, click(position(&settings, "Done").expect("Done")));
        let home = draw(&mut app, Vec::new());
        assert!(position(&home, BENCHMARK_LIBRARY_LABEL).is_none());
        assert!(position(&home, BENCHMARK_READER_LABEL).is_none());
        let _ = draw(
            &mut app,
            click(position(&home, "Settings").expect("Settings")),
        );
        let settings = draw(&mut app, Vec::new());
        let show_tabs = position(&settings, HIDE_BENCHMARK_LABEL).expect("benchmark setting");
        let _ = draw(&mut app, click(show_tabs));
        assert!(!reopen().benchmark.settings.disabled);
    }

    #[test]
    fn benchmark_targets_the_same_window_area_as_reader_with_wrapped_or_hidden_bars() {
        let folder = tempfile::tempdir().expect("comparison fixture");
        std::fs::write(folder.path().join("page.png"), []).expect("indexable image");
        let ctx = egui::Context::default();
        let mut app = ReaderApp::with_storage(&ctx, None, None, None);
        app.show_comic(Comic::open(folder.path()).expect("open reader fixture"));
        app.library_view = false;
        app.benchmark.compare();
        app.benchmark.comic = app.comic.clone();

        let viewport = |app: &mut ReaderApp, width, fullscreen| {
            let mut view = None;
            for _ in 0..2 {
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
                    .fullscreen = Some(fullscreen);
                let mut output = ctx.run_ui(input, |ui| {
                    let header = app.header(ui);
                    assert_eq!(header.title_height == 0.0, fullscreen);
                    view = header.benchmark_viewport.or_else(|| {
                        Some(ReaderViewport::new(
                            ui.ctx(),
                            ui.available_size(),
                            app.cache_mode(),
                        ))
                    });
                });
                output.textures_delta.clear();
            }
            view.expect("layout has a Reader viewport")
        };
        for (width, fullscreen) in [(680.0, false), (760.0, false), (1100.0, true)] {
            for bars in [
                HiddenBars::default(),
                HiddenBars {
                    navigation: true,
                    ..HiddenBars::default()
                },
                HiddenBars {
                    reader: true,
                    ..HiddenBars::default()
                },
                HiddenBars {
                    filename: true,
                    ..HiddenBars::default()
                },
                HiddenBars::ALL,
            ] {
                app.hidden_bars = bars;
                app.benchmark.deactivate();
                let reader = viewport(&mut app, width, fullscreen);
                app.benchmark.compare();
                let comparison = viewport(&mut app, width, fullscreen);
                assert_eq!(
                    reader.size, comparison.size,
                    "{width} points, fullscreen {fullscreen}, {bars:?}"
                );
            }
        }
    }
}

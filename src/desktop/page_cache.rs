use super::*;

impl ReaderApp {
    pub(super) fn visible_pages(&self) -> Vec<usize> {
        self.comic
            .as_ref()
            .map_or_else(Vec::new, |comic| self.position.pages(comic.page_count()))
    }

    pub(super) fn cached_page_bytes(&self) -> usize {
        self.textures.values().map(Rendered::byte_size).sum()
    }

    pub(super) fn enforce_texture_budget(&mut self, budget: usize) {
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

    pub(super) fn filename_details(&self) -> Option<(String, &'static str)> {
        if self.benchmark.is_open() {
            return None;
        }
        Some((
            self.textures.get(&self.position.page)?.details()?,
            "Texture resolution and decode and resize time for the current page. In a spread, details are for the first page in reading order.",
        ))
    }

    pub(super) fn page_plan(&self, ctx: &egui::Context, viewport: Vec2, count: usize) -> PagePlan {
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

    pub(super) fn precise_viewport(&self) -> bool {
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

    pub(super) fn poll_page(&mut self, ctx: &egui::Context, budget: usize) {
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
        if matches!(result, Err(Error::PreloadCancelled)) {
            return;
        }
        // A probe or interrupted large decode identifies a large page without
        // installing a placeholder or pausing the queue.
        if matches!(result, Err(Error::LargeImage)) {
            self.deferred_pages.insert(index);
            return;
        }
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

    pub(super) fn cancel_page_job(&self) {
        if let Some(job) = &self.pages {
            job.cancel.cancel();
        }
    }

    fn pages_per_turn(&self) -> usize {
        if self.position.double { 2 } else { 1 }
    }

    // Give ordinary pages within two turns a head start. Limit large
    // speculation to the adjacent page or spread, even with Full comic.
    fn next_request(
        &self,
        visible: &Range<usize>,
        cached: Range<usize>,
        exact: bool,
    ) -> Option<usize> {
        let turn = self.pages_per_turn();
        let mut adjacent_large = None;
        for index in preload_order(visible, cached) {
            let distance = preload_priority(visible, index).0;
            if distance > 2 * turn && adjacent_large.is_some() {
                break;
            }
            if self
                .textures
                .get(&index)
                .is_some_and(|page| page.fits(self.plan.target(index), exact && distance == 0))
            {
                continue;
            }
            if distance == 0 || !self.deferred_pages.contains(&index) {
                return Some(index);
            }
            if distance <= turn {
                // Under cache pressure, use the same nearest-first order as
                // eviction. A blocked farther page must not stall this one.
                if self.preload_blocked.is_some() {
                    return Some(index);
                }
                adjacent_large.get_or_insert(index);
            }
        }
        adjacent_large
    }

    pub(super) fn queue_pages(&mut self, ctx: &egui::Context, viewport: Vec2) {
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
        let exact = self.precise_viewport() && (visible.len() == 1 || plan.spread.is_some());
        if let Some(job) = &self.pages {
            // A regular preload can run anywhere in the selected range.
            // Only large preloads are limited to the adjacent page or spread.
            if job.mode != self.cache_mode()
                || !cached.contains(&job.index)
                || (job.allow_large
                    && preload_priority(&visible, job.index).0 > self.pages_per_turn())
                || (!visible.contains(&job.index)
                    && visible.clone().any(|index| {
                        !self
                            .textures
                            .get(&index)
                            .is_some_and(|page| page.fits(plan.target(index), exact))
                    }))
            {
                job.cancel.cancel();
            }
            return;
        }
        if self.page_failure.is_some() {
            return;
        }
        let retry = self.retry_page;
        let Some(index) = retry.or_else(|| self.next_request(&visible, cached, exact)) else {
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
                .farther_pages(visible.clone(), index)
                .map(|(_, size)| size)
                .sum();
            if bytes > available + reclaimable {
                return;
            }
        }
        let target = plan.target(index);
        let retry = self.retry_page.take().is_some();
        let foreground = visible.contains(&index) || retry;
        if foreground {
            self.stop_cover_batch();
        }
        let allow_large = foreground || self.deferred_pages.contains(&index);
        let cancel = Arc::new(PageCancel::default());
        self.pages = Some(PageJob {
            allow_large,
            cancel: cancel.clone(),
            generation: self.generation,
            index,
            mode: self.cache_mode(),
            target,
            job: Job::start(ctx, move || {
                PageLoad::timed(|| {
                    if retry {
                        comic.retry_page_raster(index, target)
                    } else if allow_large {
                        comic.read_interruptible_page(index, target, &cancel)
                    } else {
                        comic.interruptible_preload(index, target, &cancel)
                    }
                })
            }),
        });
    }
}

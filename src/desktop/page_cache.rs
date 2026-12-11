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
                .farther_pages(visible.clone(), index)
                .map(|(_, size)| size)
                .sum();
            if bytes > available + reclaimable {
                return;
            }
        }
        let target = plan.target(index);
        let retry = self.retry_page.take().is_some();
        if visible.contains(&index) {
            self.stop_cover_batch();
        }
        self.pages = Some(PageJob {
            generation: self.generation,
            index,
            mode: self.cache_mode(),
            target,
            job: Job::start(ctx, move || PageLoad::decode(&comic, index, target, retry)),
        });
    }
}

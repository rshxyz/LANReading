use super::*;

impl ReaderApp {
    pub(super) fn report_open_failure(&mut self, error: Error) {
        if let Some(path) = self.opening.take() {
            self.failed_open = Some((path, error));
        } else {
            self.report(error);
        }
    }

    pub(super) fn open(&mut self, ctx: &egui::Context, source: OpenSource) {
        self.random_history.clear();
        self.load_comic(ctx, source, None);
    }

    fn load_comic(&mut self, ctx: &egui::Context, source: OpenSource, page: Option<usize>) {
        if self.open_source.as_ref().map(OpenSource::path) != Some(source.path()) {
            self.scaler = self.default_scaler;
        }
        self.stop_cover_batch();
        self.cancel_page_job();
        self.generation = self.generation.wrapping_add(1);
        self.comic = None;
        self.open_source = Some(source.clone());
        self.reopen_page = page;
        self.page_failure = None;
        self.retry_page = None;
        self.textures.clear();
        self.deferred_pages.clear();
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

    pub(super) fn reopen(&mut self, ctx: &egui::Context) {
        if let Some(source) = self.open_source.clone() {
            let page = self.reopen_page.or_else(|| {
                self.comic
                    .as_ref()
                    .filter(|_| !self.restart_on_open)
                    .map(|comic| comic.source_page(self.position.page))
            });
            self.load_comic(ctx, source, page);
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

    pub(super) fn open_adjacent_comic(&mut self, ctx: &egui::Context, next: bool) {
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

    pub(super) fn open_random_comic(&mut self, ctx: &egui::Context) {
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
        let next = OpenSource::Library(candidates[index].clone());
        if let Some(comic) = &self.comic {
            if self.random_history.len() == RANDOM_HISTORY_LIMIT {
                self.random_history.pop_front();
            }
            self.random_history.push_back(RandomVisit {
                path: comic.path.clone(),
                page: if self.restart_on_open {
                    0
                } else {
                    comic.source_page(self.position.page)
                },
                from_library: matches!(self.open_source, Some(OpenSource::Library(_))),
            });
        }
        self.load_comic(ctx, next, None);
    }

    fn back_from_random(&mut self, ctx: &egui::Context) {
        if self.opening.is_some() {
            return;
        }
        while let Some(visit) = self.random_history.pop_back() {
            // Keep library opens relative to a current library root, even after a refresh.
            let source = if visit.from_library {
                let Some(entry) = self.entries.iter().find(|entry| entry.path == visit.path) else {
                    continue;
                };
                OpenSource::Library(entry.clone())
            } else {
                OpenSource::Selected(visit.path)
            };
            self.load_comic(ctx, source, Some(visit.page));
            break;
        }
    }

    pub(super) fn set_page(&mut self, page: usize) {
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

    pub(super) fn step(&mut self, next: bool) {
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

    pub(super) fn set_library_view(&mut self, ctx: &egui::Context, show: bool) {
        self.conversion.active = false;
        if show {
            self.cancel_page_job();
        } else {
            self.cancel_large_cover();
        }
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

    pub(super) fn library_active(&self) -> bool {
        self.library_view && !self.benchmark.is_open() && !self.conversion.active
    }

    pub(super) fn library_browser_active(&self) -> bool {
        self.library_active() || self.benchmark.is_browsing() || self.conversion.active
    }

    pub(super) fn browse_benchmark(&mut self, ctx: &egui::Context) {
        if ctx.input(|input| input.viewport().fullscreen == Some(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.scroll_page_turn.pending = None;
        self.cancel_page_job();
        self.conversion.active = false;
        self.benchmark.browse();
        ctx.request_repaint();
    }

    pub(super) fn pick_comic(&mut self, ctx: &egui::Context) {
        let purpose = if self.benchmark.is_open() {
            Pick::Benchmark
        } else {
            Pick::Archive
        };
        self.pick(ctx, purpose);
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        self.conversion.poll();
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

    pub(super) fn show_comic(&mut self, mut comic: Comic) {
        self.restart_on_open = false;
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

    pub(super) fn set_skip_unsupported_media(&mut self, skip: bool) -> Result<()> {
        self.edit_settings(|settings| {
            settings.reader.skip_unsupported_media = skip;
            Ok(())
        })?;
        let previous = std::mem::replace(&mut self.skip_unsupported_media, skip);
        if previous != skip
            && let Some(comic) = &self.comic
        {
            let changed = comic.changes_page_list(skip);
            if !self.library_view && !self.benchmark.is_open() && (changed || self.restart_on_open)
            {
                self.restart_on_open = changed;
                self.record_progress();
            } else if !changed {
                self.restart_on_open = false;
            }
        }
        Ok(())
    }

    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.picking_path() || self.settings_open || self.folders_dialog_open || self.about {
            return;
        }
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::O)) {
            if self.conversion.active {
                if !self.conversion.running() {
                    self.pick(ctx, Pick::Conversion);
                }
            } else {
                self.pick_comic(ctx);
            }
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
            if self.benchmark.shortcuts(ctx, escape) {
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
        let random_key = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Key {
                    key: key @ (Key::R | Key::E),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                    ..
                } => Some(*key),
                _ => None,
            })
        });
        if let Some(key) = random_key {
            if key == Key::R {
                self.open_random_comic(ctx);
            } else {
                self.back_from_random(ctx);
            }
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
}

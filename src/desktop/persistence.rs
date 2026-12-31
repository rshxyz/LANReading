use super::*;

impl ReaderApp {
    // Another window may have enabled or replaced the file since this window
    // opened. Check the generation before marking anything for cleanup.
    fn saving_change(
        &self,
        kind: SavedData,
        enable: bool,
    ) -> Result<(state::SettingsLock, Settings)> {
        let locked = self.lock_settings()?;
        let settings: Settings = locked.load()?.unwrap_or_default();
        let path = self.data_path(kind.filename())?;
        let (saved, here) = match kind {
            SavedData::Library if settings.privacy.library_is_saved() => (
                state::load_optional::<LibraryIndex>(&path)?.map(|i| i.revision),
                self.remember.then_some(self.index.revision),
            ),
            SavedData::Progress if settings.privacy.progress_is_saved() => (
                state::load_optional::<ReadingProgress>(&path)?.map(|p| p.revision),
                self.progress.as_ref().map(|p| p.revision),
            ),
            _ => (None, None),
        };
        let conflict = if enable {
            saved.is_some()
        } else {
            saved.is_none() || saved != here
        };
        if conflict {
            return Err(Error::PreferencesChanged);
        }
        Ok((locked, settings))
    }

    fn warn_unsavable_path(&mut self) {
        if !self.warned_unsavable_path {
            self.warned_unsavable_path = true;
            self.report(Error::PathEncoding);
        }
    }

    fn saved_roots(&mut self) -> Vec<PathBuf> {
        let roots: Vec<_> = self
            .roots
            .iter()
            .filter(|root| root.to_str().is_some())
            .cloned()
            .collect();
        if roots.len() != self.roots.len() {
            self.warn_unsavable_path();
        }
        roots
    }

    pub(super) fn update_index(&mut self) -> Result<()> {
        if !self.index_ok {
            return Err(Error::State);
        }
        library::check_root_count(&self.roots)?;
        let roots = self.saved_roots();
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
                index.roots.clone_from(&roots);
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
                .filter(|path| roots.iter().any(|root| path.starts_with(root)));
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

    pub(super) fn toggle_remember(&mut self, value: bool) {
        let result = (|| {
            let kind = SavedData::Library;
            let path = self.data_path(kind.filename())?;
            let index = if value {
                library::check_root_count(&self.roots)?;
                Some(LibraryIndex {
                    roots: self.saved_roots(),
                    revision: state::revision()?,
                })
            } else {
                None
            };
            let (locked, mut settings) = self.saving_change(kind, value)?;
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

    pub(super) fn set_startup_folder(&mut self, folder: Option<PathBuf>) -> Result<()> {
        if folder.as_ref().is_some_and(|p| p.to_str().is_none()) {
            return Err(Error::PathEncoding);
        }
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

    pub(super) fn progress_page(&self, comic: &Comic) -> usize {
        if self.restart_on_open {
            // The next open restarts the comic. Page turns in the old layout
            // must preserve that starting position.
            0
        } else {
            comic.saved_page(self.position.page)
        }
    }

    pub(super) fn record_progress(&mut self) {
        if let Some(comic) = &self.comic {
            let page = self.progress_page(comic);
            self.session_positions.insert(comic.path.clone(), page);
            if self.progress.is_some() {
                if comic.path.to_str().is_none() {
                    self.warn_unsavable_path();
                    return;
                }
                self.pending_progress.insert(comic.path.clone(), page);
                self.progress_due = Some(Instant::now() + Duration::from_millis(350));
            }
        }
    }

    pub(super) fn last_page(&self, comic: &Path) -> Option<usize> {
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

    pub(super) fn saved_page_shortcut(&self) -> Option<(usize, usize)> {
        let comic = self.comic.as_ref()?;
        if self.restart_on_open || self.pending_progress.contains_key(&comic.path) {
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

    pub(super) fn toggle_progress(&mut self, enable: bool) -> Result<()> {
        let kind = SavedData::Progress;
        let path = self.data_path(kind.filename())?;
        let progress = if enable {
            let mut progress = ReadingProgress {
                revision: state::revision()?,
                ..ReadingProgress::default()
            };
            if let Some(comic) = &self.comic {
                if comic.path.to_str().is_some() {
                    progress
                        .pages
                        .insert(comic.path.clone(), self.progress_page(comic));
                } else {
                    self.warn_unsavable_path();
                }
            }
            Some(progress)
        } else {
            None
        };
        let (locked, mut settings) = self.saving_change(kind, enable)?;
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

    pub(super) fn clear_saved(&mut self, ctx: &egui::Context) -> Result<()> {
        let locked = self.lock_settings()?;
        // An explicit reset must work even when the old settings cannot be parsed.
        // Commit the opt-out and retry markers before removing either data file.
        let mut settings = Settings::default();
        settings.privacy.pending_cleanup =
            BTreeSet::from([SavedData::Library, SavedData::Progress]);
        locked.save(&settings)?;
        let cleanup = retry_saved_cleanup(&locked, &mut settings, self.directory.as_deref());
        drop(locked);

        self.remember = false;
        self.index_ok = true;
        self.index = LibraryIndex::default();
        self.progress = None;
        self.session_positions.clear();
        self.random_history.clear();
        self.reopen_page = None;
        self.pending_progress.clear();
        self.progress_due = None;
        self.progress_ok = true;
        self.show_full_path = settings.privacy.show_full_path;
        self.thumbnail_view_enabled = settings.privacy.thumbnail_view_enabled;
        self.invalidate_covers();

        self.folder = None;
        self.startup_folder = settings.library.startup_folder;
        self.library_layout = settings.library.view;
        self.library_columns = settings.library.columns;
        self.sort = settings.library.sort;
        library::sort(&mut self.entries, self.sort);
        self.benchmark.settings = settings.benchmark;
        self.conversion.settings = settings.conversion;
        self.reset_reader(ctx, settings.reader);

        cleanup
    }

    fn reset_reader(&mut self, ctx: &egui::Context, reader: ReaderLayout) {
        self.manga = reader.manga;
        self.position.double = reader.two_pages;
        self.hidden_bars = reader.hidden_bars;
        self.preload = reader.preload;
        self.default_fit = reader.default_fit;
        self.fit = self.default_fit;
        self.zoom = DEFAULT_ZOOM;
        self.default_scaler = reader.default_scaler;
        self.select_scaler(self.default_scaler);
        self.skip_unsupported_media = reader.skip_unsupported_media;
        self.restart_on_open = self
            .comic
            .as_ref()
            .is_some_and(|comic| comic.changes_page_list(self.skip_unsupported_media));
        if self.fullscreen != reader.fullscreen {
            self.fullscreen(ctx);
        }
    }

    pub(super) fn reload_saved_progress(&mut self) {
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
}

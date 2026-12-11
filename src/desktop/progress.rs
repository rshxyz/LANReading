use super::{Job, ReaderApp, SavedData, Settings};
use eframe::egui;
use lanreading::{
    Error, Result,
    state::{self, ReadingProgress},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

type Positions = BTreeMap<PathBuf, usize>;
const RETRY_DELAY: Duration = Duration::from_secs(2);

pub(super) struct ProgressWrite {
    pub(super) revision: u64,
    pub(super) edits: Arc<Positions>,
    job: Job<Result<Option<ReadingProgress>>>,
}

struct ProgressStore {
    settings: PathBuf,
    data: PathBuf,
    revision: u64,
}

impl ProgressStore {
    fn save(&self, edits: &Positions) -> Result<Option<ReadingProgress>> {
        let Some(locked) = state::lock_settings(&self.settings, false)? else {
            return Ok(None);
        };
        let settings: Settings = locked.load()?.unwrap_or_default();
        // Check saving under the same lock used by opt-out and Clear saved data.
        if !settings.privacy.progress_is_saved() {
            return Ok(None);
        }
        let matches_revision = |progress: &ReadingProgress| progress.revision == self.revision;
        Ok(state::update(
            &self.data,
            false,
            |current: &mut Option<ReadingProgress>| {
                let Some(progress) = current
                    .as_mut()
                    .filter(|progress| matches_revision(progress))
                else {
                    return false;
                };
                progress
                    .pages
                    .extend(edits.iter().map(|(path, &page)| (path.clone(), page)));
                !edits.is_empty()
            },
        )?
        .filter(matches_revision))
    }
}

impl ReaderApp {
    fn progress_store(&self) -> Result<Option<ProgressStore>> {
        let Some(progress) = &self.progress else {
            return Ok(None);
        };
        Ok(Some(ProgressStore {
            settings: self.settings_path.clone().ok_or(Error::State)?,
            data: self.data_path(SavedData::Progress.filename())?,
            revision: progress.revision,
        }))
    }

    pub(super) fn poll_progress(&mut self, ctx: &egui::Context) {
        if let Some(result) = self
            .progress_write
            .as_ref()
            .and_then(|write| write.job.ready())
            && let Some(write) = self.progress_write.take()
            && let Err(error) = self.finish_progress_write(
                write.revision,
                &write.edits,
                result.and_then(|result| result),
            )
        {
            self.report(error);
        }
        if self.progress_write.is_none()
            && self.progress_due.is_some_and(|due| due <= Instant::now())
        {
            match self.progress_store() {
                Ok(Some(store)) => {
                    let revision = store.revision;
                    let edits = Arc::new(std::mem::take(&mut self.pending_progress));
                    let queued = Arc::clone(&edits);
                    let job = Job::start(ctx, move || store.save(&queued));
                    self.progress_due = None;
                    self.progress_write = Some(ProgressWrite {
                        revision,
                        edits,
                        job,
                    });
                }
                Ok(None) => self.discard_pending_progress(),
                Err(error) => {
                    self.progress_due = Some(Instant::now() + RETRY_DELAY);
                    self.report(error);
                }
            }
        }
        self.schedule_progress_repaint(ctx);
    }

    pub(super) fn schedule_progress_repaint(&self, ctx: &egui::Context) {
        if self.progress_write.is_none()
            && let Some(due) = self.progress_due
        {
            ctx.request_repaint_after(due.saturating_duration_since(Instant::now()));
        }
    }

    fn finish_progress_write(
        &mut self,
        revision: u64,
        edits: &Positions,
        result: Result<Option<ReadingProgress>>,
    ) -> Result<()> {
        if self
            .progress
            .as_ref()
            .is_none_or(|current| current.revision != revision)
        {
            return Ok(());
        }
        match result {
            Ok(progress) => {
                self.progress = progress;
                if self.progress.is_none() {
                    self.discard_pending_progress();
                }
                Ok(())
            }
            Err(error) => {
                for (path, &page) in edits {
                    self.pending_progress.entry(path.clone()).or_insert(page);
                }
                self.progress_due = Some(Instant::now() + RETRY_DELAY);
                Err(error)
            }
        }
    }

    fn discard_pending_progress(&mut self) {
        self.pending_progress.clear();
        self.progress_due = None;
    }

    fn finish_active_write(&mut self) {
        if let Some(write) = self.progress_write.take() {
            let result = write
                .job
                .0
                .recv()
                .map_err(|_| Error::Worker)
                .and_then(|result| result);
            // Failed edits return to the queue unless superseded by newer ones.
            self.finish_progress_write(write.revision, &write.edits, result)
                .ok();
        }
    }

    pub(super) fn flush_progress(&mut self) -> Result<()> {
        self.finish_active_write();
        if self.progress_due.is_some() {
            self.save_progress()?;
        }
        Ok(())
    }

    pub(super) fn erase_folder_positions(&mut self, root: &Path) -> Result<()> {
        // A writer can be waiting for the settings lock. Join it before locking.
        self.finish_active_write();
        let keep = |path: &PathBuf, _: &mut usize| {
            !path.starts_with(root)
                || self
                    .roots
                    .iter()
                    .any(|other| other != root && path.starts_with(other))
        };
        let locked = self
            .settings_path
            .as_deref()
            .map(|path| state::lock_settings(path, false))
            .transpose()?
            .flatten();
        let settings: Settings = match &locked {
            Some(lock) => lock.load()?.unwrap_or_default(),
            None => Settings::default(),
        };
        // Avoid erasing history with an out-of-date list of overlapping roots.
        if settings.privacy.library_is_saved() != self.remember
            || (self.remember
                && !state::load_optional::<lanreading::state::LibraryIndex>(
                    &self.data_path(SavedData::Library.filename())?,
                )?
                .is_some_and(|index| index.revision == self.index.revision))
            || settings.privacy.progress_is_saved() != self.progress.is_some()
        {
            return Err(Error::PreferencesChanged);
        }
        if let Some(progress) = &self.progress {
            // Rotate the revision even for an empty file. Older windows may
            // still have edits queued for comics in this folder.
            let revision = state::revision()?;
            let data = self.data_path(SavedData::Progress.filename())?;
            let updated = state::update(&data, false, |saved: &mut Option<ReadingProgress>| {
                let Some(current) = saved.as_mut().filter(|p| p.revision == progress.revision)
                else {
                    return false;
                };
                current.pages.retain(keep);
                current.revision = revision;
                true
            })?
            .filter(|p| p.revision == revision)
            .ok_or(Error::PreferencesChanged)?;
            self.progress = Some(updated);
        }
        self.session_positions.retain(keep);
        self.pending_progress.retain(keep);
        if self.pending_progress.is_empty() {
            self.progress_due = None;
        }
        Ok(())
    }

    pub(super) fn save_progress(&mut self) -> Result<()> {
        if let Some(store) = self.progress_store()? {
            self.progress = store.save(&self.pending_progress)?;
        }
        self.discard_pending_progress();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_background_progress_write_retries_the_latest_page() {
        let directory = tempfile::tempdir().expect("temporary profile");
        let config = directory.path().join("config/settings.json");
        let data = directory.path().join("data");
        let progress = data.join("progress.json");
        let comic = directory.path().join("book.cbz");
        let context = egui::Context::default();
        let mut app = ReaderApp::with_storage(&context, None, Some(data), Some(config));
        app.toggle_progress(true).expect("save explicit consent");

        let saved = directory.path().join("progress-backup.json");
        std::fs::rename(&progress, &saved).expect("set aside progress file");
        std::fs::create_dir(&progress).expect("make progress temporarily unreadable");
        app.pending_progress.insert(comic.clone(), 1);
        app.progress_due = Some(Instant::now());
        app.poll_progress(&context);
        app.pending_progress.insert(comic.clone(), 2);
        let write = app
            .progress_write
            .take()
            .expect("scheduled a background write");
        let result = write
            .job
            .0
            .recv_timeout(Duration::from_secs(5))
            .expect("write completed");
        assert!(
            app.finish_progress_write(write.revision, &write.edits, result)
                .is_err()
        );
        assert_eq!(app.pending_progress[&comic], 2);
        assert!(app.progress_due.is_some());

        std::fs::remove_dir(&progress).expect("restore access to the progress file");
        std::fs::rename(saved, &progress).expect("restore previous progress");
        app.progress_due = Some(Instant::now());
        app.poll_progress(&context);
        app.flush_progress().expect("wait for the retry on exit");
        assert_eq!(
            state::load::<ReadingProgress>(&progress)
                .expect("read saved progress")
                .pages[&comic],
            2
        );
    }
}

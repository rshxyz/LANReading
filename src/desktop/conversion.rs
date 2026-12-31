use super::{ConversionSettings, Job, Pick, ReaderApp};
use eframe::egui::{self, Button, ComboBox, ScrollArea};
use lanreading::conversion::{self, ConversionError, Progress};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[derive(Default)]
pub(super) struct Conversion {
    pub(super) settings: ConversionSettings,
    pub active: bool,
    source: Option<PathBuf>,
    folders: Vec<PathBuf>,
    output: Option<PathBuf>,
    progress: Arc<Progress>,
    job: Option<Job<Result<usize, ConversionError>>>,
    result: Option<Result<usize, String>>,
}

impl Conversion {
    pub(super) fn new(settings: ConversionSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    pub fn select(&mut self, path: PathBuf) {
        if self.job.is_some() {
            return;
        }
        self.result = None;
        if lanreading::comic::rar_path(&path) {
            self.source = Some(path);
        } else {
            self.source = None;
            self.result = Some(Err(ConversionError::Source.to_string()));
        }
    }

    pub fn poll(&mut self) {
        if let Some(result) = Job::poll(&mut self.job) {
            self.result = Some(match result {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            });
        }
    }

    pub fn cancel(&self) {
        self.progress.cancel();
    }

    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    fn output_picker(&mut self, ui: &mut egui::Ui) {
        ui.strong("Output folder");
        if self.folders.is_empty() {
            ui.label(format!(
                "Create a separate folder for converted comics. In Flatseal, open {} → Filesystem → Other files, add its full path with :rw and restart the app.",
                lanreading::APP_NAME
            ));
        } else {
            let selected = self
                .output
                .as_ref()
                .map(|p| p.to_string_lossy())
                .unwrap_or("Choose a folder…".into());
            ComboBox::from_id_salt("conversion-output")
                .width(ui.available_width().min(560.0))
                .selected_text(selected.as_ref())
                .show_ui(ui, |ui| {
                    for folder in &self.folders {
                        if ui
                            .selectable_value(
                                &mut self.output,
                                Some(folder.clone()),
                                folder.to_string_lossy().as_ref(),
                            )
                            .changed()
                        {
                            self.result = None;
                        }
                    }
                });
        }
        ui.weak(
            "Grant write access only to a dedicated output folder. The entire app can write to it.",
        );
    }

    fn show(&mut self, ui: &mut egui::Ui) -> bool {
        ui.heading("CBR and RAR conversion");
        ui.label("Copy JPEG, PNG, WebP and BMP pages without re-encoding them. Other files are skipped. The original stays unchanged.");
        ui.add_space(12.0);
        let running = self.running();
        let mut choose = false;
        ui.add_enabled_ui(!running, |ui| {
            ui.strong("Source");
            choose = ui.button("Choose CBR or RAR…").clicked();
            if let Some(path) = &self.source {
                ui.label(path.to_string_lossy().as_ref());
            }
            ui.add_space(12.0);
            self.output_picker(ui);
            ui.add_space(12.0);
            if let Some(name) = self.source.as_deref().and_then(conversion::output_name) {
                ui.label(format!("Save as {}", name.display()));
            }
        });
        if running {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                let (done, total) = self.progress.pages();
                if total == 0 {
                    ui.label("Converting…");
                } else {
                    ui.label(format!("Verifying pages… {done} / {total}"));
                }
                if ui.button("Cancel").clicked() {
                    self.cancel();
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        } else if ui
            .add_enabled(
                self.output.is_some() && self.source.is_some(),
                Button::new("Convert to CBZ"),
            )
            .clicked()
            && let (Some(source), Some(output)) = (self.source.clone(), self.output.clone())
        {
            self.result = None;
            self.progress = Arc::default();
            let progress = self.progress.clone();
            self.job = Some(Job::start(ui.ctx(), move || {
                conversion::convert(&source, &output, &progress)
            }));
        }
        if let Some(result) = &self.result {
            ui.add_space(8.0);
            match result {
                Ok(pages) => {
                    ui.strong(format!(
                        "Saved and verified {pages} page{}.",
                        if *pages == 1 { "" } else { "s" }
                    ));
                    ui.label("Move the CBZ into your read-only library with your file manager, then click Refresh in Library.");
                }
                Err(message) => {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
            }
        }
        choose
    }
}

impl ReaderApp {
    pub(super) fn set_conversion_disabled(
        &mut self,
        ctx: &egui::Context,
        disabled: bool,
    ) -> lanreading::Result<()> {
        self.edit_settings(|settings| {
            settings.conversion.disabled = disabled;
            Ok(())
        })?;
        self.conversion.settings.disabled = disabled;
        if disabled && self.conversion.active {
            self.set_library_view(ctx, true);
        }
        Ok(())
    }

    pub(super) fn open_conversion(&mut self, ctx: &egui::Context) {
        if self.conversion.settings.disabled {
            return;
        }
        self.set_library_view(ctx, true);
        self.cancel_large_cover();
        self.conversion.active = true;
        if self.conversion.running() {
            return;
        }
        let folders = conversion::output_folders();
        if self.conversion.folders != folders {
            self.conversion.output = match folders.as_slice() {
                [only] => Some(only.clone()),
                _ => None,
            };
            self.conversion.folders = folders;
            self.conversion.result = None;
        }
    }

    pub(super) fn conversion_view(&mut self, ui: &mut egui::Ui) {
        if ScrollArea::vertical()
            .show(ui, |ui| self.conversion.show(ui))
            .inner
        {
            self.pick(ui.ctx(), Pick::Conversion);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2};

    #[test]
    fn conversion_is_independent_of_benchmark_and_keeps_selection_in_session() {
        let profile = tempfile::tempdir().expect("temporary profile");
        let ctx = egui::Context::default();
        let start = || {
            ReaderApp::with_storage(
                &ctx,
                None,
                Some(profile.path().join("data")),
                Some(profile.path().join("settings.json")),
            )
        };
        let mut app = start();
        app.benchmark.settings.disabled = true;
        let render = |app: &mut ReaderApp, events| {
            let mut result = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        egui::vec2(680.0, 420.0),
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
            result.textures_delta.clear();
            result
        };
        let label = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|entry| match &entry.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        let click = |pos| {
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            vec![Event::PointerMoved(pos), button(true), button(false)]
        };
        let _ = render(&mut app, vec![]);
        let home = render(&mut app, vec![]);
        assert!(label(&home, "Benchmark Reader").is_none());
        let tab = label(&home, "Conversion").expect("conversion visible");
        let _ = render(&mut app, click(tab));
        assert!(app.conversion.active && !app.library_active());
        let view = render(&mut app, vec![]);
        let source = label(&view, "Choose CBR or RAR…").expect("source picker");
        assert!(label(&view, "Previous").is_none());
        assert!(label(&view, "Add library folder…").is_none());
        let _ = render(&mut app, click(source));
        assert!(matches!(
            app.file_picker.take().map(|p| p.purpose),
            Some(Pick::Conversion)
        ));
        let path = PathBuf::from("/sample/series.cbr");
        app.select_path(&ctx, Pick::Conversion, path.clone());
        app.set_library_view(&ctx, false);
        assert!(!app.conversion.active);
        app.open_conversion(&ctx);
        assert_eq!(app.conversion.source.as_ref(), Some(&path));
        assert!(!app.conversion.running());
        app.benchmark.settings.disabled = false;
        app.browse_benchmark(&ctx);
        assert!(!app.conversion.active);
        app.open_conversion(&ctx);
        assert!(!app.benchmark.is_open());
        let (send, receive) = std::sync::mpsc::channel();
        app.conversion.job = Some(Job(receive));
        let view = render(&mut app, vec![]);
        let _ = render(&mut app, click(label(&view, "Settings").expect("settings")));
        let dialog = render(&mut app, vec![]);
        let hide = label(&dialog, "Hide conversion view").expect("visibility checkbox");
        let _ = render(&mut app, click(hide));
        assert!(app.library_active());
        assert!(app.conversion.running());
        assert_eq!(app.conversion.source.as_ref(), Some(&path));
        let home = render(&mut app, vec![]);
        assert!(label(&home, "Conversion").is_none());
        assert!(label(&home, "Benchmark Reader").is_some());
        send.send(Ok(3)).expect("conversion still running");
        app.conversion.poll();
        assert_eq!(app.conversion.result, Some(Ok(3)));

        let mut reopened = start();
        assert!(reopened.conversion.settings.disabled);
        reopened.open_conversion(&ctx);
        assert!(reopened.library_active());
        reopened
            .set_conversion_disabled(&ctx, false)
            .expect("unhide");
        assert!(!start().conversion.settings.disabled);
        assert!(label(&render(&mut reopened, vec![]), "Conversion").is_some());
    }
}

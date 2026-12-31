use super::{Job, Pick};
use eframe::egui::{self, Button, Key, ScrollArea};
use lanreading::{
    Result,
    comic::{archive_path, rar_path},
    flatpak::read_only_folder_grants,
    library::{DirectoryListing, browse_matching, canonical_root},
};
use std::path::{Path, PathBuf};

pub(super) enum Action {
    Browse(PathBuf),
    Locations,
    Select(PathBuf),
    Cancel,
}

pub(super) struct FilePicker {
    pub purpose: Pick,
    home: Option<PathBuf>,
    grants: Vec<PathBuf>,
    directory: PathBuf,
    location: String,
    scan: Option<Job<Result<DirectoryListing>>>,
    listing: Option<Result<DirectoryListing>>,
}

impl Pick {
    fn accepts_file(self, path: &Path) -> bool {
        match self {
            Self::Conversion => rar_path(path),
            Self::Archive | Self::Benchmark => archive_path(path),
            _ => false,
        }
    }
}

impl FilePicker {
    pub fn new(ctx: &egui::Context, purpose: Pick, home: PathBuf) -> Self {
        let grants = read_only_folder_grants(&home);
        Self::with_grants(ctx, purpose, &home, grants)
    }

    fn with_grants(ctx: &egui::Context, purpose: Pick, home: &Path, grants: Vec<PathBuf>) -> Self {
        let home = home
            .is_absolute()
            .then(|| canonical_root(home).ok())
            .flatten();
        let grants: Vec<_> = grants
            .into_iter()
            .filter_map(|path| canonical_root(&path).ok())
            .filter(|path| Some(path) != home.as_ref())
            .collect();
        let start = match (purpose, home.as_ref(), grants.as_slice()) {
            (Pick::Library, _, _) => None,
            (_, Some(home), _) => Some(home),
            (_, None, [only]) => Some(only),
            _ => None,
        }
        .cloned();
        let mut picker = Self {
            purpose,
            home,
            grants,
            directory: PathBuf::new(),
            location: String::new(),
            scan: None,
            listing: None,
        };
        if let Some(start) = start {
            picker.browse(ctx, start);
        }
        picker
    }

    pub fn browse(&mut self, ctx: &egui::Context, directory: PathBuf) {
        self.location = directory.to_string_lossy().into_owned();
        self.directory = directory.clone();
        self.listing = None;
        let purpose = self.purpose;
        self.scan = Some(Job::start(ctx, move || {
            browse_matching(&directory, |file| purpose.accepts_file(file))
        }));
    }

    pub(super) fn show_locations(&mut self) {
        self.location.clear();
        self.directory.clear();
        self.listing = None;
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Action> {
        if let Some(result) = Job::poll(&mut self.scan) {
            self.listing = Some(result.and_then(|result| result));
        }
        let modal = egui::Modal::new(egui::Id::unique("file-picker")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 40.0).clamp(300.0, 540.0));
            ui.heading(self.purpose.title());
            ui.label("Choose a location mounted read-only (:ro) in this Flatpak.");
            let navigation = self.toolbar(ui);
            ui.separator();

            let browse = ui.scope(|ui| {
                ui.set_height((ctx.content_rect().height() * 0.52).clamp(120.0, 380.0));
                match &self.listing {
                    Some(Ok(listing)) => Self::show_entries(ui, listing, self.purpose),
                    Some(Err(error)) => {
                        ui.label(error.to_string());
                        ui.label("Grant access to the folder as read-only in Flatseal.");
                        None
                    }
                    None if self.scan.is_some() => {
                        ui.spinner();
                        None
                    }
                    None => self.location_choices(ui),
                }
            });
            let mut action = navigation.or(browse.inner);

            ui.separator();
            ui.horizontal(|ui| {
                if self.purpose.directory() {
                    let location = self
                        .listing
                        .as_ref()
                        .and_then(|result| result.as_ref().ok());
                    let label = match self.purpose {
                        Pick::Library => "Add this folder",
                        _ => "Open this folder",
                    };
                    if ui
                        .add_enabled(location.is_some(), Button::new(label))
                        .clicked()
                        && let Some(location) = location
                    {
                        action = Some(Action::Select(location.path.clone()));
                    }
                }
                if ui.button("Cancel").clicked() {
                    action = Some(Action::Cancel);
                }
            });
            action
        });
        let close = modal.should_close();
        modal.inner.or(close.then_some(Action::Cancel))
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let ready = self.scan.is_none();
        let parent = self.directory.parent().filter(|_| {
            self.home.as_ref() != Some(&self.directory) && !self.grants.contains(&self.directory)
        });
        let mut action = None;
        ui.horizontal(|ui| {
            if !matches!(self.purpose, Pick::Library)
                && let Some(home) = self.home.as_ref()
            {
                if ui.add_enabled(ready, Button::new("Home")).clicked() {
                    action = Some(Action::Browse(home.clone()));
                }
            } else if ui
                .add_enabled(
                    ready && !self.directory.as_os_str().is_empty(),
                    Button::new("Locations"),
                )
                .clicked()
            {
                action = Some(Action::Locations);
            }
            if ui
                .add_enabled(ready && parent.is_some(), Button::new("Up"))
                .clicked()
                && let Some(parent) = parent
            {
                action = Some(Action::Browse(parent.to_path_buf()));
            }
            let id = egui::Id::unique("file-picker-path");
            let enter = ui.memory(|memory| memory.has_focus(id))
                && ui.input(|input| input.key_pressed(Key::Enter));
            ui.add_sized(
                [
                    (ui.available_width() - 84.0).max(60.0),
                    ui.spacing().interact_size.y,
                ],
                egui::TextEdit::singleline(&mut self.location)
                    .id(id)
                    .hint_text("/path/to/folder"),
            );
            let path = Path::new(&self.location);
            let submit = ready && path.is_absolute();
            let open_file = self.purpose.accepts_file(path);
            let label = if open_file { "Open" } else { "Go" };
            if ui.add_enabled(submit, Button::new(label)).clicked() || (submit && enter) {
                action = Some(if open_file {
                    Action::Select(path.to_path_buf())
                } else {
                    Action::Browse(path.to_path_buf())
                });
            }
        });
        action
    }

    fn location_choices(&self, ui: &mut egui::Ui) -> Option<Action> {
        if self.home.is_none() && self.grants.is_empty() {
            ui.label("Share a folder as read-only (:ro) in Flatseal or with flatpak override, then relaunch LANReading.");
            return None;
        }
        let mut action = None;
        ScrollArea::vertical()
            .id_salt("file-picker-locations")
            .show(ui, |ui| {
                for path in self.home.iter().chain(&self.grants) {
                    let label = path.to_string_lossy();
                    if ui
                        .add(Button::new(label.as_ref()).truncate())
                        .on_hover_text(label.as_ref())
                        .clicked()
                    {
                        action = Some(Action::Browse(path.clone()));
                    }
                }
            });
        action
    }

    fn show_entries(
        ui: &mut egui::Ui,
        listing: &DirectoryListing,
        purpose: Pick,
    ) -> Option<Action> {
        if listing.entries.is_empty() && !listing.truncated {
            let message = if matches!(purpose, Pick::Library) {
                "No subfolders to browse. You can add this folder."
            } else {
                "No matching files or folders."
            };
            ui.label(message);
        }
        if listing.truncated {
            ui.label("This folder has more entries. You can enter an exact path above.");
        }
        let mut action = None;
        ScrollArea::vertical()
            .id_salt(&listing.path)
            .max_height(ui.available_height())
            .auto_shrink([false, true])
            .show_rows(
                ui,
                ui.spacing().interact_size.y,
                listing.entries.len(),
                |ui, rows| {
                    for entry in &listing.entries[rows] {
                        let name = entry.name.to_string_lossy();
                        let label = if entry.is_directory {
                            format!("{name}/")
                        } else {
                            name.into_owned()
                        };
                        ui.scope(|ui| {
                            ui.with_layout(
                                egui::Layout::top_down_justified(egui::Align::Min),
                                |ui| {
                                    if ui
                                        .add(
                                            Button::new(&label)
                                                .frame(false)
                                                .wrap_mode(egui::TextWrapMode::Truncate),
                                        )
                                        .on_hover_text(label.as_str())
                                        .clicked()
                                    {
                                        let path = listing.path.join(&entry.name);
                                        action = Some(if entry.is_directory {
                                            Action::Browse(path)
                                        } else {
                                            Action::Select(path)
                                        });
                                    }
                                },
                            );
                        });
                    }
                },
            );
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, fs, os::unix::ffi::OsStringExt, time::Duration};

    fn frame(
        picker: &mut FilePicker,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> (Option<Action>, egui::FullOutput) {
        let mut action = None;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 650.0),
                )),
                events,
                ..Default::default()
            },
            |ui| action = picker.show(ui.ctx()),
        );
        output.textures_delta.clear();
        (action, output)
    }

    fn wait_for_listing(picker: &mut FilePicker) {
        let job = picker.scan.take().expect("browsing requested");
        picker.listing = Some(
            job.0
                .recv_timeout(Duration::from_secs(2))
                .expect("browse completed"),
        );
    }

    fn click(picker: &mut FilePicker, ctx: &egui::Context, label: &str) -> Option<Action> {
        frame(picker, ctx, vec![]);
        let (_, output) = frame(picker, ctx, vec![]);
        let pos = label_position(&output, label);
        frame(picker, ctx, vec![egui::Event::PointerMoved(pos)]);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(picker, ctx, vec![button(true)]);
        frame(picker, ctx, vec![button(false)]).0
    }

    fn label_position(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("label is visible")
    }

    #[test]
    fn click_through_folders_and_choose_a_comic_or_library() {
        let root = tempfile::tempdir().expect("create dialog fixture");
        let shelf = root.path().join("Manga test shelf");
        fs::create_dir(&shelf).expect("create folder");
        let filename = OsString::from_vec(b"Manga test \xff.cbz".to_vec());
        let comic = shelf.join(&filename);
        fs::write(&comic, []).expect("create archive entry");

        let rar = shelf.join("Volume 1.CbR");
        fs::write(&rar, []).expect("create RAR entry");
        for purpose in [
            Pick::Archive,
            Pick::Library,
            Pick::Benchmark,
            Pick::Conversion,
        ] {
            let ctx = egui::Context::default();
            let mut picker = FilePicker::new(&ctx, purpose, root.path().into());
            if matches!(purpose, Pick::Library) {
                assert!(picker.scan.is_none());
                assert!(click(&mut picker, &ctx, "Add this folder").is_none());
                assert!(matches!(
                    click(&mut picker, &ctx, &root.path().to_string_lossy()),
                    Some(Action::Browse(path)) if path == root.path()
                ));
                picker.browse(&ctx, root.path().into());
            }
            wait_for_listing(&mut picker);
            let Some(Action::Browse(path)) = click(&mut picker, &ctx, "Manga test shelf/") else {
                panic!("clicking a folder should enter it")
            };
            assert_eq!(path, shelf);
            picker.browse(&ctx, path);
            wait_for_listing(&mut picker);
            let (label, expected) = match purpose {
                Pick::Library => {
                    frame(&mut picker, &ctx, vec![]);
                    let (_, output) = frame(&mut picker, &ctx, vec![]);
                    label_position(&output, "No subfolders to browse. You can add this folder.");
                    ("Add this folder", &shelf)
                }
                Pick::Conversion | Pick::Benchmark => {
                    assert_eq!(
                        purpose.accepts_file(&comic),
                        matches!(purpose, Pick::Benchmark)
                    );
                    assert!(purpose.accepts_file(Path::new("another.RAR")));
                    ("Volume 1.CbR", &rar)
                }
                _ => ("Manga test \u{fffd}.cbz", &comic),
            };
            assert!(
                matches!(click(&mut picker, &ctx, label), Some(Action::Select(path)) if &path == expected)
            );
        }
    }

    #[test]
    fn library_add_starts_at_locations_with_a_single_readable_grant() {
        let ctx = egui::Context::default();
        let root = tempfile::tempdir().expect("temporary grant directory");
        let home = root.path().join("unavailable");
        let comics = root.path().join("Comics");
        let manga = root.path().join("Manga");
        fs::create_dir(&comics).expect("create comics shelf");
        fs::create_dir(&manga).expect("create manga shelf");
        let file = root.path().join("single-file.cbz");
        fs::write(&file, []).expect("create file grant");

        let mut picker =
            FilePicker::with_grants(&ctx, Pick::Library, &home, vec![file, comics.clone()]);
        assert!(picker.scan.is_none());
        assert!(matches!(
            click(&mut picker, &ctx, &comics.to_string_lossy()),
            Some(Action::Browse(path)) if path == comics
        ));
        picker.browse(&ctx, comics.clone());
        wait_for_listing(&mut picker);
        assert_eq!(picker.directory, comics);
        assert!(matches!(
            click(&mut picker, &ctx, "Locations"),
            Some(Action::Locations)
        ));
        picker.show_locations();
        assert!(picker.directory.as_os_str().is_empty());
        let mut picker = FilePicker::with_grants(
            &ctx,
            Pick::Library,
            &home,
            vec![comics.clone(), manga.clone()],
        );
        assert!(picker.scan.is_none());
        assert!(
            matches!(click(&mut picker, &ctx, &manga.to_string_lossy()), Some(Action::Browse(path)) if path == manga)
        );
    }

    #[test]
    fn changing_folders_leaves_the_picker_controls_in_place() {
        let ctx = egui::Context::default();
        let mut picker = FilePicker::new(&ctx, Pick::Library, PathBuf::new());
        let listing = |count, truncated| DirectoryListing {
            path: PathBuf::from("/comics"),
            entries: (0..count)
                .map(|index| lanreading::library::BrowseEntry {
                    name: format!("Shelf {index}").into(),
                    is_directory: true,
                })
                .collect(),
            truncated,
        };
        let positions = |picker: &mut FilePicker| {
            let (_, output) = frame(picker, &ctx, vec![]);
            [
                "Add a library folder",
                "Locations",
                "Add this folder",
                "Cancel",
            ]
            .map(|label| label_position(&output, label))
        };

        picker.listing = Some(Ok(listing(200, true)));
        frame(&mut picker, &ctx, vec![]);
        let expected = positions(&mut picker);

        for state in [
            Some(Ok(listing(1, false))),
            Some(Ok(listing(0, false))),
            Some(Err(lanreading::Error::ReadOnlyMount)),
        ] {
            picker.listing = state;
            assert_eq!(positions(&mut picker), expected);
        }

        let (_sender, receiver) = std::sync::mpsc::channel();
        picker.scan = Some(Job(receiver));
        picker.listing = None;
        assert_eq!(positions(&mut picker), expected);
    }
}

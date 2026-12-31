mod transitions;

use super::*;
use lanreading::comic::{COVER_SIDE, MAX_PAGES};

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
        std::fs::write(folder.path().join(format!("{page}.png")), []).expect("indexable page name");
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
            (text.galley.job.text.trim() == "Page").then(|| text.visual_bounding_rect().center())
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

fn full_width_dividers(output: &egui::FullOutput, width: f32) -> impl Iterator<Item = f32> + '_ {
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

fn press_reader_key(
    ctx: &egui::Context,
    app: &mut ReaderApp,
    key: Key,
    modifiers: egui::Modifiers,
) {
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
}

fn finish_comic_open(ctx: &egui::Context, app: &mut ReaderApp) {
    let result = app
        .open
        .as_ref()
        .expect("shortcut starts opening a comic")
        .0
        .recv_timeout(Duration::from_secs(2))
        .expect("comic open finished");
    let (tx, rx) = mpsc::channel();
    tx.send(result).expect("requeue completed open");
    app.open = Some(Job(rx));
    app.poll(ctx);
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

    press_reader_key(&ctx, &mut app, Key::ArrowLeft, egui::Modifiers::CTRL);
    assert!(app.open.is_none());
    assert_eq!(app.position.page, 1);

    press_reader_key(&ctx, &mut app, Key::ArrowRight, egui::Modifiers::CTRL);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.comic.as_ref().expect("next comic").path, earlier);
    assert_eq!(app.position.page, 0);

    press_reader_key(&ctx, &mut app, Key::ArrowLeft, egui::Modifiers::NONE);
    assert_eq!(app.position.page, 1);
    press_reader_key(&ctx, &mut app, Key::ArrowRight, egui::Modifiers::CTRL);
    assert!(app.open.is_none());
    assert_eq!(app.position.page, 1);

    press_reader_key(&ctx, &mut app, Key::ArrowLeft, egui::Modifiers::CTRL);
    finish_comic_open(&ctx, &mut app);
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
    let mut selected = new_reader();
    selected.folder = Some(current.clone());
    press_reader_key(&ctx, &mut selected, Key::R, egui::Modifiers::NONE);
    assert!(selected.opening.is_none());
    assert_eq!(selected.comic.as_ref().expect("still open").path, current);
    assert_eq!(
        selected.notice.as_deref(),
        Some("No other comics in the selected library folders.")
    );

    selected.folder = Some(shelf);
    press_reader_key(&ctx, &mut selected, Key::R, egui::Modifiers::CTRL);
    assert!(selected.opening.is_none());
    press_reader_key(&ctx, &mut selected, Key::R, egui::Modifiers::NONE);
    assert_eq!(selected.opening.as_deref(), Some(next.as_path()));

    let mut all_folders = new_reader();
    all_folders.entries.retain(|entry| entry.path != next);
    all_folders.set_library_view(&ctx, true);
    press_reader_key(&ctx, &mut all_folders, Key::R, egui::Modifiers::NONE);
    assert!(all_folders.opening.is_none());
    all_folders.set_library_view(&ctx, false);
    press_reader_key(&ctx, &mut all_folders, Key::R, egui::Modifiers::NONE);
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
        .texture()
        .expect("cover is ready in List");
    assert_eq!(cover.resolution(), [12, 18]);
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
            app.covers[&cover_path].texture().map(TextureHandle::id),
            Some(cover_id)
        );
    }
    app.browse_benchmark(&ctx);
    let _ = render(&mut app, None);
    app.advance_covers(&ctx);
    assert!(app.cover_job.is_none());
    assert_eq!(
        app.covers[&cover_path].texture().map(TextureHandle::id),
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
    assert!(
        cover_stopped.load(Ordering::Relaxed),
        "pause the batch for the visible page"
    );
    assert!(app.foreground_decode_pending());
    pending_cover
        .send((
            app.cover_generation,
            cover_path.clone(),
            Ok(make_texture(image::RgbaImage::new(18, 24), COVER_SIDE)),
        ))
        .expect("finish a cover while Reader is open");
    app.advance_covers(&ctx);
    let texture = app.covers[&cover_path].texture().expect("ready cover");
    assert_eq!(texture.resolution(), [18, 24]);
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
fn folder_menus_list_added_libraries_before_image_folders() {
    let ctx = egui::Context::default();
    let temporary = tempfile::tempdir().expect("library fixtures");
    let comics = temporary.path().join("Comics");
    let manga = temporary.path().join("Manga");
    let nested = comics.join("Series 10");
    for folder in [&nested, &comics.join("Series 2"), &manga] {
        std::fs::create_dir_all(folder).expect("create image folder");
        std::fs::write(folder.join("1.png"), []).expect("indexable image");
    }

    let mut app = ReaderApp::with_storage(&ctx, None, None, None);
    app.roots = vec![manga, comics];
    app.refresh_all(&ctx);
    finish_library_scan(&ctx, &mut app);
    let labels = |app: &ReaderApp| {
        app.folders
            .iter()
            .map(|folder| folder.label.clone())
            .collect::<Vec<_>>()
    };
    let expected = ["Comics", "Manga", "Comics/Series 2", "Comics/Series 10"];
    assert_eq!(labels(&app), expected);

    // A subfolder can also be added as a library in its own right.
    app.select_path(&ctx, Pick::Library, nested.clone());
    finish_library_scan(&ctx, &mut app);
    assert_eq!(
        labels(&app),
        ["Comics", "Manga", "Series 10", "Comics/Series 2"]
    );
    assert_eq!(app.entries.len(), 3);
    assert_eq!(app.folders[0].comic_count, 2);

    app.forget_folder(&ctx, &nested);
    assert_eq!(labels(&app), expected);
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
        image: CoverImage::Ready(ctx.load_texture(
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
            image: CoverImage::Failed,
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
        allow_large: true,
        cancel: Default::default(),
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
        app.set_library_view(&ctx, false);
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
fn large_covers_follow_visibility_and_ignore_late_results() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().expect("temporary library");
    for name in ["damaged.cbz", "large.cbz", "other.cbz"] {
        std::fs::write(root.path().join(name), []).expect("indexable fixture");
    }
    let mut app = ReaderApp::with_storage(&ctx, None, None, None);
    app.entries = library::scan(&[root.path().to_owned()])
        .expect("index library")
        .entries;
    library::sort(&mut app.entries, Sort::Name);
    app.cover_targets = app.entries.clone();
    app.thumbnail_view_enabled = true;
    app.library_layout = LibraryView::Thumbnails;
    let (tx, rx) = mpsc::channel();
    for (entry, error) in
        app.entries
            .iter()
            .zip([Error::Image, Error::LargeImage, Error::LargeImage])
    {
        tx.send((app.cover_generation, entry.path.clone(), Err(error)))
            .expect("cover result");
    }
    drop(tx);
    app.cover_job = Some(CoverJob::new(rx));
    app.poll_covers(&ctx);
    app.update_large_cover(&ctx, 1);
    assert!(
        app.large_cover.is_none(),
        "skip damaged and offscreen covers"
    );

    let path = app.entries[1].path.clone();
    // Hold the worker reply until after the UI transition.
    let start = |app: &mut ReaderApp| {
        app.update_large_cover(&ctx, 3);
        let active = app.large_cover.as_mut().expect("visible large cover");
        assert_eq!(active.path, path);
        let (tx, rx) = mpsc::channel();
        active.job = Job(rx);
        (active.cancel.clone(), tx)
    };
    let image = || Ok(make_texture(image::RgbaImage::new(128, 192), COVER_SIDE));
    let (cancel, late) = start(&mut app);
    app.update_large_cover(&ctx, 2);
    assert!(!cancel.is_cancelled(), "still on screen");
    app.update_large_cover(&ctx, 1);
    assert!(cancel.is_cancelled());
    app.update_large_cover(&ctx, 3);
    late.send(image()).expect("wait for the cancelled job");
    app.poll_covers(&ctx);
    assert!(matches!(
        app.covers[&path].image,
        CoverImage::NeedsLargeDecoder
    ));

    let (cancel, late) = start(&mut app);
    app.set_library_view(&ctx, false);
    assert!(cancel.is_cancelled(), "Reader takes priority");
    late.send(Err(Error::DecoderReply))
        .expect("cancelled cover");
    app.advance_covers(&ctx);
    assert!(app.large_cover.is_none());
    app.browse_benchmark(&ctx);
    let (_, ready) = start(&mut app);
    ready.send(image()).expect("visible cover");
    app.poll_covers(&ctx);
    app.set_library_view(&ctx, true);
    app.update_large_cover(&ctx, 2);
    assert!(
        app.large_cover.is_none(),
        "reuse Benchmark Library's texture"
    );
    assert_eq!(
        app.covers[&path].texture().expect("cover").resolution(),
        [128, 192]
    );
    assert_eq!(app.covers.len(), 3);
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
        if app.comic.is_some() && app.textures.is_empty() {
            assert!(app.foreground_decode_pending());
            // A page-level error also finishes visible work and allows covers to resume.
            app.textures.insert(0, Rendered::Error(Error::Image));
            assert!(!app.foreground_decode_pending());
        }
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
                image: CoverImage::Failed,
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
    assert_eq!(initial.scaler, ReaderScaler::Filter(Scaler::Lanczos3));
    assert!(!path.exists());

    std::fs::write(
        &path,
        r#"{"privacy":{"show_full_path":true},"library":{"view":"thumbnails"}}"#,
    )
    .expect("save preferences");
    let mut app = start();
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    assert_eq!(app.scaler, ReaderScaler::Filter(Scaler::Lanczos3));
    assert!(app.show_full_path);
    assert_eq!(app.library_layout, LibraryView::List);
    assert!(!app.thumbnail_view_enabled);
    app.set_default_scaler(ReaderScaler::Source)
        .expect("select original-size textures");
    let mut restarted = start();
    assert_eq!(restarted.cache_mode(), CacheMode::Native);
    assert!(restarted.show_full_path);
    restarted
        .set_default_scaler(ReaderScaler::Filter(Scaler::Lanczos3))
        .expect("restore viewport sizing");
    assert_eq!(start().cache_mode(), CacheMode::Viewport);
}

#[test]
fn reader_scaler_round_trips_as_a_single_name() {
    for name in [
        "source",
        "lanczos3",
        "triangle",
        "hermite",
        "mitchell",
        "catmull_rom",
    ] {
        let json = serde_json::json!({"reader": {"scaler": name}});
        let settings: Settings = serde_json::from_value(json).expect("load downsampler");
        let saved = serde_json::to_value(settings).expect("save downsampler");
        assert_eq!(saved["reader"]["scaler"], name);
    }
}

#[test]
fn settings_reject_unknown_fields_and_invalid_values() {
    let directory = tempfile::tempdir().expect("temporary preferences");
    let path = directory.path().join("settings.json");
    let data = directory.path().join("data");
    let ctx = egui::Context::default();
    for invalid in [
        r#"{"reader":"#,
        r#"{"unexpected":true}"#,
        r#"{"reader":{"unexpected":true}}"#,
        r#"{"reader":{"scaler":true}}"#,
        r#"{"reader":{"hidden_bars":true}}"#,
        r#"{"reader":{"preload":"invalid"}}"#,
        r#"{"reader":{"scaler":"invalid"}}"#,
        r#"{"library":{"columns":["invalid"]}}"#,
        r#"{"privacy":{"unexpected":true}}"#,
        r#"{"benchmark":{"middle":null}}"#,
        r#"{"benchmark":{"middle":"source"}}"#,
        r#"{"conversion":{"disabled":1}}"#,
        r#"{"conversion":{"unexpected":true}}"#,
        r#"{"reader":{"scaler":null}}"#,
    ] {
        std::fs::write(&path, invalid).expect("write invalid preferences");
        let start = || ReaderApp::with_storage(&ctx, None, Some(data.clone()), Some(path.clone()));
        let mut app = start();
        let message = app.notice.as_deref().expect("settings warning");
        assert!(message.contains("settings.json") && message.contains("Clear saved data"));
        assert_eq!(app.cache_mode(), CacheMode::Viewport);
        assert!(matches!(app.set_default_fit(Fit::Width), Err(Error::State)));
        assert_eq!(
            std::fs::read_to_string(&path).expect("read settings"),
            invalid
        );
        app.clear_saved(&ctx).expect("explicit reset");
        assert_eq!(app.settings().expect("read defaults"), Settings::default());
        assert!(start().notice.is_none());
        app.set_default_fit(Fit::Width)
            .expect("settings writable again");
        assert_eq!(start().default_fit, Fit::Width);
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
    app.scaler = ReaderScaler::Filter(Scaler::Hermite);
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
fn small_pages_center_at_native_size_and_tall_pages_start_at_the_top() {
    let folder = tempfile::tempdir().expect("temporary comic folder");
    std::fs::write(folder.path().join("cover.png"), []).expect("indexable cover");
    let ctx = egui::Context::default();
    let mut app = ReaderApp::with_storage(&ctx, None, None, None);
    app.show_comic(Comic::open(folder.path()).expect("test comic"));
    app.library_view = false;
    let texture = ctx.load_texture(
        "cover",
        ColorImage::filled([256; 2], egui::Color32::WHITE),
        TextureOptions::LINEAR,
    );
    let id = texture.id();
    app.textures.insert(
        0,
        Rendered::Image(RenderedPage {
            texture,
            original: Vec2::splat(256.0),
            requested_scaler: app.scaler.filter(),
            downsampler: None,
            elapsed: Duration::ZERO,
        }),
    );
    for (fit, height) in [
        (Fit::Page, 600.0),
        (Fit::Width, 600.0),
        (Fit::Width, 180.0),
        (Fit::Actual, 480.0),
    ] {
        app.fit = fit;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, height),
            )),
            ..Default::default()
        };
        let mut view = egui::Rect::NOTHING;
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                view = ui.available_rect_before_wrap();
                app.reader(ui);
            });
        });
        output.textures_delta.clear();
        let page = ctx
            .tessellate(output.shapes, output.pixels_per_point)
            .iter()
            .find_map(|item| match &item.primitive {
                egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id => {
                    Some(mesh.calc_bounds())
                }
                _ => None,
            })
            .expect("painted cover");
        assert_eq!(page.size(), Vec2::splat(256.0));
        assert_eq!(page.center().x, view.center().x);
        if view.height() < page.height() {
            assert_eq!(page.top(), view.top() + 2.0);
        } else {
            assert_eq!(page.center().y, view.center().y);
        }
    }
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
            allow_large: true,
            cancel: Default::default(),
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
                    requested_scaler: app.scaler.filter(),
                    downsampler: Some(app.scaler.filter()),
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
            let spread = rects[1].map_or(first, |second| first.union(second));
            let center = input.screen_rect.expect("test window").center();
            assert!((spread.center() - center).length() * pixel_ratio <= 1.0);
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
            allow_large: true,
            cancel: Default::default(),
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
        (labels["Comics folder"].left() - labels[books.to_string_lossy().as_ref()].left()).abs()
            < 2.0
    );
    let title = books.join("Issue.cbz");
    app.session_positions.insert(title.clone(), 3);
    let _ = render(&mut app, click(labels["Forget…"].center()));
    let labels = render(&mut app, Vec::new());
    assert!(labels.contains_key("Forget folder"));
    assert!(labels.contains_key("Forget and erase positions"));
    let _ = render(&mut app, click(labels["Cancel"].center()));
    assert!(app.confirm_forget.is_none());
    assert_eq!(app.last_page(&title), Some(3));
    assert_eq!(app.roots.as_slice(), std::slice::from_ref(&books));
    let labels = render(&mut app, Vec::new());
    let _ = render(&mut app, click(labels["Forget…"].center()));
    let labels = render(&mut app, Vec::new());
    let _ = render(
        &mut app,
        click(labels["Forget and erase positions"].center()),
    );
    assert_eq!(app.last_page(&title), None);
    assert!(title.exists());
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
    assert_eq!(app.roots.as_slice(), std::slice::from_ref(&books));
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
    let saved = state::load::<LibraryIndex>(&index_path).expect("load folders saved in Settings");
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
    assert!(labels.contains_key("Default downsampler"));
    let _ = render(&mut app, click(labels["Lanczos3"].center()));
    let menu = render(&mut app, Vec::new());
    let _ = render(&mut app, click(menu["Source"].center()));
    assert_eq!(
        app.settings()
            .expect("saved reader default")
            .reader
            .default_scaler,
        ReaderScaler::Source
    );
    let labels = render(&mut app, Vec::new());
    for bar in TopBar::ALL {
        assert!(labels[bar.label()].top() > labels["Skip unsupported media"].top());
    }
    assert!(labels[HIDE_BENCHMARK_LABEL].top() > labels[TopBar::Filename.label()].bottom());
    assert!(labels[HIDE_CONVERSION_LABEL].top() > labels[HIDE_BENCHMARK_LABEL].bottom());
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

    let _ = render(&mut app, click(labels["Settings"].center()));
    let dialog = render(&mut app, Vec::new());
    let _ = render(&mut app, click(dialog["Clear saved data…"].center()));
    let dialog = render(&mut app, Vec::new());
    let confirm = dialog["Clear saved data"];
    assert!(
        confirm.bottom() <= 420.0,
        "reset button is offscreen: {confirm:?}"
    );
    let _ = render(&mut app, click(confirm.center()));
    assert_eq!(app.settings().expect("reset settings"), Settings::default());
    assert!(!app.remember && app.progress.is_none());
    assert!(!index_path.exists() && !storage.join("progress.json").exists());
    assert_eq!(app.roots.as_slice(), std::slice::from_ref(&books));
    assert!(title.exists());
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
        .set_default_scaler(ReaderScaler::Filter(Scaler::Mitchell))
        .expect("save default scaler");
    let before = second.reader_layout();
    second.position.double = true;
    second.fit = Fit::Actual;
    second.zoom = 1.2;
    second.fullscreen = true;
    second.update_hidden_bars(|bars| bars.reader = true);
    second.preload = Preload::Twenty;
    second.scaler = ReaderScaler::Filter(Scaler::Hermite);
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
        default_scaler: ReaderScaler::Filter(Scaler::Mitchell),
        skip_unsupported_media: false,
    };
    assert_eq!(restarted.reader_layout(), expected);
    assert_eq!(restarted.fit, Fit::Width);
    assert_eq!(restarted.zoom, 1.0);
    assert_eq!(restarted.scaler, ReaderScaler::Filter(Scaler::Mitchell));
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
    let start = || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(path.clone()));
    let mut app = start();
    let defaults = app.benchmark.settings;
    assert_eq!(app.default_scaler, ReaderScaler::Filter(Scaler::Lanczos3));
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

fn choose_reader_option(ctx: &egui::Context, app: &mut ReaderApp, current: &str, label: &str) {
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
            .expect("reader option is visible")
    };
    let toolbar = render(app, Vec::new());
    render(app, click(choose_position(&toolbar, current)));
    let menu = render(app, Vec::new());
    render(app, click(choose_position(&menu, label)));
}

#[test]
fn reader_dropdown_choices_reset_on_the_next_comic() {
    let directory = tempfile::tempdir().expect("temporary settings");
    let path = directory.path().join("settings.json");
    let ctx = egui::Context::default();
    let mut app = ReaderApp::with_storage(&ctx, None, None, Some(path.clone()));
    let book = |name| {
        let folder = directory.path().join(name);
        std::fs::create_dir(&folder).expect("image folder");
        for page in ["1.png", "2.png"] {
            std::fs::write(folder.join(page), []).expect("indexable page");
        }
        OpenSource::Selected(folder)
    };
    app.open(&ctx, book("first"));
    finish_comic_open(&ctx, &mut app);
    app.fit = Fit::Width;
    app.zoom = 1.2;
    app.set_page(1);
    let select_source = |app: &mut ReaderApp| {
        choose_reader_option(&ctx, app, "Downsampler: Lanczos3", "Source");
        assert_eq!(app.cache_mode(), CacheMode::Native);
        let plan = app.page_plan(&ctx, Vec2::new(604.0, 404.0), 2);
        assert_eq!(plan.bounds, [plan.max_side; 2]);
    };
    choose_reader_option(&ctx, &mut app, "Downsampler: Lanczos3", "Mitchell");
    assert_eq!(app.scaler, ReaderScaler::Filter(Scaler::Mitchell));
    assert_eq!(
        app.page_plan(&ctx, Vec2::new(604.0, 404.0), 2).scaler,
        Scaler::Mitchell
    );
    app.reopen(&ctx);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.scaler, ReaderScaler::Filter(Scaler::Mitchell));
    app.open(&ctx, book("after-mitchell"));
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.scaler, ReaderScaler::Filter(Scaler::Lanczos3));
    app.set_page(1);
    select_source(&mut app);
    assert_eq!((app.fit, app.zoom, app.position.page), (Fit::Width, 1.2, 1));
    app.benchmark.compare();
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    app.set_library_view(&ctx, false);
    assert_eq!(app.cache_mode(), CacheMode::Native);
    choose_reader_option(&ctx, &mut app, "Downsampler: Source", "Lanczos3");
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    select_source(&mut app);
    app.open(&ctx, book("second"));
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    assert_eq!(app.scaler, ReaderScaler::Filter(Scaler::Lanczos3));
    assert!(!path.exists());

    app.set_default_scaler(ReaderScaler::Source)
        .expect("save Source");
    let saved = std::fs::read(&path).expect("read settings");
    choose_reader_option(&ctx, &mut app, "Downsampler: Source", "Triangle");
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    app.open(&ctx, book("after-triangle"));
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.cache_mode(), CacheMode::Native);
    app.benchmark.compare();
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    assert_eq!(std::fs::read(&path).expect("unchanged settings"), saved);
}

#[test]
fn changing_fit_in_the_toolbar_resets_zoom_without_saving() {
    let directory = tempfile::tempdir().expect("temporary settings");
    let path = directory.path().join("settings.json");
    let ctx = egui::Context::default();
    let mut app = ReaderApp::with_storage(&ctx, None, None, Some(path.clone()));
    app.fit = Fit::Actual;

    for (current, label, target) in [
        ("Actual size", "Fit page", Fit::Page),
        ("Fit page", "Fit width", Fit::Width),
        ("Fit width", "Actual size", Fit::Actual),
    ] {
        app.zoom = 0.58;
        choose_reader_option(&ctx, &mut app, current, label);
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
        assert_eq!(title_height.get(), 28.0, "width {width} {labels:?}");
        assert!(labels[APP_NAME].bottom() <= title_height.get());
        let scaler = labels["Downsampler: Lanczos3"];
        let benchmark_library = labels[BENCHMARK_LIBRARY_LABEL];
        let benchmark_reader = labels[BENCHMARK_READER_LABEL];
        assert!(
            scaler.right() <= width && scaler.bottom() <= file_row.top(),
            "width {width}, reader labels: {labels:?}"
        );
        assert!(benchmark_reader.right() <= width && benchmark_reader.bottom() <= file_row.top());
        assert!(
            labels["Fullscreen"].right() < scaler.left(),
            "scaler position at width {width}"
        );
        assert!((scaler.center().y - labels["Fullscreen"].center().y).abs() < 2.0);
        assert!(benchmark_library.right() < benchmark_reader.left());
        let conversion = labels["Conversion"];
        assert!(conversion.right() <= width && conversion.bottom() <= file_row.top());
        if width >= SINGLE_ROW_TITLE_WIDTH {
            assert!(conversion.left() > benchmark_reader.right());
            assert!((conversion.center().y - benchmark_reader.center().y).abs() < 2.0);
        }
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
            // The title bar reserves a drag region next to the caption buttons.
            let blank = egui::pos2(width - 90.0, title.y);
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
        .clear_saved(&ctx)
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
        default_scaler: ReaderScaler::Source,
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
    let new_app = || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(path.clone()));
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
    assert_eq!(app.default_scaler, ReaderScaler::Source);
    assert!(app.show_full_path);
    assert_eq!(app.sort, Sort::ModifiedNewest);
    app.clear_saved(&ctx)
        .expect("clear activity and preferences");
    assert_eq!(
        app.settings().expect("read reset settings"),
        Settings::default()
    );
    assert_eq!(app.reader_layout(), ReaderLayout::default());
    assert_eq!(app.sort, Sort::default());
    assert_eq!(app.cache_mode(), CacheMode::Viewport);
    assert_eq!(new_app().cache_mode(), CacheMode::Viewport);
    assert!(!storage.join("library.json").exists());
    assert!(!storage.join("progress.json").exists());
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
    let start = || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(config.clone()));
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
    let start = || ReaderApp::with_storage(&ctx, None, Some(storage.clone()), Some(config.clone()));
    let mut app = start();
    app.toggle_remember(true);
    app.toggle_progress(true).expect("enable progress saving");
    let mut stale = start();
    let progress = storage.join("progress.json");
    let old_progress = std::fs::read(&progress).expect("read saved progress");
    std::fs::remove_file(&progress).expect("replace progress file temporarily");
    std::fs::create_dir(&progress).expect("prevent file deletion");
    assert!(matches!(app.clear_saved(&ctx), Err(Error::CleanupPending)));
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

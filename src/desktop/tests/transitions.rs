use super::*;
use std::fs;

fn window(dir: &Path, ctx: &egui::Context) -> ReaderApp {
    ReaderApp::with_storage(
        ctx,
        None,
        Some(dir.join("data")),
        Some(dir.join("config/settings.json")),
    )
}

fn book(path: &Path) -> Comic {
    fs::create_dir_all(path).expect("test fixture");
    for n in 1..=4 {
        fs::write(path.join(format!("{n}.png")), []).expect("test fixture");
    }
    Comic::open(path).expect("test fixture")
}

#[test]
fn random_back_restores_each_visit_even_if_the_same_comic_was_read_again() {
    let dir = tempfile::tempdir().expect("temporary reader profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    let shelf = dir.path().join("shelf");
    let first = shelf.join("first");
    let second = shelf.join("second");
    book(&first);
    book(&second);
    app.select_path(&ctx, Pick::Library, shelf);
    finish_library_scan(&ctx, &mut app);
    app.open(&ctx, OpenSource::Selected(first.clone()));
    finish_comic_open(&ctx, &mut app);
    let press = |app: &mut ReaderApp, key| press_reader_key(&ctx, app, key, egui::Modifiers::NONE);
    app.set_page(1);
    press(&mut app, Key::R);
    press(&mut app, Key::E);
    assert_eq!(app.random_history.len(), 1, "busy Reader ignores Back");
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.comic.as_ref().expect("open comic").path, second);
    app.set_page(2);
    press(&mut app, Key::R);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.comic.as_ref().expect("open comic").path, first);
    app.set_page(3);

    press_reader_key(&ctx, &mut app, Key::E, egui::Modifiers::CTRL);
    app.set_library_view(&ctx, true);
    press(&mut app, Key::E);
    app.set_library_view(&ctx, false);
    assert_eq!(app.random_history.len(), 2);
    press(&mut app, Key::E);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.comic.as_ref().expect("open comic").path, second);
    assert!(matches!(app.open_source, Some(OpenSource::Library(_))));
    assert_eq!(app.position.page, 2);
    press(&mut app, Key::E);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.comic.as_ref().expect("open comic").path, first);
    assert!(matches!(app.open_source, Some(OpenSource::Selected(_))));
    assert_eq!(app.position.page, 1);
    press(&mut app, Key::E);
    assert!(app.open.is_none() && app.random_history.is_empty());
    assert!(!dir.path().join("data").exists());

    fs::remove_dir_all(&second).expect("remove second comic");
    press(&mut app, Key::R);
    finish_comic_open(&ctx, &mut app);
    assert!(app.failed_open.is_some());
    press(&mut app, Key::E);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.comic.as_ref().expect("open comic").path, first);
    assert_eq!(app.position.page, 1);
}

#[test]
fn random_history_is_bounded_and_respects_open_forget_and_clear() {
    let dir = tempfile::tempdir().expect("temporary reader profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    let shelf = dir.path().join("shelf");
    let first = shelf.join("first");
    let second = shelf.join("second");
    book(&first);
    book(&second);
    app.select_path(&ctx, Pick::Library, shelf.clone());
    finish_library_scan(&ctx, &mut app);
    app.open(&ctx, OpenSource::Selected(first.clone()));
    finish_comic_open(&ctx, &mut app);
    for _ in 0..6 {
        app.open_random_comic(&ctx);
        finish_comic_open(&ctx, &mut app);
    }
    assert_eq!(app.random_history.len(), 5);
    for expected in [&second, &first, &second, &first, &second] {
        press_reader_key(&ctx, &mut app, Key::E, egui::Modifiers::NONE);
        finish_comic_open(&ctx, &mut app);
        assert_eq!(&app.comic.as_ref().expect("open comic").path, expected);
    }
    press_reader_key(&ctx, &mut app, Key::E, egui::Modifiers::NONE);
    assert!(app.open.is_none() && app.random_history.is_empty());
    app.open_random_comic(&ctx);
    finish_comic_open(&ctx, &mut app);
    app.open(&ctx, OpenSource::Selected(first));
    finish_comic_open(&ctx, &mut app);
    assert!(app.random_history.is_empty());
    app.open_random_comic(&ctx);
    finish_comic_open(&ctx, &mut app);
    app.clear_saved(&ctx).expect("clear saved data");
    assert!(app.random_history.is_empty());
    app.open_random_comic(&ctx);
    finish_comic_open(&ctx, &mut app);
    assert_eq!(app.random_history.len(), 1);
    app.forget_folder(&ctx, &shelf);
    assert!(app.random_history.is_empty());
}

#[test]
fn second_opt_in_preserves_first_windows_library() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let ctx = egui::Context::default();
    let (mut first, mut second) = (window(root, &ctx), window(root, &ctx));
    let path = root.join("shelf");
    fs::create_dir(&path).expect("test fixture");
    first.select_path(&ctx, Pick::Library, path.clone());
    finish_library_scan(&ctx, &mut first);
    first.toggle_remember(true);
    let saved = || {
        state::load::<LibraryIndex>(&root.join("data/library.json"))
            .expect("test fixture")
            .roots
    };
    assert!(saved().contains(&path));
    second.toggle_remember(true);
    assert!(saved().contains(&path), "previously saved folder lost");
}

#[test]
fn second_opt_in_preserves_first_windows_progress() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let ctx = egui::Context::default();
    let (mut first, mut second) = (window(root, &ctx), window(root, &ctx));
    let path = root.join("book");
    first.show_comic(book(&path));
    first.set_page(2);
    first.toggle_progress(true).expect("test fixture");
    let saved = || {
        state::load::<ReadingProgress>(&root.join("data/progress.json"))
            .expect("test fixture")
            .pages
    };
    assert_eq!(saved().get(&path), Some(&2));
    assert!(matches!(
        second.toggle_progress(true),
        Err(Error::PreferencesChanged)
    ));
    assert_eq!(saved().get(&path), Some(&2));
}

#[test]
fn non_utf8_title_does_not_block_valid_progress() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let ctx = egui::Context::default();
    let mut app = window(root, &ctx);
    app.toggle_progress(true).expect("test fixture");
    let unusual = root.join(std::ffi::OsString::from_vec(vec![b'A', 0xff]));
    let normal = root.join("normal");
    app.show_comic(book(&unusual));
    app.set_page(1);
    app.flush_progress().expect("save valid paths");
    app.show_comic(book(&normal));
    app.set_page(2);
    app.flush_progress().expect("save valid paths");
    let saved =
        state::load::<ReadingProgress>(&root.join("data/progress.json")).expect("test fixture");
    assert_eq!(saved.pages.get(&normal), Some(&2));
    assert_eq!(saved.pages.len(), 1);
    assert_eq!(app.last_page(&unusual), Some(1));
}

#[test]
fn holding_escape_only_reveals_bars_in_benchmark() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    app.benchmark.compare();
    app.hidden_bars = HiddenBars::ALL;
    for repeat in [false, true] {
        let events = vec![egui::Event::Key {
            key: Key::Escape,
            physical_key: Some(Key::Escape),
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::NONE,
        }];
        let mut output = ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| app.shortcuts(ui.ctx()),
        );
        output.textures_delta.clear();
        assert_eq!(app.hidden_bars, HiddenBars::default());
        assert!(app.benchmark.is_comparing(), "repeated key left comparison");
    }
}

#[test]
fn background_comic_keeps_progress_while_benchmark_changes_media_filter() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let path = root.join("mixed");
    fs::create_dir(&path).expect("test fixture");
    fs::write(path.join("2.mp4"), []).expect("test fixture");
    let ctx = egui::Context::default();
    let mut app = window(root, &ctx);
    app.set_library_view(&ctx, false);
    app.show_comic(book(&path));
    app.set_page(4);
    app.toggle_progress(true).expect("test fixture");
    assert_eq!(app.last_page(&path), Some(3));
    app.benchmark.compare();
    app.set_skip_unsupported_media(true).expect("test fixture");
    app.flush_progress().expect("test fixture");
    let saved =
        state::load::<ReadingProgress>(&root.join("data/progress.json")).expect("test fixture");
    assert_eq!(saved.pages.get(&path), Some(&3));
}

#[test]
fn page_turns_source_mapping_spreads_and_edges() {
    let root = tempfile::tempdir().expect("temporary profile");
    for n in 0..=8 {
        let name = if [1, 3, 4, 7].contains(&n) {
            format!("{n}.png")
        } else {
            format!("{n}.mp4")
        };
        fs::write(root.path().join(name), []).expect("test fixture");
    }
    let mut comic = Comic::open(root.path()).expect("test fixture");
    for skip in [false, true] {
        comic.set_skip_unsupported_media(skip);
        let count = comic.page_count();
        for double in [false, true] {
            let mut pos = Position { page: 0, double };
            let mut seen = vec![];
            loop {
                let visible = pos.pages(count);
                for &i in &visible {
                    assert!(i < count);
                    assert_eq!(comic.index_for_source_page(comic.source_page(i)), i);
                    let saved = comic.saved_page(i);
                    assert_eq!(comic.saved_page(comic.index_for_saved_page(saved)), saved);
                }
                seen.extend(visible);
                let prev = pos;
                pos.next(count);
                if pos.page == prev.page {
                    break;
                }
                let mut back = pos;
                back.previous(count);
                assert_eq!(back.page, prev.page);
            }
            assert_eq!(seen, (0..count).collect::<Vec<usize>>());
        }
    }
}

#[test]
fn late_page_error_cannot_poison_new_open() {
    let root = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(root.path(), &ctx);
    let (tx, rx) = mpsc::channel();
    app.pages = Some(PageJob {
        allow_large: true,
        cancel: Default::default(),
        generation: app.generation,
        index: 2,
        target: RasterTarget::Fit([100; 2]),
        mode: app.cache_mode(),
        job: Job(rx),
    });
    let new = root.path().join("new");
    drop(book(&new));
    app.open(&ctx, OpenSource::Selected(new));
    tx.send(Err(Error::DecoderReply)).expect("test fixture");
    app.poll_page(&ctx, PAGE_CACHE_BYTES);
    assert!(app.page_failure.is_none() && app.textures.is_empty());
    app.open
        .take()
        .expect("open job")
        .0
        .recv_timeout(Duration::from_secs(5))
        .expect("opening completed")
        .1
        .expect("new comic");
}

#[test]
fn navigation_between_nonempty_pages() {
    for count in (1..=101).chain([999, 1000, 9999, 10000]) {
        for double in [false, true] {
            let mut p = Position { page: 0, double };
            let mut seen = Vec::new();
            loop {
                let start = p.page;
                let pages = p.pages(count);
                assert!(!pages.is_empty() && pages.iter().all(|&x| x < count));
                for &page in &pages {
                    let mut q = p;
                    q.set(page, count);
                    assert_eq!(q.page, p.page);
                }
                seen.extend(pages);
                p.next(count);
                if start == p.page {
                    break;
                }
                let mut q = p;
                q.previous(count);
                assert_eq!(q.page, start);
            }
            assert_eq!(seen, (0..count).collect::<Vec<_>>());
        }
    }
}

#[test]
fn clear_saved_restores_live_defaults_and_keeps_the_current_comic_open() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let ctx = egui::Context::default();
    let mut app = window(root, &ctx);
    app.edit_settings(|settings| {
        settings.reader = ReaderLayout {
            manga: true,
            two_pages: true,
            default_fit: Fit::Width,
            fullscreen: true,
            hidden_bars: HiddenBars::ALL,
            preload: Preload::Off,
            default_scaler: ReaderScaler::Source,
            skip_unsupported_media: true,
        };
        settings.library.columns = BTreeSet::from([LibraryColumn::Name]);
        settings.library.sort = Sort::NameDescending;
        settings.library.view = LibraryView::Thumbnails;
        settings.privacy.thumbnail_view_enabled = true;
        settings.privacy.show_full_path = true;
        settings.benchmark.disabled = true;
        settings.benchmark.middle = Scaler::Mitchell;
        settings.benchmark.right = Scaler::Hermite;
        settings.conversion.disabled = true;
        Ok(())
    })
    .expect("set preferences");
    app = window(root, &ctx);
    let shelf = root.join("shelf");
    let path = shelf.join("first");
    let comic = book(&path);
    book(&shelf.join("second"));
    app.select_path(&ctx, Pick::Library, shelf.clone());
    finish_library_scan(&ctx, &mut app);
    app.toggle_remember(true);
    app.set_startup_folder(Some(shelf.clone()))
        .expect("select folder");
    app.set_library_view(&ctx, false);
    app.show_comic(comic);
    app.set_page(1);
    app.zoom = 1.5;
    app.toggle_progress(true).expect("save position");
    assert_ne!(app.entries[0].path, path);
    app.clear_saved(&ctx).expect("reset everything");
    assert_eq!(
        app.settings().expect("read reset settings"),
        Settings::default()
    );
    assert_eq!(app.reader_layout(), ReaderLayout::default());
    assert_eq!(app.fit, Fit::Page);
    assert_eq!(app.zoom, DEFAULT_ZOOM);
    assert_eq!(app.scaler, ReaderScaler::default());
    assert_eq!(app.benchmark.settings, BenchmarkSettings::default());
    assert!(!app.conversion.settings.disabled);
    assert!(!app.thumbnail_view_enabled && !app.show_full_path);
    assert_eq!(app.library_columns, default_columns());
    assert_eq!(app.library_layout, LibraryView::List);
    assert_eq!(app.sort, Sort::default());
    assert!(app.folder.is_none() && app.startup_folder.is_none());
    assert_eq!(app.roots, [shelf]);
    assert_eq!(app.entries[0].path, path);
    assert_eq!(app.comic.as_ref().expect("comic stays open").path, path);
    assert_eq!(app.position.page, 1);
    assert_eq!(app.last_page(&path), None);
    let restarted = window(root, &ctx);
    assert!(restarted.roots.is_empty() && restarted.progress.is_none());
    assert_eq!(restarted.reader_layout(), app.reader_layout());
}

#[test]
fn reset_only_removes_saved_data_after_defaults_can_be_committed() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let ctx = egui::Context::default();
    let mut app = window(root, &ctx);
    app.toggle_remember(true);
    app.toggle_progress(true).expect("save progress");
    let config = root.join("config/settings.json");
    let library = root.join("data/library.json");
    let progress = root.join("data/progress.json");
    fs::remove_file(&config).expect("remove settings");
    fs::create_dir(&config).expect("block replacement");
    assert!(app.clear_saved(&ctx).is_err());
    assert!(app.remember && app.progress.is_some());
    assert!(library.is_file() && progress.is_file());

    fs::remove_dir(&config).expect("unblock replacement");
    fs::write(&config, b"{").expect("unreadable settings");
    let mut reopened = window(root, &ctx);
    assert!(reopened.notice.is_some());
    assert!(library.is_file() && progress.is_file());
    reopened.clear_saved(&ctx).expect("recover without parsing");
    assert!(!library.exists() && !progress.exists());
    assert_eq!(
        reopened.settings().expect("repaired file"),
        Settings::default()
    );
    assert!(window(root, &ctx).notice.is_none());
}

#[test]
fn completed_progress_write_cannot_restore_data_after_clear() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let root = dir.path();
    let ctx = egui::Context::default();
    let mut app = window(root, &ctx);
    app.show_comic(book(&root.join("book")));
    app.toggle_progress(true).expect("enable saves");
    app.set_page(2);
    app.progress_due = Some(Instant::now());
    app.poll_progress(&ctx);
    let deadline = Instant::now() + Duration::from_secs(5);
    let path = root.join("data/progress.json");
    while state::load::<ReadingProgress>(&path)
        .expect("read progress")
        .pages
        .get(&root.join("book"))
        != Some(&2)
    {
        assert!(Instant::now() < deadline, "waiting for write");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(app.progress_write.is_some());
    app.clear_saved(&ctx).expect("clear data");
    app.flush_progress().expect("handle late reply");
    assert!(!path.exists());
    assert!(app.progress.is_none());
    assert!(app.pending_progress.is_empty());
}

#[test]
fn non_utf8_roots_stay_in_session_and_do_not_block_valid_updates() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    let unusual = dir.path().join(std::ffi::OsString::from_vec(vec![0xff]));
    let normal = dir.path().join("comics");
    app.roots = vec![unusual.clone(), normal.clone()];
    app.toggle_remember(true);
    assert!(app.remember);
    assert_eq!(app.roots.len(), 2);
    assert_eq!(app.index.roots, [normal]);
    assert!(matches!(
        app.set_startup_folder(Some(unusual.clone())),
        Err(Error::PathEncoding)
    ));
    app.roots.pop();
    app.update_index().expect("save changes");
    assert!(app.index.roots.is_empty());
    app.show_comic(book(&unusual));
    app.set_page(1);
    app.toggle_progress(true)
        .expect("enable with a session-only path");
    assert_eq!(app.last_page(&unusual), Some(1));
    assert!(
        app.progress
            .as_ref()
            .expect("active store")
            .pages
            .is_empty()
    );
}

#[test]
fn stale_opt_out_cannot_erase_replacement_files() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let start = || window(dir.path(), &ctx);
    let mut app = start();
    app.toggle_remember(true);
    app.toggle_progress(true).expect("enable progress");
    let mut stale = start();
    app.toggle_remember(false);
    app.toggle_progress(false).expect("disable progress");
    app.toggle_remember(true);
    app.toggle_progress(true).expect("new progress");
    stale.toggle_remember(false);
    assert!(matches!(
        stale.toggle_progress(false),
        Err(Error::PreferencesChanged)
    ));
    let fresh = start();
    assert!(fresh.remember);
    assert_eq!(fresh.index.revision, app.index.revision);
    assert_eq!(
        fresh.progress.expect("saved progress").revision,
        app.progress.expect("active progress").revision
    );
}

#[test]
fn changes_in_library_keep_the_hidden_readers_page_mapping() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let path = dir.path().join("mixed");
    fs::create_dir(&path).expect("comic directory");
    fs::write(path.join("2.mp4"), []).expect("video placeholder");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    app.set_library_view(&ctx, false);
    app.show_comic(book(&path));
    app.set_page(3);
    app.set_library_view(&ctx, true);
    app.set_skip_unsupported_media(true).expect("change filter");
    assert_eq!(app.last_page(&path), Some(2));
    app.set_library_view(&ctx, false);
    app.step(true);
    assert_eq!(app.last_page(&path), Some(3));
    app.show_comic(book(&path));
    assert_eq!(app.jump, 5);
    assert_eq!(app.position.page, 3);
}

#[test]
fn erasing_a_folder_filters_queued_and_in_flight_writes_and_preserves_shared_titles() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    let shelf = dir.path().join("shelf");
    let nested = shelf.join("kept");
    let archived = dir.path().join("shelf-archive");
    let deleted = shelf.join("issue.cbz");
    let shared = nested.join("issue.cbz");
    let sibling = archived.join("issue.cbz");
    app.roots = vec![shelf.clone(), nested.clone(), archived.clone()];
    app.toggle_remember(true);
    app.toggle_progress(true).expect("enable progress");
    app.session_positions.extend([
        (deleted.clone(), 1),
        (shared.clone(), 2),
        (sibling.clone(), 3),
    ]);
    app.pending_progress = app.session_positions.clone();
    app.progress_due = Some(Instant::now());
    app.poll_progress(&ctx);
    assert!(app.progress_write.is_some());
    app.pending_progress.insert(deleted.clone(), 4);
    app.pending_progress.insert(shared.clone(), 5);
    app.progress_due = Some(Instant::now());
    app.erase_folder_positions(&shelf).expect("erase history");
    app.forget_folder(&ctx, &shelf);
    assert!(app.progress_write.is_none());
    assert_eq!(app.last_page(&deleted), None);
    assert_eq!(app.last_page(&shared), Some(5));
    assert_eq!(app.last_page(&sibling), Some(3));
    app.flush_progress().expect("save other edits");
    let saved = state::load::<ReadingProgress>(&dir.path().join("data/progress.json"))
        .expect("progress after deletion");
    assert_eq!(saved.pages, BTreeMap::from([(shared, 5), (sibling, 3)]));
    assert_eq!(app.index.roots, [nested, archived]);
}

#[test]
fn older_windows_cannot_restore_erased_positions_or_erase_newer_data() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let start = || window(dir.path(), &ctx);
    let mut first = start();
    let shelf = dir.path().join("library");
    let title = shelf.join("issue");
    first.roots.push(shelf.clone());
    first.toggle_progress(true).expect("enable progress");
    let mut stale = start();
    let mut writer = start();
    writer.show_comic(book(&title));
    writer.set_page(1);
    first
        .erase_folder_positions(&shelf)
        .expect("erase including queued history");
    writer
        .flush_progress()
        .expect("drop edits from older revision");
    assert_eq!(start().last_page(&title), None);
    first.show_comic(book(&title));
    first.set_page(2);
    first.flush_progress().expect("save a new reading position");
    stale.roots.push(shelf.clone());
    assert!(matches!(
        stale.erase_folder_positions(&shelf),
        Err(Error::PreferencesChanged)
    ));
    assert_eq!(start().last_page(&title), Some(2));
}

#[test]
fn session_erasure_never_creates_files_and_plain_forget_keeps_history() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    let root = dir.path().join("images");
    app.roots.push(root.clone());
    app.session_positions.insert(root.clone(), 2);
    app.forget_folder(&ctx, &root);
    assert_eq!(app.last_page(&root), Some(2));
    app.roots.push(root.clone());
    app.erase_folder_positions(&root).expect("session erasure");
    app.forget_folder(&ctx, &root);
    assert_eq!(app.last_page(&root), None);
    assert!(!dir.path().join("data").exists());
    assert!(!dir.path().join("config").exists());
    app.toggle_progress(true).expect("enable progress");
    app.show_comic(book(&root));
    app.set_page(3);
    app.roots.push(root.clone());
    app.forget_folder(&ctx, &root);
    app.flush_progress().expect("save position");
    assert_eq!(window(dir.path(), &ctx).last_page(&root), Some(3));
}

#[test]
fn stale_folder_list_cannot_erase_positions_in_newly_added_subfolder() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    let shelf = dir.path().join("shelf");
    let nested = shelf.join("nested");
    let title = nested.join("title");
    app.show_comic(book(&title));
    app.set_page(2);
    app.roots.push(shelf.clone());
    app.toggle_remember(true);
    app.toggle_progress(true).expect("enable progress");
    let mut stale = window(dir.path(), &ctx);
    finish_library_scan(&ctx, &mut stale);
    app.roots.push(nested);
    app.update_index().expect("add another root");
    assert!(matches!(
        stale.erase_folder_positions(&shelf),
        Err(Error::PreferencesChanged)
    ));
    assert_eq!(stale.last_page(&title), Some(2));
    let saved = state::load::<ReadingProgress>(&dir.path().join("data/progress.json"))
        .expect("read saved position");
    assert_eq!(saved.pages[&title], 2);
}

#[test]
fn deferred_preloads_never_hide_visible_pages_or_block_the_next_preload() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let viewport = Vec2::new(1920.0, 1080.0);
    for preload in [
        Preload::Five,
        Preload::Ten,
        Preload::Twenty,
        Preload::EntireComic,
    ] {
        let mut app = window(dir.path(), &ctx);
        app.set_library_view(&ctx, false);
        app.show_comic(book(&dir.path().join("mixed")));
        app.preload = preload;
        // A completed first page lets the queue advance to page 2.
        app.textures.insert(0, Rendered::Error(Error::Image));
        app.queue_pages(&ctx, viewport);
        let job = app.pages.as_mut().expect("background request");
        assert_eq!(job.index, 1);
        let (tx, rx) = mpsc::channel();
        job.job = Job(rx);
        tx.send(Err(Error::LargeImage)).expect("size probe");
        app.poll_page(&ctx, PAGE_CACHE_BYTES);
        assert!(app.page_failure.is_none());
        assert!(!app.textures.contains_key(&1));
        assert!(app.deferred_pages.contains(&1));
        app.queue_pages(&ctx, viewport);
        assert_eq!(app.pages.take().expect("preload after large page").index, 2);
        app.set_page(1);
        app.queue_pages(&ctx, viewport);
        assert_eq!(app.pages.take().expect("visible large page").index, 1);
        app.set_page(2);
        app.textures.insert(2, Rendered::Error(Error::Image));
        app.textures.insert(3, Rendered::Error(Error::Image));
        app.queue_pages(&ctx, viewport);
        assert_eq!(app.pages.take().expect("backward preload").index, 1);
        app.set_page(3);
        app.queue_pages(&ctx, viewport);
        assert!(app.pages.is_none(), "distant large page stays deferred");
        app.open(&ctx, OpenSource::Selected(dir.path().join("mixed")));
        assert!(app.deferred_pages.is_empty());
        let _ = app
            .open
            .take()
            .expect("reopen")
            .0
            .recv_timeout(Duration::from_secs(5))
            .expect("reopen finished");
    }
}

#[test]
fn foreground_can_claim_a_page_while_the_preload_probe_finishes() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    app.set_library_view(&ctx, false);
    app.show_comic(book(&dir.path().join("comic")));
    let (tx, rx) = mpsc::channel();
    app.pages = Some(PageJob {
        allow_large: true,
        cancel: Default::default(),
        generation: app.generation,
        index: 2,
        mode: app.cache_mode(),
        target: RasterTarget::Fit([1920, 1080]),
        job: Job(rx),
    });
    app.position.double = true;
    app.set_page(1);
    assert_eq!(app.visible_pages(), [1, 2]);
    app.textures.insert(1, Rendered::Error(Error::Image));
    tx.send(Err(Error::LargeImage))
        .expect("defer now-visible page");
    app.poll_page(&ctx, PAGE_CACHE_BYTES);
    assert!(app.page_failure.is_none());
    app.queue_pages(&ctx, Vec2::new(1920., 1080.));
    assert_eq!(app.pages.as_ref().expect("second visible page").index, 2);
}

#[test]
fn a_regular_preload_yields_only_to_a_missing_visible_page() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let viewport = Vec2::new(1920.0, 1080.0);
    for double in [false, true] {
        let mut app = window(dir.path(), &ctx);
        app.set_library_view(&ctx, false);
        app.show_comic(book(&dir.path().join("comic")));
        app.position.double = double;
        app.textures.insert(0, Rendered::Error(Error::Image));
        app.textures.insert(2, Rendered::Error(Error::Image));
        app.textures.insert(3, Rendered::Error(Error::Image));
        app.queue_pages(&ctx, viewport);
        let job = app.pages.as_mut().expect("preload page 2");
        assert_eq!(job.index, 1);
        assert!(!job.allow_large);
        let (tx, rx) = mpsc::channel();
        job.job = Job(rx);
        let cancel = job.cancel.clone();
        app.set_page(1);
        app.queue_pages(&ctx, viewport);
        assert!(!cancel.is_cancelled(), "keep the requested page or spread");
        app.set_page(3);
        app.queue_pages(&ctx, viewport);
        assert!(!cancel.is_cancelled(), "the destination is cached");
        app.textures.remove(&3);
        app.queue_pages(&ctx, viewport);
        assert!(cancel.is_cancelled(), "make room for the visible page");
        tx.send(Err(Error::PreloadCancelled)).expect("interrupted");
        app.poll_page(&ctx, PAGE_CACHE_BYTES);
        assert!(app.page_failure.is_none());
        assert!(!app.deferred_pages.contains(&1));
        assert!(!app.textures.contains_key(&1));
        assert!(app.textures.contains_key(&0));
        app.queue_pages(&ctx, viewport);
        assert_eq!(app.pages.as_ref().expect("requested page").index, 3);
    }
}

#[test]
fn preparing_an_oversized_neighbor_keeps_a_turn_and_yields_to_a_jump() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let viewport = Vec2::new(1920.0, 1080.0);
    for double in [false, true] {
        let mut app = window(dir.path(), &ctx);
        app.set_library_view(&ctx, false);
        app.show_comic(book(&dir.path().join("comic")));
        app.position.double = double;
        app.textures.insert(0, Rendered::Error(Error::Image));
        app.textures.insert(2, Rendered::Error(Error::Image));
        app.deferred_pages.insert(1);
        if double {
            app.textures.insert(3, Rendered::Error(Error::Image));
        }
        app.queue_pages(&ctx, viewport);
        let job = app.pages.as_mut().expect("preload oversized page 2");
        assert_eq!(job.index, 1);
        let (tx, rx) = mpsc::channel();
        job.job = Job(rx);
        let cancel = job.cancel.clone();
        app.set_page(1);
        app.queue_pages(&ctx, viewport);
        assert!(!cancel.is_cancelled(), "finish the visible page");
        app.textures.remove(&3);
        app.set_page(3);
        app.queue_pages(&ctx, viewport);
        assert!(cancel.is_cancelled(), "yield to the new page");
        tx.send(Err(Error::LargeImage)).expect("cancelled reply");
        app.poll_page(&ctx, PAGE_CACHE_BYTES);
        assert!(app.page_failure.is_none());
        assert!(!app.textures.contains_key(&1));
        app.queue_pages(&ctx, viewport);
        assert_eq!(app.pages.as_ref().expect("foreground request").index, 3);
    }
}

#[test]
fn leaving_reader_or_turning_off_preload_stops_large_speculation() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let viewport = Vec2::new(1920.0, 1080.0);
    for action in ["off", "library", "benchmark", "open"] {
        let mut app = window(dir.path(), &ctx);
        app.set_library_view(&ctx, false);
        let path = dir.path().join(action);
        app.show_comic(book(&path));
        app.textures.insert(0, Rendered::Error(Error::Image));
        app.textures.insert(2, Rendered::Error(Error::Image));
        app.deferred_pages.insert(1);
        app.queue_pages(&ctx, viewport);
        let job = app.pages.as_ref().expect("preload oversized page");
        assert_eq!(job.index, 1);
        let cancel = job.cancel.clone();
        match action {
            "off" => {
                app.preload = Preload::Off;
                app.queue_pages(&ctx, viewport);
                app.pages = None;
                app.queue_pages(&ctx, viewport);
                assert!(app.pages.is_none());
            }
            "library" => app.set_library_view(&ctx, true),
            "benchmark" => app.browse_benchmark(&ctx),
            "open" => app.open(&ctx, OpenSource::Selected(path)),
            _ => unreachable!(),
        }
        assert!(cancel.is_cancelled(), "{action}");
    }
}

#[test]
fn blocked_ordinary_preload_does_not_starve_the_next_large_page() {
    let dir = tempfile::tempdir().expect("temporary profile");
    let ctx = egui::Context::default();
    let mut app = window(dir.path(), &ctx);
    app.set_library_view(&ctx, false);
    app.show_comic(book(&dir.path().join("comic")));
    let viewport = Vec2::new(1920.0, 1080.0);
    app.plan = app.page_plan(&ctx, viewport, 4);
    app.textures.insert(0, Rendered::Error(Error::Image));
    app.deferred_pages.insert(1);
    app.preload_blocked = Some((2, PAGE_CACHE_BYTES + 1));
    app.queue_pages(&ctx, viewport);
    assert_eq!(
        app.pages.take().expect("adjacent page gets a chance").index,
        1
    );
    app.preload_blocked = Some((1, PAGE_CACHE_BYTES + 1));
    app.queue_pages(&ctx, viewport);
    assert!(app.pages.is_none(), "do not cycle between blocked pages");
}

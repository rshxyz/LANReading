use image::{
    ImageFormat, Rgba, RgbaImage,
    imageops::{FilterType, resize},
};
use lanreading::{
    APP_ID, Error,
    comic::{Comic, MAX_ARCHIVE_ENTRIES, MAX_PAGE_BYTES, RasterTarget, Scaler},
    decoder::{DecoderLimit, PageCancel},
    library::{Sort, browse_directory, scan, sort},
    reading::Position,
    state::{self, LibraryIndex, ReadingProgress},
};
use std::{
    fs::{self, FileTimes},
    io::{Cursor, Write},
    path::Path,
    process::Command,
    time::{Duration, UNIX_EPOCH},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn decoder() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_lanreading-decoder"))
}

fn open(path: &Path) -> lanreading::Result<Comic> {
    Comic::open_with_decoder(path, decoder())
}

fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    RgbaImage::from_pixel(width, height, Rgba(color))
        .write_to(&mut output, ImageFormat::Png)
        .expect("test image should encode");
    output.into_inner()
}

fn archive(path: &Path, files: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(fs::File::create(path).expect("create test archive"));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in files {
        zip.start_file(*name, options).expect("start test entry");
        zip.write_all(bytes).expect("write test entry");
    }
    zip.finish().expect("finish test archive");
}

#[test]
fn file_browser_lists_real_folders_and_supported_archives() {
    let root = tempfile::tempdir().expect("create browser fixture");
    for name in ["Shelf 10", "Shelf 2", ".hidden"] {
        fs::create_dir(root.path().join(name)).expect("create directory");
    }
    for name in ["Manga 10.zip", "Manga 2.CBZ", "page.png", ".hidden.cbz"] {
        fs::write(root.path().join(name), []).expect("create file");
    }
    std::os::unix::fs::symlink("Shelf 2", root.path().join("Symlinked folder"))
        .expect("create directory symlink");
    std::os::unix::fs::symlink("Manga 2.CBZ", root.path().join("Symlinked comic.cbz"))
        .expect("create archive symlink");

    let listing = browse_directory(root.path(), true).expect("list directories and archives");
    let listed: Vec<_> = listing
        .entries
        .iter()
        .map(|entry| {
            (
                entry.name.to_str().expect("expected fixture name"),
                entry.is_directory,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("Shelf 2", true),
            ("Shelf 10", true),
            ("Manga 2.CBZ", false),
            ("Manga 10.zip", false)
        ]
    );
    assert!(!listing.truncated);
    let folders = browse_directory(root.path(), false).expect("list directories only");
    assert_eq!(folders.entries.len(), 2);
    assert!(folders.entries.iter().all(|entry| entry.is_directory));
    assert!(matches!(
        browse_directory(Path::new("relative"), true),
        Err(Error::UnsafePath)
    ));
}

#[test]
fn file_browser_bounds_a_directory_listing() {
    let root = tempfile::tempdir().expect("create browser fixture");
    for index in 0..4_097 {
        fs::write(root.path().join(format!("{index}.cbz")), []).expect("create archive entry");
    }
    let listing = browse_directory(root.path(), true).expect("browse large directory");
    assert!(listing.truncated);
    assert!(!listing.entries.is_empty());
    assert!(listing.entries.len() <= 4_096);
}

#[test]
fn opens_deflated_cbz_in_natural_order_without_extracting_pages() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("Sample.CBZ");
    let red = png(7, 5, [255, 0, 0, 255]);
    let blue = png(5, 7, [0, 0, 255, 255]);
    archive(
        &path,
        &[
            ("pages/10.PNG", &blue),
            ("pages/2.png", &red),
            ("ComicInfo.xml", b"metadata"),
        ],
    );

    let comic = open(&path).expect("open comic");
    assert_eq!(comic.page_count(), 2);
    assert_eq!(
        comic.read_page(0).expect("decode first page").dimensions(),
        (7, 5)
    );
    let fitted = comic
        .read_page_fitted(0, [4, 3])
        .expect("resize archive page");
    assert_eq!(fitted.original, [7, 5]);
    assert_eq!(fitted.pixels.dimensions(), (4, 2));
    assert_eq!(
        comic
            .read_page(1)
            .expect("decode second page")
            .get_pixel(0, 0)
            .0,
        [0, 0, 255, 255]
    );
    assert_eq!(
        fs::read_dir(root.path()).expect("check directory").count(),
        1
    );
}

#[test]
fn mixed_media_retains_source_page_numbers_in_archives_and_folders() {
    let root = tempfile::tempdir().expect("create mixed-media fixture");
    let folder = root.path().join("images");
    fs::create_dir(&folder).expect("create image folder");
    let path = root.path().join("mixed.cbz");
    let first = png(4, 6, [150, 65, 25, 255]);
    let third = png(6, 4, [25, 65, 150, 255]);
    let files: [(&str, &[u8]); 5] = [
        ("3.png", &third),
        ("ComicInfo.xml", b"metadata"),
        ("2.gif", b"skipped media"),
        ("4.png", &first),
        ("1.png", &first),
    ];
    archive(&path, &files);
    for (name, bytes) in files {
        fs::write(folder.join(name), bytes).expect("write image-folder entry");
    }

    for source in [&path, &folder] {
        let mut comic = open(source).expect("open mixed-media comic");
        assert_eq!(comic.source_page_count(), 4);
        assert_eq!(comic.page_count(), 3);
        assert_eq!((comic.source_page(0), comic.source_page(1)), (0, 2));
        assert_eq!(comic.index_for_source_page(1), 1);
        assert_eq!(
            comic.read_page(1).expect("decode page 3").dimensions(),
            (6, 4)
        );
        comic.set_skip_unsupported_media(false);
        assert_eq!(comic.page_count(), 4);
        assert!(matches!(comic.read_page(1), Err(Error::UnsupportedPage)));
        assert_eq!(comic.index_for_saved_page(1), 2);
        assert_eq!(comic.saved_page(2), 1);
    }

    archive(&path, &[("video.mp4", b"skipped media")]);
    assert!(matches!(open(&path), Err(Error::Empty)));
}

#[test]
fn cover_skips_leading_unsupported_media_and_keeps_its_own_bounds() {
    let root = tempfile::tempdir().expect("fixture");
    let folder = root.path().join("images");
    fs::create_dir(&folder).expect("image folder");
    let path = root.path().join("mixed.cbz");
    let page = png(384, 256, [25, 65, 150, 255]);
    let files: [(&str, &[u8]); 2] = [("1.mp4", b"unsupported"), ("2.png", &page)];
    archive(&path, &files);
    for (name, bytes) in files {
        fs::write(folder.join(name), bytes).expect("write fixture");
    }
    for source in [&path, &folder] {
        let mut comic = open(source).expect("mixed comic");
        for skip in [false, true] {
            comic.set_skip_unsupported_media(skip);
            let cover = comic.read_cover().expect("first supported image");
            assert_eq!(cover.original, [384, 256]);
            assert_eq!(cover.pixels.dimensions(), (192, 128));
            assert_eq!(cover.downsampler, Some(Scaler::Triangle));
        }
    }
}

#[test]
fn viewport_fits_comic_pages_and_exempts_tall_strips() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("mixed.cbz");
    let page = RgbaImage::from_fn(60, 80, |x, y| {
        let ink = if (x + y / 3) % 9 < 3 { 0 } else { 255 };
        Rgba([ink, ink, ink, 255])
    });
    let mut page_png = Cursor::new(Vec::new());
    page.write_to(&mut page_png, ImageFormat::Png)
        .expect("encode patterned comic page");
    let strip = png(40, 120, [0, 0, 255, 255]);
    archive(&path, &[("1.png", page_png.get_ref()), ("2.png", &strip)]);
    let comic = open(&path).expect("open mixed archive");
    let viewport = RasterTarget::Viewport {
        bounds: [32; 2],
        max_side: 128,
        scaler: Scaler::Triangle,
    };
    let mut outputs = Vec::new();
    for scaler in [
        Scaler::Triangle,
        Scaler::Hermite,
        Scaler::Mitchell,
        Scaler::CatmullRom,
        Scaler::Lanczos3,
    ] {
        let fitted = comic
            .read_page_raster(
                0,
                RasterTarget::Viewport {
                    bounds: [32; 2],
                    max_side: 128,
                    scaler,
                },
            )
            .expect("fit comic page");
        assert_eq!(fitted.original, [60, 80]);
        assert_eq!(fitted.pixels.dimensions(), (24, 32));
        assert!(
            !outputs.contains(&fitted.pixels),
            "{scaler:?} duplicates another scaler"
        );
        outputs.push(fitted.pixels);
    }
    let triangle = resize(&page, 24, 32, FilterType::Triangle);
    assert_eq!(outputs[0], triangle);
    assert_eq!(outputs[3], resize(&page, 24, 32, FilterType::CatmullRom));
    assert_eq!(outputs[4], resize(&page, 24, 32, FilterType::Lanczos3));
    let thumbnail = comic.read_page_fitted(0, [32; 2]).expect("fit thumbnail");
    assert_eq!(thumbnail.pixels, triangle);
    let cover = comic
        .read_cover()
        .expect("read the first supported page as a cover");
    assert_eq!(cover.original, [60, 80]);
    let preserved = comic
        .read_page_raster(1, viewport)
        .expect("keep strip at native size");
    assert_eq!(preserved.original, [40, 120]);
    assert_eq!(preserved.pixels.dimensions(), (40, 120));

    let limited = RasterTarget::Viewport {
        bounds: [32; 2],
        max_side: 96,
        scaler: Scaler::Lanczos3,
    };
    let fitted = comic
        .read_page_raster(1, limited)
        .expect("apply renderer limit to strip");
    assert_eq!(fitted.pixels.dimensions(), (32, 96));
    assert_eq!(fitted.downsampler, Some(Scaler::Triangle));
}

#[test]
fn decoder_closes_inherited_descriptors_before_reading() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("sample.cbz");
    archive(&path, &[("page.png", &png(7, 5, [0, 0, 255, 255]))]);

    let output = Command::new("/bin/sh")
        .args([
            "-c",
            "exec 9</dev/null; exec \"$1\" --check \"$2\"",
            "decoder-test",
            env!("CARGO_BIN_EXE_lanreading"),
        ])
        .arg(path)
        .output()
        .expect("run the reader with an inheritable descriptor");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"Verified 1 image pages.\n");
}

#[test]
fn reports_bad_archives_and_unsupported_formats() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let bad = root.path().join("bad.cbz");
    let pdf = root.path().join("excluded.pdf");
    fs::write(&bad, b"not a zip").expect("write invalid archive");
    fs::write(&pdf, b"not a pdf").expect("write excluded file");
    assert!(matches!(open(&bad), Err(Error::Archive)));
    assert!(matches!(open(&pdf), Err(Error::Unsupported)));
}

#[test]
fn cache_benchmark_reports_input_errors_without_panicking() {
    let root = tempfile::tempdir().expect("create benchmark fixtures");
    let invalid = root.path().join("private-damaged-archive.cbz");
    let corrupt_page = root.path().join("private-damaged-page.cbz");
    let single_page = root.path().join("private-one-page.cbz");
    fs::write(&invalid, b"invalid archive").expect("write invalid fixture");
    archive(&corrupt_page, &[("page.png", b"invalid PNG")]);
    archive(&single_page, &[("page.png", &png(2, 3, [7, 8, 9, 255]))]);

    for (scenario, path, status, message) in [
        (
            "jumps",
            &invalid,
            1,
            "The archive is damaged or uses an unsupported compression method.\n",
        ),
        (
            "jumps",
            &corrupt_page,
            1,
            "Page 1 could not be rendered. This image is damaged or uses an unsupported format.\n",
        ),
        (
            "roundtrip",
            &single_page,
            1,
            "The round-trip benchmark requires at least two pages.\n",
        ),
        (
            "unknown",
            &invalid,
            2,
            "Usage: lanreading --benchmark-cache roundtrip|jumps COMIC\n",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_lanreading"))
            .args(["--benchmark-cache", scenario])
            .arg(path)
            .output()
            .expect("run cache benchmark");
        assert_eq!(output.stderr, message.as_bytes());
        assert_eq!(output.status.code(), Some(status));
    }
}

#[test]
fn desktop_launch_requires_a_flatpak_application_sandbox() {
    let output = Command::new(env!("CARGO_BIN_EXE_lanreading"))
        .output()
        .expect("launch the reader outside its application sandbox");

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        format!("Start the desktop reader with `flatpak run {APP_ID}`.\n").as_bytes()
    );
}

#[test]
fn cli_validation_keeps_paths_out_of_output_and_writes_no_profile_files() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let profile = root.path().join("profile");
    fs::create_dir(&profile).expect("create disposable profile");
    let valid = root.path().join("private-comic-fixture.cbz");
    let invalid = root.path().join("private-damaged-fixture.cbz");
    let invalid_page = root.path().join("private-page-fixture.cbz");
    let page = png(2, 3, [7, 8, 9, 255]);
    archive(&valid, &[("page.png", &page)]);
    archive(
        &invalid_page,
        &[("01.png", &page), ("02.png", b"damaged page")],
    );
    fs::write(&invalid, b"invalid archive").expect("write invalid fixture");

    let check = |path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_lanreading"))
            .arg("--check")
            .arg(path)
            .env("HOME", &profile)
            .env("XDG_CONFIG_HOME", profile.join("config"))
            .env("XDG_DATA_HOME", profile.join("data"))
            .env("XDG_CACHE_HOME", profile.join("cache"))
            .env("XDG_STATE_HOME", profile.join("state"))
            .output()
            .expect("run reader CLI")
    };
    let success = check(&valid);
    assert!(success.status.success());
    assert_eq!(success.stdout, b"Verified 1 image pages.\n");
    assert!(success.stderr.is_empty());

    let failure = check(&invalid);
    assert_eq!(failure.status.code(), Some(1));
    assert!(failure.stdout.is_empty());
    assert_eq!(
        failure.stderr,
        b"The archive is damaged or uses an unsupported compression method.\n"
    );
    let failure = check(&invalid_page);
    assert_eq!(failure.status.code(), Some(1));
    assert!(failure.stdout.is_empty());
    assert_eq!(
        failure.stderr,
        "Page 2 — This image is damaged or uses an unsupported format.\n".as_bytes()
    );
    assert!(
        fs::read_dir(&profile)
            .expect("check profile")
            .next()
            .is_none()
    );
}

#[test]
fn archive_names_survive_directory_buffer_reuse_and_sorting() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("names.cbz");
    let page = png(2, 3, [7, 8, 9, 255]);
    // Together these names fill more than the decoder's reusable directory buffer.
    let names: Vec<_> = (0..320)
        .rev()
        .map(|i| format!("pages/{i}/{}.png", "x".repeat(700)))
        .collect();
    let entries: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), page.as_slice()))
        .collect();
    archive(&path, &entries);
    let comic = open(&path).expect("open archive");
    assert_eq!(comic.page_count(), entries.len());
    for index in [0, 1, 150, 319] {
        assert_eq!(
            comic.read_page(index).expect("read page").dimensions(),
            (2, 3)
        );
    }
}

#[test]
fn rejects_duplicate_zip_page_names() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("duplicate.cbz");
    let page = png(2, 3, [7, 8, 9, 255]);
    archive(&path, &[("a.png", &page), ("b.png", &page)]);
    let mut bytes = fs::read(&path).expect("read generated archive");
    let entries: Vec<_> = bytes
        .windows(b"b.png".len())
        .enumerate()
        .filter_map(|(offset, name)| (name == b"b.png").then_some(offset))
        .collect();
    assert_eq!(entries.len(), 2, "local and central entries");
    for offset in entries {
        bytes[offset] = b'a';
    }
    fs::write(&path, bytes).expect("write duplicate name fixture");
    assert!(matches!(open(&path), Err(Error::Archive)));
}

#[test]
fn rejects_a_mismatched_local_zip_header() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("name-mismatch.cbz");
    let page = png(2, 3, [7, 8, 9, 255]);
    archive(&path, &[("page.png", &page)]);
    let mut bytes = fs::read(&path).expect("read generated archive");
    let local_name = bytes
        .windows(b"page.png".len())
        .position(|name| name == b"page.png")
        .expect("find local filename");
    bytes[local_name] = b'P';
    fs::write(&path, bytes).expect("write mismatched name fixture");
    let comic = open(&path).expect("central directory is valid");
    assert!(matches!(comic.read_page(0), Err(Error::Archive)));
}

#[test]
fn rejects_zip_page_bytes_with_a_bad_checksum() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("checksum.cbz");
    let page = png(2, 3, [7, 8, 9, 255]);
    let mut writer = ZipWriter::new(fs::File::create(&path).expect("create fixture archive"));
    writer
        .start_file(
            "page.png",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .expect("start stored image");
    writer.write_all(&page).expect("store image");
    writer.finish().expect("finish archive");
    let mut bytes = fs::read(&path).expect("read generated archive");
    let payload = bytes
        .windows(page.len())
        .position(|part| part == page)
        .expect("find stored image payload");
    bytes[payload] ^= 1;
    fs::write(&path, bytes).expect("write corrupted payload fixture");
    let comic = open(&path).expect("headers are consistent");
    assert!(matches!(comic.read_page(0), Err(Error::Archive)));
}

#[test]
fn cancelling_before_or_after_a_preload_leaves_the_worker_usable() {
    let root = tempfile::tempdir().expect("test folder");
    let path = root.path().join("comic.cbz");
    let page = png(3, 4, [1, 2, 3, 255]);
    archive(&path, &[("1.png", &page), ("2.png", &page)]);
    let comic = open(&path).expect("open test comic");
    let target = RasterTarget::Fit([16; 2]);
    let early = PageCancel::default();
    early.cancel();
    assert!(matches!(
        comic.interruptible_preload(0, target, &early),
        Err(Error::PreloadCancelled)
    ));
    let late = PageCancel::default();
    let first = comic
        .interruptible_preload(0, target, &late)
        .expect("preload");
    late.cancel();
    assert_eq!(comic.read_page(1).expect("next page"), first.pixels);
}

#[test]
fn interrupted_preloads_reopen_the_original_source_for_the_next_page() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::thread;
    use std::time::Instant;

    let root = tempfile::tempdir().expect("test folder");
    let path = root.path().join("comic.cbz");
    let folder = root.path().join("pages");
    fs::create_dir(&folder).expect("image folder");
    let first = png(3, 4, [1, 2, 3, 255]);
    let second = png(7, 8, [4, 5, 6, 255]);
    archive(&path, &[("1.png", &first), ("2.png", &second)]);
    fs::write(folder.join("1.png"), &first).expect("first");
    fs::write(folder.join("2.png"), &second).expect("second");

    for (source, decoder_name, startup) in [
        (
            &path,
            "archive-worker",
            "dd bs=1 count=1 of=/dev/null status=none\nprintf '\\000\\002\\000\\000\\000\\001\\001'",
        ),
        (&folder, "folder-worker", ""),
    ] {
        // Signal after receiving a request so cancellation never depends on decode speed.
        let fixture = root.path().join(decoder_name);
        fs::write(&fixture, format!("#!/bin/sh\nset -eu\nprintf '\\000'\n{startup}\ndd bs=1 count=1 of=/dev/null status=none\n: > \"$0.ready\"\nexec sleep 30\n"))
            .expect("write worker fixture");
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).expect("executable");
        let comic = Comic::open_with_decoder(source, &fixture).expect("open comic");
        let token = PageCancel::default();
        thread::scope(|scope| {
            let task =
                scope.spawn(|| comic.interruptible_preload(0, RasterTarget::Fit([16; 2]), &token));
            let deadline = Instant::now() + Duration::from_secs(5);
            while !fixture.with_extension("ready").exists() {
                assert!(Instant::now() < deadline, "worker never received request");
                thread::sleep(Duration::from_millis(5));
            }
            token.cancel();
            token.cancel();
            assert!(matches!(
                task.join().expect("preload thread"),
                Err(Error::PreloadCancelled)
            ));
        });
        fs::remove_file(&fixture).expect("replace test worker");
        symlink(decoder(), &fixture).expect("install real decoder");
        assert_eq!(
            comic.read_page(1).expect("jump past preload").dimensions(),
            (7, 8)
        );
        assert_eq!(
            comic.read_page(0).expect("return to preload").dimensions(),
            (3, 4)
        );
    }
}

#[test]
fn a_decoder_exit_can_be_retried_on_the_same_archive() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("create temporary directory");
    let failing = root.path().join("decoder-fixture");
    fs::write(
        &failing,
        b"#!/bin/sh\nset -eu\nprintf '\\000'\ndd bs=1 count=1 of=/dev/null status=none\nprintf '\\000\\001\\000\\000\\000\\001'\ndd bs=1 count=17 of=/dev/null status=none\n",
    )
    .expect("write decoder fixture");
    fs::set_permissions(&failing, fs::Permissions::from_mode(0o700))
        .expect("make fixture executable");
    let page = png(2, 3, [7, 8, 9, 255]);
    let interrupted = root.path().join("interrupted.cbz");
    archive(&interrupted, &[("page.png", &page)]);
    let comic = Comic::open_with_decoder(&interrupted, &failing).expect("worker opens archive");
    assert!(matches!(comic.read_page(0), Err(Error::DecoderReply)));
    fs::remove_file(&failing).expect("remove exited decoder fixture");
    std::os::unix::fs::symlink(decoder(), &failing).expect("use the real decoder for the retry");
    assert!(matches!(comic.read_page(0), Err(Error::DecoderReply)));
    let target = lanreading::comic::RasterTarget::Fit([12, 12]);
    assert_eq!(
        comic
            .retry_page_raster(0, target)
            .expect("retry spawn and decode")
            .pixels
            .dimensions(),
        (2, 3)
    );

    let next = root.path().join("next.cbz");
    archive(&next, &[("page.png", &page)]);
    assert_eq!(
        open(&next)
            .expect("open next comic")
            .read_page(0)
            .expect("decode next comic")
            .dimensions(),
        (2, 3)
    );
}

#[test]
fn detects_changes_to_open_sources_and_can_reopen_them() {
    let root = tempfile::tempdir().expect("create fixture directory");
    let path = root.path().join("mutable.cbz");
    let page = png(2, 3, [7, 8, 9, 255]);
    archive(&path, &[("page.png", &page)]);
    let fixed = FileTimes::new().set_modified(UNIX_EPOCH);
    fs::File::open(&path)
        .expect("open the archive fixture")
        .set_times(fixed)
        .expect("set a stable modification time");
    let comic = open(&path).expect("open archive");
    let bytes = fs::read(&path).expect("read original archive");
    fs::write(&path, bytes).expect("overwrite the open archive inode");
    fs::File::open(&path)
        .expect("open the overwritten archive")
        .set_times(fixed)
        .expect("restore its modification time");
    assert!(matches!(comic.read_page(0), Err(Error::SourceChanged)));
    let target = lanreading::comic::RasterTarget::Fit([12, 12]);
    assert!(matches!(
        comic.retry_page_raster(0, target),
        Err(Error::SourceChanged)
    ));
    assert!(open(&path).expect("reopen archive").read_page(0).is_ok());

    let image_path = root.path().join("page.png");
    fs::write(&image_path, page).expect("write original loose image");
    let comic = open(root.path()).expect("open image folder");
    fs::write(&image_path, png(3, 2, [6, 5, 4, 255])).expect("replace loose image bytes");
    assert!(matches!(comic.read_page(0), Err(Error::SourceChanged)));
    assert_eq!(
        open(root.path())
            .expect("reopen image folder")
            .read_page(0)
            .expect("read updated image")
            .dimensions(),
        (3, 2)
    );
}

#[test]
fn folder_reader_rejects_a_page_replaced_by_a_symlink() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let page = root.path().join("page.png");
    let other = root.path().join("replacement.png");
    let bytes = png(7, 5, [255, 0, 0, 255]);
    fs::write(&page, &bytes).expect("write image");
    let comic = open(root.path()).expect("open folder");
    assert!(matches!(
        comic.read_page_fitted(0, [0, 1]),
        Err(Error::Limit(_))
    ));
    let fitted = comic
        .read_page_fitted(0, [3, 4])
        .expect("resize folder page");
    assert_eq!(fitted.original, [7, 5]);
    assert_eq!(fitted.pixels.dimensions(), (3, 2));
    assert!(comic.read_page(0).is_ok());
    fs::rename(&page, &other).expect("rename test page");
    std::os::unix::fs::symlink(&other, &page).expect("create test symlink");
    assert!(matches!(comic.read_page(0), Err(Error::UnsafePath)));
}

#[test]
fn reports_image_dimensions_and_page_size_limits() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let page = root.path().join("page.png");
    for ((width, height), expected) in [
        (
            (32_769u32, 1u32),
            "Image (32,769 × 1 px) exceeds the 32,768 px limit per side.",
        ),
        (
            (1, 32_769),
            "Image (1 × 32,769 px) exceeds the 32,768 px limit per side.",
        ),
        (
            (9_001, 13_500),
            "Image (9,001 × 13,500 px) contains 121,513,500 pixels > 121,500,000 pixel limit.",
        ),
    ] {
        let mut header = png(1, 1, [255, 0, 0, 255]);
        header[16..20].copy_from_slice(&width.to_be_bytes());
        header[20..24].copy_from_slice(&height.to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(&header[12..29]);
        header[29..33].copy_from_slice(&crc.sum().to_be_bytes());
        fs::write(&page, header).expect("write a PNG header beyond the image limits");
        let comic = open(root.path()).expect("open image folder");
        let error = comic.read_page(0).expect_err("reject oversized dimensions");
        assert!(matches!(
            error,
            Error::DecoderLimit(DecoderLimit::ImageDimensions { width: w, height: h })
                if (w, h) == (width, height)
        ));
        assert_eq!(
            error.to_string(),
            format!("A safety limit was exceeded. {expected}")
        );
    }

    let file = fs::File::create(page).expect("replace image");
    let bytes = 90 * 1024 * 1024;
    file.set_len(bytes).expect("set oversize length");
    let comic = open(root.path()).expect("open oversize image folder");
    let error = comic.read_page(0).expect_err("reject oversized page");
    assert!(matches!(
        error,
        Error::DecoderLimit(DecoderLimit::PageBytes { bytes: actual }) if actual == bytes
    ));
    assert!(error.to_string().contains("90 MiB > 64 MiB limit"));
}

#[test]
fn large_images_return_a_bounded_raster_and_leave_the_next_page_readable() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let folder = root.path().join("images");
    fs::create_dir(&folder).expect("create image folder");
    let width = 8192u32;
    let height = 4097u32;
    let mut compressed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let row = [0; 1025]; // Filter byte plus 8192 one-bit grayscale samples.
    for _ in 0..height {
        compressed.write_all(&row).expect("encode PNG row");
    }
    let mut large = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |tag: &[u8; 4], data: &[u8]| {
        let mut crc = flate2::Crc::new();
        crc.update(tag);
        crc.update(data);
        large.extend_from_slice(&(data.len() as u32).to_be_bytes());
        large.extend_from_slice(tag);
        large.extend_from_slice(data);
        large.extend_from_slice(&crc.sum().to_be_bytes());
    };
    let mut header = [0; 13];
    header[..4].copy_from_slice(&width.to_be_bytes());
    header[4..8].copy_from_slice(&height.to_be_bytes());
    header[8] = 1;
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &compressed.finish().expect("finish PNG data"));
    chunk(b"IEND", &[]);
    let next = png(3, 4, [64, 32, 16, 255]);
    fs::write(folder.join("01.png"), &large).expect("write large page");
    fs::write(folder.join("02.png"), &next).expect("write next page");
    let path = root.path().join("large.cbz");
    archive(&path, &[("01.png", &large), ("02.png", &next)]);

    for source in [&folder, &path] {
        let comic = open(source).expect("open comic");
        assert!(matches!(comic.read_cover(), Err(Error::LargeImage)));
        let cover = comic
            .read_visible_cover(&PageCancel::default())
            .expect("decode visible oversized cover");
        assert_eq!(cover.original, [width, height]);
        assert_eq!(cover.pixels.dimensions(), (192, 96));
        assert_eq!(cover.downsampler, Some(Scaler::Triangle));
        assert!(matches!(comic.read_cover(), Err(Error::LargeImage)));
        let target = RasterTarget::Viewport {
            bounds: [1920, 1080],
            max_side: 8192,
            scaler: Scaler::Lanczos3,
        };
        assert!(matches!(
            comic.preload_page_raster(0, target),
            Err(Error::LargeImage)
        ));
        let cancelled = PageCancel::default();
        cancelled.cancel();
        assert!(matches!(
            comic.read_interruptible_page(0, target, &cancelled),
            Err(Error::LargeImage)
        ));
        let next = comic
            .preload_page_raster(1, target)
            .expect("preload past the deferred page");
        assert_eq!(next.pixels.dimensions(), (3, 4));
        let page = comic
            .read_interruptible_page(0, RasterTarget::Fit([256; 2]), &PageCancel::default())
            .expect("decode large page after cancellation");
        assert_eq!(page.original, [width, height]);
        assert_eq!(page.pixels.dimensions(), (256, 128));
        assert_eq!(page.downsampler, Some(Scaler::Triangle));
        assert_eq!(page.pixels.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(
            comic.read_page(1).expect("decode next page").dimensions(),
            (3, 4)
        );
    }
}

#[test]
fn accepts_a_64_mib_page_and_can_turn_past_a_larger_archive_member() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let folder = root.path().join("images");
    fs::create_dir(&folder).expect("create image folder");
    let page = folder.join("01.png");
    fs::write(&page, png(4, 3, [60, 80, 100, 255])).expect("write valid page");
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&page)
        .expect("open fixture");
    assert_eq!(MAX_PAGE_BYTES, 64 * 1024 * 1024);
    file.set_len(MAX_PAGE_BYTES)
        .expect("pad the valid PNG to the limit");

    let comic = open(&folder).expect("open image folder");
    assert_eq!(
        comic.read_page(0).expect("read 64 MiB page").dimensions(),
        (4, 3)
    );

    let archive = |filename, bytes| {
        file.set_len(bytes).expect("set synthetic page length");
        let path = root.path().join(filename);
        let mut zip = ZipWriter::new(fs::File::create(&path).expect("create archive"));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1));
        zip.start_file("01.png", options).expect("add ZIP page");
        std::io::copy(
            &mut fs::File::open(&page).expect("open padded page"),
            &mut zip,
        )
        .expect("write ZIP page");
        zip.start_file("02.png", options)
            .expect("add another ZIP page");
        zip.write_all(&png(3, 4, [60, 80, 100, 255]))
            .expect("write the next ZIP page");
        zip.finish().expect("finish archive");
        path
    };
    let within = open(&archive("within.cbz", MAX_PAGE_BYTES)).expect("open 64 MiB archive page");
    assert_eq!(
        within
            .read_page(0)
            .expect("read 64 MiB ZIP page")
            .dimensions(),
        (4, 3)
    );

    let above = open(&archive("above.cbz", MAX_PAGE_BYTES + 1))
        .expect("open archive with an oversized page");
    let error = above
        .read_page(0)
        .expect_err("reject oversized archive page");
    assert!(matches!(
        error,
        Error::DecoderLimit(DecoderLimit::PageBytes { bytes }) if bytes == MAX_PAGE_BYTES + 1
    ));
    assert!(error.to_string().contains("64 MiB + 1 byte > 64 MiB limit"));
    assert_eq!(
        above.read_page(1).expect("decode next page").dimensions(),
        (3, 4)
    );
}

#[test]
fn rejects_an_archive_with_more_than_the_entry_limit() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let path = root.path().join("large-index.cbz");
    let mut writer = ZipWriter::new(fs::File::create(&path).expect("create test archive"));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for index in 0..=MAX_ARCHIVE_ENTRIES {
        writer
            .start_file(format!("{index}.txt"), options)
            .expect("append entry");
    }
    writer.finish().expect("finish test archive");
    assert!(matches!(
        open(&path),
        Err(Error::DecoderLimit(DecoderLimit::ArchiveEntries))
    ));
}

#[test]
fn scan_rejects_large_root_lists_before_opening_folders() {
    let roots =
        vec![std::path::PathBuf::from("/nonexistent"); lanreading::library::MAX_LIBRARY_ROOTS + 1];
    assert!(matches!(scan(&roots), Err(Error::Limit(_))));
}

#[test]
fn library_uses_only_selected_folders_and_sorts_by_name_and_size() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let series = root.path().join("Series");
    fs::create_dir(&series).expect("create series directory");
    let first = series.join("Issue 10.cbz");
    let second = series.join("Issue 2.zip");
    fs::write(&first, [0; 3]).expect("write first entry");
    fs::write(&second, [0; 5]).expect("write second entry");
    fs::write(series.join("Excluded.cbr"), [0; 9]).expect("write excluded entry");
    std::os::unix::fs::symlink(&second, series.join("Linked.cbz")).expect("symlink entry");
    let mut scan = scan(&[root.path().to_path_buf()]).expect("scan library");
    assert_eq!(scan.entries.len(), 2);
    assert!(scan.entries.iter().all(|e| e.folder.ends_with("Series")));
    assert_eq!(scan.folders.len(), 2);
    assert!(scan.folders.iter().all(|folder| folder.comic_count == 2));
    assert_eq!(scan.skipped, 1);
    sort(&mut scan.entries, Sort::Smallest);
    assert_eq!(scan.entries[0].path, first);
    sort(&mut scan.entries, Sort::Name);
    assert_eq!(scan.entries[0].path, second);
}

#[test]
fn library_sorts_filenames_and_comic_titles_separately() {
    let root = tempfile::tempdir().expect("create temporary library");
    for name in [
        "Whatever 10.zip",
        "Whatever 2.zip",
        "Whatever.zip",
        "Whatever 9.cbz",
        "Whatever 10.cbz",
    ] {
        fs::write(root.path().join(name), []).expect("write indexable archive");
    }
    let image_folder = root.path().join("Whatever 2.cbz");
    fs::create_dir(&image_folder).expect("create image folder with a dotted name");
    fs::write(image_folder.join("1.png"), []).expect("write indexable page");

    let mut scan = scan(&[root.path().to_path_buf()]).expect("index the library");
    let filename_order = [
        "Whatever 2.cbz",
        "Whatever 2.zip",
        "Whatever 9.cbz",
        "Whatever 10.cbz",
        "Whatever 10.zip",
        "Whatever.zip",
    ];
    let title_order = [
        "Whatever.zip",
        "Whatever 2.zip",
        "Whatever 2.cbz",
        "Whatever 9.cbz",
        "Whatever 10.cbz",
        "Whatever 10.zip",
    ];
    let mut filename_descending = filename_order;
    filename_descending.reverse();
    for (mode, expected) in [
        (Sort::Name, filename_order),
        (Sort::NameDescending, filename_descending),
        (Sort::ComicTitle, title_order),
    ] {
        sort(&mut scan.entries, mode);
        let names: Vec<_> = scan
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, expected, "sort mode {mode:?}");
    }
}

#[test]
fn library_sorts_by_archive_or_latest_page_modification_time() {
    let root = tempfile::tempdir().expect("create temporary library");
    let image_comic = root.path().join("Image comic");
    fs::create_dir(&image_comic).expect("create image comic folder");
    let write_at = |path: &Path, seconds| {
        fs::File::create(path)
            .expect("create fixture")
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)))
            .expect("set modification timestamp");
    };
    write_at(&root.path().join("Issue 1.cbz"), 10);
    write_at(&root.path().join("Issue 10.zip"), 20);
    write_at(&root.path().join("Issue 2.cbz"), 20);
    write_at(&image_comic.join("01.png"), 15);
    write_at(&image_comic.join("02.png"), 30);
    write_at(&image_comic.join("Notes.txt"), 40);

    let mut scan = scan(&[root.path().to_path_buf()]).expect("scan library");
    for (mode, expected) in [
        (
            Sort::ModifiedNewest,
            ["Image comic", "Issue 2.cbz", "Issue 10.zip", "Issue 1.cbz"],
        ),
        (
            Sort::ModifiedOldest,
            ["Issue 1.cbz", "Issue 2.cbz", "Issue 10.zip", "Image comic"],
        ),
    ] {
        sort(&mut scan.entries, mode);
        let names: Vec<_> = scan
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, expected);
    }
}

#[test]
fn library_sorts_by_library_in_both_directions() {
    let root = tempfile::tempdir().expect("create temporary library");
    for (folder, name) in [
        ("Shelf 10/Series 1", "Issue 2.cbz"),
        ("Shelf 2/Series 10", "Issue 1.cbz"),
        ("Shelf 2/Series 2", "Issue 3.cbz"),
    ] {
        let folder = root.path().join(folder);
        fs::create_dir_all(&folder).expect("create fixture folder");
        fs::write(folder.join(name), []).expect("create fixture archive");
    }
    let mut scan =
        scan(&[root.path().join("Shelf 2"), root.path().join("Shelf 10")]).expect("scan library");
    for (mode, expected) in [
        (Sort::Library, ["Issue 1.cbz", "Issue 3.cbz", "Issue 2.cbz"]),
        (
            Sort::LibraryDescending,
            ["Issue 2.cbz", "Issue 1.cbz", "Issue 3.cbz"],
        ),
    ] {
        sort(&mut scan.entries, mode);
        let names: Vec<_> = scan
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, expected);
    }
}

#[test]
fn library_entry_rechecks_its_directory_chain_on_open() {
    let root = tempfile::tempdir().expect("temporary directory");
    let library = root.path().join("library");
    let series = library.join("series");
    fs::create_dir_all(&series).expect("create library");
    let bytes = png(3, 3, [0, 0, 255, 255]);
    archive(&series.join("issue.cbz"), &[("page.png", &bytes)]);

    let result = scan(&[library]).expect("scan library");
    let entry = result.entries.first().expect("find comic");
    assert!(entry.open_with_decoder(decoder()).is_ok());
    let moved = root.path().join("moved");
    fs::rename(&series, &moved).expect("relocate series");
    std::os::unix::fs::symlink(moved, &series).expect("replace series with a link");
    assert!(entry.open_with_decoder(decoder()).is_err());
}

#[test]
fn saved_library_roots_require_canonical_parent_components() {
    let temporary = tempfile::tempdir().expect("temporary library");
    let root = temporary.path().join("real/shelf");
    let alias = temporary.path().join("alias");
    fs::create_dir_all(&root).expect("create library");
    fs::write(root.join("issue.cbz"), []).expect("create indexable file");
    std::os::unix::fs::symlink(temporary.path().join("real"), &alias).expect("create a path alias");
    let selected = alias.join("shelf");
    let canonical =
        lanreading::library::canonical_root(&selected).expect("resolve explicit selection");
    assert_eq!(canonical, root);
    assert_eq!(
        scan(&[canonical])
            .expect("scan selected root")
            .entries
            .len(),
        1
    );
    let scan = scan(&[selected]).expect("scan checks the saved path");
    assert_eq!(scan.unavailable_roots, 1);
    assert!(scan.entries.is_empty());
}

#[test]
fn keeps_cover_separate_and_clamps_spread_navigation() {
    let mut p = Position {
        page: 0,
        double: true,
    };
    assert_eq!(p.pages(5), [0]);
    p.next(5);
    assert_eq!(p.pages(5), [1, 2]);
    p.next(5);
    assert_eq!(p.pages(5), [3, 4]);
    p.next(5);
    assert_eq!(p.pages(5), [3, 4]);
    p.previous(5);
    p.previous(5);
    assert_eq!(p.pages(5), [0]);
    p.set(usize::MAX, 6);
    assert_eq!(p.pages(6), [5]);
}

#[test]
fn defaults_do_not_create_files_and_explicit_state_can_be_removed() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let directory = root.path().join("app-data");
    let library = directory.join("library.json");
    let progress = directory.join("progress.json");
    assert!(
        state::load::<LibraryIndex>(&library)
            .expect("empty library")
            .roots
            .is_empty()
    );
    assert!(
        state::load::<ReadingProgress>(&progress)
            .expect("empty reading positions")
            .pages
            .is_empty()
    );
    assert!(!directory.exists());
    let index = LibraryIndex {
        roots: vec![root.path().to_owned()],
        ..LibraryIndex::default()
    };
    state::save(&library, &index).expect("save library explicitly");
    assert_eq!(
        state::load::<LibraryIndex>(&library)
            .expect("load saved library")
            .roots,
        index.roots
    );
    assert!(!progress.exists());
    state::remove(&library).expect("clear library");
    assert!(!library.exists());
}

#[test]
fn refuses_symlinks_in_saved_data() {
    let root = tempfile::tempdir().expect("temporary directory");
    let storage = root.path().join("storage");
    let outside = root.path().join("outside");
    fs::create_dir(&outside).expect("create separate directory");
    std::os::unix::fs::symlink(&outside, &storage).expect("link state directory");
    let path = storage.join("progress.json");
    assert!(state::save(&path, &ReadingProgress::default()).is_err());
    assert!(!outside.join("progress.json").exists());

    let target = outside.join("progress.json");
    fs::write(&target, br#"{"pages":{},"revision":0}"#).expect("valid reading positions");
    let link = outside.join("link.json");
    std::os::unix::fs::symlink(&target, &link).expect("link saved file");
    assert!(state::load::<ReadingProgress>(&link).is_err());
    state::remove(&link).expect("remove only the link");
    assert!(target.is_file());
}

#[test]
fn corrupt_state_is_not_treated_as_empty() {
    let root = tempfile::tempdir().expect("create temporary directory");
    let library = root.path().join("library.json");
    let progress = root.path().join("progress.json");
    for contents in [
        r#"{"roots":[],"revision":0,"unexpected":true}"#,
        r#"{"roots":[]}"#,
    ] {
        fs::write(&library, contents).expect("write invalid library");
        assert!(matches!(
            state::load::<LibraryIndex>(&library),
            Err(Error::State)
        ));
        assert_eq!(
            fs::read_to_string(&library).expect("unchanged library"),
            contents
        );
    }
    for contents in [
        r#"{"pages":{},"revision":0,"unexpected":true}"#,
        r#"{"pages":{}}"#,
    ] {
        fs::write(&progress, contents).expect("write invalid progress");
        assert!(matches!(
            state::load::<ReadingProgress>(&progress),
            Err(Error::State)
        ));
        assert_eq!(
            fs::read_to_string(&progress).expect("unchanged progress"),
            contents
        );
    }
}

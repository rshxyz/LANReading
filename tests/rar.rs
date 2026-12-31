use lanreading::{
    Error,
    comic::{Comic, RasterTarget, Scaler},
    conversion::WorkerFailure,
    decoder::PageCancel,
    library,
    state::{self, ReadingProgress},
};
use std::{
    fs::{self, File},
    io::{Cursor, Read},
    path::Path,
    process::{Command, Output},
};

// Build a stored RAR4 fixture without an archiving utility or external files.
fn rar4(files: &[(&str, &[u8])]) -> Vec<u8> {
    fn header(archive: &mut Vec<u8>, kind: u8, flags: u16, fields: &[u8]) {
        let mut bytes = vec![kind];
        bytes.extend(flags.to_le_bytes());
        bytes.extend(((fields.len() + 7) as u16).to_le_bytes());
        bytes.extend(fields);
        archive.extend((rawzip::crc32(&bytes) as u16).to_le_bytes());
        archive.extend(bytes);
    }
    let mut archive = b"Rar!\x1a\x07\x00".to_vec();
    header(&mut archive, 0x73, 0, &[0; 6]);
    for &(name, data) in files {
        let size = (data.len() as u32).to_le_bytes();
        let mut fields = size.repeat(2);
        fields.push(3);
        fields.extend(rawzip::crc32(data).to_le_bytes());
        fields.extend(0x58210000u32.to_le_bytes());
        fields.extend([20, 48]);
        fields.extend((name.len() as u16).to_le_bytes());
        fields.extend(0o100644u32.to_le_bytes());
        fields.extend(name.as_bytes());
        header(&mut archive, 0x74, 0x8000, &fields);
        archive.extend(data);
    }
    header(&mut archive, 0x7b, 0, &[]);
    archive
}

fn repack(bytes: &[u8]) -> Output {
    let directory = tempfile::tempdir().expect("test folder");
    let path = directory.path().join("source.cbr");
    std::fs::write(&path, bytes).expect("write source");
    let result = Command::new(env!("CARGO_BIN_EXE_lanreading-rar"))
        .arg("--convert")
        .stdin(File::open(&path).expect("open source"))
        .output()
        .expect("launch converter");
    assert!(result.stderr.is_empty());
    assert_eq!(std::fs::read(path).expect("source untouched"), bytes);
    result
}

#[test]
fn stored_pages_are_copied_in_chunks_and_other_files_are_skipped() {
    let bytes = vec![42; 150_000];
    let archive = rar4(&[
        ("series/01.PNG", &bytes),
        ("02.jpg", b"copy me"),
        ("info.xml", b"metadata"),
        (".hidden.png", b"skip"),
    ]);
    let result = repack(&archive);
    assert!(result.status.success(), "{:?}", result.status);
    let mut zip = zip::ZipArchive::new(Cursor::new(result.stdout)).expect("valid CBZ");
    assert_eq!(zip.len(), 2);
    for (name, expected) in [
        ("series/01.PNG", bytes.as_slice()),
        ("02.jpg", b"copy me".as_slice()),
    ] {
        let mut output = Vec::new();
        zip.by_name(name)
            .expect("page")
            .read_to_end(&mut output)
            .expect("check CRC");
        assert_eq!(output, expected);
    }
}

#[test]
fn rejects_unsafe_duplicate_incomplete_and_unsupported_input() {
    use WorkerFailure::{Archive, Empty, Unsafe};
    let mut multi = rar4(&[("a.jpg", b"a")]);
    multi[10] |= 1;
    let mut truncated = rar4(&[("a.jpg", b"abcdef")]);
    truncated.truncate(truncated.len() - 10);
    for (archive, failure) in [
        (b"not RAR".to_vec(), Archive),
        (
            [&b"prefix"[..], &rar4(&[("a.png", b"a")])].concat(),
            Archive,
        ),
        (multi, Archive),
        (truncated, Archive),
        (rar4(&[("../outside.jpg", b"a")]), Unsafe),
        (rar4(&[("same.jpg", b"a"), ("same.jpg", b"b")]), Unsafe),
        (rar4(&[("info.xml", b"metadata")]), Empty),
    ] {
        assert_eq!(repack(&archive).status.code(), Some(failure as i32));
    }
}

fn decoder() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_lanreading-decoder"))
}

fn open(path: &Path) -> lanreading::Result<Comic> {
    Comic::open_with_decoder(path, decoder())
}

fn png(width: u32, height: u32, red: u8) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(width, height, image::Rgb([red, 25, 31]))
        .write_to(&mut output, image::ImageFormat::Png)
        .expect("encode fixture");
    output.into_inner()
}

#[test]
fn library_reads_rar_in_natural_order_with_covers_preloads_and_saved_positions() {
    let root = tempfile::tempdir().expect("read-only source fixture");
    let state_dir = tempfile::tempdir().expect("separate profile");
    let source = rar4(&[
        ("series/10.png", &png(30, 40, 10)),
        ("info.xml", b"text"),
        ("series/2.gif", b"unsupported"),
        ("series/1.png", &png(300, 400, 1)),
        ("series/3.png", &png(60, 80, 3)),
        ("__MACOSX/02.png", b"ignore"),
    ]);
    for name in ["issue1.cBr", "issue2.RAR"] {
        fs::write(root.path().join(name), &source).expect("write archive");
    }
    let listing = library::scan(&[root.path().to_owned()]).expect("scan library");
    assert_eq!(listing.entries.len(), 2);
    for entry in listing.entries {
        let mut comic = entry.open_with_decoder(decoder()).expect("direct open");
        assert_eq!(comic.path, entry.path);
        assert_eq!(comic.page_count(), 3);
        assert_eq!(comic.source_page_count(), 4);
        let cover = comic.read_cover().expect("cover");
        assert_eq!(cover.original, [300, 400]);
        assert_eq!(cover.pixels.dimensions(), (144, 192));
        assert_eq!(cover.pixels.get_pixel(0, 0).0, [1, 25, 31, 255]);
        let target = RasterTarget::Viewport {
            bounds: [30, 40],
            max_side: 8192,
            scaler: Scaler::Lanczos3,
        };
        let preloaded = comic.preload_page_raster(1, target).expect("preload");
        assert_eq!(preloaded.downsampler, Some(Scaler::Lanczos3));
        assert_eq!(preloaded.pixels.dimensions(), (30, 40));
        for (index, expected) in [(2, 10), (0, 1), (1, 3), (2, 10), (2, 10), (1, 3)] {
            assert_eq!(
                comic.read_page(index).expect("turn").get_pixel(0, 0).0[0],
                expected
            );
        }
        comic.set_skip_unsupported_media(false);
        assert!(matches!(comic.read_page(1), Err(Error::UnsupportedPage)));
        assert_eq!(comic.saved_page(2), 1);
        let mut progress = ReadingProgress::default();
        progress
            .pages
            .insert(comic.path.clone(), comic.saved_page(2));
        let path = state_dir.path().join("progress.json");
        state::save(&path, &progress).expect("opt-in save");
        drop(comic);
        let saved: ReadingProgress = state::load(&path).expect("load progress");
        let comic = open(&entry.path).expect("reopen original");
        let resumed = comic.index_for_saved_page(saved.pages[&comic.path]);
        assert_eq!(
            comic.read_page(resumed).expect("resume").dimensions(),
            (60, 80)
        );
        assert_eq!(fs::read(&entry.path).expect("unchanged"), source);
    }
    assert_eq!(
        fs::read_dir(root.path())
            .expect("no extracted files")
            .count(),
        2
    );
}

#[test]
fn damaged_middle_page_can_be_skipped_and_source_changes_are_detected() {
    let root = tempfile::tempdir().expect("test folder");
    let path = root.path().join("broken.cbr");
    let image = png(2, 3, 41);
    let bytes = rar4(&[("1.png", &image), ("2.png", b"broken"), ("3.png", &image)]);
    fs::write(&path, bytes).expect("write comic");
    let comic = open(&path).expect("headers alone suffice");
    assert_eq!(comic.read_page(0).expect("first").dimensions(), (2, 3));
    assert!(matches!(comic.read_page(1), Err(Error::Image)));
    assert_eq!(comic.read_page(2).expect("last").dimensions(), (2, 3));
    assert_eq!(
        comic
            .retry_page_raster(0, RasterTarget::Fit([1, 1]))
            .expect("fresh worker")
            .original,
        [2, 3]
    );
    fs::write(&path, b"changed").expect("replace contents");
    assert!(matches!(comic.read_page(0), Err(Error::SourceChanged)));
}

#[test]
fn direct_reader_rejects_unsafe_and_unsupported_archives_without_creating_files() {
    let root = tempfile::tempdir().expect("test folder");
    let path = root.path().join("issue.cbr");
    let try_archive = |data: Vec<u8>| {
        fs::write(&path, data).expect("write source");
        open(&path)
    };
    let mut split = rar4(&[("1.png", b"data")]);
    split[10] |= 1;
    assert!(matches!(try_archive(split), Err(Error::Archive)));
    assert!(matches!(
        try_archive(b"not rar".to_vec()),
        Err(Error::Archive)
    ));
    assert!(matches!(
        try_archive(rar4(&[("file.gif", b"unsupported")])),
        Err(Error::Empty)
    ));
    assert!(matches!(
        try_archive(rar4(&[("../page.png", b"bad")])),
        Err(Error::UnsafePath)
    ));
    assert!(matches!(
        try_archive(rar4(&[("page.png", b"a"), ("page.png", b"b")])),
        Err(Error::UnsafePath)
    ));
    assert_eq!(fs::read_dir(root.path()).expect("no output").count(), 1);
}

#[test]
fn large_page_preload_defers_without_disrupting_the_regular_cursor() {
    use std::io::Write;
    let root = tempfile::tempdir().expect("test folder");
    let path = root.path().join("large.cbr");
    let mut bytes = Vec::new();
    let height = 4097;
    let mut encoder = png::Encoder::new(&mut bytes, 8192, height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::One);
    {
        let mut writer = encoder.write_header().expect("PNG header");
        let mut stream = writer.stream_writer().expect("PNG stream");
        for _ in 0..height {
            stream.write_all(&[0; 1024]).expect("write row");
        }
        stream.finish().expect("finish PNG");
    }
    let last = png(20, 24, 2);
    fs::write(&path, rar4(&[("1.png", &bytes), ("2.png", &last)])).expect("write CBR");
    let comic = open(&path).expect("open large comic");
    assert!(matches!(comic.read_cover(), Err(Error::LargeImage)));
    let cover = comic
        .read_visible_cover(&PageCancel::default())
        .expect("large worker");
    assert_eq!(cover.original, [8192, 4097]);
    assert_eq!(comic.read_page(1).expect("next").dimensions(), (20, 24));
}

// RAR5 main-header flags are independent of the file compression method.
// Stored data keeps both the direct and sequential paths deterministic.
fn rar5(flags: u8, name: &str, bytes: &[u8], page_size: u64) -> Vec<u8> {
    fn vint(output: &mut Vec<u8>, mut value: u64) {
        while value >= 128 {
            output.push(value as u8 | 128);
            value >>= 7;
        }
        output.push(value as u8);
    }
    fn header(archive: &mut Vec<u8>, body: &[u8]) {
        let mut bytes = Vec::new();
        vint(&mut bytes, body.len() as u64);
        bytes.extend(body);
        archive.extend(rawzip::crc32(&bytes).to_le_bytes());
        archive.extend(bytes);
    }
    let mut archive = b"Rar!\x1a\x07\x01\x00".to_vec();
    header(&mut archive, &[1, 0, flags]);
    let mut entry = vec![2, 2];
    vint(&mut entry, bytes.len() as u64);
    entry.push(4);
    vint(&mut entry, page_size);
    vint(&mut entry, 0o100644);
    entry.extend(rawzip::crc32(bytes).to_le_bytes());
    entry.extend([0, 1]);
    vint(&mut entry, name.len() as u64);
    entry.extend(name.as_bytes());
    header(&mut archive, &entry);
    archive.extend(bytes);
    header(&mut archive, &[5, 0, 0]);
    archive
}

#[test]
fn rar5_reads_in_memory_and_reserves_solid_streams_for_explicit_conversion() {
    let root = tempfile::tempdir().expect("fixture");
    let path = root.path().join("漫画.rar");
    let member = "漫画/표지.png";
    let image = png(22, 44, 93);
    for flags in [0, 4, 1] {
        let archive = rar5(flags, member, &image, image.len() as u64);
        fs::write(&path, &archive).expect("write comic");
        match flags {
            0 => assert_eq!(
                open(&path)
                    .expect("read RAR5")
                    .read_page(0)
                    .expect("page")
                    .dimensions(),
                (22, 44)
            ),
            4 => {
                assert!(matches!(open(&path), Err(Error::SolidRar)));
                let output = repack(&archive);
                assert!(output.status.success());
                let mut zip = zip::ZipArchive::new(Cursor::new(output.stdout)).expect("converted");
                let mut actual = vec![];
                zip.by_name(member)
                    .expect("same name")
                    .read_to_end(&mut actual)
                    .expect("page data");
                assert_eq!(actual, image);
            }
            _ => assert!(matches!(open(&path), Err(Error::Archive))),
        }
        assert_eq!(fs::read_dir(root.path()).expect("original only").count(), 1);
        assert_eq!(fs::read(&path).expect("source"), archive);
    }
}

#[test]
fn rar5_limits_are_checked_before_allocating_the_declared_page() {
    use lanreading::{
        comic::MAX_PAGE_BYTES,
        decoder::{DecoderLimit, MAX_RAR_BYTES},
    };
    let root = tempfile::tempdir().expect("fixture");
    let path = root.path().join("limits.rar");
    fs::write(&path, rar5(0, "1.png", b"x", MAX_PAGE_BYTES + 1)).expect("page fixture");
    let comic = open(&path).expect("read index");
    assert!(
        matches!(comic.read_page(0),Err(Error::DecoderLimit(DecoderLimit::PageBytes{bytes})) if bytes==MAX_PAGE_BYTES+1)
    );
    fs::write(&path, rar5(0, "metadata.txt", b"x", MAX_RAR_BYTES + 1)).expect("archive fixture");
    assert!(matches!(
        open(&path),
        Err(Error::DecoderLimit(DecoderLimit::RarContents))
    ));
}

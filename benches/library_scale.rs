use std::{
    error::Error,
    fs,
    hint::black_box,
    path::{Path, PathBuf},
    time::Instant,
};

use lanreading::{
    comic::Comic,
    library::{self, Scan, Sort},
    reading::Position,
    state::{self, LibraryIndex, ReadingProgress},
};

const SIZES: [usize; 7] = [100, 500, 1_000, 1_500, 2_000, 2_500, 3_000];
const CATEGORIES: [&str; 3] = ["Manga", "Comics", "Webtoons"];
const REPEATS: usize = 15;
const IMAGE_TRIALS: usize = 24;
const COVER_BATCH: usize = 12;
const COVER_SIDE: u32 = 192;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Metric {
    count: usize,
    operation: &'static str,
    times: Vec<f64>,
    state_bytes: Option<u64>,
}

impl Metric {
    fn print(mut self) {
        self.times.sort_by(f64::total_cmp);
        let len = self.times.len();
        let median = (self.times[(len - 1) / 2] + self.times[len / 2]) / 2.0;
        let p95 = self.times[(95 * len).div_ceil(100) - 1];
        println!(
            "{},{},{len},{median:.5},{p95:.5},{}",
            self.count,
            self.operation,
            self.state_bytes.map(|n| n.to_string()).unwrap_or_default()
        );
    }
}

fn record<T>(times: &mut Vec<f64>, run: impl FnOnce() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    let result = black_box(run()?);
    times.push(start.elapsed().as_secs_f64() * 1_000.0);
    Ok(result)
}

fn measure<T>(
    count: usize,
    operation: &'static str,
    trials: usize,
    state_path: Option<&Path>,
    mut run: impl FnMut(usize) -> Result<T>,
) -> Result<()> {
    let mut times = Vec::with_capacity(trials);
    for trial in 0..trials {
        record(&mut times, || run(trial))?;
    }
    let state_bytes = state_path.map(fs::metadata).transpose()?.map(|m| m.len());
    Metric {
        count,
        operation,
        times,
        state_bytes,
    }
    .print();
    Ok(())
}

fn main() -> Result<()> {
    let Some(fixtures) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!(
            "Usage: cargo bench --bench library_scale -- /path/to/writable/fixture-directory"
        );
        return Ok(());
    };
    let fixtures = fixtures.canonicalize()?;
    let source: Vec<_> = ["manga.cbz", "comic.cbz", "webtoon.cbz"]
        .iter()
        .map(|name| fixtures.join(name))
        .collect();
    let page_counts: Vec<_> = source
        .iter()
        .map(|path| {
            Comic::open_with_decoder(path, Path::new(env!("CARGO_BIN_EXE_lanreading-decoder")))
                .map(|comic| comic.page_count())
        })
        .collect::<lanreading::Result<_>>()?;
    let trial_dir = tempfile::Builder::new()
        .prefix("library-scale-")
        .tempdir_in(&fixtures)?;

    println!("comics,operation,trials,median_ms,p95_ms,state_bytes");
    for count in SIZES {
        benchmark_size(count, trial_dir.path(), &source, &page_counts)?;
    }
    Ok(())
}

fn benchmark_size(
    count: usize,
    bench_path: &Path,
    source: &[PathBuf],
    page_counts: &[usize],
) -> Result<()> {
    let base = bench_path.join(count.to_string());
    let root = base.join("Library");
    let roots = [root.clone()];
    let startup = root.join("Comics");
    let path_index = base.join("state/library.json");
    let path_progress = base.join("state/progress.json");
    let mut paths = Vec::with_capacity(count);
    for index in 0..count {
        let kind = index % CATEGORIES.len();
        let folder = root
            .join(CATEGORIES[kind])
            .join(format!("Series {}", index / 60 + 1));
        fs::create_dir_all(&folder)?;
        let comic = folder.join(format!("Issue {}.cbz", index + 1));
        fs::hard_link(&source[kind], &comic)?;
        paths.push(comic);
    }

    let warm = scan_sort(&roots)?;
    assert_eq!(warm.entries.len(), count);
    assert_eq!(warm.skipped, 0);
    measure(count, "private_scan_and_sort", REPEATS, None, |_| {
        scan_sort(&roots)
    })?;

    let index = LibraryIndex {
        roots: roots.to_vec(),
        ..LibraryIndex::default()
    };
    measure(
        count,
        "save_library_index",
        REPEATS,
        Some(&path_index),
        |_| Ok(state::save(&path_index, &index)?),
    )?;
    measure(
        count,
        "load_scan_and_filter_remembered_library",
        REPEATS,
        Some(&path_index),
        |_| {
            let index: LibraryIndex = state::load(&path_index)?;
            let scan = scan_sort(&index.roots)?;
            let matching = scan
                .entries
                .iter()
                .filter(|entry| entry.path.starts_with(&startup))
                .count();
            assert_eq!(matching, count.div_euclid(3) + usize::from(count % 3 > 1));
            Ok(matching)
        },
    )?;
    measure(count, "startup_folder_filter_only", REPEATS, None, |_| {
        Ok(warm
            .entries
            .iter()
            .filter(|entry| entry.path.starts_with(&startup))
            .count())
    })?;
    measure(count, "sort_by_size", REPEATS, None, |_| {
        let mut entries = warm.entries.clone();
        library::sort(&mut entries, Sort::Largest);
        Ok(entries)
    })?;
    // Save one position per comic, using first, quarter, middle, three-quarters and last.
    let mut progress = ReadingProgress {
        revision: 0,
        pages: paths
            .iter()
            .enumerate()
            .map(|(index, path)| (path.clone(), test_position(index, page_counts[index % 3])))
            .collect(),
    };
    let books_with_multiple_pages: Vec<_> = (0..count)
        .filter(|index| page_counts[index % 3] > 1)
        .collect();
    if books_with_multiple_pages.is_empty() {
        return Err("At least one fixture needs multiple pages.".into());
    }
    measure(
        count,
        "save_one_changed_position",
        REPEATS,
        Some(&path_progress),
        |trial| {
            let index = books_with_multiple_pages[(trial * 37) % books_with_multiple_pages.len()];
            let current = *progress
                .pages
                .get(&paths[index])
                .ok_or("Missing benchmark position")?;
            let next = (current + 1) % page_counts[index % 3];
            progress.pages.insert(paths[index].clone(), next);
            Ok(state::save(&path_progress, &progress)?)
        },
    )?;
    measure(
        count,
        "load_saved_positions",
        REPEATS,
        Some(&path_progress),
        |_| Ok(state::load::<ReadingProgress>(&path_progress)?),
    )?;

    // Test all lookups against the positions that were saved.
    let progress: ReadingProgress = state::load(&path_progress)?;
    assert_eq!(progress.pages.len(), count);
    measure(count, "restore_all_positions", REPEATS, None, |_| {
        let mut sum = 0;
        for (index, path) in paths.iter().enumerate() {
            let mut position = Position::default();
            position.set(progress.pages[path], page_counts[index % 3]);
            sum += position.page;
        }
        assert!(sum > 0);
        Ok(sum)
    })?;
    measure(count, "open_and_resolve_every_saved_page", 3, None, |_| {
        let mut sum = 0;
        for (index, path) in paths.iter().enumerate() {
            let comic = Comic::open_with_decoder(
                path,
                Path::new(env!("CARGO_BIN_EXE_lanreading-decoder")),
            )?;
            assert_eq!(comic.page_count(), page_counts[index % 3]);
            let page = progress.pages[&comic.path];
            let mut position = Position::default();
            position.set(page, comic.page_count());
            assert_eq!(position.page, page);
            sum += position.page;
        }
        assert!(sum > 0);
        Ok(sum)
    })?;

    // Interleave real archive opens to keep both scenarios exposed to the same host load.
    let mut first = Vec::new();
    let mut resumed = Vec::new();
    let mut cover = Vec::new();
    for trial in 0..IMAGE_TRIALS {
        let index = (trial * 37) % count;
        let path = &paths[index];
        let open_first = || open_page(path, &ReadingProgress::default());
        let open_saved = || open_page(path, &progress);
        if trial % 2 == 0 {
            record(&mut first, open_first)?;
            record(&mut resumed, open_saved)?;
        } else {
            record(&mut resumed, open_saved)?;
            record(&mut first, open_first)?;
        }
        record(&mut cover, || {
            Ok(
                Comic::open_with_decoder(
                    path,
                    Path::new(env!("CARGO_BIN_EXE_lanreading-decoder")),
                )?
                .read_page_fitted(0, [COVER_SIDE; 2])?,
            )
        })?;
    }
    for (operation, times) in [
        ("open_and_decode_first_page", first),
        ("open_and_decode_saved_page", resumed),
        ("decode_and_scale_one_cover", cover),
    ] {
        Metric {
            count,
            operation,
            times,
            state_bytes: None,
        }
        .print();
    }

    // Measure a viewport of covers using the same render size as the library.
    measure(count, "generate_twelve_visible_covers", 3, None, |trial| {
        for index in 0..COVER_BATCH {
            let path = &paths[(trial * COVER_BATCH + index) % count];
            black_box(
                Comic::open_with_decoder(
                    path,
                    Path::new(env!("CARGO_BIN_EXE_lanreading-decoder")),
                )?
                .read_page_fitted(0, [COVER_SIDE; 2])?,
            );
        }
        Ok(())
    })?;

    Ok(())
}

fn scan_sort(roots: &[PathBuf]) -> Result<Scan> {
    let mut scan = library::scan(roots)?;
    library::sort(&mut scan.entries, Sort::Name);
    Ok(scan)
}

fn test_position(index: usize, count: usize) -> usize {
    (count.saturating_sub(1) * (index / 3 % 5)) / 4
}

fn open_page(path: &Path, progress: &ReadingProgress) -> Result<image::RgbaImage> {
    let comic =
        Comic::open_with_decoder(path, Path::new(env!("CARGO_BIN_EXE_lanreading-decoder")))?;
    let mut position = Position::default();
    let page = progress.pages.get(&comic.path).copied().unwrap_or_default();
    position.set(page, comic.page_count());
    Ok(comic.read_page(position.page)?)
}

# LANReading

An offline comic, manga, manhwa, and webtoon reader for Wayland on Linux.
Open a CBZ, ZIP, CBR or RAR comic, or a folder of JPEG, PNG, WebP or BMP pages.

Simple, secure, and private.\
Made by Codex in [Rust](https://rust-lang.org/), built on the work of [egui](https://github.com/emilk/egui), [wgpu](https://github.com/gfx-rs/wgpu), and the wider open-source community.

[Download](https://github.com/rshxyz/LANReading/releases/latest) · [Installation](#install-the-flatpak) · [Settings](#settings) · [Security](#security-measures) · [Architecture](#architecture) · [Changelog](CHANGELOG.md)

LANReading opens comics read-only and uses a sandbox to parse archives and decode images. Reader pages and thumbnails stay in memory.

LANReading saves your preferences automatically. It saves your folder list and reading positions only if you enable those options.

- **Library** finds archives and image folders in your library and its subfolders. Bundled fonts display Japanese and Korean filenames.
- **Reader** fits large pages to the window and lets you zoom up to the source resolution, within graphics limits.
- **Benchmark Reader** shows the source page alongside the results of two downsamplers. Each panel shows its resolution and load time in milliseconds, including decoding and any resizing.
- **[Conversion](#convert-a-cbr-or-rar)** copies supported image pages into a new CBZ. The original stays unchanged.

## Screenshots

<table>
  <tr>
    <th width="50%">Default view</th>
    <th width="50%">Library list</th>
  </tr>
  <tr>
    <td valign="top">
      <a href="assets/screenshots/default.png"><img src="assets/screenshots/default.png" width="360" alt="LANReading on first launch with an empty library"></a>
    </td>
    <td valign="top">
      <a href="assets/screenshots/library-list.png"><img src="assets/screenshots/library-list.png" width="360" alt="Library list with comic names, file sizes, and modification dates"></a>
    </td>
  </tr>
  <tr>
    <th>Library thumbnails</th>
    <th>Reader</th>
  </tr>
  <tr>
    <td valign="top">
      <a href="assets/screenshots/library-thumbnails.png"><img src="assets/screenshots/library-thumbnails.png" width="360" alt="Library thumbnail grid showing Frank Reade Library covers"></a>
    </td>
    <td valign="top">
      <a href="assets/screenshots/reader.png"><img src="assets/screenshots/reader.png" width="360" alt="Reader displaying the cover of Frank Reade Library issue 1"></a>
    </td>
  </tr>
</table>

The sample covers are from *Frank Reade Library*, published by Frank Tousey from 1892 to 1898. [Digitized collection](https://digitalcommons.usf.edu/frank_reade/)

## Install the Flatpak

[Download the x86-64 Flatpak](https://github.com/rshxyz/LANReading/releases/latest). LANReading needs Wayland, Vulkan, Freedesktop 26.08, Landlock ABI 6 or newer, and seccomp.

No folders are shared by default. Replace `$HOME/Comics` with your comics folder.

```sh
flatpak install --user --bundle ./LANReading-1.0.22-x86_64.flatpak
flatpak override --user --filesystem="$HOME/Comics:ro" org.local.LANReading
```

To grant access in **Flatseal**, skip the second command. Under **LANReading → Filesystem → Other files**, add the full folder path with `:ro` at the end.

Open LANReading and choose **Add library folder → Locations**. Select the folder and click **Add this folder**.

### Read a CBR or RAR

Use **Open comic…** or choose a comic in Library or Benchmark Library. Only the read-only source folder is needed. LANReading indexes the archive, loads individual pages into memory and keeps reading positions under the original filename. It creates no CBZ.

Direct reading supports single-volume, unencrypted, non-solid archives that the Flatpak runtime can decode. A solid archive can require decompressing earlier pages to reach a later one. LANReading directs these archives to **Conversion**.

### Convert a CBR or RAR

Use this optional tab for a permanent CBZ copy, including supported solid RAR archives.

1. Keep the source folder read-only (`:ro`). Create a separate local folder for converted comics.
2. In **Flatseal → LANReading → Filesystem → Other files**, add the full output folder path with `:rw`. Restart LANReading. This grants the entire app write access to that folder.
3. Open **Conversion**, choose one CBR or RAR, select the output folder and click **Convert to CBZ**.
4. Move the new CBZ into your read-only library using your file manager. Click **Refresh** in Library.

LANReading copies visible JPEG, PNG, WebP and BMP pages with their original bytes and embedded metadata. It skips other files. Each copied page must decode before the CBZ is saved. Cancellation or a failed check discards the unfinished file. Existing files are never overwritten.

Use a single-volume, unencrypted archive and a local output filesystem that supports unnamed temporary files, such as ext4 or Btrfs. Some RAR compression methods and filenames are unsupported.

## Session behavior

- **Reader** starts at 100% zoom. Zoom and fit changes last for this session. Reopening a comic in the same window resumes reading.
- **Downsampler** changes only the current comic. Opening another comic restores **Settings → Default downsampler**. For example, if you set Lanczos3 as your default and switch to Mitchell or Source in Reader, the next comic uses Lanczos3.
- Small pages stay centered at their original size. Two-page spreads are centered together. Tall pages start at the top.
- If the decoder stops, **Retry page** starts a fresh decoder. If a page read detects a change to the source, **Reopen comic** keeps your place and zoom.
- **Library** and **Benchmark Library** share the current search and folder filter. Search starts blank after a restart.
- **Browse** and **Startup folder** list **All folders** first, then the libraries you added, then their subfolders. Each group sorts by name.
- **Benchmark Reader** keeps its place and zoom when you switch views.
- **Conversion** keeps running when you switch views. The selected source and destination stay in memory for this session.
- To open a comic at launch, pass its path after `flatpak run org.local.LANReading//stable`. For cache flags and diagnostic commands, see [Developer launch options](#developer-launch-options).

Click the app name to go back to Library. Drag the title bar or its text buttons to move the window. Double-click the blank area to maximize or restore.

Saved library folders are scanned at startup. **Refresh** scans the folder selected under **Browse** and its subfolders. Select **All folders** to scan every library. **Folders** marks unavailable libraries, and their comics and covers disappear until a refresh finds them again. An incomplete refresh keeps entries from locations it couldn’t inspect.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| Ctrl+O | Open a comic. In Conversion, choose a CBR or RAR source. |
| Ctrl+Left / Ctrl+Right | Previous or next comic in the current library results, in the selected sort order |
| R | Open a different random comic from the selected folder and its subfolders, or from every library when **All folders** is selected. The search text has no effect. |
| E | Go back one random jump in Reader, returning to the comic and page you left. Each window remembers up to five jumps in memory. |
| Left / Right | Turn a page or spread, following manga direction |
| Page Up / Page Down | Previous or next page or spread |
| Scroll up / down | Scroll the page. At an edge, scroll twice in the same direction to turn a page. |
| Home / End | First or last page or spread |
| + / − / 0 | Zoom in, zoom out, or reset zoom |
| H | Hide or show Reader and Benchmark bars |
| F11 | Toggle fullscreen |
| Escape | Reveal hidden bars, exit fullscreen, or return from Reader to Library |

## Settings

LANReading saves changes made in Settings automatically.

| Setting | Default | What it does |
| --- | --- | --- |
| Enable thumbnail view | Off | Adds a cover grid. Oversized covers load one at a time while visible. Opening a comic interrupts that work. |
| Save library folders to disk | Off | Saves the paths of your library folders and lets you choose a startup folder. |
| Save reading positions to disk | Off | Saves full comic paths and reading positions across launches, even if saving library folders is off. |
| Show full file path in Reader | Off | Shows the path in the filename bar. Reader errors show the affected path even when this is off. |
| Skip unsupported media | Off | Skips images and videos the reader recognizes but cannot display, such as GIF and MP4. Page numbers stay the same. When off, these pages show an orange warning. |
| Hide navigation bar in Reader | Off | Hides the navigation bar in Reader. |
| Hide Reader controls | Off | Hides the controls above the page. |
| Hide filename bar | Off | Hides the filename and page details. |
| Hide benchmark views | Off | Hides Benchmark Library and Benchmark Reader. |
| Hide conversion view | Off | Hides the Conversion tab. An active conversion keeps running. Show the tab again to check progress or cancel. |
| Startup fit | Fit page | Choose Fit page, Fit width, or Actual size. |
| Default downsampler | Lanczos3 | Choose Source, Lanczos3, Triangle, Hermite, Mitchell, or Catmull–Rom for each new comic. |

**Source** loads pages at their original resolution, up to 8,192 pixels per side or the graphics limit, whichever is lower. It keeps your fit and zoom. The filters size pages for the window. Actual size and pages at least three times as tall as they are wide always use source resolution within those limits.

Changing **Skip unsupported media** in Reader restarts the current mixed-media comic at its first supported page the next time you open it. Changing it in Library or Benchmark keeps your place.

### Saved toolbar preferences

| Toolbar | Saved preference | Default |
| --- | --- | --- |
| Reader | Reading direction and layout | Left to right, single page |
| Reader | Fullscreen and bar visibility | Windowed, all bars visible |
| Reader | Preload | Full comic |
| Library | Startup folder | All folders |
| Library | View and sort order | List, Name A–Z |
| Library | Visible columns | Name, Library, File size, Last modified |
| Benchmark Reader | Middle and right downsamplers | Triangle, Lanczos3 |

- Preload 5, 10 or 20 pages in each direction, choose **Full comic**, or turn preloading off.
- **Full comic** preloads as many pages as the cache can hold, starting with nearby pages.
- Reader and Benchmark Reader share a 512 MiB page texture cache per window. The decoder and other parts of the app use additional memory.
- Click a column to sort. **Name** includes the extension. **Comic title A–Z** sorts `Series.cbz`, `Series 2.cbz`, then `Series 10.cbz`.

## Data stored on disk

The Flatpak stores local app data under `~/.var/app/org.local.LANReading/`.

LANReading uses Linux file permissions to restrict access to your account. It stores JSON as plain text without encryption. It writes no files alongside your comics.

| File | Contents |
| --- | --- |
| `config/lanreading/settings.json` | Preferences, including the full startup folder path if you choose one |
| `config/lanreading/.settings.lock` | Empty file used to coordinate saves across windows |
| `data/lanreading/library.json` | Library folder paths, only if you enable folder saving |
| `data/lanreading/progress.json` | Full comic paths and the last reading position for each comic, only if you enable position saving |

Pages, thumbnails and benchmark comparisons stay in memory. Opening a comic manually, switching comics with Ctrl+Left or Ctrl+Right, clearing saved data or closing the window clears its random jump history. Paths that cannot be saved as UTF-8 also stay in memory. LANReading creates no log files.

### Removing saved data

| Action | What happens |
| --- | --- |
| Turn off a save option in Settings | Deletes the corresponding library or progress file. |
| Clear saved data | Resets all preferences, including toolbar choices, to their defaults. Deletes `library.json` and `progress.json`. Both save options turn off. |
| Folders → Forget… → Forget folder | Removes the folder from the library and keeps reading positions. |
| Folders → Forget… → Forget and erase positions | Removes the folder and erases its reading positions from memory and disk. Comics covered by another library folder keep their positions. |

These actions leave your comics and Flatpak permissions unchanged. **Clear saved data** keeps your current folders and open comic available in this window. It clears saved positions and random jump history. Reopen other windows to discard positions they still hold in memory.

### How saves work across windows

LANReading finishes writing a temporary file before replacing the old one. The empty `.settings.lock` file ensures that only one window saves settings at a time.

`library.json` and `progress.json` each contain one random number called `revision`. It helps prevent an older window from restoring folders or reading positions you removed. The number contains no timestamps or comic details. LANReading keeps no revision history.

### Settings file reference

Dotted names describe nested keys in `settings.json`. Omitted keys use the defaults below. If LANReading cannot read the file, it starts with defaults and leaves the file intact. To start over, choose **Settings → Clear saved data** and confirm. This replaces the unreadable file with default settings and clears the saved folder list and reading positions.

| Key | Default | Accepted values |
| --- | --- | --- |
| `privacy.remember_library` | `false` | `true` saves library folders across launches, `false` keeps them for the session |
| `privacy.remember_reading_position` | `false` | `true` saves comic paths and reading positions across launches, `false` keeps them for the session |
| `privacy.thumbnail_view_enabled` | `false` | `true` enables the thumbnail view, `false` disables it |
| `privacy.show_full_path` | `false` | `true` shows the full path in the filename bar, `false` shows the filename |
| `reader.skip_unsupported_media` | `false` | `true` skips media the reader recognizes but cannot display, `false` shows placeholders |
| `reader.hidden_bars.navigation` | `false` | `true` hides the navigation bar, `false` shows it |
| `reader.hidden_bars.reader` | `false` | `true` hides the Reader controls, `false` shows them |
| `reader.hidden_bars.filename` | `false` | `true` hides the filename bar, `false` shows it |
| `reader.manga` | `false` | `true` reads right to left, `false` reads left to right |
| `reader.two_pages` | `false` | `true` shows spreads, `false` shows one page |
| `reader.fullscreen` | `false` | `true` starts Reader fullscreen, `false` starts it windowed |
| `reader.fit` | `"page"` | `"page"`, `"width"`, `"actual"` |
| `reader.preload` | `"entire_comic"` | `"off"`, `"five"`, `"ten"`, `"twenty"`, `"entire_comic"` |
| `reader.scaler` | `"lanczos3"` | `"source"`, `"lanczos3"`, `"triangle"`, `"hermite"`, `"mitchell"`, `"catmull_rom"` |
| `library.startup_folder` | `null` | `null` for All folders or an absolute path to a saved library folder or subfolder |
| `library.view` | `"list"` | `"list"` or `"thumbnails"`. Thumbnails require **Enable thumbnail view**. |
| `library.columns` | `["name", "library", "size", "last_modified"]` | Array of visible column IDs chosen from `"name"`, `"library"`, `"size"`, and `"last_modified"`. `[]` uses all four columns. |
| `library.sort` | `"name"` | `"name"`, `"name_descending"`, `"comic_title"`, `"library"`, `"library_descending"`, `"smallest"`, `"largest"`, `"modified_newest"`, `"modified_oldest"` |
| `benchmark.disabled` | `false` | `true` hides both benchmark tabs, `false` shows them |
| `benchmark.middle` | `"triangle"` | `"lanczos3"`, `"triangle"`, `"hermite"`, `"mitchell"`, `"catmull_rom"` |
| `benchmark.right` | `"lanczos3"` | `"lanczos3"`, `"triangle"`, `"hermite"`, `"mitchell"`, `"catmull_rom"` |
| `conversion.disabled` | `false` | `true` hides the Conversion tab, `false` shows it |

If deletion fails, LANReading keeps saving disabled for that file and retries on the next launch. It lists the affected files in `privacy.pending_cleanup` as `"library"`, `"progress"` or both. It omits the key when no cleanup is pending.

## Security measures

LANReading treats comics and images as untrusted input.

| Component | Access and responsibilities |
| --- | --- |
| Flatpak | Allows Wayland and graphics access. Network access is disabled. No library folders are shared by default. |
| Main application | Can read files throughout each shared folder, even if they never appear in your library. Keep comics read-only (`:ro`). Only grant write access to a separate output folder if you use Conversion. |
| Conversion worker | Receives one read-only archive and one unnamed output file. It cannot open paths or create sockets. |
| Decoder workers | Receive individual read-only files from the app. They parse archives and decode pages without permission to open other files or create sockets. |
| Storage | Preferences are saved automatically. Saving library folders and reading positions is optional and disabled by default. [Saved data](#data-stored-on-disk) stays in local, unencrypted JSON files with access restricted to your Linux account. |
| Host system | LANReading relies on the Linux kernel, desktop, graphics drivers, Flatpak runtime and host memory allocator. |

LANReading requires a read-only mount for comics. A per-file portal grant is insufficient. Saved folders reopen without following symlinks.

Workers require Landlock ABI 6 and seccomp before parsing any file. Seccomp rejects `PROT_EXEC` in `mmap` and `mprotect`. The app and workers disable core dumps.

Archive workers reject unsafe paths, links and duplicate names. ZIP and CBZ workers check page headers, sizes and CRCs. RAR and CBR workers use the runtime’s `libarchive` RAR readers and check page names, declared sizes and extracted byte counts. All formats use the same image decoder and page limits.

The project has not published an independent security audit.

### Resource limits

| Limit | Regular worker | Temporary large worker |
| --- | ---: | ---: |
| Source pixels | Up to 33,554,432 | 33,554,433–121,500,000 |
| Linux data limit (`RLIMIT_DATA`, hard maximum) | 512 MiB | 2 GiB |
| Image library budget (best effort) | 256 MiB | 1 GiB |
| Reply timeout | 15 seconds | 60 seconds |

These limits apply per worker. Total app memory also includes the interface, textures and other workers.

| Input or output | Limit |
| --- | --- |
| Comic | 10,000 pages |
| ZIP archive | 20,000 entries, 32 MiB index |
| RAR archive | 20,000 entries, 32 MiB name budget including overhead, 8 GiB total declared data |
| Optional CBZ conversion | 8 GiB output. Repacking has a 512 MiB Linux data limit and a five-minute timeout. Page verification uses the decoder limits above. |
| Encoded image | 64 MiB per page and 64 MiB per compressed ZIP entry |
| Source dimensions | 32,768 px per side and 121,500,000 pixels total (9,000 × 13,500 in either orientation) |
| Output texture | 8,192 px per side or the graphics limit, whichever is lower |

[Decoder sandbox](src/decoder/sandbox.rs) · [Archive checks](src/decoder/archive.rs) · [Report a vulnerability](SECURITY.md)

## Architecture

```mermaid
flowchart TD
    files["Read-only comic folders"]
    subgraph app["LANReading Flatpak"]
        ui["Main process · egui, Library, Reader, Benchmark and Conversion"]
        converter["Optional RAR conversion worker"]
        ui -->|Read-only source and unnamed output| converter
        converter -->|CBZ for verification| ui
        storage["Local JSON files"]
        subgraph workers["Sandboxed CPU decoding and downsampling"]
            regular["ZIP, RAR or image worker · pages and covers"]
            large["Temporary worker · one large page"]
        end
        renderer["wgpu · Vulkan"]
        ui <-->|Settings and saves| storage
        ui <--> regular
        ui <--> large
        ui -->|Textures| renderer
    end
    files --> ui
    ui -->|Save after verification| output["Optional writable output folder"]
    renderer --> display["Wayland display"]
```

Decoder workers accept only read-only regular files passed over a Unix socket. They parse archives and return RGBA pixels. The app checks dimensions and buffer sizes before uploading textures.

| Component | Behavior |
| --- | --- |
| [CBR and RAR](src/bin/lanreading-rar/archive.rs) | A dedicated decoder reads archive headers and loads requested pages. It reuses its position for forward reads. Backward jumps can require scanning earlier headers again. |
| [Conversion](src/conversion.rs) | An isolated [worker](src/bin/lanreading-rar/main.rs) repacks image pages. The app checks the CBZ in a separate decoder before giving the file its final name. |
| [Reader](src/desktop/page_cache.rs) | Reuses a worker per comic. A jump to an uncached page can interrupt a preload. Turning to the page already loading lets it finish. |
| [Large pages](src/decoder.rs) | Each app instance decodes one large page at a time. Large-page preloading extends one page or spread in each direction. |
| [PNG](src/decoder/archive/png_rows.rs) | Large static, noninterlaced images decode row by row. |
| [JPEG and WebP](src/decoder/archive.rs) | Workers decode the full image. When shrinking large RGB or grayscale pages, they convert rows individually to avoid a second full-size copy. |
| [Covers](src/desktop.rs) | Library and Benchmark Library share up to 300 covers, each at most 192 px per side. Regular covers preload in batches of 10, including while you read. |
| Oversized covers | Above 33,554,432 source pixels, only covers visible in the grid can use the large decoder. Scrolling a cover out of view or leaving the grid cancels its decode. Returning to it retries the load. |

Each worker inherits `LD_PRELOAD` when set. The Flatpak disables Mesa’s shader disk cache. LANReading omits Linux AT-SPI screen-reader integration.

[Library](src/library.rs) · [Comic loader](src/comic.rs) · [Storage](src/state.rs)

## Dependencies

| Component | Rust crates | Purpose |
| --- | --- | --- |
| Interface | `eframe`, `egui` | Manage the Wayland window and draw the interface |
| Rendering | `wgpu` | Display pages and the interface using Vulkan |
| Images | `image`, `png` | Decode and resize pages, including row-by-row decoding for large, noninterlaced static PNGs |
| Archives | `rawzip`, `flate2` | Read CBZ and ZIP entries, decompress Deflate data in memory and write CBZ files |
| Sandbox | `landlock`, `seccompiler` | Restrict worker access to files, networks and system calls |
| Linux | `rustix`, `libc` | Pass file descriptors between processes and enforce resource limits |
| Storage | `serde`, `serde_json`, `tempfile` | Read and write JSON and replace saved files atomically |
| Errors | `thiserror` | Define application errors and their messages |

Only the RAR worker links to `libarchive` from the Freedesktop runtime. It runs in either read-only decoding mode or explicit conversion mode.

`eframe` brings in `egui`. Tests use `zip` to create sample archives.
See [Cargo.toml](Cargo.toml) for direct dependencies and [Cargo.lock](Cargo.lock) for exact versions.

## Developer launch options

| Option | Action |
| --- | --- |
| `--native-cache` / `--viewport-cache` | Use source-resolution or viewport-sized textures for this launch. |
| `--check COMIC_OR_IMAGE_FOLDER` | Diagnostic used mainly by automated tests. Checks supported pages in order and exits at the first failure. Page errors include the original page number and reason. Output omits file paths. |
| `--benchmark-cache roundtrip COMIC` / `--benchmark-cache jumps COMIC` | Print cache timings as CSV. |
| `--version` / `--help` | Print the version or usage. |

You can run `--check` to troubleshoot a comic. In normal use, Reader reports the page number and reason automatically when a page fails to load.

## Build and test

Use Rust 1.95 or newer, Python 3, and Freedesktop SDK and Platform 26.08.

```sh
flatpak install --user flathub org.freedesktop.Sdk//26.08 org.freedesktop.Platform//26.08
cargo fetch --locked
scripts/sdk-cargo fmt --check
scripts/sdk-cargo clippy --offline --locked --all-targets -- -D warnings
scripts/sdk-cargo test --offline --locked
```

### Installed Flatpak checks

Run `scripts/build-flatpak` to build `dist/LANReading-<version>-<arch>.flatpak` locally.
Run `scripts/check-flatpak BUNDLE` to verify permissions, ZIP and RAR reading, conversion and a fresh profile in a disposable installation. Add `--wayland-smoke` for an automated software Vulkan check or `--desktop` to try the picker and reader yourself.

### Prepare a GitHub release

**Verify Flatpak** skips pull requests and pushes to `main` that change only top-level Markdown files, `docs/` or `assets/screenshots/`. Mixed changes, version tags and manual runs still get a full build.

1. Run `scripts/check-dependencies --update` to update compatible crates, fetch them and audit the new lockfile. Review the changes, run the SDK tests and check the installed Flatpak.
2. Include the tested `Cargo.lock` in the release commit. Run `scripts/check-dependencies --release` before pushing to `main`. Wait for **Verify Flatpak** to pass.
3. From that clean checkout, run `scripts/push-release-tag vX.Y.Z` using the version in `Cargo.toml`. The script verifies the commit and repeats the release dependency check.
4. Publish the GitHub release with the verified files from the tag run. Manual runs are for testing.

To build locally, run `scripts/build-flatpak --release` from the release commit on a host that supports Flatpak’s sandboxed icon validator.

The output is in `dist/release-<commit>-<arch>/`. Run `sha256sum --check SHA256SUMS` there and use `scripts/check-flatpak BUNDLE --desktop` on Secureblue. Attach the bundle, checksums, compiler version, build information, and crate inventory to the matching GitHub release tag.

To sign a Flatpak remote, pass a GPG fingerprint to `scripts/build-flatpak --release`. For a future store submission, see the [Flathub submission guide](https://docs.flathub.org/docs/for-app-authors/submission).

### Dependency maintenance

Run `scripts/check-dependencies` weekly to audit and list updates without changing the lockfile. Before release testing, also review major crate upgrades, Rust, Flatpak, CI actions, cargo-audit and bundled fonts.

The `--release` check stops if the audit fails or Cargo would change the tested lockfile. Apply updates in the test build and repeat the checks before publishing.

For library benchmarks and contribution notes, see [CONTRIBUTING.md](CONTRIBUTING.md).

GPL-3.0-only. See [COPYING.txt](COPYING.txt), [NOTICE](NOTICE), and [CHANGELOG.md](CHANGELOG.md).

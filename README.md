# LANReading

An offline comic, manga, manhwa, and webtoon reader for Wayland on Linux.
Open a CBZ or ZIP archive, or a folder of JPEG, PNG, WebP, or BMP pages.

Simple, minimal, auditable, private, and security-minded. Reading stays local, and saving activity to disk is optional.

- **Library** finds archives and image folders in your library and its subfolders. Bundled fonts display Japanese and Korean filenames.
- **Reader** fits large pages to the window and lets you zoom up to the source resolution, within graphics limits.
- **Benchmark Reader** compares the source page with two downsamplers and shows their sizes and timings.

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
flatpak install --user --bundle ./LANReading-1.0.12-x86_64.flatpak
flatpak override --user --filesystem="$HOME/Comics:ro" org.local.LANReading
```

To grant access in **Flatseal**, skip the second command. Under **LANReading → Filesystem → Other files**, add the full folder path with `:ro` at the end.

Open LANReading and choose **Add library folder → Locations**. Select the folder and click **Add this folder**.

## Session controls and launch options

- **Reader** starts at 100% zoom with your saved fit mode and downsampler. Changes to those three controls last for the session. Comics resume where you left off while the app is open.
- If the decoder stops, **Retry page** starts a fresh decoder. If a page read detects a change to the source, **Reopen comic** keeps your place and zoom.
- **Library** and **Benchmark Library** share the current search and folder filter. Search starts blank after a restart.
- **Benchmark Reader** keeps its place and zoom when you switch views.
- To open a comic at launch, pass its path after `flatpak run org.local.LANReading//stable`. For cache flags and diagnostic commands, see [Developer launch options](#developer-launch-options).

Click the app name to go back to Library. Drag the title bar or its text buttons to move the window. Double-click the blank area to maximize or restore.

Saved library folders are scanned at startup. **Refresh** scans the folder selected under **Browse** and its subfolders. Select **All folders** to scan every library. **Folders** marks unavailable libraries, and their comics and covers disappear until a refresh finds them again. An incomplete refresh keeps entries from locations it couldn’t inspect.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| Ctrl+O | Open a comic |
| Ctrl+Left / Ctrl+Right | Previous or next comic in the current library results, in the selected sort order |
| R | Open a different random comic from the selected folder and its subfolders, or from every library when **All folders** is selected. The search text has no effect. |
| Left / Right | Turn a page or spread, following manga direction |
| Page Up / Page Down | Previous or next page or spread |
| Scroll up / down | Scroll the page. At an edge, scroll twice in the same direction to turn a page. |
| Home / End | First or last page or spread |
| + / − / 0 | Zoom in, zoom out, or reset zoom |
| H | Hide or show Reader and Benchmark bars |
| F11 | Toggle fullscreen |
| Escape | Reveal hidden bars, exit fullscreen, or return from Reader to Library |

## Settings

Settings are saved as you change them.

| Setting | Default | What it does |
| --- | --- | --- |
| Enable thumbnail view | Off | Adds a cover grid. Visible pages take priority over loading covers. Covers above 33,554,432 pixels show a placeholder. You can still open the comic. |
| Save library folders to disk | Off | Keeps your library folders and lets you choose a startup folder. |
| Save reading positions to disk | Off | Resumes reading across launches. |
| Show full file path in Reader | Off | Shows the full path in the filename bar. Comic errors always show the affected path in the reader. |
| Load pages at source file resolution | Off | Keeps source dimensions up to the graphics limit. |
| Skip unsupported media | Off | Skips unsupported images and videos while keeping the original page numbers. With skipping off, unsupported pages show an orange warning. Changing this in Reader restarts the current mixed-media comic on its next open. Changing it in Library or Benchmark keeps your reading position. |
| Hide navigation bar in Reader | Off | Hides the navigation bar in Reader. |
| Hide Reader controls | Off | Hides the controls above the page. |
| Hide filename bar | Off | Hides the filename and page details. |
| Hide benchmark views | Off | Hides Benchmark Library and Benchmark Reader. |
| Startup fit | Fit page | Choose Fit page, Fit width, or Actual size. |
| Default downsampler | Lanczos3 | Choose Lanczos3, Triangle, Hermite, Mitchell, or Catmull–Rom. |

### Preferences saved from the toolbars

| Where | What gets saved |
| --- | --- |
| Reader | Manga direction, two-page view, fullscreen, hidden bars, and preload. Preload defaults to Full comic. You can turn it off or choose 5, 10, or 20 pages each way. For pages above 33,554,432 pixels, Reader preloads only the neighboring page or spread in each direction. Nearby ordinary pages load first. Jumping to an uncached page interrupts an unneeded preload. Turning to a page already loading lets it finish. If you return to a skipped page before it is cached, Reader loads it again. Reader and Benchmark share a 512 MiB texture cache per window. |
| Library | Startup folder, List or Thumbnails, sort order, and visible columns. The defaults are All folders, List, and Name A–Z, with Name, Library, File size, and Last modified visible. Click a column to sort. |
| Benchmark Reader | The middle and right downsamplers. They start at Triangle and Lanczos3. |

**Name A–Z** and **Name Z–A** sort full filenames. Choose **Comic title A–Z** to put an unnumbered comic before its numbered issues. This option compares titles first and uses the archive extension to break ties. Both styles sort digits numerically.

## Library data on disk

The Flatpak stores local app data under `~/.var/app/org.local.LANReading/`.

| Data | Path under that directory |
| --- | --- |
| Settings | `config/lanreading/settings.json` |
| Saved library folders | `data/lanreading/library.json` |
| Saved comic paths and page numbers | `data/lanreading/progress.json` |

Saving folders and positions is opt-in. Turning off a save option removes its file. **Clear saved data** removes both files, resets privacy and the startup folder, and switches the library to List. Paths that cannot be saved as UTF-8 stay in memory.

In **Folders → Forget…**, choose **Forget folder** to keep reading positions or **Forget and erase positions** to remove them from this session and saved history. Comics covered by another library folder keep their positions. Either choice leaves files and Flatpak permissions alone. Reopen any other LANReading windows after erasing history to use the updated saved data.

Pages, thumbnails, and comparisons stay in memory. LANReading creates no log files.

### Settings file reference

Dotted names describe nested keys in `settings.json`. Omitted keys use the defaults below. If the file contains an unknown key or an invalid value, LANReading reports an error, starts with defaults, and leaves the file intact.

| Key | Default | Accepted values |
| --- | --- | --- |
| `privacy.remember_library` | `false` | `true` saves library folders across launches, `false` keeps them for the session |
| `privacy.remember_reading_position` | `false` | `true` saves reading positions across launches, `false` keeps them for the session |
| `privacy.thumbnail_view_enabled` | `false` | `true` enables the thumbnail view, `false` disables it |
| `privacy.show_full_path` | `false` | `true` shows the full path in the filename bar, `false` shows the filename |
| `reader.source_sizing` | `false` | `true` keeps source resolution within graphics limits, `false` sizes pages for the viewport |
| `reader.skip_unsupported_media` | `false` | `true` skips unsupported image and video entries, `false` shows their placeholders |
| `reader.hidden_bars.navigation` | `false` | `true` hides the navigation bar, `false` shows it |
| `reader.hidden_bars.reader` | `false` | `true` hides the Reader controls, `false` shows them |
| `reader.hidden_bars.filename` | `false` | `true` hides the filename bar, `false` shows it |
| `reader.manga` | `false` | `true` reads right to left, `false` reads left to right |
| `reader.two_pages` | `false` | `true` shows spreads, `false` shows one page |
| `reader.fullscreen` | `false` | `true` starts Reader fullscreen, `false` starts it windowed |
| `reader.fit` | `"page"` | `"page"`, `"width"`, `"actual"` |
| `reader.preload` | `"entire_comic"` | `"off"`, `"five"`, `"ten"`, `"twenty"`, `"entire_comic"` |
| `reader.scaler` | `"lanczos3"` | `"lanczos3"`, `"triangle"`, `"hermite"`, `"mitchell"`, `"catmull_rom"` |
| `library.startup_folder` | `null` | `null` for All folders or an absolute path to a saved library folder or subfolder |
| `library.view` | `"list"` | `"list"` or `"thumbnails"`. Thumbnails require **Enable thumbnail view**. |
| `library.columns` | `["name", "library", "size", "last_modified"]` | Array of visible column IDs chosen from `"name"`, `"library"`, `"size"`, and `"last_modified"`. `[]` uses all four columns. |
| `library.sort` | `"name"` | `"name"`, `"name_descending"`, `"comic_title"`, `"library"`, `"library_descending"`, `"smallest"`, `"largest"`, `"modified_newest"`, `"modified_oldest"` |
| `benchmark.disabled` | `false` | `true` hides both benchmark tabs, `false` shows them |
| `benchmark.middle` | `"triangle"` | `"lanczos3"`, `"triangle"`, `"hermite"`, `"mitchell"`, `"catmull_rom"` |
| `benchmark.right` | `"lanczos3"` | `"lanczos3"`, `"triangle"`, `"hermite"`, `"mitchell"`, `"catmull_rom"` |

LANReading manages `privacy.pending_cleanup` for library and progress files
awaiting deletion. Its values are `"library"` and `"progress"`. The key is
omitted when empty.

## Security review

- The bundle requests Wayland and graphics devices. You choose which folders to share. LANReading requires read-only mounts for comics and libraries. The in-app picker uses existing grants, and saved library roots reopen without following symlinks.
- Decoder workers accept read-only regular files and require Landlock ABI 6 and seccomp. Seccomp rejects `PROT_EXEC` in `mmap` and `mprotect` after decoder startup. The encoded page and its ZIP-compressed entry each have a 64 MiB limit. Images can be up to 32,768 pixels per side and 121,500,000 pixels total, including 9,000 × 13,500 px in either orientation. The renderer receives images up to 8,192 pixels per side, within the graphics limit. Both the app and workers disable core dumps.
- The regular worker uses a 512 MiB Linux data limit and a 256 MiB best-effort image-library budget. Pages above 33,554,432 pixels use a temporary worker with a 2 GiB Linux data limit and a 1 GiB best-effort image-library budget. Each app instance dispatches one large page at a time. Resizing uses a row at a time for large pages, transparent images and memory-intensive resizes.
- The large worker decodes static, noninterlaced PNGs one row at a time. It keeps the encoded file, filter buffers and final image in memory. Other images still use the full decoded source. When shrinking large RGB or grayscale JPEG and WebP pages, the worker converts one row at a time to avoid a second full-size copy.
- Optional saves use private files and atomic writes. A settings lock and per-file revisions guard against stale writes from other windows. The decoder uses the allocator configured through `LD_PRELOAD` when present.
- Archive pages decode in memory. The Flatpak has no network permission. The Linux AT-SPI screen-reader integration was removed.

To report a vulnerability, see the [Security policy](SECURITY.md).

## Architecture

```mermaid
flowchart TD
    files["Comic archives and image folders"]
    display["Wayland display"]
    subgraph flatpak["LANReading Flatpak"]
        library["Library, picker, and comic loader"]
        reader["Reader and Benchmark · egui and in-memory caches"]
        decoder["Decoder subprocess · archive parsing, image decoding, CPU downsampling"]
        renderer["wgpu · Vulkan"]
        storage["App-private JSON · settings, optional library and progress"]
        library -->|Selected comic| reader
        reader -->|Read-only file descriptors and requests| decoder
        decoder -->|RGBA pixels| reader
        reader -->|Textures| renderer
        reader <-->|Load and save| storage
    end
    files -->|Read-only mounts| library
    renderer --> display
```

The main process sends read-only file descriptors over a local Unix socket. The worker enforces Landlock and seccomp before it receives a file. It parses archives, decodes pages, and returns pixel data that the main process checks before uploading textures. [Library](src/library.rs) · [Comic loader](src/comic.rs) · [Desktop](src/desktop.rs) · [Decoder](src/decoder.rs) · [Storage](src/state.rs)

## Developer launch options

wgpu renders the egui interface with Vulkan. The CPU decodes and downsamples pages. The Flatpak disables Mesa’s shader disk cache. Library and Benchmark Library share an in-memory cache of up to 300 covers. Preloading continues while the window is covered. Cover requests use only the regular worker and return images up to 192 pixels per side. When a visible page needs decoding, a cover already in progress can finish before the batch pauses.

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
Run `scripts/check-flatpak BUNDLE` to verify permissions, the decoder, and a fresh profile in a disposable installation. Add `--wayland-smoke` for an automated software Vulkan check or `--desktop` to try the picker and reader yourself.

### Prepare a GitHub release

The **Verify Flatpak** workflow builds and tests the Stable bundle from a clean checkout. Pushes to `main`, tags and manual runs save a downloadable artifact.

Push the release commit to `main` and wait for **Verify Flatpak** to pass. From a clean checkout of that commit, run `scripts/push-release-tag vX.Y.Z` with the version in `Cargo.toml`. The script checks the commit and workflow result, then reruns the dependency checks before pushing the tag. Use the artifact from the successful tag run for the release.

To build locally, run `scripts/build-flatpak --release` from the release commit on a host that supports Flatpak’s sandboxed icon validator.

The output is in `dist/release-<commit>-<arch>/`. Run `sha256sum --check SHA256SUMS` there and use `scripts/check-flatpak BUNDLE --desktop` on Secureblue. Attach the bundle, checksums, compiler version, build information, and crate inventory to the matching GitHub release tag.

To sign a Flatpak remote, pass a GPG fingerprint to `scripts/build-flatpak --release`. For a future store submission, see the [Flathub submission guide](https://docs.flathub.org/docs/for-app-authors/submission).

### Dependency maintenance

Run `scripts/check-dependencies` weekly and before release. Review security findings promptly and routine updates monthly. Verify dependency changes against the installed Flatpak.

For library benchmarks and contribution notes, see [CONTRIBUTING.md](CONTRIBUTING.md).

GPL-3.0-only. See [COPYING.txt](COPYING.txt), [NOTICE](NOTICE), and [CHANGELOG.md](CHANGELOG.md).

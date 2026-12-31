# Changelog

## 1.0.22

- **Settings → Clear saved data** resets all preferences and clears the saved folder list and reading positions. It works even when LANReading cannot read `settings.json`. Your comics and Flatpak permissions stay unchanged.
- **Hide conversion view** hides the Conversion tab. An active conversion keeps running.
- Updated `thiserror` and `thiserror-impl` to 2.0.29.

## 1.0.21

- Reader now uses only `reader.scaler` for the default downsampler. Settings files with a removed key trigger the usual settings error and stay untouched.

## 1.0.20

- Choose Source or a filter in Settings → Default downsampler.
- Change the downsampler in Reader for the current comic. Opening another comic restores your saved default. Benchmark Reader keeps its own choices.

## 1.0.19

- Open supported single-volume CBR and RAR comics directly from read-only folders. Library covers, preloading, reading positions and Benchmark Reader work with the original archive.
- Use the optional Conversion tab to save a CBZ copy, including for supported solid archives. Grant write access to a separate output folder. LANReading checks every copied page and never replaces an existing file.
- Update compatible Rust dependencies. The default Flatpak permissions stay the same.

## 1.0.17

- Speed up resizing for large pages and covers while keeping the same downsampling filters.
- Reduce peak memory when opening CBZ and ZIP files with many long filenames. The page list and duplicate check now share one copy of each page name.
- Update Rust dependencies, including the library used to decompress ZIP entries.

## 1.0.16

- Check for pending compatible crate updates before tagging a release.
- Update egui and eframe to 0.38.1. This includes a fix for continuous redrawing on Wayland while a text field has focus.

## 1.0.15

- Update compatible Rust dependencies, including the JPEG decoder. Release preparation now updates and audits the lockfile before testing.

## 1.0.14

- Center small pages and two-page spreads in Reader. Pages taller than the reading area still start at the top.
- Press E to retrace up to five random comic jumps in the current Reader window. Each jump remembers the comic and page in memory only.

## 1.0.13

- List added library folders before subfolders in Browse and Startup folder. A subfolder added as a library appears once, with the other libraries.
- Load oversized covers one at a time in the visible thumbnail grid. Scrolling away or opening a comic interrupts the decode.

## 1.0.12

- Interrupt regular background page loads when jumping to an uncached page. Keep a preload running when you turn to that page.
- Reduce peak memory when shrinking large RGB and grayscale JPEG or WebP pages.

## 1.0.11

- Preload nearby ordinary pages first, then oversized neighbors. Interrupt a large background decode when another page needs to be shown.
- Decode large static, noninterlaced PNGs one row at a time to reduce peak memory.
- Combine the installation and read-only folder setup instructions.

## 1.0.10

- Remove the default Documents grant. Share a comics folder read-only through Flatseal or the Flatpak CLI.
- Prioritize visible pages and keep cover generation in the regular decoder. Oversized covers get a placeholder.
- Limit temporary memory during resizing and prevent transparent pixels from tinting visible edges.
- Offer to erase a folder’s reading positions when forgetting it. Keep the positions of comics shared with other library folders.
- Protect saved folders and reading positions from stale windows. Keep paths with invalid UTF-8 in memory without blocking other saves.
- Preserve Reader progress when changing **Skip unsupported media** in another view. Holding Escape in Benchmark Reader reveals hidden bars once.

## 1.0.9

- Support up to 121,500,000 pixels with a separate sandboxed worker for large pages.
- Use Escape to return to Library after revealing controls or leaving fullscreen.
- Show unsupported media in orange and restart a mixed-media comic on its next open after changing the skip setting in Reader.
- Update Serde to 1.0.230.

## 1.0.7

- Put the read-only folder setup alongside the Flatpak install instructions.
- Keep loading library covers in the background while you read.
- Show oversized pages as yellow warnings and let you turn past them. Include image dimensions and the exceeded limit when available.
- Add an optional **Skip unsupported media** setting for mixed-media comics. Skipping preserves original page numbers in the existing toolbar.
- Disable core dumps for command-line diagnostics as well as the desktop reader.

## 1.0.6

- Explain how to grant read-only access to just your comics folder during Flatpak setup.
- Block explicit requests for executable memory after the isolated decoder starts.

## 1.0.5

- Update `serde_json` to 1.0.157 to address RUSTSEC-2026-0649 before publishing the Flatpak.

## 1.0.4

- Include the version and architecture in Flatpak filenames.
- Clarify that a library folder with no subfolders can still be added.

## 1.0.3

- Press **R** in Reader to open a random comic from the selected folder or from all libraries. The search text has no effect.
- Add **Comic title A–Z** to put an unnumbered comic before numbered issues by comparing titles before archive extensions.
- Refresh the selected library folder and its subfolders, or scan every root with **All folders**. Remove comics and covers when a root becomes unavailable. Keep last-known entries from unreadable locations during a partial refresh.
- Retry a page with a fresh decoder when the worker stops, and reopen a comic when a source change is detected during a read.
- Include the page number in `--check` errors for automated tests and troubleshooting.

## 1.0.2

- Grant read-only Documents access by default. The in-app picker lists the configured Documents directory and other read-only folder grants.

## 1.0.1

- Show comic failures in red with the affected path. Report the measured file size, width, height, or total pixel count when it exceeds a limit.
- Allow encoded image pages up to 64 MiB.

## 1.0.0

- Read CBZ and ZIP archives and image folders with single-page, spread, and manga layouts.
- Browse local libraries with list and thumbnail views. Saving folders and reading positions is optional.
- Display Japanese and Korean filenames with bundled fonts. Share in-memory thumbnails between Library and Benchmark Library.
- Render with wgpu and Vulkan on Wayland. Compare five downsamplers in Benchmark Reader.
- Open comic files read-only and decode pages in a separate sandboxed process.
- Install as the `org.local.LANReading` Flatpak.

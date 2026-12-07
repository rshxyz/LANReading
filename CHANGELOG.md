# Changelog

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

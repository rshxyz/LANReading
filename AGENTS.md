# LANReading

See `NOTICE` for the project's source history and credits.

- Build and test with Cargo, preferably inside the Freedesktop 26.08 SDK.
- Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
- Before release testing, update compatible crates with `scripts/check-dependencies --update`. Review new major versions, Rust and Cargo, the Flatpak runtime and SDK, CI actions, cargo-audit and bundled fonts in the same pass.
- Review the lockfile and Linux runtime crate changes. Run `scripts/check-dependencies --release` before pushing a release commit. Publish the tested lockfile unchanged. Retest after any dependency change.
- Keep core/archive/library code independent of egui.
- Keep only current settings, saved data schemas and build options. Remove obsolete code and tests with the feature. Add backward compatibility, aliases or migrations only on explicit request.
- Preserve `COPYING.txt` and upstream attribution.
- English only. The desktop app runs in Flatpak on Wayland.
- The Flatpak has no default library filesystem grant. Require explicit read-only folder access.
- No runtime network, shell command execution, or telemetry.
- Default sessions must not write reading history, progress, thumbnails, or page caches.
- Library persistence requires an explicit user action.
- Never log filenames, comic titles, or full paths.
- Enforce stream, image, archive-entry, scan, and cache limits. Do not extract archives to disk.
- Add meaningful tests for malformed input, privacy state, sorting, and reader navigation.
- Do not add PDF, EPUB, a server, Comic Vine, or online metadata.

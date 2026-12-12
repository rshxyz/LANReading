# Development and releases

See [Build and test](README.md#build-and-test) for the Rust SDK workflow and
[Prepare a GitHub release](README.md#prepare-a-github-release) for packaging
and release checks. See [Security policy](SECURITY.md) for private reporting.

Use generated or redistributable test fixtures. Keep local profiles, sample
comics, benchmark output, and build output outside the tagged source. Use
`git archive --format=tar HEAD | tar -tf -` to check the source archive before
release.

For a dependency change, review upstream notes, the lockfile, and the packaged
Linux crate inventory. Run the locked SDK checks and the installed Flatpak
checks. Exercise the file picker, comic decoding, and navigation on Secureblue.

## Library benchmarks

Put representative archives named `manga.cbz`, `comic.cbz`, and `webtoon.cbz`
in a writable directory inside `target/`. Use covers of at most 33,554,432 pixels
so every case measures a rendered cover.

```sh
scripts/sdk-cargo bench --offline --locked --bench library_scale -- \
  "$PWD/target/library-benchmark"
```

The benchmark creates libraries of 100 to 3,000 entries using hard links. It
checks saved positions, image decoding, and thumbnail generation. The CSV
reports median and 95th-percentile times with warm filesystem caches.

For preload options and the page cache limit, see [Saved toolbar preferences](README.md#saved-toolbar-preferences).

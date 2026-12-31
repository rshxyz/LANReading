# Security policy

This policy covers LANReading on Linux with Wayland. It reads comics
offline and treats comic and image data as untrusted. The decoder requires
Landlock ABI 6 and seccomp before processing files. It only receives read-only
regular file descriptors. The desktop, kernel, Flatpak runtime, and host allocator
configuration are trusted. Reading activity stays in memory by default.
The desktop reader, command-line diagnostics and workers disable core dumps before loading private data.
The bundle grants a Wayland socket and DRI device access. It requests no
default access to user folders. The in-app file browser uses existing
filesystem permissions. In the Flatpak, comic and library paths require
read-only mounts, checked on each opened source descriptor. Saved library roots
reopen without following symlinks.
The mount policy also rejects document portal paths
with per-item read-only access.

Only the RAR worker links to the runtime's libarchive. Direct reading uses
the same decoder sandbox and read-only protocol as ZIP. It indexes non-solid
archives and returns pixels for individual pages without writing a converted file.

Optional conversion requires a dedicated writable folder. This permission applies
to the whole app. A separate invocation of the RAR worker reads a single archive
and writes an unnamed CBZ without extracting individual files to disk. The app verifies each copied page in the decoder before
linking the completed file into the output folder. Image metadata is retained.

See [Install the Flatpak](README.md#install-the-flatpak) to grant
access to specific read-only library folders.

On GitHub, use the project's **Security → Report a vulnerability** form to
report privately. If the form is unavailable, open an issue asking for a private
contact. Include the app version, Flatpak branch, and a description of the
issue in the private report. Use a synthetic fixture and leave out personal
paths, titles, and library data.

See the [installed Flatpak checks](README.md#installed-flatpak-checks) for test
coverage and the [release instructions](README.md#prepare-a-github-release) for
bundle verification.

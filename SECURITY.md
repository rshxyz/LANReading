# Security policy

This policy covers LANReading on Linux with Wayland. It reads comics
offline and treats comic and image data as untrusted. The decoder requires
Landlock ABI 6 and seccomp before processing files. It only receives read-only
regular file descriptors. The desktop, kernel, Flatpak runtime, and host allocator
configuration are trusted. Reading activity stays in memory by default.
The desktop reader, command-line diagnostics, and decoder disable core dumps before loading private data.
The bundle grants a Wayland socket, DRI device access, and read-only access to
the configured Documents directory. The in-app file browser uses existing
filesystem permissions. In the Flatpak, comic and library paths require
read-only mounts, checked on each opened source descriptor. Saved library roots
reopen without following symlinks.
The mount policy also rejects document portal paths
with per-item read-only access.

See [Limit access to your comics folder](README.md#limit-access-to-your-comics-folder) to grant
access to specific read-only library folders.

On GitHub, use the project's **Security → Report a vulnerability** form to
report privately. If the form is unavailable, open an issue asking for a private
contact. Include the app version, Flatpak branch, and a description of the
issue in the private report. Use a synthetic fixture and leave out personal
paths, titles, and library data.

See the [installed Flatpak checks](README.md#installed-flatpak-checks) for test
coverage and the [release instructions](README.md#prepare-a-github-release) for
bundle verification.

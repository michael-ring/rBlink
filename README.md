# rBlink

Rust desktop astrophotography preview reviewer, built with egui and eframe.
It shows the JPEG previews written by `createImageCache`, lets you keep or
discard each frame, syncs previews and decisions with a remote cache through
`rclone`, and can delete the FITS originals of discarded frames.

## Install

rBlink checks GitHub for a newer release at every start. When there is one,
it downloads it into your Downloads folder (the status bar shows the
progress), checks it, and offers **Upgrade now** or **Later**. Upgrade now
saves your decisions, then opens the disk image (macOS: drag rBlink into
Applications) or starts the installer (Windows) and closes rBlink. Without a
network connection nothing happens.

- **macOS:** open `rblink-<version>-macos-universal.dmg` and drag rBlink to
  Applications. The app is not signed with an Apple Developer ID: on the
  first start macOS refuses to open it; allow it under System Settings →
  Privacy & Security → "Open Anyway".
- **Windows:** run `rblink-<version>-windows-x86_64-setup.exe`. It installs
  for your user only (no administrator rights) into
  `%LOCALAPPDATA%\Programs\rBlink` and adds a Start-menu entry; uninstall it
  under Settings → Apps. The installer is not signed, so SmartScreen may ask
  for confirmation ("More info" → "Run anyway").
- **Linux:** unpack `rblink-<version>-linux-x86_64.tar.gz` and start
  `rblink` in the folder.

Every package contains `createImageCache` and `rclone`, so nothing else needs
to be installed. On the first start rBlink copies the sample configurations
into your configuration folder and says so in Diagnostics:

| | rBlink | createImageCache |
|---|---|---|
| macOS | `~/Library/Application Support/rBlink/rBlink.json` | `~/Library/Application Support/createImageCache/createImageCache.json` |
| Windows | `%APPDATA%\rBlink\rBlink.json` | `%APPDATA%\createImageCache\createImageCache.json` |
| Linux | `~/.config/rBlink/rBlink.json` | `~/.config/createImageCache/createImageCache.json` |

Both contain placeholders: enter your datasources and remotes in
`rBlink.json` and your telescope aliases in `createImageCache.json`, then
restart rBlink. rclone uses its own configuration as usual (`rclone config`;
`~/.config/rclone/rclone.conf`, on Windows `%APPDATA%\rclone\rclone.conf`).
Updating or uninstalling rBlink keeps these files.

## Run

```sh
cargo run --release
cargo run --release -- "/path/to/preview/root"
cargo run --release -- --create-image-cache /path/to/createImageCache "/path/to/fits"
```

Usage: `rBlink [--create-image-cache <path>] [directory]` (also
`--create-image-cache=<path>`). A directory argument is opened as if chosen
with **Open...**. `--create-image-cache <path>` uses that `createImageCache`
executable instead of searching beside rBlink and on `PATH`. Unknown options
print the usage and exit with status 2. A leading `~` in these paths and in
`lastUsedLocalDir` is expanded to your home directory, also after `=` or in
quotes.

## Reviewing

**Open...** accepts a cache root, a datasource directory, a project directory
or a folder with FITS files (see below). Only the PascalCase JSON metadata in
the JPEG COM segment is supported. Each load shows one object from one
telescope: the first preview found sets `Alias` and `Object`, and previews of
other objects or telescopes are skipped and reported in Diagnostics.

The window, top to bottom:

- **Toolbar**: Open..., Remote Open..., Sync all,
  Sync project, Align stars, Set as reference, Delete, Cancel (while an
  operation runs) and Diagnostics (n).
- **Preview** on the left. Click it to toggle fit and 1:1 (one JPEG pixel per
  logical display point; in 1:1 50 points stay free left and right). The
  background turns red when you discarded the selected frame. Frames with
  `PierSide` East are shown rotated by 180°. With **Align stars** on (the
  default), each
  frame is shifted and rotated so its stars sit on the reference frame's
  stars (by default the not-discarded frame with the most detected stars;
  **Set as reference** picks the selected one). Pixels without data turn
  black; frames that cannot be matched are shown as they are.
- **Info panel** on the right, top to bottom: frame counts and the
  unsaved-decisions note, with the key hints beside them; **NOT DISCARDED**
  statistics per filter and exposure time with Total and Integration
  (hh:mm; groups whose frames are all discarded are left out; the row of
  the selected frame is highlighted, and a click on a row shows the first
  frame of that filter and exposure time in the table), with **Target
  availability** beside them: tonight's altitude of the target and the Moon
  at the site, with twilight shading, in site time estimated from the
  longitude; and **Frame quality**: three graphs for the selected frame's
  filter and exposure time, star count with eccentricity, HFR with
  ADUMedian, and PSFSignalWeight (written by createImageCache 1.1 and later),
  over all frames of that group in exposure order, each line
  scaled to its own range, in colors chosen for red-green color blindness
  with the second line dashed (discarded frames are crosses, the selected frame
  is marked, a click selects a frame and switches the filter if needed).
- **Table** with exactly 5 rows: 12 metadata columns, **Alt** and **Az**
  (altitude and azimuth of the target in the middle of the exposure,
  calculated from the coordinates, the site and `ExposureStart`; the local
  time zone is estimated from the longitude, so daylight saving time is not
  considered), plus your status and the other reviewers' status. Own discards are red, discards by others
  light red.
- **Filter row**: All, New, Discarded, Not discarded, Discarded by others.
- **Status bar**: one line with the current activity or the newest
  diagnostic.

Keys (when the table has focus; any click returns focus to it):

| Key | Action |
|---|---|
| Up / Down | Keep the current frame (unless it is discarded), then move to the previous/next row |
| X | Toggle the current frame between kept and discarded |
| C (hold) | Show the best frame of the same filter and exposure time (most detected stars, then lowest HFR, not discarded), star-aligned; release to return |
| A (hold) | Aberration inspector: a 3x3 mosaic of the four corners, four edge middles and the center of the frame at 1:1 pixels, unaligned; release to return. Wins over C |

A newly loaded target starts with the **New** filter while some frames have
no decision of yours, otherwise with **Not discarded**. Deciding never removes
a frame from the list; the list is recalculated only when you pick a filter
(also the active one again) or load something. The statistics update
immediately.

Decisions are saved automatically: before every operation, on exit, and
about a minute after the last
unsaved decision once you pause for two seconds, in each project's
`status-<username>.json`. Other
reviewers' decisions are read-only. If another program (a second rBlink, a
sync tool) changed your status file meanwhile, your unsaved decisions are
merged into its new content, and Diagnostics says so. Saving also removes the
obsolete `statusothers` and `startrails` fields written by older versions;
entries are never removed. Frames whose decisions cannot be saved (unreadable status
file, missing or duplicate identity) are read-only: Up/Down still move.

New diagnostics never open the Diagnostics window by themselves; the button
is highlighted instead.

`test/` is read-only reference data. To experiment with review decisions, copy
its contents into a temporary working directory and open that copy.

## Configuration and external tools

For remote operations, put your `rBlink.json` beside the executable, or in
the directory above it, or the one above that, or in the per-user
configuration folder listed under Install; the first one found is used.
For `cargo run` the executable is in `target/release/` or `target/debug/`, so
an `rBlink.json` in the project root is found. Use `rBlink.json.sample` as
the format reference. In JSON a single backslash starts an escape, so write
Windows paths with doubled backslashes or forward slashes (`"D:\\test"` or
`"D:/test"`; `"D:\test"` would contain a tab). Problems in the file are
reported with the line, the line itself and a hint. Missing or invalid configuration is reported in
Diagnostics and disables remote operations, but local preview review keeps
working.

The release packages bundle `rclone` and `createImageCache` beside rBlink.
Otherwise install them beside rBlink or on `PATH`. On Windows
their executable names end in `.exe`. If the plain `createImageCache` name is
not found, rBlink also searches for `createImageCache-<target>[.exe]` matching
its own build target (for example `createImageCache-aarch64-apple-darwin`).
For each name it searches beside rBlink first, then on `PATH`.

- **Opening FITS folders:** runs `createImageCache --basedir <folder>
  --detect-alias-object`, which prints `<alias>/<object>`, and uses the
  previews in `<OS-cache-root>/<alias>/<object>/`. Only when a preview or one
  of its metadata fields is missing does it run `createImageCache --basedir
  <folder> --targetdir <OS-cache-root>`. A dialog shows the step, the file
  being processed and a progress bar. Opening a FITS folder requires
  `createImageCache` and its own `createImageCache.json`. JPEGs inside the
  FITS folder are ignored. Completed previews remain usable after a partial
  generation failure.
- **Remote Open:** copies the missing JPEG previews of every enabled
  datasource from its remote cache into the local cache (`rclone copy
  --ignore-existing`, nothing is overwritten or deleted), all datasources in
  parallel with one progress bar each, once per datasource per session. Then
  a tree shows the remote projects with the number of previews you have not
  decided yet (bold when there are some). Clicking a project shows its
  statistics below the tree; Up/Down move the selection. Double-click a
  project, press Enter, or select it and press OK to sync and open it;
  Escape or Cancel closes the tree. The datasources start collapsed; until
  you quit rBlink, the tree reopens with the same datasources expanded, the
  same project selected and the same scroll position. A datasource that
  failed to clone is always expanded so its error stays visible.
- **Sync all / Sync project:** four steps: upload previews that are missing
  remotely or differ in size (replacing the remote copy), upload only your
  own status file, download missing previews, download the status files.
  Nothing is deleted and FITS originals are never transferred. A failed step
  stops the sync. A dialog shows the step, the datasource, the file being
  transferred and one progress bar for the whole sync. **Sync project** syncs
  the selected image's project and only works for projects in the OS cache.
  **Sync all** works on all enabled datasources of the OS cache; with nothing
  open it does not load anything afterwards.
- **Cancel:** stops the owned helper processes. When createImageCache fails,
  its own error message (for example a broken `createImageCache.json`, with
  the line) is shown in Diagnostics. rclone's raw output is never shown,
  because it may contain credentials; its exit status is reported.

**Delete** permanently deletes the local FITS originals of the frames you
discarded. It only works for a target opened from its FITS folder with
**Open...**, because only then does rBlink know which FITS file belongs to
each preview. A confirmation lists every file, its folder, count and size,
warns about frames other reviewers kept, and shows the statistics of the FITS
files that will remain. Symbolic links are never deleted. Previews,
decisions, other files and remote files are kept.

The GUI and helper adapters target macOS, Linux, and Windows. Linux requires
the platform's windowing and OpenGL runtime libraries, and an XDG portal for
folder dialogs. For development, Linux also needs the system libraries
required by winit/glutin.

## Cross-platform release builds

On macOS, `build-all.sh` builds macOS arm64 and x86_64 with Cargo, plus Linux
x86_64 GNU and Windows x86_64 GNU with cargo-zigbuild (without Docker).
Install the prerequisites:

```sh
brew install rustup zig
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cargo install cargo-zigbuild
rustup target add aarch64-apple-darwin x86_64-apple-darwin \
  x86_64-unknown-linux-gnu x86_64-pc-windows-gnu
./build-all.sh
```

The script writes `rblink-<target>[.exe]` into `dist/`, together with the sample
configuration, README, license notes and `THIRD-PARTY-NOTICES.txt` (the
license texts of all bundled crates and fonts, generated by
`tools/third_party_notices.py`; needs `python3`). Existing `dist/` files are not cleaned,
and private `rBlink.json` is never copied or overwritten. A custom
`CARGO_TARGET_DIR` is supported. An Apple SDK/Xcode command-line tools are
required for the macOS targets.

These are plain executables. `./package-all.sh` (needs `brew install
makensis`) then builds the release packages in `dist/pkg/`: the macOS DMG with
a universal `rBlink.app`, the per-user Windows installer and the Linux archive,
each with `createImageCache` and `rclone` (downloaded at pinned versions and
checked against pinned SHA-256 sums) and a `THIRD-PARTY-NOTICES.txt` that also
covers them. The app and installer are unsigned. Linux still requires
compatible system runtime libraries. Verify execution on each target OS before
distributing. `tools/make_icons.sh` redraws the icon in `assets/`.

## Development

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Tests cover the supplied 13 JPEGs, headless egui rendering, review decisions,
filters, statistics, status preservation, metadata, zoom geometry, the
astronomy formulas, subprocesses, transfer arguments and deletion. Tests that
need `createImageCache` use a fixed development path (see `AGENTS.md`) and
still pass when it is absent. Optional integration
tests run rclone only against isolated temporary local directories when the
executable is installed; no cloud credentials are required.

See `AGENTS.md` for the detailed implementation contract and `License.md`
for licensing and distribution notes.

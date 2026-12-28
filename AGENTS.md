# AGENTS.md

Guidance for people and AI agents working on **rBlink**.

## Project goal

rBlink is a desktop tool for reviewing astrophotography subframes, managing
keep/discard decisions, and synchronizing image projects locally and remotely.
Preserve the user-visible behavior and the status/config file compatibility
described here unless a change is explicitly requested. Use **egui + eframe**
for the desktop GUI on macOS, Linux, and Windows. The Cargo application is implemented under `src/`;
`README.md` documents startup, external helpers, and current limitations.

### Scope and reference precedence

- This file and `rBlink.json.sample` define rBlink's requirements.
- Do not add star-trail controls, `T`/`S` shortcuts, an embedded
  solver, image (pixel) statistics calculation, or screen-stretch
  implementation. The frame counts per filter and duration (the overview) are
  not image statistics and are in scope, and so is the low-precision
  altitude calculation for the target-availability graph and the Alt and Az
  columns (`sky.rs`), and so
  is star detection and star alignment of previews for blinking (`align.rs`,
  see Star alignment). Delegate preview generation and metadata completion to
  `createImageCache`.
- Do not reproduce silent error handling, first-project-only persistence, or
  success-after-failure behavior: report every failure and persist every
  affected project.

## Code map

All code lives in `src/`. Put new code in the module that owns the responsibility.

| Module | Responsibility |
|---|---|
| `main.rs` | Parses the command line (`parse_args` into `app::Options`) and starts eframe (1280x900 window). `#![forbid(unsafe_code)]`. |
| `app.rs` | `App` state, egui layout (toolbar, preview canvas, info panel with frame statistics, target availability and frame-quality graphs (`quality_graphs`, `quality_graph`, `QUALITY_PANELS`), table, filter row, status bar, dialogs: progress modal for open and sync, Remote Open's clone dialog and project tree with `project_row` and its statistics area `project_statistics`, delete confirmation `delete_dialog_ui` with `remaining_after_delete`; actions `PrepareDelete`/`Delete`), keyboard handling, filter handling (`set_filter`, `pinned`, `preset_filter`), background `Action`/`Event` plumbing (`ProgressDialog`), Remote Open session memory (`cloned`), star alignment state and drawing (`reference`, `alignments`, `default_reference`, `draw_preview`; decode-worker `ImageRequest`/`StarCache`), texture cache, zoom geometry (`image_rect`, `preview_viewport`), canvas color (`canvas_fill`), headless GUI tests. |
| `model.rs` | `FIELDS` (35 metadata fields), `COLUMNS` (16 table columns, `STATUS_COLUMN`), computed `Frame::altaz`, `Decision`, `Orientation`, `Frame` (with `original`, the linked FITS file), `Filter`, `status_key`, `overview`/`overview_by`/`OverviewRow`, `quality_graphs`/`QualityGraph`/`QUALITY_FIELDS`, `integration_seconds`, `hours_minutes`, value display rules. |
| `align.rs` | Star alignment without egui: star detection on a half-size grey preview (`detect_stars`, `Star`), triangle matching and rigid fit (`align`, `Transform`). |
| `cache.rs` | Recursive JPEG/FITS discovery, single-target (`Target`: Alias + Object) loading, JPEG COM JSON metadata parsing and completeness check (`has_all_fields`), dataset loading from one or more directories with progress (`load_with_progress`), sorting, FITS preview completeness check (`incomplete_previews`), unprocessed-preview count for Remote Open (`unprocessed_previews`), FITS-original links for Delete (`link_originals`), bounded JPEG decoding with orientation. |
| `status.rs` | Per-project `status-<user>.json` load/set/save, removal of `OBSOLETE_FIELDS` on save, other-reviewer aggregation, dirty tracking, external-change detection, decision count (`decision_count`). |
| `config.rs` | `rBlink.json` lookup (`locate`, including the per-user directory `user_dir`) and loading, first-start copy of the shipped samples (`install_samples`), filename-component validation, OS username, atomic writes, `lastUsedLocalDir` update. |
| `process.rs` | Helper executable lookup, `createImageCache --detect-alias-object` (`detect_alias_object`, `ProjectDir`), owned child process execution with output pumping, bounded output, cancellation, rclone progress parsing. |
| `remote.rs` | rclone remote path joining, Remote Open's parallel clone (`clone_datasources`, `clone_args`, project listing with `lsjson`), `copy` argument construction, four-phase sync. |
| `sky.rs` | Target-availability astronomy without egui: angle parsing (`parse_angle`), estimated site time zone (`estimated_utc_offset`), tonight's target/Sun/Moon altitudes (`tonight`, `Night`, `Place`), twilight classes (`Light`). |
| `update.rs` | Release check without egui: GitHub latest-release query (`check`), version comparison (`parse_version`, `newer_release`), platform package (`asset_name`), SHA-256 check against `SHA256SUMS.txt` (`listed_sum`, `file_sum`, `Damaged`), installed-copy detection (`installed`), upgrade start (`start_upgrade`, `CAN_UPGRADE`). |
| `theme.rs` | Dark theme, colors (`ACCENT`, `MUTED`, `WARNING`, `STRIPE`, `CANVAS`, `DISCARDED_CANVAS`, `DONE_TEXT`, `QUALITY_COLORS`, `DISCARDED_POINT`, `TABLE_SELECTION`), the `dark_panel()` and `dark_dialog()` frames, `modal()` (the dark modal dialog) and `dialog_widgets()` (the button colors of all dialogs). |

`build.rs` and `build-all.sh` support release builds (see Build and verification);
on Windows targets `build.rs` embeds the icon and version information
(`zig rc`). `package-all.sh` turns the built binaries into the release
packages (see Releases), using `packaging/macos/Info.plist` and
`packaging/windows/rblink.nsi`. `assets/` holds the icon (`rBlink-1024.png`,
`rBlink.icns`, `rBlink.ico`, the raw window icon `rBlink-256.rgba`), drawn and
converted by `tools/make_icons.sh` (ImageMagick). `tools/third_party_notices.py`
(Python standard library only) writes the third-party license texts for
releases, with standard texts in `tools/licenses/`; `--program` and `--text`
add the bundled createImageCache and rclone.

## GUI framework and architecture

- Use `eframe` for application startup, windowing, and rendering, and `egui`
  for the interface. Use `egui_extras::TableBuilder` for the metadata table,
  rendering only visible rows for large image sets.
- `egui`, `eframe`, and `egui_extras` are approved dependencies. Select
  compatible versions together and enable only the features needed.
- Keep domain logic independent of egui: image processing, metadata, cache,
  solving, and synchronization must remain testable without opening a window.
- The UI update function must not perform blocking file/network I/O, image
  decoding, pixel statistics, star detection or matching, plate solving, or
  subprocess waits. (Counting
  loaded frames for the overview is cheap and done per repaint.) Workers send typed
  progress/results through bounded channels; the UI applies results without
  blocking. Workers request a repaint when new results are available.
- Retain decoded previews and texture handles across UI updates in bounded
  caches (currently at most 3 textures and 128 MiB of RGBA data, evicting the
  oldest). Split images larger than the GPU's maximum texture side into tiles.
  Decoding is limited to 16384 x 16384 pixels and 256 MiB of allocation. Do
  not decode images or recreate textures on every repaint. Release
  evicted resources and distinguish display points from image pixels when
  implementing 1:1 viewing on high-DPI screens.
- Preserve table focus and keyboard navigation explicitly. Do not intercept
  review shortcuts while a text editor, modal dialog, or another control owns
  keyboard input. While the table owns focus, reserve vertical arrow keys for
  review navigation so egui's directional focus navigation cannot move focus
  away. Tab must still allow leaving the table.
  - egui applies a focus-lock filter only one frame after a widget gains
    focus, so when the table handles an arrow key, also cancel egui's
    directional navigation (`move_focus(FocusDirection::None)`).
  - Table rows use `Sense::CLICK` without `FOCUSABLE`, so row cells can never
    take keyboard focus away from the table's focus widget.
  - Any mouse click returns focus to the table, as does finishing a background
    operation. Tab leaves the table until the next click. Review shortcuts are
    paused while a modal dialog (close prompt, folder dialog, Remote
    Open's clone dialog and project tree, delete confirmation, open/sync
    progress) or a running
    operation owns input.
  - Process every queued Up/Down/X press in order within a frame, so fast key
    repeats are not merged.
  - Whether review keys apply depends on rBlink's own table-focus state, not
    on egui's focus memory. The table's focus widget is re-requested as needed.
    Shift is ignored; Ctrl/Alt/Cmd combinations are not review keys.
- Use egui layouts and widgets rather than Qt `.ui` files or a web frontend.
- Dialog titles (modal dialogs and egui windows) are always white
  (`dialog_title`), independent of the theme's text colors. Every dialog
  calls `theme::dialog_widgets` first, so its buttons have the colors of
  Remote Open's project tree (the reference): a dark fill (`BACKGROUND`,
  `STRIPE` on hover and press), light text (236,241,247) and a visible
  frame (112,128,148), white text and an accent frame on hover; the toolbar
  keeps the normal theme. All modal dialogs are created with `theme::modal`
  (dark frame, darkened backdrop) and the close prompt window uses the same
  frame, so the buttons sit on the same dark background everywhere.
- Use a cohesive dark desktop theme with blue accents, subtle panel borders,
  grouped wrapping toolbar actions, a dark preview canvas, and readable compact
  table rows. The image table and the info panel use `theme::dark_panel()`
  (`BACKGROUND` fill, `BORDER` stroke) with `STRIPE` row stripes; the toolbar
  uses `SURFACE`. Keep status text alongside color cues and retain keyboard
  focus behavior when changing presentation.

## Functional requirements

### Image review

- Read FITS images from the local filesystem and show cached JPEG previews in a table/grid workflow. Use the `createImageCache` tool to generate/update the previews cache.
- Display the following 12 JPEG metadata columns in the image table, in the
  order shown:

  ```text
  Object, FilterName, Duration, DetectedStars, HFR, FWHM, Eccentricity, ADUMean, MoonAngle, SolvedRA, SolvedDEC, SolvedRotation
  ```
  Read these values from the cached JPEG's JSON comment. Keep every column
  present even when its value is missing or `null`; display an empty cell in
  that case, not zero. Preserve legitimate zero values. Support horizontal
  scrolling so all columns are accessible.
- Two computed columns follow, **Alt** and **Az** (`Frame::altaz`): the
  altitude above the horizon (negative below) and the azimuth (from north
  through east, 0 to 360) of the frame's target in the middle of its
  exposure, one decimal and no unit. They are calculated once when a preview
  is read (`cache::load_with_progress`, on the worker thread, never in the UI
  update) by `sky::altaz_of`: target `ObjectRA`/`ObjectDEC` (else
  `SolvedRA`/`SolvedDEC`), `SiteLat`, `SiteLong`, `ExposureStart` (the site's
  local clock time, converted with the offset estimated from the longitude,
  so legal time zones and daylight saving time are ignored and the values
  can be off by up to an hour of sky motion) plus half the `Duration`. The
  same low-precision formulas as the availability graph (no precession, no
  refraction). Any missing input leaves both cells empty. They are derived
  values, not metadata fields: never stored in the 35 fields and never
  written to a file.
- Append two reviewer-status columns after the metadata columns (and Alt and
  Az), in this order:
  `own-status`, `other-reviewer-status`. Read `own-status` from the current
  user's project status file and derive `other-reviewer-status` from the other
  reviewers' project status files using the aggregation rules below. These
  values are not JPEG metadata. The table therefore has 16 columns in total.
- Support keep/discard state per image. Keep/discard
  state is per user; only the current user's status file is written or synced upstream.
- Preserve the main image-view interaction: clicking toggles fit-to-panel and
  1:1; in 1:1 mode center the clicked image coordinate where possible, clamp
  at image edges, and retain the mode and focal image coordinate when changing
  the selected image. Keep keyboard focus on the image table rather than the
  image view.

### Application workflow

- Startup: `rBlink [--create-image-cache <path>] [directory]` (the option
  also accepts `--create-image-cache=<path>`). With a directory argument the
  app opens it as if chosen through **Open...**. Without one it shows an empty
  state. Unknown options or extra arguments print the usage and exit with
  status 2. A leading `~` (alone or followed by a separator) in both paths
  and in `lastUsedLocalDir` of `rBlink.json` is expanded to the user's home
  directory (`config::expand_home`), because no shell expands it after `=`,
  in quotes or in the configuration; `~user` is not expanded.
- Toolbar actions: **Open...** (folder dialog starting at `lastUsedLocalDir`;
  when that is not an existing directory, for example the sample's
  placeholder, silently at the home directory, `config::dialog_start_directory`,
  checked on the dialog's thread; without a configuration at the open
  target's directory, else home),
  **Remote Open...**, **Sync all**,
  **Sync project**, the **Align stars** checkbox and **Set as reference**
  (see Star alignment), **Delete** (see Confirmed deletion), **Cancel**
  (shown while an operation runs), and **Diagnostics (n)**. There are no
  Save or Reload buttons: decisions are saved automatically (see Autosave),
  before every operation and on close.
- Every background operation (open, save, remote open, sync, delete check
  and delete, close) runs on a single worker thread; only one runs at a time
  and the toolbar actions are disabled while it runs. Each operation saves
  dirty decisions first.
- Closing the window saves dirty decisions on the worker, then closes. A save
  failure keeps the window open and reports the error. If an operation is
  running, closing shows an "Operation in progress" prompt (Cancel operation /
  Keep working) instead of closing.
- Diagnostics are kept in a list limited to the latest 200 messages. New
  messages never open the Diagnostics window automatically, because that would
  take input away from the table. Instead, the first line of the newest
  message is shown in the status bar, and the **Diagnostics (n)** button is
  highlighted until the window is opened. The window is non-modal and does
  not pause the review shortcuts.
- After any load, keep the previously selected image if it still exists,
  otherwise select the first one. **Sync project** acts on the selected
  image's project directory; there is no separate project selector.
- Image decoding runs on one dedicated worker with a single-slot request
  channel. While a newly selected image decodes, keep drawing the previously
  shown preview to avoid flicker, then swap in the new texture. Show
  "Loading preview..." only when no preview has been shown yet (for example
  right after a load) and "Cannot decode preview; see diagnostics" after a
  decode failure of the selected image.
- On shutdown, set cancellation, drop pending event channels, then join the
  operation, image-decode and statistics workers so a full channel cannot
  block exit.
- **Open...** (and a startup directory), **Sync all**, **Sync project** and
  selecting a project in **Remote Open...** show one modal progress dialog
  (`ProgressDialog`) until the operation finishes: a title, the current step
  with an "n of m" counter, one truncated line naming the file being
  processed, a progress bar and a Cancel button. Steps without a known total
  use an indeterminate bar. While the dialog is open, closing the window does
  not show the "Operation in progress" prompt; use the dialog's Cancel.
  - Opening ("Opening folder"): steps Scanning folder, Detecting telescope
    and object, Checking previews, Generating previews, Loading previews.
    Generation progress counts `createImageCache`'s `Working on <file>` lines
    against the number of FITS files found during discovery; loading progress
    counts previews read.
  - Syncing ("Syncing all datasources" or "Syncing <datasource> / <project>"):
    the step line reads "Step n of 4: <phase>", for Sync all followed by
    "· <datasource> (k of m)". The file line is the first file rclone is
    transferring, with its percentage, or "Checking <directory>" until rclone
    reports. The bar covers the whole sync: each phase × target is one equal
    share, filled by rclone's transferred bytes over its total bytes known so
    far (`process::TransferStats`, parsed from `--use-json-log` stats). It
    never restarts at zero between steps or datasources; skipped targets just
    advance it.

### Review layout and selection

- Provide local Open, Remote Open, Sync, and Delete actions, a main image
  panel, a filter selector, an overview, and the image table.
- Window layout, top to bottom:
  1. Toolbar.
  2. The image canvas (left) beside a fixed-width (550 px, `INFO_PANEL_WIDTH`)
     right-hand info panel. The canvas has no header row and no top or bottom
     margin (12 px left and right); the image starts directly below the
     toolbar and reaches the table. The info panel, top to bottom: the
     FRAMES label, "n visible / m total · last frame YYYY-MM-DD" (the date
     part of the latest `ExposureStart` of all loaded frames,
     `model::last_exposure_date`; omitted when no frame has a date) and an
     "Unsaved decisions" note (always laid out, invisible when everything
     is saved, so the area keeps its height)
     when decisions are dirty on the left, with the Up/Down, X, "Hold C" and "Hold A" key hints
     on the right; then the frame statistics (see the overview rule below)
     on the left beside the "Target availability" graph on the right (two
     equal columns); then the frame-quality graphs (see below). The whole
     panel scrolls as one area when the window is too low (the statistics
     table additionally scrolls after 14 filter rows, `INFO_STATISTICS_ROWS`,
     plus header, Total and Integration; its height comes from
     `statistics_line_height`, the grid's real row height, which egui makes at
     least `interact_size.y`; with fewer rows it is shorter).
  3. The image table, spanning the full window width.
  4. The filter row, directly below the table.
  5. A single-line status bar: busy spinner and activity text.
- The table panel is not resizable and always shows exactly 5 body rows. With
  fewer visible frames, empty placeholder rows keep the height stable,
  including when nothing is loaded; with more, the table scrolls. Only the
  selected row is highlighted, in a dark neutral grey
  (`theme::TABLE_SELECTION`) with white text, so the green ✔ and red ✖
  status symbols stay readable; there is no row-hover highlight.
- Keep the specified order of the 12 metadata columns, Alt and Az, and the
  two reviewer-status columns.
- Select whole rows. Maintain selection by a stable internal image identity,
  not a visible row number or formatted table text. Use deterministic initial
  ordering by FilterName, then numeric Duration (missing durations last),
  then ExposureStart (the stored string).
- Offer All (default), New, Discarded, Not discarded (kept plus new), and
  Discarded by others filters. New means no current-user status entry. Other
  reviewers' decisions do not change the current user's decision. Highlight
  own discards red and other-reviewer-only discards a lighter red.
  When the selected image is discarded by the current user, the preview
  canvas behind it is red (`theme::DISCARDED_CANVAS`) instead of the dark canvas
  color, and it switches in the same frame as the decision.
- Filter preset: whenever a different target is loaded (Open, a FITS open,
  Remote Open's pick, or a sync that loads another target), the filter is set
  to New if any loaded frame has no own decision, otherwise to Not discarded
  (`preset_filter`). Opening or syncing the target that is already open
  keeps the current filter. All remains the filter before anything is loaded.
- A decision never changes the visible list. Frames decided since the last
  filter change stay in the list (`pinned`) even when they no longer match
  the filter (for example a frame kept under New), so the complete filtered
  list stays visible while reviewing. Only selecting a filter (also clicking
  the active one again) or a new load (open, sync) recalculates the
  list from the current decisions; `App::set_filter` is the only place that
  changes the filter.
- Up/Down act on the current image before moving to the previous/next visible
  row, without wrapping. X changes the current image without advancing. Handle
  an empty table or absent selection as a no-op. Up/Down move along the
  visible list as shown, including pinned frames. If a filter change removes
  the selection, choose the next available visible row, otherwise the previous
  one; clear the preview when none remain.
- The overview ("NOT DISCARDED" frame statistics in the info panel) groups
  all loaded images by `FilterName` and numeric `Duration` (`600`, `600.0`
  and `"600"` are one group) and counts those not discarded by the current
  user, independent of the table filter. It is a Filter / Duration / Frames
  table with a Total row and, below it, an Integration row: the sum of
  duration × frames over all rows (rows without a duration add nothing),
  shown as `hh:mm`, rounded to the nearest minute, hours not wrapped at 24.
  The table is shown at 14 pt (`STATISTICS_FONT_SIZE`); filter names,
  durations and counts are white and strong. Rows are sorted by filter, then numerically by duration (missing
  durations last); whole seconds display without decimals (`600s`). In the
  info panel, groups whose frames are all discarded are left out (Total and
  Integration are unchanged); Remote Open's project statistics and the
  delete dialog's "remaining after deletion" table still list them with 0.
  It is computed from current decisions on every repaint, so it changes in
  the same frame as an X/Up/Down decision.
  - In the info panel the row of the selected frame's group (FilterName and
    numeric Duration) is highlighted (`theme::ACTIVE_ROW`, via the grid's
    row colors), in the same frame as the selection changes; nothing is
    highlighted without a selection. The other copies of the table
    (`statistics_grid` without `RowPicking`) are neither highlighted nor
    clickable.
  - A click anywhere on a filter row, also where there is no text (a
    row-wide click area per row, `statistics_grid`), as in the main grid,
    selects the first frame of that group in
    grid order among the frames the table shows (pinned ones included),
    decided or not, and scrolls the grid to it (`show_first_of_group`). If
    the current filter shows no frame of the group, the filter of the group's
    first not-discarded frame is applied first (`filter_showing`: Not
    discarded or Discarded) and the frame is selected under it. Total and
    Integration ignore clicks. A click on the already active row also goes
    back to the group's first frame. The cell texts are not selectable, so a
    click never leaves selected text.
- "FRAME QUALITY", below the statistics and the target availability in the
  info panel, shows only the filter and exposure time of the
  selected frame (for example the L 300s frames while an L 300s frame is
  selected); no other groups are shown. Without a selection it says "Select
  a frame to see the quality of its filter".
  - Three graphs, each 90 px high (`QUALITY_GRAPH_HEIGHT`, `QUALITY_PANELS`):
    first DetectedStars and Eccentricity, then HFR and ADUMedian, then
    PSFSignalWeight alone (legend "SignalWeight"), labelled like the
    statistics row ("Oiii 600s"). Colors must stay distinguishable with
    red-green color blindness: Okabe-Ito colors (`theme::QUALITY_COLORS`;
    stars sky blue, eccentricity orange, HFR yellow, median reddish purple,
    signal weight bluish green), and the second line of each two-line graph
    is dashed. A legend with drawn line samples (the bundled fonts have no
    line or cross symbols) names the five lines in this order
    (`model::QUALITY_FIELDS` is median, HFR, eccentricity, stars, signal
    weight; the legend follows `QUALITY_PANELS`) and the discard marker.
    `PSFSignalWeight` is written by createImageCache 1.1 and later; previews
    without it lack one of the 35 fields, so opening their FITS folder
    regenerates the metadata, and other previews just leave the graph empty.
  - All frames of that group, whatever the table filter, evenly spaced in
    `ExposureStart` order (ties by path). Each line is scaled to its own
    minimum and maximum within the group (equal values: middle); no axis
    numbers. Missing values leave gaps.
  - Discarded frames are crosses (`draw_cross`, vermillion
    `theme::DISCARDED_POINT`), recognisable by shape; the selected frame is a
    white vertical line in both graphs.
  - A click selects the nearest frame. If the current table filter (including
    pinned frames) already shows it, the filter stays; otherwise the filter
    switches to the one that shows it (`filter_showing`): Discarded for a
    frame discarded by the current user, Not discarded for a kept or new one.
    A picked frame is never pinned into a list it does not belong to.
    Computed from the loaded frames on every repaint (no file or pixel work).
- "Target availability", to the right of the statistics in the info panel, plots
  tonight's altitude (0–90°) of the loaded target (accent blue) and of the
  Moon (grey) over twilight shading (day; civil, nautical, astronomical
  twilight at Sun altitudes -0.833°, -6°, -12°, -18°; night), with grid
  lines at 30° and 60°, site-time labels every 6 hours, and a `WARNING`
  marker for now. Below it: "Highest after sunset: n° at hh:mm" (or "Below
  the horizon after sunset") and "Site time UTC±n (estimated from
  longitude)".
  - Inputs are the first frame with `ObjectRA`/`ObjectDEC` (else
    `SolvedRA`/`SolvedDEC`), `SiteLat` and `SiteLong`; sexagesimal text or
    decimal values. Without them the section says "No target or site
    coordinates in the metadata". `ExposureStart` is not used.
  - "Tonight" is the current date from the system clock: noon to noon in
    site time, starting at the preceding noon (before noon, the night that
    began yesterday). Site time is estimated as UTC + round(longitude / 15)
    hours (limited to -12..+14); it can differ from the legal time zone and daylight saving time.
  - Altitudes are sampled every 10 minutes with low-precision formulas
    (Sun ~0.01°, Moon ~0.3° with topocentric parallax; target coordinates
    used as given, no precession, no refraction, no horizon profile). The
    night is computed once per target and night and cached; the UI repaints
    once a minute to move the marker and roll over to the next night.
- Star alignment ("Align stars" checkbox in the toolbar, label in white, on
  at start, not remembered between runs):
  - Reference frame: after every load of a different target, the frame not
    discarded by the current user with the most `DetectedStars`, then the
    lowest `HFR` (frames without the values last; `default_reference`). It is
    not re-picked when that frame is discarded later. **Set as reference**
    (enabled while aligning, with a selected frame that is not the reference;
    hover text names the reference) makes the selected frame the reference,
    discarded or not. Opening or syncing the same target again keeps the reference
    while it exists. The reference lives in memory only.
  - Algorithm (`align.rs`): grey half-size image, background and MAD noise
    per 32-pixel tile, local maxima 5σ above the background with at least 3
    bright neighbours (no hot pixels), 5x5 centroids, the 40 brightest stars;
    triangles from each star and its 6 nearest neighbours, matched by side
    ratios and length (scale must agree within 2 %); every two voted star
    pairs give a candidate rigid transform, the one most pairs agree with
    (2.5 px) is refined by least squares. Only rotation and shift: no scale
    and no mirroring, so frames of another image scale (another camera) do
    not align. At least 6 agreeing pairs are required.
  - Runs only for the frame being shown, on the image-decode worker
    (`ImageRequest::Decode` with a reference, or `ImageRequest::Align` when
    the reference changes); the worker keeps star lists per preview and
    orientation (`StarCache`) and sends the transform (`Event::Aligned`)
    before the image. Transforms are kept per frame for the current reference
    (`App::alignments`) and cleared when the reference changes or a load
    finishes. Detection takes about 5–10 ms per preview in release builds.
  - Display (`draw_preview`): the frame is drawn shifted and rotated onto the
    reference inside its own, unchanged preview rectangle (tile corners
    mapped through the transform into a mesh); preview pixels it does not
    cover are black, and the canvas around the preview (red for discards)
    is unchanged. Fit and 1:1 work as before. A frame that cannot be aligned,
    or whose transform is not known yet, is shown unaligned without any
    indication. Decisions, statistics and files are never affected.
- Comparison (hold C): while C is held (review-key rules: table focus, no
  dialog or running operation; Shift ignored, Ctrl/Alt/Cmd+C is not C) the
  canvas shows the comparison frame instead of the selected one; releasing
  C shows the selected frame again. The comparison frame
  (`comparison_frame`) is the best frame of the selected frame's
  `FilterName` and numeric `Duration` group by the default-reference rule
  (`best_frame`: not discarded by the current user, most `DetectedStars`,
  then lowest `HFR`); it can be the selected frame itself.
  - It is drawn like any frame: aligned onto the current alignment reference
    while Align stars is on (identity when it is the reference), unaligned
    otherwise, with the same zoom mode and 1:1 focus. The canvas keeps the
    selected frame's color; there is no label.
  - After the selected frame is shown, the decode worker loads and aligns
    the comparison frame in the background (`ImageRequest::Decode`), so it
    is ready when C is pressed; its texture is kept at the recent end of the
    texture cache. Until it is decoded, the selected frame stays visible.
  - C changes no decision, selection, filter, statistics or file; Up/Down/X
    keep acting on the selected frame while C is held.
- Aberration inspector (hold A; same key rules as C): while A is held the
  canvas shows a 3x3 mosaic of the selected frame instead of its normal
  view; releasing A shows what was shown before (zoom mode and 1:1 focus are
  untouched, and a click does not toggle the zoom meanwhile). A wins over C.
  - The nine panels (`inspector_panels`, `draw_inspector`) are in reading
    order: the four corners touch the corners of the preview, the four edge
    panels are centered on the edge middles, the center panel on the
    center. Each panel is about a third of the canvas (canvas minus
    `INSPECTOR_MARGIN`, `INSPECTOR_GAP` between panels), so a bigger window
    shows bigger crops, and shows one preview pixel per logical point (the
    1:1 of this file), cut at whole preview pixels from the loaded preview
    tiles. A preview smaller than a panel is shown whole in smaller panels.
  - The frame is shown as it is, never star-aligned, rotated like its
    normal view (East pier side). There are no labels or borders, only the
    gaps on the canvas color (red for a discarded frame). Nothing is decoded
    or computed; it only draws the existing textures.
- Previews whose `PierSide` is `East` (case-insensitive) are displayed
  rotated by 180°; all others are shown as stored. The rotation is applied on
  the image-decode worker, never in the UI update, and the JPEG files are not
  modified. 1:1 focus coordinates refer to the displayed (rotated) image.
- In 1:1 mode keep 50 logical points free on the left and right of the
  preview (at most a quarter of the canvas width each), clipping the image
  there, so the canvas color (red for discarded images) stays visible.
  Clicks in those margins do not toggle the zoom.
- Fit mode preserves aspect ratio and fits the entire JPEG. Here 1:1 means one
  JPEG pixel per logical display point, not per physical display pixel or
  original FITS pixel. On a 2x Retina display, each JPEG pixel therefore spans
  2x2 physical display pixels.

### Keyboard controls

These controls require focus on the image table:

| Key | Behavior |
|---|---|
| Up / Down | Mark the current row kept unless it is already discarded, then move to the previous/next visible row. On a read-only frame, only move. |
| X | Toggle the current row between discarded and kept, without moving. Discarded rows are highlighted red and the preview canvas turns red. |
| C (hold) | Show the best frame of the current row's filter and exposure time (see Comparison) while held; release to show the current row again. |
| A (hold) | Show the aberration inspector (3x3 mosaic of the current frame, see above) while held; release to show what was shown before. Wins over C. |

Keep each key handler at the same level as its
siblings so an early return cannot make another shortcut unreachable. Do not
assign these shortcuts to toolbar actions or change them without an explicit
request.

### Cache, metadata, and derived values

- Resolve the cache directory with the platform's standard per-user cache
  location; do not hardcode a machine-specific path.
- Cache layout is `<cache-root>/<datasource>/<object>/<stem>.jpg`, with project
  status files next to the previews. Discover JPEGs recursively and compare
  extensions case-insensitively without following symlinks.
- Allow opening an existing preview root, datasource directory, or project
  directly, without running a generator. This includes the supplied `test/`
  tree. Opening a FITS directory instead invokes external `createImageCache`
  with `--basedir <selected-directory> --targetdir <cache-root>`, using its
  normal default `nina` stretch and its own `createImageCache.json`. Any jpg files that might exist in the selected directory are ignored; only the FITS files are used to generate new previews.
- Discovery treats `.jpg`/`.jpeg` as previews and `.fits` as FITS originals.
  If a selected directory contains any FITS file, it is treated as a FITS
  directory. rBlink first runs `createImageCache --basedir <dir>
  --detect-alias-object`, which prints `<alias>/<object>` (one line, `/` as
  separator, the object already written as its directory name; each part is
  validated as a filename component). The previews of these FITS files are
  `<cache-root>/<alias>/<object>/<FITS stem>.jpg`; rBlink only looks at that
  project directory and never searches the cache. It derives neither alias
  nor object directory itself: if `createImageCache` is missing or detects
  nothing, the open fails with that error. It runs the generator (`--basedir
  <dir> --targetdir <cache-root>`) only if a FITS file has no
  `<FITS stem>.jpg` there or the preview lacks a key of the 35 fields (`null`
  values count as present, matching `createImageCache`'s own completeness
  rule); if every preview is complete, no generation runs. After the check
  (and any generation), load that project directory, not the selected
  directory. Report when it does not exist.
- Every load (open, sync) is limited to one target: the first preview
  with readable metadata, in path order, fixes its `Alias` and `Object`, and
  only previews with the same `Alias` and `Object` (compared as stored, so a
  missing `Alias` only matches a missing one) enter the grid. This keeps
  decisions and status files project specific. All previews are still
  inspected; the others are skipped and reported in one diagnostic
  ("Showing only Object … (Alias …): n preview(s) … not loaded"), and the
  status line names the loaded target. Unreadable previews are reported as
  usual and never choose the target.
- Opening a target replaces the dataset completely: grid rows, statuses,
  selection, zoom focus and textures come only from the new target's
  directories. **Sync all** reloads the same set of directories.
- A preview is supported only if its COM JSON object contains `Object`,
  `FilterName`, and `ExposureStart`. Missing fields among the 35 known ones
  are filled with `null`; unknown extra fields are kept.
- After sorting by FilterName, Duration and ExposureStart, ties break by path.
  A load holds one target, so Object is not a sort key.
- The OS cache root is `directories::ProjectDirs::from("", "", "rBlink")`'s
  cache directory. **Sync all** only operates on datasource directories
  below it, not on arbitrary opened directories.
- `--create-image-cache <path>` selects the `createImageCache` executable
  explicitly. It is used as given, without searching; if it does not exist,
  report that at startup and whenever generation is needed (existing previews
  stay browsable). Without the option, use the lookup below.
- Resolve helper executables beside the application first, then on `PATH`.
  For `createImageCache`, if the short name is absent from both locations,
  repeat the search with `createImageCache-<rBlink-build-target>[.exe]`.
  Use the exact compile target, including `.exe` on Windows; do not select
  binaries for a different platform.
  Do not add executable-path or telescope-alias keys to `rBlink.json` without
  approval. `createImageCache` owns telescope aliases in its separate config;
  the rBlink sample currently defines no alias configuration.
- Run the generator as an owned background child with separately passed
  arguments, concurrently drained output, cancellation, and checked exit
  status. Its output is human-readable, not a JSON protocol: show operation
  activity and diagnostics, using indeterminate progress when no reliable
  total is available. Do not invent a four-worker protocol for this tool.
  When createImageCache (`--detect-alias-object` or generation) exits with
  an error, its own stderr is part of the error in Diagnostics
  (`process::Errors::Shown`: the last 40 lines of the retained 16 KiB tail,
  "(earlier lines left out)" when shortened), because it explains problems
  such as a broken `createImageCache.json` with the line and a marker.
  rclone's output is never shown (`Errors::Hidden`: only the exit status
  and the number of bytes), because it may contain credentials.
- Reload completed JPEGs after generation. A nonzero generator exit may
  coexist with usable previews (for example when catalogs are absent): report
  the partial failure and make completed previews available, not a false
  all-success result. Missing tools must not prevent existing-cache browsing (opening a
  cache, datasource or project directory directly).
- Read only the PascalCase metadata schema written by `createImageCache` in
  JPEG COM JSON. The cache will be recreated; legacy EXIF tags and
  lowercase metadata schemas are not supported. Do not implement legacy tag
  readers, fallback mappings, or automatic migration.
  Report unsupported previews with a request to recreate them using
  `createImageCache`, while continuing to load supported previews.
  Do not invent or guess metadata values. Do not reformat the exposure-start
  string; preserve it as-is for legacy status-key calculation.
- `Alias` (after `Telescope`) is the unique alias of the telescope that took
  the frame, set by `createImageCache`. It is not a table column. Previews
  without it load with `Alias` = `null`; never derive it from directory names
  or `Telescope`.
- Keep all 35 `createImageCache` fields in the image model even though only the
  specified 12 metadata columns are displayed. Missing, null, blank, or
  non-finite numeric values display empty; legitimate zero remains a value.
  Do not substitute filenames or guessed values for missing metadata.
- A corrupt JPEG or invalid metadata must produce a per-file diagnostic while
  other images load. Missing identity fields prevent legacy-status association
  for that image and must be reported, not silently mapped to a shared key.
- Track the original FITS path separately from preview path and metadata
  (`Frame::original`). It is set only by **Open...** of a FITS folder
  (`cache::link_originals`): each preview `<FITS stem>.jpg` of the loaded
  project is linked to the FITS file with exactly that stem found in the
  opened folder (createImageCache keeps the FITS stem unchanged in the
  preview name, and the file was found on disk, so the link is verified). A
  stem shared by several FITS files leaves those previews unlinked and is
  reported. Syncs of the same target keep the links; any other
  open (cache, datasource or project directory, Remote Open, `test/`) has
  none. Cached or remote-only previews do not prove an original exists.

### Synchronization, deletion, and configuration

- Preserve the local directory import/sync flow, Remote Open (clone and
  project tree) and the sync flow, and progress reporting. Deletion of
  discarded frames is limited to local FITS originals (see Confirmed
  deletion).
- Continue to use `rclone` for remote operations; report a clear error if the
  required executable or configuration is unavailable.
- Runtime configuration covers data sources, rclone cache/image paths and the
  last-used directory. Data sources have an enabled flag, `CachePath`,
  `ImagesPath`. Treat `rBlink.json` as local/user state:
  never commit machine-specific values, and update `rBlink.json.sample`
  whenever adding a configuration key. The sample is public and shipped in
  every release: it holds placeholder values only (`telescope1`,
  `cacheremote:…`, `/path/to/fits`), never real remotes or paths, and must
  stay a valid configuration (`config::tests::shipped_sample_configuration_is_valid`).
- Support only the recreated `createImageCache` cache format. Preserve the
  documented status-file compatibility rules; never write another user's
  status file.
- The new format of the status-<User>.json file is a JSON object like this:
  {
  "Abell 31 Oiii 2026-12-01 01:47:48": {
  "status": "\u2714"
  }
  }
  when reading old status files, treat any non-keep value as discard. Do not change this
  format without an explicit request. the key is calculated from the image's object, filter, and exposure start time.
  current format of the rBlink.json configuration file can be found in rBlink.json.sample. Do not change this format without an explicit request.

### Configuration and status persistence

- Read `rBlink.json` from the application executable's directory, or else the
  directory above it, or else the one above that, or else the per-user
  configuration directory (`config::user_dir`: `~/Library/Application
  Support/rBlink` on macOS, `%APPDATA%\rBlink` on Windows, `~/.config/rBlink`
  on Linux) (first existing file wins; `config::locate`). The per-user
  directory is for installed copies (app bundle, Windows installer), whose
  own directory must not hold user files.
- First start of an installed copy (`config::install_samples`, at startup
  before the lookup): when no `rBlink.json` is found, `rBlink.json.sample`
  from beside the executable or from `Contents/Resources` of the app bundle
  is copied to the per-user `rBlink.json`; likewise
  `createImageCache.json.sample` to createImageCache's per-user
  `createImageCache.json` when no `createImageCache.json` is beside the
  executable or up to two directories above it. Existing files are never
  overwritten, nothing is copied without a sample, and each copy is reported
  in Diagnostics ("Created … It contains placeholders; edit it …"). Do not resolve it relative to an arbitrary working
  directory. Updates such as `lastUsedLocalDir` are written back to the file
  that was found. `Config::load` reads the file as plain JSON first, then
  checks it key by key, and reports problems in the words of the file, never
  as Rust types: `<path>, line N: <problem>.`, the line itself (with a `^`
  under the column for syntax errors, `config::describe_json_error`), a hint
  for the usual causes (single backslash: write `\\` or `/`; trailing or
  missing comma; missing `}`/`]`; unquoted or single-quoted keys and text;
  `lastUsedLocalDir` inside `datasources`: a `}` is missing; a tab or other
  control character in a path), and "Fix the file or replace it with a copy
  of rBlink.json.sample.". A missing or unusable `lastUsedLocalDir` (not
  text, or containing a control character) is only a warning in Diagnostics:
  the rest of the configuration is used and Open... starts in the home
  directory. The Diagnostics window shows the first line of a message
  normally and the rest (excerpt, hint) in monospace, so the marker lines
  up. On missing/invalid config, add a diagnostic at startup
  (shown in the status bar, Diagnostics button highlighted) with the searched
  paths or the path and an actionable error, keep local preview browsing available, and
  disable operations requiring unavailable settings. Do not silently invent
  remotes or overwrite an invalid file with defaults.
- Preserve unknown configuration properties when updating
  `lastUsedLocalDir`. Update it only after an accepted local selection; cancel
  leaves it unchanged. Write configuration atomically.
- Resolve the current OS username once; strip a Windows `DOMAIN\` prefix.
  Validate it as a filename component and report failure rather than falling
  back to a shared identity.
- Form the legacy status key exactly as
  `Object + " " + FilterName + " " + ExposureStart`, without reformatting the
  stored exposure-start string. Namespace internal identities by project/path.
  If two images in one project share a legacy key, retain both in the UI and
  report that persistence is ambiguous; never silently overwrite one.
- An absent entry is New. An existing `"status": "\u2714"` is Kept; any other
  existing status value is Discarded, per the compatibility rule above. Write
  kept as `"\u2714"` and discarded as `"\u2718"` (`Decision::symbol`). The
  table shows ✔ and, because the bundled fonts lack U+2718, ✖ U+2716
  (`Decision::display`); use only characters the bundled fonts contain in
  the UI. Do not write unreviewed
  images as empty-status entries, which would reload as discarded.
- Read every project's `status-*.json`. Aggregate other reviewers read-only:
  any discard wins, otherwise any keep wins, otherwise no other decision.
  Preserve unknown fields and unknown records during read-modify-write,
  without exposing removed features. Exception: whenever an own status file
  is saved, the obsolete fields `statusothers` and `startrails` written by
  older versions (`status::OBSOLETE_FIELDS`) are removed from inside every
  record, also from records of images that are not loaded. Only these
  fields are removed: every record (entry) stays in the file, with its
  `status` and any other fields. Every save (autosave and the save before
  every operation) rewrites an own file
  that has unsaved decisions or still contains these fields, even without
  unsaved decisions; files that are already clean and unchanged are not
  rewritten. Unreadable or invalid own files are never rewritten, and other
  reviewers' files are never touched.
- Before saving, compare the file on disk with the bytes read at load time
  (or last saved). If another program changed it (or created or removed it),
  merge (`status::save`): read it again and write the decisions changed since
  the last load or save (`ProjectStatus::changed`) on top of its current
  records, setting only their `status` and keeping every other record and
  field the file now has; a removed file is recreated with these decisions.
  Report each merged file once in Diagnostics ("… was changed by another
  program; your unsaved decisions were merged into it.") and show the merged
  decisions in the grid (`status::refresh`). A changed file that is not a
  valid status file is never overwritten: the save fails, the error is
  reported and the decisions stay unsaved. An unreadable or invalid own status file, a missing identity, or a
  duplicate legacy key marks the affected frames read-only: X/Up/Down report
  that decisions cannot be saved instead of changing them. Up/Down still move
  the selection over read-only frames. The refusal goes to the status line
  only, because the cause was already reported per file during loading.
- Save only `status-<current-user>.json`, separately for each affected project,
  atomically. Preserve unrelated entries, including records for images not
  currently loaded. No operation removes entries, including Delete (see
  Confirmed deletion). Never serialize other reviewers' aggregate decisions as
  the current user's decisions.
- Save dirty decisions before switching projects, syncing, deleting, and
  closing. A save error keeps decisions dirty and is shown to the user; do not
  silently switch or close and lose work. Invalid status JSON is reported and
  must not be overwritten as if it were an empty file.
- Autosave (`App::autosave`): unsaved decisions are saved with the normal
  Save operation once they have been unsaved for 60 s (`AUTOSAVE_AFTER`)
  and the user has not pressed a key or clicked for 2 s (`AUTOSAVE_IDLE`),
  so a crash or a killed process loses at most about a minute of work. It
  waits while an operation runs or a dialog is open (close prompt,
  folder dialog, Remote Open tree, delete confirmation). The status line says
  "Decisions saved automatically.". A failed autosave is reported once in
  Diagnostics ("Automatic save failed; decisions are still unsaved: …") and
  pauses autosave until the next decision or a successful save, so the error
  is not repeated every minute; the decisions stay unsaved.


### Release check and upgrade

- At every start (never in tests), a detached background thread asks
  `https://api.github.com/repos/michael-ring/rBlink/releases/latest` (drafts
  and pre-releases are never offered). If its tag is a newer version than
  `CARGO_PKG_VERSION` and it has this platform's package
  (`rblink-<v>-macos-universal.dmg`, `-windows-x86_64-setup.exe`,
  `-linux-x86_64.tar.gz`) and `SHA256SUMS.txt`, the package is downloaded
  into the user's Downloads folder (`directories::UserDirs`) as `<name>.part`,
  checked against the sum, and renamed. A checked file already there is not
  downloaded again; older downloads are never deleted. Closing rBlink stops
  the download (`update_cancel`).
- Being offline, GitHub errors and missing packages are silent. Only a
  damaged download (sum mismatch; the part file is deleted) is reported in
  Diagnostics. The status bar shows "Downloading rBlink <v>... n %" on its
  right while it downloads.
- An installed copy (macOS app bundle, Windows `%LOCALAPPDATA%\Programs\rBlink`,
  Linux folder with the bundled createImageCache; `update::installed`) then
  shows the modal "rBlink <v> is available" with the release notes and
  where the package is, once no operation runs and no other dialog is open
  (review keys and autosave pause while it shows). **Later** closes it until
  the next start (no skipped-version memory). **Upgrade now** (macOS and
  Windows) saves decisions through the normal close (`Action::Close`), then
  starts the package (`open` the DMG on macOS, where the user drags rBlink
  into Applications; run the installer on Windows, where the user clicks
  through it) and closes rBlink. If the package cannot be started, the
  error is reported and rBlink stays open. Linux shows the location only.
  Other copies (development builds) only get a Diagnostics line naming the
  new version and where it was downloaded.
- `cargo test live_release_download -- --ignored` exercises the real
  download (as version 0.0.1) into a temporary directory.

### Remote Open

**Remote Open...** clones the remote previews and lets the user pick a
project (`Action::RemoteOpen`, one background operation):

1. **Clone.** After saving dirty decisions, every enabled datasource that
   has not been cloned successfully in this session is cloned, all at the
   same time (one owned rclone process each, in a scoped thread). Per
   datasource: `rclone lsjson <CachePath> --dirs-only` lists the remote
   project directories (each validated as a filename component), then
   `rclone copy <CachePath> <cache-root>/<datasource> --transfers 4
   --use-json-log --stats 1s --stats-log-level NOTICE --ignore-existing`
   with includes `*.jpg`/`*.jpeg` (case-insensitive) and `--exclude *`
   copies the missing JPEG previews. Never JSON, FITS or any other file;
   nothing local is overwritten or deleted (not `rclone sync`).
2. **Clone dialog** (modal): one row per enabled datasource, in
   configuration order, with its name and a progress bar: "Listing
   projects" (animated), then rclone's transferred/total bytes
   (`TransferStats`), or full with "Already cloned in this session".
   Cancel stops every running rclone. The dialog closes when all are done.
3. **Session memory.** Successfully cloned datasources are remembered with
   their remote project names (`App::cloned`) and never cloned again in this
   session. Failed or cancelled clones are not remembered and are retried
   by the next Remote Open. There is no forced re-clone.
4. **Count.** For each remote project of each successfully cloned (or
   remembered) datasource, on the worker: unprocessed previews = JPEG
   previews in `<cache-root>/<datasource>/<project>` minus the number of
   entries in the current user's `status-<user>.json` there (missing file:
   0 entries), at least 0 (`cache::unprocessed_previews`). This is the
   requested estimate; entries of previews that are no longer present
   lower it. An unreadable status file shows "?" with the error as hover
   text.
5. **Project tree** (modal "Remote projects"): one collapsible node per
   enabled datasource (its name in white), with one row per remote project
   (local-only projects are not listed): name on the left, unprocessed count
   on the right. Rows with unprocessed previews are bold and white
   (egui's default fonts have no bold face, so the text is drawn twice with
   a sub-pixel offset, `project_row`); others use the dimmer
   `theme::DONE_TEXT`. The tree uses a dark dialog (`theme::dark_dialog()`:
   `BACKGROUND` fill, `BORDER` stroke, darkened backdrop) and dark hover
   fills, so the white rows stand out. A datasource whose
   clone failed shows "Clone failed: <error>" instead of projects, and the
   failure is also added to Diagnostics; the tree opens anyway. A click
   selects a row; double-clicking anywhere on a row, or selecting it and
   pressing **OK**, picks it; **Cancel** closes the tree.
   Keyboard: Up/Down move the selection along the visible project rows
   (collapsed datasources and failed ones have none; no wrapping; without a
   selection the first row is chosen; every queued press counts) and scroll
   it into view; Enter picks the selected project like OK; Escape closes the
   tree like Cancel. These keys are consumed by the tree, and egui's
   directional focus navigation is cancelled so focus cannot jump to the
   buttons. The tree keeps a fixed height (`REMOTE_TREE_HEIGHT`).
   Session memory (`App::remote_memory`, `RemoteTreeMemory`): every
   datasource is collapsed the first time the tree opens; a click on its
   header expands or collapses it. Expanded datasources, the selected
   project and the scroll position are kept for the rest of the session
   (not written to any file), so the next Remote Open shows the tree as it
   was left. A remembered selection is dropped when that project is no
   longer listed. A datasource whose clone failed is always expanded and
   its header click does nothing, so the error stays visible.
6. **Project statistics.** Below the tree, a fixed-height area shows the
   statistics of the selected project (click only, not hover), as in the
   main info panel: a "<datasource> / <project>" heading, "n new (without
   your decision)", and the Filter / Duration / Frames table with Total and
   Integration (`statistics_grid`, shared with the info panel). It has room
   for the header, 14 filter rows (`PROJECT_STATISTICS_ROWS`), Total and
   Integration; longer tables scroll inside it. The area never changes height
   while the window keeps its size. On a window too low for the whole dialog
   (for example the default 900 px), the area is limited so the dialog keeps
   `REMOTE_DIALOG_SCREEN_GAP` from the window edges and OK/Cancel stay
   visible; fewer rows then show before scrolling.
   - The numbers come from loading the project like Open does (single-target
     rule, status rules), on a dedicated statistics thread with a single-slot
     request channel, never on the UI thread and never on the operation
     worker; the main window's target is not touched. Until the result
     arrives the area shows "Loading statistics...". Before a selection it
     shows "Select a project to see its statistics".
   - Results are cached while the tree is open and cleared when it closes.
     Once a project's statistics are known, its tree row shows the exact
     number of undecided frames instead of the estimate.
   - Load problems (for example an unreadable status file) are shown in
     the area in `WARNING` color, not added to Diagnostics; a failed load
     shows "Cannot read this project" with the error.
7. **Pick.** Close the tree and run `Action::SyncProject` on
   `<cache-root>/<datasource>/<project>`, whether or not it already exists
   locally (see Sync project): save, the four sync phases in the progress
   dialog, then load the project as the new target.

Review shortcuts are paused while either dialog is open, and closing the
window while cloning does not show the "Operation in progress" prompt (use
the dialog's Cancel). `ImagesPath` stays a required `rBlink.json` key but is
currently unused; it is reserved for deleting rejected remote originals.

### Transfer semantics

- Only enabled datasources participate.
- Sync supports all enabled datasources or one selected project. Persist dirty
  status first, then run these phases in order: upload preview files that are
  missing remotely or differ in size, excluding JSON; upload only the current user's status JSON with updates
  allowed; download missing previews; download JSON with updates allowed.
  Use four rclone transfers and report overall activity plus up to four active
  files. Never transfer FITS originals as part of cache sync.
- Phases and rclone include filters (all use `rclone copy --transfers 4
  --use-json-log --stats 1s --stats-log-level NOTICE`):

  | Phase | Direction | Filters |
  |---|---|---|
  | 1. Upload previews | local to remote | `--size-only`, include `*.jpg`/`*.jpeg` (case-insensitive), exclude all else |
  | 2. Upload own decisions | local to remote | `--ignore-times`, include only `status-<user>.json` (glob characters escaped), exclude all else |
  | 3. Download previews | remote to local | `--ignore-existing`, same includes as phase 1 |
  | 4. Download decisions | remote to local | `--ignore-times`, include `*.json`, exclude all else |

  Phases 1 and 2 are skipped for targets with no local directory. Phase 2 is
  skipped for targets with no own status file. Each phase runs for every target
  before the next phase starts, and the first failure stops the operation.
  **Sync all** targets `<cache-root>/<datasource>` against each enabled
  `CachePath`. **Sync project** targets one project directory (see below).
  After a successful sync the open target's directories are reloaded. If no
  target was open, Sync all keeps the empty state ("Sync complete. Open a
  folder to review.") instead of loading anything from the cache.
- Preview uploads compare sizes only (`--size-only`): a local preview is
  uploaded when it is missing remotely or its size differs, replacing the
  remote file (for example after `createImageCache` completed its metadata);
  previews of equal size are left alone, even if their content differs.
  Preview downloads never overwrite (`--ignore-existing`), so a local preview
  is never replaced by a remote one. Status/JSON transfers may update
  existing files. Never upload other users'
  status files. Omit phase two when the current user's file does not exist.
- A status file must not be overwritten by a download while it has unsaved or
  unuploaded changes. On a failed upload, stop before a conflicting download.
  Reload statuses only after successful relevant transfers, preserving the
  active selection where possible.
- Remote paths are formed from the configured root plus validated project and
  relative file components; never apply local `Path` semantics or indiscriminate
  slash replacement to `remote:path`.

### Sync project

**Sync project** (toolbar) and selecting a project in **Remote Open...** run
the same `Action::SyncProject` on the worker:

1. **Choose the project.** It is the directory of the selected image; there
   is no project selector. `project_in_cache` accepts it only if it is exactly
   `<cache-root>/<datasource>/<project>` (lexical comparison, no file I/O in
   the UI) and both names are valid filename components; datasource and
   project are the two directory names. Remote Open uses
   `<cache-root>/<datasource>/<project>` of the project picked in its tree. The
   button is enabled only when no operation runs, `rBlink.json` is valid and
   the selected image's directory passes the check; otherwise it is disabled
   and its hover text gives the reason (for example for an opened `test/`
   project). The worker repeats the check before any transfer.
2. **Prepare.** Save dirty decisions first; a save failure stops the sync.
   The datasource must exist in `rBlink.json` and be enabled. The remote is
   `remote::join(CachePath, <project>)` (for example `cache:cache/speedy/` +
   `Abell 85`). `rclone` is found beside the application, then on `PATH`.
3. **Transfer.** Run the four phases above for this single target: phases 1
   and 2 only if the local directory exists, phase 2 only if
   `status-<user>.json` exists in it, phase 3 creates the local directory.
   The progress dialog shows the step, current file and byte progress; the
   status line shows rclone's JSON stats (bytes, speed, up to four active
   files). Cancel terminates the owned rclone process. A
   failing phase stops the sync and reports the phase, directory and exit
   status, never rclone's raw output (it may contain credentials).
4. **Reload.** Load the project directory again (single-target rule),
   keeping the selected image if it still exists.

Known limitations of the current implementation (not requirements; change
them only on request):

- The datasource is the cache directory name, which `createImageCache`
  sets to the telescope alias. Sync project therefore needs every alias to
  be a datasource key in `rBlink.json`; otherwise it reports "selected
  project has no enabled datasource".
- Phase 4 downloads all `*.json` with `--ignore-times`, including the
  current user's own status file. This is consistent only because phase 2
  uploaded the same file just before; a concurrent remote change to it is
  overwritten without notice.
- There is no command-line option for the `rclone` executable (unlike
  `--create-image-cache`).

### Confirmed deletion

**Delete** permanently deletes the local FITS originals of the frames the
current user discarded, only for a target opened from its FITS folder with
**Open...** (the only case with verified links, see `Frame::original`):

1. **Enable.** The button is enabled when no operation runs and at least one
   frame discarded by the current user has a linked original. Otherwise it
   is disabled and its hover text says why (the target must be opened from
   its FITS folder with Open..., or no frame discarded by you has a FITS
   original).
2. **Check** (`Action::PrepareDelete`, on the worker after saving dirty
   decisions): every candidate must still be a regular file at its path
   (`symlink_metadata`; symbolic links and directories are refused and
   listed as skipped). Other reviewers' decisions do not matter: frames they
   kept are deleted too, with a warning.
3. **Confirm.** A dark modal shows the folder(s), the number of files and
   their total size, a warning that deletion is permanent, how many were
   kept by another reviewer (highlighted in the list), the skipped files,
   and the exact path of every file. Below it, "REMAINING AFTER DELETION"
   shows the FITS originals that will stay, in the statistics page's table
   (Filter / Duration / Frames, Total, Integration; `statistics_grid`):
   linked frames whose original is not in the deletion, whatever their
   decision (skipped files count as staying); groups that lose all files show
   0 (`remaining_after_delete`, `model::overview_by`). Buttons: **Delete n
   files** and **Cancel**. Review shortcuts are paused while it is open.
4. **Delete** (`Action::Delete`): only files whose frame is still discarded
   and linked are deleted with `std::fs::remove_file`, each checked again
   right before. Failures are reported per file and do not stop the others.
5. **Afterwards.** Only the FITS original is deleted: no other file with
   the same stem, no `ImageMetaData*.json` entry, no preview, no status
   record, nothing remote. The frame stays in the grid as discarded and its
   link is cleared, so it cannot be deleted twice.

- Do not infer original paths from preview names alone or from remote
  basenames; only the verified links above may be used.
- Remote originals below `ImagesPath` are not deleted yet; that is planned
  as a later step.

### rclone CLI adapter

- Use a small Rust adapter around the external `rclone` executable for remote
  browsing, transfers, and deletion. Do not embed `librclone` or introduce
  `rclone-sdk` or an RC HTTP server.
- Keep command construction and output parsing separate from process execution
  and from the UI. Expose typed operations and progress/results to callers.
- Invoke commands with `std::process::Command` and separate arguments, never
  through a shell or interpolated command string. Keep rclone remote
  specifications such as `remote:path` distinct from local filesystem paths.
- Use machine-readable output: `lsjson` for listings and `--use-json-log`
  with periodic `--stats` for transfer progress. Do not parse human-formatted
  terminal progress. Drain stdout and stderr concurrently to avoid pipe
  deadlocks, and bound retained diagnostic output.
- Execute and monitor processes on workers, never in the egui update function.
  Cancellation must terminate and reap the child owned by that operation;
  never terminate unrelated rclone processes.
- Report executable/configuration problems, malformed output, and failed exit
  statuses explicitly. Include useful diagnostics without exposing credentials.
  Distinguish cancellation from failure and mark success only after checking
  the process exit status.
- Reuse the user's rclone configuration; do not copy credentials into rBlink's
  configuration or logs. Local preview browsing must work without rclone.
- Prefer non-destructive copy operations for transfers. Use deletion or
  deletion-capable sync only for the explicitly requested operation and scope;
  never let a general sync remove unrelated images or other users' status files.
- Test argument construction, JSON parsing, progress, failure, and cancellation
  without requiring cloud credentials. Use controlled process fixtures and
  optional real-rclone integration tests against temporary local directories.

## Rust implementation practices

These practices follow the companion Rust project's conventions, adapted to
rBlink. Keep responsibilities in small, domain-focused modules (for example
image/cache, metadata, external-tool adapters, review state, sync, and UI
integration); keep pure decision/conversion logic separate from file, network,
and GUI I/O. Put new code in the module that owns the responsibility.

### Design and portability

- Keep functions small and single-purpose. Prefer enums and explicit types to
  booleans or strings that callers must interpret.
- Pass paths as `&Path`, not `&str` or `&PathBuf`; do not assume file names are
  UTF-8.
- Build paths with `std::path` and `Path::join`/`with_file_name`, never by
  concatenating separators. Handle case-insensitive file extensions explicitly.
- Keep the implementation portable across macOS, Linux, and Windows. Avoid
  platform-specific APIs unless behind `cfg` gates, and use test paths valid on
  Windows.
- Do not use `unsafe`.

### Errors and file safety

- Use `anyhow::Result` with `.context(...)` at application boundaries; include
  what operation failed and the affected path or image.
- Do not use `unwrap()` or `expect()` in production code and do not panic on
  malformed user files. Surface actionable errors instead of silently
  defaulting or swallowing failures.
- A file-level failure should be reported and counted while other files
  continue processing, unless continuing would risk corrupting data or violate
  an operation's all-or-nothing contract.
- Write generated files atomically: use a temporary file in the destination
  directory and rename only after the complete output has been validated.
  Preserve existing previews unless the user explicitly requests regeneration.
- Never follow symbolic links during recursive directory walks.
- Treat user data as read-only in tests; tests that need to write must use
  isolated temporary directories.

### Dependencies and licenses

- Add a dependency only when it removes real work. Check maintenance, license,
  feature requirements, and support for the intended target platforms first;
  ask before adding a new dependency.
- Supporting crates approved for this implementation: `anyhow`, `serde`,
  `serde_json`, `image` (JPEG), `directories`, `rfd`, `whoami`, `walkdir`,
  `tempfile`, and for the release check `ureq` with `rustls` on the `ring`
  provider (`ring` also computes SHA-256; not `aws-lc-rs`, which needs CMake
  and NASM for the cross builds). Together with the egui stack these are
  listed in `Cargo.toml`.
- Enable only the features actually used and prefer portable implementations.
  Keep `Cargo.lock` checked in for the application.
- Keep distributed dependencies compatible with the project's license.
  Review transitive licenses after dependency changes and update the
  repository's license notices when needed.
- Do not copy a domain-specific approved-crate list from another project
  without checking that each crate fits rBlink.

### Style and tests

- Use `rustfmt` formatting and keep `cargo fmt --check` clean.
- Keep `cargo clippy --all-targets` clean; do not silence lints without a
  documented, narrowly scoped reason.
- Prefer iterators and `?` over needless index loops and nested `Result`
  matches. Avoid needless cloning and large intermediate image buffers.
- Put focused unit tests beside their implementation in
  `#[cfg(test)] mod tests`. Assert expected values and observable effects, not
  only that a function returned successfully.
- Use a unique `TempDir` under `std::env::temp_dir()` for test files, with
  cleanup guaranteed on success and failure. Never modify real image data.
- For behavior changes, add regression tests for the changed behavior and
  preserve tests for the current cache schema and status/config compatibility.

### Supplied test data

`test/` contains real, read-only JPEG preview fixtures with embedded JSON
metadata in JPEG comment (COM) segments:

| Directory | Images | Preview dimensions |
|---|---|---|
| `test/cdk14/NGC 2467/` | 5 | 2916 x 2187 |
| `test/speedy/Abell 85/` | 3 | 3112 x 2084 |
| `test/vst/Collinder 69/` | 5 | 2394 x 1597 and 3032 x 2020 |

- Resolve fixtures relative to the crate, not the current working directory:
  `Path::new(env!("CARGO_MANIFEST_DIR")).join("test")`.
- Tests that create an `App` pass `--create-image-cache`'s equivalent,
  `TEST_CREATE_IMAGE_CACHE` =
  `/Users/ring/devel/createImageCache/target/debug/createImageCache` (via
  `test_options`). Tests must still pass when that binary is absent, which is
  reported as an unavailable generator. When launching rBlink manually for
  testing, pass the same path with `--create-image-cache`.
- Use these fixtures for recursive project discovery, JPEG decoding, metadata
  parsing, table population, and image-selection regression tests. Cover paths
  with spaces and non-ASCII characters, different image sizes, and legitimate
  zero-valued metadata.
- Support the supplied comment metadata with PascalCase keys (for example
  `FilterName`, `ExposureStart`, `Duration`, and `CameraTemp`). Load it into
  the shared image model without changing the source files. Test that
  legacy-only previews are reported as unsupported, not interpreted through
  fallback tags.
- Assert concrete fixture values and image dimensions. Use synthetic fixtures
  for malformed or missing metadata rather than damaging the supplied files.
- Never create cache entries, status files, or rewritten JPEGs under `test/`.
  Direct output to an isolated temporary directory; copy fixtures there before
  testing metadata updates, status persistence, deletion, or synchronization.
- Use the supplied projects for manual GUI checks of preview display,
  fit/1:1 behavior, selection changes, table navigation, and keyboard focus.
  Keep review decisions and other writes in a temporary working copy.
- The supplied data currently has no FITS originals or standalone metadata
  JSON files. It cannot validate FITS reading, linear-image stretching,
  pixel-derived measurements, or plate solving; those need separate synthetic
  or explicitly supplied FITS fixtures in `createImageCache`'s own tests.
  rBlink tests its generator invocation and result handling, not a second
  implementation of those algorithms. Preview browsing must not require FITS
  originals, solver catalogs, or network access.

### Implementation acceptance cases

- Each supplied project opens with its own previews (5, 3 and 5) and
  displays the specified 12 metadata columns in order (and Alt and Az),
  without rclone or
  `createImageCache` installed. Opening the supplied root inspects all 13
  previews but loads only the first object (NGC 2467, 5 frames).
- Own/other status, New versus Discarded, X toggling, and Up/Down behavior
  round-trip through the documented JSON format. Multi-project saves remain
  separate; unrelated records and other users' files remain unchanged.
- Filters, overview counts, empty selections and
  fit/logical-point-1:1 transitions behave correctly for different preview
  dimensions, including when a selected row disappears.
- Helper-process tests cover missing executable, paths with spaces, malformed
  output, nonzero exit with partial output, cancellation, and shutdown. Old
  results from a cancelled project load cannot update the newly opened project.
- Transfer tests assert the direction and include/exclude rules of every phase,
  current-user-only upload, and protection against overwriting dirty decisions.
- The info-panel statistics omit groups without not-discarded frames. The
  quality graphs show only the selected frame's filter and exposure time, in
  three graphs (stars and eccentricity; HFR and median; signal weight) with all its frames,
  discarded ones marked; a click on a frame the filter hides switches to
  Discarded or Not discarded and selects it.
- Star alignment recovers synthetic shifts and rotations, rejects unrelated
  and rescaled star fields, aligns the supplied NGC 2467 frames, and draws an
  aligned frame moved by its transform; a frame is its own reference with
  the identity.
- Delete is only possible after Open... of a FITS folder, deletes only the
  confirmed regular FITS files of the user's discards (never symbolic links,
  previews, status records or remote files), and keeps the frames as
  discarded.
- Opening a second target leaves only its frames and statuses; FITS opens load
  only the cache projects holding previews of the opened FITS files.
- Remote Open clones each enabled datasource at most once per session (JPEG
  only, never overwriting or deleting), opens its tree even when a
  datasource fails, lists only remote projects with their unprocessed
  counts, and picks a project by double-click or OK through Sync project. A
  newly loaded target starts with the New or Not discarded preset.
- East-pier-side previews decode rotated by 180°. Diagnostics never open their
  window by themselves or block Up/Down, and Up/Down navigate over read-only
  frames without changing decisions. The overview and the red canvas follow a
  decision in the same frame.

## Build and verification

Use the Rust toolchain managed by `rustup`, with `rustfmt` and `clippy`
installed. Once the Cargo project is in place, the
baseline checks are:

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
./build-all.sh                 # macOS arm64/x86_64, Linux x86_64, Windows x86_64
./package-all.sh               # DMG, Windows installer, Linux archive in dist/pkg/
```

Run the smallest relevant test set while iterating, then the baseline checks
before completing a change. `build-all.sh` uses rustup targets and cargo-zigbuild
for Linux/Windows and native Cargo for macOS; see README.md for prerequisites.
It preserves existing `dist/` files and never copies private configuration.
Manually verify image
viewing, keyboard focus, table navigation, and responsive background progress
after GUI behavior changes.

**Restarting a running rBlink:** never stop a running instance by killing it
(`pkill`, `kill`, force quit): that skips the save on close and loses every
unsaved decision since the last (auto)save. Before rebuilding and starting
rBlink again, check whether it is running (`pgrep -fl rblink`); if it is, ask
the user to close its window normally (which saves decisions) and only start
the new build after it has exited, with the same arguments as before.

### Releases

The repository is `git@github.com:michael-ring/rBlink.git` (public); releases
are published with the GitHub CLI (`gh`). The current version is 1.5.2
(`Cargo.toml`, tag `v1.5.2`). A release is made like this:

1. Set `version` in `Cargo.toml` and let a build update `Cargo.lock`
   (`build-all.sh` builds with `--locked`).
2. Run the baseline checks above.
3. Empty `dist/` (the user has given standing permission to clear it; the
   scripts themselves never delete it) and run `./build-all.sh`.
4. Run `./package-all.sh` (needs `makensis`: `brew install makensis`). It
   downloads the bundled helpers at pinned versions with pinned SHA-256 sums
   (createImageCache release archives and source from GitHub, rclone from
   downloads.rclone.org and its `COPYING`; cached in `target/helpers/`; to
   update a helper, change its version and sums at the top of the script),
   writes `THIRD-PARTY-NOTICES.txt` for rBlink, createImageCache and rclone,
   and creates in `dist/pkg/`:
   - `rblink-<version>-macos-universal.dmg`: `rBlink.app` (bundle id
     `org.michael-ring.rblink`; universal `rblink`, `createImageCache` and
     `rclone` in `Contents/MacOS`, icon, samples and documentation in
     `Contents/Resources`; ad-hoc signed, not notarized) and an
     Applications link;
   - `rblink-<version>-windows-x86_64-setup.exe`: NSIS installer, per user
     into `%LOCALAPPDATA%\Programs\rBlink` without administrator rights,
     Start-menu shortcut, optional desktop shortcut, uninstaller and
     "Apps & features" entry; the uninstaller keeps the user's configuration;
   - `rblink-<version>-linux-x86_64.tar.gz`: folder with `rblink`,
     `createImageCache`, `rclone`, both samples and the documentation;
   - `SHA256SUMS.txt`.
5. Commit, push `main`, create and push an annotated tag `v<version>`.
6. `gh release create v<version> --title "rBlink <version>" --notes-file …`
   with the three packages and checksums. Notes cover highlights,
   installation and known limitations (unsigned macOS app and Windows
   installer, Linux runtime libraries).

rBlink is a GUI application on Windows (`windows_subsystem = "windows"`: no
console window; child processes use `CREATE_NO_WINDOW`), and on macOS it
ignores the `-psn_…` argument the Finder may pass to an app bundle.

`dist/`, `target/`, `rBlink.json` and `status-*.json` files below `test/` are
git-ignored (`.gitignore`); `Cargo.lock` is tracked.

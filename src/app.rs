use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use eframe::egui::{self, Color32, Key, Pos2, Rect, Sense, TextureHandle, Vec2};
use egui_extras::{Column, TableBuilder};

use crate::cache::{self, Dataset};
use crate::config::{self, Config};
use crate::model::{self, Decision, Filter};
use crate::theme;
use crate::{align, process, remote, sky, status, update};

/// The table always shows exactly this many rows, filled or empty; more scroll.
const MIN_TABLE_ROWS: usize = 5;
const TABLE_ROW_HEIGHT: f32 = 27.0;
/// Width of the right-hand info panel with the frame statistics.
const INFO_PANEL_WIDTH: f32 = 550.0;
/// Height of one frame-quality graph.
const QUALITY_GRAPH_HEIGHT: f32 = 90.0;
/// The graphs of the selected group, as indices into `model::QUALITY_FIELDS`:
/// star count and eccentricity, then HFR and median, then the PSF signal weight.
const QUALITY_PANELS: [&[usize]; 3] = [&[3, 2], &[1, 0], &[4]];
/// Font size of the frame statistics (the small text style is 11).
const STATISTICS_FONT_SIZE: f32 = 14.0;
/// Unsaved decisions are saved automatically after this long...
const AUTOSAVE_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
/// ...once the user has not pressed a key or clicked for this long.
const AUTOSAVE_IDLE: std::time::Duration = std::time::Duration::from_secs(2);
/// Height of the target-availability plot.
const AVAILABILITY_PLOT_HEIGHT: f32 = 120.0;
/// Height of Remote Open's project tree; it does not change with the selection.
const REMOTE_TREE_HEIGHT: f32 = 300.0;
/// Filter rows the tree's statistics area shows without scrolling, when the
/// window is high enough.
const PROJECT_STATISTICS_ROWS: usize = 14;
/// Space kept free above and below Remote Open's tree dialog.
const REMOTE_DIALOG_SCREEN_GAP: f32 = 12.0;
/// Filter rows the info panel's statistics show before they scroll.
const INFO_STATISTICS_ROWS: usize = 14;

#[derive(Clone)]
enum Action {
    Open(PathBuf),
    Save,
    /// Remote Open: clone the given datasources, then count unprocessed previews.
    RemoteOpen(Vec<remote::CloneTarget>),
    Sync,
    SyncProject(remote::Project, PathBuf),
    /// Check the FITS originals of the own discards before confirming.
    PrepareDelete(Vec<DeleteFile>),
    /// Permanently delete the confirmed FITS originals.
    Delete(Vec<DeleteFile>),
    Close,
}

/// A FITS original to delete, with the preview it belongs to.
#[derive(Clone, Debug, PartialEq)]
struct DeleteFile {
    preview: PathBuf,
    original: PathBuf,
    /// Bytes on disk, filled in when the plan is checked.
    size: u64,
    /// Another reviewer kept this frame.
    kept_by_others: bool,
}

/// What the delete confirmation shows: the files that can be deleted and the
/// ones that cannot (missing, not a regular file).
#[derive(Clone, Debug, Default, PartialEq)]
struct DeletePlan {
    files: Vec<DeleteFile>,
    problems: Vec<String>,
}

enum Outcome {
    /// The directories that make up the open target, and their previews.
    Loaded(Vec<PathBuf>, Dataset),
    Saved,
    /// Sync all finished while no target was open; the empty state is kept.
    Synced,
    /// Remote Open finished: newly cloned datasources with their remote projects,
    /// and the tree to choose from.
    Remote {
        cloned: Vec<(String, Vec<String>)>,
        tree: Vec<TreeSource>,
    },
    DeletePlan(DeletePlan),
    /// Previews whose originals were deleted, and the files that failed.
    Deleted {
        deleted: Vec<PathBuf>,
        failures: Vec<String>,
    },
    Close,
}

/// What the modal progress dialog of an open or a sync shows: a title, the
/// current step with an "n of m" counter, one file name and a progress bar.
#[derive(Clone, Debug, Default, PartialEq)]
struct ProgressDialog {
    title: String,
    phase: String,
    file: String,
    /// Shown as "(done + 1 of total)" when `total` is known.
    done: usize,
    total: Option<usize>,
    /// Bar position; `None` while no reliable total is known (indeterminate).
    fraction: Option<f32>,
}

impl ProgressDialog {
    /// Progress counted in items: the bar shows `done` of `total`.
    fn counted(phase: &str, file: &Path, done: usize, total: Option<usize>) -> Self {
        Self {
            phase: phase.into(),
            file: file_label(file),
            done,
            total,
            fraction: total
                .filter(|total| *total > 0)
                .map(|total| (done as f32 / total as f32).clamp(0.0, 1.0)),
            ..Default::default()
        }
    }

    /// Progress of a sync. The step line names the step and, for Sync all, the
    /// datasource ("k of n"); the file line follows rclone's active file. The bar
    /// covers the whole sync: every step × target is one equal share, filled by
    /// rclone's byte progress within the running transfer.
    fn sync(progress: &remote::SyncProgress) -> Self {
        let steps = remote::SYNC_STEPS.len();
        let targets = progress.targets.max(1);
        let mut phase = format!(
            "Step {} of {steps}: {}",
            progress.step + 1,
            remote::SYNC_STEPS[progress.step]
        );
        if let Some(datasource) = progress.datasource {
            phase.push_str(&format!(
                " · {datasource} ({} of {targets})",
                progress.target + 1
            ));
        }
        let file = progress
            .stats
            .and_then(|stats| stats.active.first())
            .map(|(name, percent)| format!("{name} ({percent}%)"))
            .unwrap_or_else(|| format!("Checking {}", file_label(progress.local)));
        let finished = (progress.step * targets + progress.target) as f32;
        let current = progress
            .stats
            .and_then(|stats| stats.fraction())
            .unwrap_or(0.0);
        Self {
            phase,
            file,
            // The counter is part of the step line.
            total: None,
            fraction: Some(((finished + current) / (steps * targets) as f32).clamp(0.0, 1.0)),
            ..Default::default()
        }
    }
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// One datasource row of the Remote Open clone dialog.
#[derive(Clone, Debug, PartialEq)]
struct CloneRow {
    name: String,
    /// Index into the clone targets; `None` when already cloned this session.
    target: Option<usize>,
    state: CloneState,
}

#[derive(Clone, Debug, PartialEq)]
enum CloneState {
    /// Listing the remote projects.
    Listing,
    /// Copying previews; the fraction is `None` until rclone reports a total.
    Copying(Option<f32>),
    /// Already cloned in this session.
    Skipped,
}

/// A datasource node of the Remote Open tree.
#[derive(Clone, Debug, PartialEq)]
struct TreeSource {
    name: String,
    /// Remote projects and their unprocessed previews, or why cloning failed.
    projects: std::result::Result<Vec<TreeProject>, String>,
}

#[derive(Clone, Debug, PartialEq)]
struct TreeProject {
    name: String,
    /// Previews without an own decision, or why they could not be counted.
    unprocessed: std::result::Result<usize, String>,
}

/// Statistics of a project, computed by loading it as Open would.
#[derive(Clone, Debug, PartialEq)]
struct ProjectStats {
    rows: Vec<model::OverviewRow>,
    /// Frames without an own decision (exact, unlike the tree's estimate).
    new: usize,
    /// Problems found while loading, for example an unreadable status file.
    problems: Vec<String>,
}

impl ProjectStats {
    fn of(dataset: &Dataset) -> Self {
        Self {
            rows: model::overview(&dataset.frames),
            new: dataset
                .frames
                .iter()
                .filter(|frame| frame.own == Decision::New)
                .count(),
            problems: dataset.diagnostics.clone(),
        }
    }
}

/// A newer release whose package is downloaded and checked.
#[derive(Clone, Debug, PartialEq)]
struct UpdateOffer {
    version: String,
    notes: String,
    path: PathBuf,
}

/// The Remote Open project dialog and its selection.
#[derive(Clone, Debug, Default, PartialEq)]
struct RemoteTree {
    sources: Vec<TreeSource>,
    selected: Option<remote::Project>,
    /// Project rows as drawn in the last frame (collapsed datasources hide
    /// theirs), in order; Up/Down move along this list.
    rows: Vec<remote::Project>,
    /// Scroll the selected row into view in the next frame.
    scroll: bool,
    /// Set when the tree opens: restore the remembered scroll position once.
    restore_offset: bool,
}

/// What Remote Open's tree remembers between openings, for this session.
#[derive(Clone, Debug, Default, PartialEq)]
struct RemoteTreeMemory {
    /// Datasources the user expanded; all start collapsed. Datasources whose
    /// clone failed are always shown expanded, so the error is visible.
    expanded: std::collections::BTreeSet<String>,
    /// The last selected project.
    selected: Option<remote::Project>,
    /// Vertical scroll position of the tree.
    offset: f32,
}

impl RemoteTree {
    /// A newly opened tree with the remembered selection (if that project is
    /// still listed) and scroll position.
    fn open(sources: Vec<TreeSource>, memory: &RemoteTreeMemory) -> Self {
        let selected = memory.selected.clone().filter(|selected| {
            sources.iter().any(|source| {
                source.name == selected.source
                    && source.projects.as_ref().is_ok_and(|projects| {
                        projects.iter().any(|project| project.name == selected.name)
                    })
            })
        });
        Self {
            sources,
            selected,
            restore_offset: true,
            ..Default::default()
        }
    }

    /// Whether a datasource's projects (or its clone error) are shown.
    fn is_open(source: &TreeSource, memory: &RemoteTreeMemory) -> bool {
        source.projects.is_err() || memory.expanded.contains(&source.name)
    }

    /// Moves the selection `steps` rows down (negative: up), without wrapping.
    /// Without a selection, the first row is selected.
    fn step(&mut self, steps: i32) {
        if self.rows.is_empty() {
            return;
        }
        let position = self
            .selected
            .as_ref()
            .and_then(|selected| self.rows.iter().position(|row| row == selected));
        let target = match position {
            Some(position) => (position as i32 + steps).clamp(0, self.rows.len() as i32 - 1),
            None => 0,
        } as usize;
        self.selected = Some(self.rows[target].clone());
        self.scroll = true;
    }
}

enum Event {
    Activity(String),
    Progress(ProgressDialog),
    Clone(usize, remote::CloneEvent),
    Finished {
        statuses: status::Statuses,
        /// Messages about own status files merged with external changes.
        merged: Vec<String>,
        result: std::result::Result<Outcome, String>,
    },
    Image(PathBuf, std::result::Result<image::RgbaImage, String>),
    /// A frame's transform onto a reference (`None`: cannot be aligned).
    Aligned {
        frame: PathBuf,
        reference: PathBuf,
        transform: Option<align::Transform>,
    },
    /// Statistics of a project selected in Remote Open's tree.
    Stats(PathBuf, std::result::Result<ProjectStats, String>),
    Folder(Option<PathBuf>),
    /// Release check: download progress, a ready package, or a damaged download.
    Update(std::result::Result<update::Progress, String>),
    LastDirectory(PathBuf),
}

/// A request to the image-decode worker.
enum ImageRequest {
    /// Decode a preview; with a reference, also align it to that reference.
    Decode {
        path: PathBuf,
        orientation: model::Orientation,
        reference: Option<(PathBuf, model::Orientation)>,
    },
    /// Align an already shown preview to a (new) reference.
    Align {
        path: PathBuf,
        orientation: model::Orientation,
        reference: (PathBuf, model::Orientation),
    },
}

/// Stars of each preview the decode worker has seen, so aligning to a new
/// reference does not decode the frame again.
#[derive(Default)]
struct StarCache {
    stars: std::collections::HashMap<(PathBuf, model::Orientation), Vec<align::Star>>,
}

impl StarCache {
    fn get(&mut self, path: &Path, orientation: model::Orientation) -> Result<&[align::Star]> {
        let key = (path.to_path_buf(), orientation);
        if !self.stars.contains_key(&key) {
            let image = cache::decode(path, orientation)?;
            self.stars.insert(key.clone(), align::detect_stars(&image));
        }
        Ok(self.stars.get(&key).map(Vec::as_slice).unwrap_or_default())
    }

    /// The transform of `path` onto `reference`; `None` when it cannot be
    /// aligned (including when the reference cannot be read).
    fn align(
        &mut self,
        path: &Path,
        orientation: model::Orientation,
        reference: &(PathBuf, model::Orientation),
    ) -> Option<align::Transform> {
        if path == reference.0 {
            return Some(align::Transform::IDENTITY);
        }
        let frame = self.get(path, orientation).ok()?.to_vec();
        let reference = self.get(&reference.0, reference.1).ok()?;
        align::align(&frame, reference)
    }
}

struct Texture {
    path: PathBuf,
    tiles: Vec<(Rect, TextureHandle)>,
    size: Vec2,
    bytes: usize,
}

pub struct App {
    config_path: PathBuf,
    config: Option<Config>,
    cache_root: Option<PathBuf>,
    user: Option<String>,
    dataset: Dataset,
    /// Directories whose previews form the open target; empty when none is open.
    root: Vec<PathBuf>,
    selected: Option<PathBuf>,
    scroll_to_selected: bool,
    filter: Filter,
    textures: VecDeque<Texture>,
    decoding: Option<PathBuf>,
    shown: Option<PathBuf>,
    failed_image: Option<PathBuf>,
    image_requests: Option<mpsc::SyncSender<ImageRequest>>,
    /// "Align stars" checkbox (on at start).
    align_stars: bool,
    /// The reference frame of the alignment: by default the best not-discarded
    /// frame of the target, or the one chosen with "Set as reference".
    reference: Option<PathBuf>,
    /// Transforms onto the current reference (`None`: cannot be aligned).
    alignments: std::collections::HashMap<PathBuf, Option<align::Transform>>,
    /// Frame whose alignment the worker is computing.
    aligning: Option<PathBuf>,
    /// C is held: the canvas shows the comparison frame (`comparison_frame`).
    comparing: bool,
    /// A is held: the canvas shows the aberration inspector (`inspector_panels`).
    inspecting: bool,
    image_worker: Option<JoinHandle<()>>,
    /// Single-slot requests to the statistics thread: project directory and user.
    stats_requests: Option<mpsc::SyncSender<(PathBuf, Option<String>)>>,
    stats_worker: Option<JoinHandle<()>>,
    stats_cancel: Arc<AtomicBool>,
    /// Stops the release download when rBlink closes.
    update_cancel: Arc<AtomicBool>,
    /// "Downloading rBlink 1.5.0... 40 %" while the new release downloads.
    update_progress: Option<String>,
    /// A downloaded newer release, offered in a dialog until Upgrade or Later.
    update_offer: Option<UpdateOffer>,
    /// Upgrade now was chosen: start this package once decisions are saved.
    upgrade_after_close: Option<PathBuf>,
    /// Statistics of projects selected in the open tree, and the request running.
    stats: std::collections::HashMap<PathBuf, std::result::Result<ProjectStats, String>>,
    stats_loading: Option<PathBuf>,
    events: mpsc::Receiver<Event>,
    tx: mpsc::SyncSender<Event>,
    worker: Option<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    busy: bool,
    activity: String,
    diagnostics: Vec<String>,
    show_diagnostics: bool,
    /// Messages added since the Diagnostics window was last opened.
    unseen_diagnostics: usize,
    /// Datasources cloned this session, with their remote project names.
    cloned: BTreeMap<String, Vec<String>>,
    /// Remote Open's clone dialog, one row per enabled datasource.
    clone_dialog: Option<Vec<CloneRow>>,
    /// Remote Open's project tree, after cloning.
    remote_tree: Option<RemoteTree>,
    /// Expanded datasources, selection and scroll position of the tree,
    /// kept for the rest of the session.
    remote_memory: RemoteTreeMemory,
    /// Delete confirmation, after the originals were checked.
    delete_plan: Option<DeletePlan>,
    /// The running operation is an Open...: its result brings its own FITS links.
    opening: bool,
    one_to_one: bool,
    focus: Option<[f32; 2]>,
    table_focused: bool,
    allow_close: bool,
    close_prompt: bool,
    folder_dialog: bool,
    progress_dialog: Option<ProgressDialog>,
    /// Explicit `createImageCache` path from `--create-image-cache`.
    create_image_cache: Option<PathBuf>,
    /// Tonight's altitudes for the loaded target, recomputed when the target or
    /// the night changes.
    night: Option<(sky::Place, sky::Night)>,
    /// When decisions first became unsaved (`None`: everything saved).
    dirty_since: Option<std::time::Instant>,
    /// Last key press or click, for autosaving only while idle.
    last_input: std::time::Instant,
    /// The running Save was started by autosave.
    autosaving: bool,
    /// An autosave failed; no further autosave until the next decision or a
    /// successful save, so the same error is not repeated every minute.
    autosave_paused: bool,
    /// Frames decided since the filter last changed. They stay visible even if
    /// they no longer match, so a decision never shrinks the filtered list; only
    /// a filter change (or a new load) does.
    pinned: std::collections::HashSet<PathBuf>,
}

/// Start-up options from the command line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    /// Directory opened at start-up, as if chosen with Open...
    pub directory: Option<PathBuf>,
    /// `createImageCache` executable to use instead of searching beside rBlink
    /// and on `PATH`.
    pub create_image_cache: Option<PathBuf>,
}

impl App {
    pub fn new(ctx: &egui::Context, options: Options) -> Self {
        let Options {
            directory: initial,
            create_image_cache,
        } = options;
        theme::apply(ctx);
        let (tx, events) = mpsc::sync_channel(64);
        let mut diagnostics = vec![];
        // rBlink.json is beside the executable, up to two directories above it,
        // or in the per-user configuration directory. An installed copy starts
        // with the shipped samples there.
        let located = match std::env::current_exe() {
            Ok(executable) => {
                if !cfg!(test) {
                    diagnostics.extend(config::install_samples(&executable));
                }
                config::locate(&executable)
            }
            .map_err(|searched| {
                let searched: Vec<String> =
                    searched.iter().map(|p| p.display().to_string()).collect();
                format!(
                    "{} not found (searched {}). Copy rBlink.json.sample to one of these \
                     places and configure your remotes.",
                    config::FILE_NAME,
                    searched.join(", ")
                )
            }),
            Err(error) => Err(format!("locating application configuration: {error}")),
        };
        let (config_path, config) = match located {
            Ok(path) => match Config::load(&path) {
                Ok((config, warnings)) => {
                    diagnostics.extend(warnings);
                    (path, Some(config))
                }
                // The message names the place in the file and how to fix it.
                Err(error) => {
                    diagnostics.push(format!("{error:#}"));
                    (path, None)
                }
            },
            Err(message) => {
                diagnostics.push(message);
                (PathBuf::new(), None)
            }
        };
        let user = match config::username() {
            Ok(user) => Some(user),
            Err(error) => {
                diagnostics.push(error.to_string());
                None
            }
        };
        let cache_root = directories::ProjectDirs::from("", "", "rBlink")
            .map(|dirs| dirs.cache_dir().to_path_buf());
        if cache_root.is_none() {
            diagnostics.push("Cannot locate the OS cache directory".into());
        }
        let (requests, receiver) = mpsc::sync_channel::<ImageRequest>(1);
        let image_tx = tx.clone();
        let worker_ctx = ctx.clone();
        let image_worker = std::thread::spawn(move || {
            let mut stars = StarCache::default();
            while let Ok(request) = receiver.recv() {
                let (path, orientation, reference, image) = match request {
                    ImageRequest::Decode {
                        path,
                        orientation,
                        reference,
                    } => {
                        let image = cache::decode(&path, orientation);
                        if let Ok(image) = &image {
                            stars
                                .stars
                                .insert((path.clone(), orientation), align::detect_stars(image));
                        }
                        (path, orientation, reference, Some(image))
                    }
                    ImageRequest::Align {
                        path,
                        orientation,
                        reference,
                    } => (path, orientation, Some(reference), None),
                };
                // The transform is sent before the image, so both arrive together.
                if let Some(reference) = reference {
                    let transform = stars.align(&path, orientation, &reference);
                    let event = Event::Aligned {
                        frame: path.clone(),
                        reference: reference.0,
                        transform,
                    };
                    if image_tx.send(event).is_err() {
                        break;
                    }
                }
                if let Some(image) = image {
                    let result = image.map_err(|error| format!("{}: {error:#}", path.display()));
                    if image_tx.send(Event::Image(path, result)).is_err() {
                        break;
                    }
                }
                worker_ctx.request_repaint();
            }
        });
        let (stats_requests, stats_receiver) = mpsc::sync_channel::<(PathBuf, Option<String>)>(1);
        let stats_tx = tx.clone();
        let stats_ctx = ctx.clone();
        let stats_cancel = Arc::new(AtomicBool::new(false));
        let stop = stats_cancel.clone();
        let stats_worker = std::thread::spawn(move || {
            while let Ok((directory, user)) = stats_receiver.recv() {
                let result = cache::load(&directory, user.as_deref(), &stop)
                    .map(|dataset| ProjectStats::of(&dataset))
                    .map_err(|error| format!("{error:#}"));
                if stats_tx.send(Event::Stats(directory, result)).is_err() {
                    break;
                }
                stats_ctx.request_repaint();
            }
        });
        let mut app = Self {
            config_path,
            config,
            cache_root,
            user,
            dataset: Dataset::default(),
            root: vec![],
            selected: None,
            scroll_to_selected: true,
            filter: Filter::All,
            textures: VecDeque::new(),
            decoding: None,
            shown: None,
            failed_image: None,
            image_requests: Some(requests),
            align_stars: true,
            reference: None,
            alignments: Default::default(),
            comparing: false,
            inspecting: false,
            aligning: None,
            image_worker: Some(image_worker),
            stats_requests: Some(stats_requests),
            stats_worker: Some(stats_worker),
            stats_cancel,
            update_cancel: Arc::new(AtomicBool::new(false)),
            update_progress: None,
            update_offer: None,
            upgrade_after_close: None,
            stats: Default::default(),
            stats_loading: None,
            events,
            tx,
            worker: None,
            cancel: Arc::new(AtomicBool::new(false)),
            busy: false,
            activity: "Open a preview directory or FITS directory to begin.".into(),
            diagnostics: vec![],
            show_diagnostics: false,
            unseen_diagnostics: 0,
            cloned: BTreeMap::new(),
            clone_dialog: None,
            remote_tree: None,
            remote_memory: RemoteTreeMemory::default(),
            delete_plan: None,
            opening: false,
            one_to_one: false,
            focus: None,
            table_focused: false,
            allow_close: false,
            close_prompt: false,
            folder_dialog: false,
            progress_dialog: None,
            create_image_cache,
            night: None,
            pinned: Default::default(),
            dirty_since: None,
            last_input: std::time::Instant::now(),
            autosaving: false,
            autosave_paused: false,
        };
        // Start-up problems (for example a missing rBlink.json) are reported like
        // any other diagnostic: status line plus highlighted Diagnostics button.
        for message in diagnostics {
            app.error(message);
        }
        if let Some(path) = &app.create_image_cache {
            if let Err(error) = process::explicit_executable(path) {
                app.error(format!("--create-image-cache: {error:#}"));
            }
        }
        if let Some(path) = initial {
            app.start(Action::Open(path), ctx);
        }
        // Tests never touch the network.
        if !cfg!(test) {
            app.check_for_update(ctx);
        }
        app
    }

    /// Looks for a newer release on GitHub in the background and downloads it
    /// into the Downloads folder. Network problems are silent; a damaged
    /// download is reported.
    fn check_for_update(&mut self, ctx: &egui::Context) {
        let Some(downloads) = directories::UserDirs::new()
            .and_then(|dirs| dirs.download_dir().map(Path::to_path_buf))
        else {
            return;
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let cancel = self.update_cancel.clone();
        // Detached: it only touches its own files, and a download stops at the
        // next chunk once `update_cancel` is set.
        std::thread::spawn(move || {
            let report = |progress: update::Progress| {
                let _ = match progress {
                    update::Progress::Downloading { .. } => {
                        tx.try_send(Event::Update(Ok(progress))).map_err(|_| ())
                    }
                    update::Progress::Ready { .. } => {
                        tx.send(Event::Update(Ok(progress))).map_err(|_| ())
                    }
                };
                ctx.request_repaint();
            };
            if let Err(error) = update::check(&downloads, &cancel, &report) {
                if error.downcast_ref::<update::Damaged>().is_some() {
                    let _ = tx.send(Event::Update(Err(format!("{error:#}"))));
                    ctx.request_repaint();
                }
            }
        });
    }

    fn error(&mut self, message: impl Into<String>) {
        let message = message.into();
        // Never open the Diagnostics window by itself: that would take input away
        // from the table. Show the message in the status line and flag the button.
        self.activity = message
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        self.diagnostics.push(message);
        if self.diagnostics.len() > 200 {
            self.diagnostics.remove(0);
        }
        if !self.show_diagnostics {
            self.unseen_diagnostics = (self.unseen_diagnostics + 1).min(self.diagnostics.len());
        }
    }

    fn start(&mut self, action: Action, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.autosaving = false;
        self.opening = matches!(action, Action::Open(_));
        let title = match &action {
            Action::Open(_) => Some("Opening folder".to_string()),
            Action::Sync => Some("Syncing all datasources".to_string()),
            Action::SyncProject(project, _) => {
                Some(format!("Syncing {} / {}", project.source, project.name))
            }
            _ => None,
        };
        self.progress_dialog = title.map(|title| ProgressDialog {
            title,
            phase: "Saving decisions".into(),
            ..Default::default()
        });
        self.clone_dialog = match &action {
            Action::RemoteOpen(targets) => Some(self.clone_rows(targets)),
            _ => None,
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        self.activity = "Saving decisions and preparing operation...".into();
        let mut statuses = self.dataset.statuses.clone();
        let config = self.config.clone();
        let config_path = self.config_path.clone();
        let user = self.user.clone();
        let root = self.root.clone();
        let cache_root = self.cache_root.clone();
        let create_image_cache = self.create_image_cache.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let cancel = self.cancel.clone();
        let known = self.cloned.clone();
        self.worker = Some(std::thread::spawn(move || {
            // Own status files another program changed, merged while saving.
            let mut merged = vec![];
            let result = (|| -> Result<Outcome> {
                merged = status::save(&mut statuses, user.as_deref())?;
                let activity = |message| {
                    let _ = tx.try_send(Event::Activity(message));
                    ctx.request_repaint();
                };
                let sync_progress = |progress: remote::SyncProgress| {
                    let _ = tx.try_send(Event::Progress(ProgressDialog::sync(&progress)));
                    ctx.request_repaint();
                };
                match action {
                    Action::Save => Ok(Outcome::Saved),
                    Action::Close => Ok(Outcome::Close),
                    Action::PrepareDelete(files) => {
                        let mut plan = DeletePlan::default();
                        for mut file in files {
                            match regular_file_size(&file.original) {
                                Ok(size) => {
                                    file.size = size;
                                    plan.files.push(file);
                                }
                                Err(error) => plan
                                    .problems
                                    .push(format!("{}: {error:#}", file.original.display())),
                            }
                        }
                        Ok(Outcome::DeletePlan(plan))
                    }
                    Action::Delete(files) => {
                        let (mut deleted, mut failures) = (vec![], vec![]);
                        for file in files {
                            anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
                            activity(format!("Deleting {}", file.original.display()));
                            // Checked again: still a regular file at that path, never a link.
                            let result = regular_file_size(&file.original).and_then(|_| {
                                std::fs::remove_file(&file.original).with_context(|| {
                                    format!("deleting {}", file.original.display())
                                })
                            });
                            match result {
                                Ok(()) => deleted.push(file.preview),
                                Err(error) => failures.push(format!("{error:#}")),
                            }
                        }
                        Ok(Outcome::Deleted { deleted, failures })
                    }
                    Action::Open(path) => {
                        let report = |phase: &str, file: &Path, done, total| {
                            let _ = tx.try_send(Event::Progress(ProgressDialog::counted(
                                phase, file, done, total,
                            )));
                            ctx.request_repaint();
                        };
                        report("Scanning folder", &path, 0, None);
                        let (_, fits, diagnostics) = cache::discover(&path, &cancel)?;
                        let mut notices = diagnostics;
                        let load_root = if fits.is_empty() {
                            vec![path.clone()]
                        } else {
                            let cache_root = cache_root.context("no OS cache directory")?;
                            let program = match &create_image_cache {
                                Some(path) => process::explicit_executable(path),
                                None => process::executable("createImageCache"),
                            }
                            .context("opening a FITS folder needs createImageCache")?;
                            // createImageCache names the cache directory of these previews:
                            // <cache root>/<alias>/<object>/<FITS stem>.jpg.
                            report("Detecting telescope and object", &path, 0, None);
                            let project = process::detect_alias_object(&program, &path, &cancel)?
                                .below(&cache_root);
                            let check = |progress: &dyn Fn(usize, usize, &Path)| {
                                cache::incomplete_previews(&project, &fits, &cancel, progress)
                            };
                            let incomplete = check(&|done, total, file| {
                                report("Checking previews", file, done, Some(total))
                            })?;
                            // Run createImageCache only when a FITS file has no preview or
                            // its preview lacks metadata fields.
                            if !incomplete.is_empty() {
                                std::fs::create_dir_all(&cache_root)?;
                                activity("Generating previews with createImageCache...".into());
                                report("Generating previews", Path::new(""), 0, Some(fits.len()));
                                // createImageCache prints "Working on <file>" once per FITS file.
                                let started = std::cell::Cell::new(0);
                                let generator = |message: String| {
                                    if let Some(file) = message.strip_prefix("Working on ") {
                                        started.set(started.get() + 1);
                                        report(
                                            "Generating previews",
                                            Path::new(file),
                                            started.get() - 1,
                                            Some(fits.len()),
                                        );
                                    }
                                    activity(message);
                                };
                                let result = process::stream(
                                    &program,
                                    &[
                                        "--basedir".into(),
                                        path.as_os_str().into(),
                                        "--targetdir".into(),
                                        cache_root.as_os_str().into(),
                                    ],
                                    &cancel,
                                    &generator,
                                    // createImageCache explains its problems to the user.
                                    process::Errors::Shown,
                                );
                                if let Err(error) = result {
                                    anyhow::ensure!(
                                        !cancel.load(Ordering::Relaxed),
                                        "operation cancelled"
                                    );
                                    notices.push(format!(
                                        "Preview generation was incomplete: {error:#}"
                                    ));
                                }
                                let incomplete = check(&|_, _, _| {})?;
                                if !incomplete.is_empty() {
                                    notices.push(format!(
                                        "{} of {} FITS files in {} still have no complete preview \
                                         in {}",
                                        incomplete.len(),
                                        fits.len(),
                                        path.display(),
                                        project.display()
                                    ));
                                }
                            }
                            if project.is_dir() {
                                vec![project]
                            } else {
                                notices.push(format!(
                                    "No previews were found for the FITS files in {} ({} does \
                                     not exist)",
                                    path.display(),
                                    project.display()
                                ));
                                vec![]
                            }
                        };
                        let mut dataset = cache::load_with_progress(
                            &load_root,
                            user.as_deref(),
                            &cancel,
                            &|done, total, file| {
                                report("Loading previews", file, done, Some(total))
                            },
                        )?;
                        dataset.diagnostics.extend(notices);
                        // Only a FITS open knows the originals of its previews.
                        if !fits.is_empty() {
                            let links = cache::link_originals(&mut dataset.frames, &fits);
                            dataset.diagnostics.extend(links);
                        }
                        if config.is_some() {
                            match config::save_last_dir(&config_path, &path) {
                                Ok(()) => {
                                    let _ = tx.send(Event::LastDirectory(path));
                                }
                                Err(error) => {
                                    dataset
                                        .diagnostics
                                        .push(format!("saving last directory: {error:#}"));
                                }
                            }
                        }
                        Ok(Outcome::Loaded(load_root, dataset))
                    }
                    Action::RemoteOpen(targets) => {
                        let config = config.context("Remote Open requires a valid rBlink.json")?;
                        let cache_root = cache_root.context("no OS cache directory")?;
                        let user = user.context("no OS username")?;
                        activity("Cloning remote previews...".into());
                        let report = |index, event| {
                            let _ = tx.try_send(Event::Clone(index, event));
                            ctx.request_repaint();
                        };
                        let results = remote::clone_datasources(&targets, &cancel, &report);
                        anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
                        let mut cloned = vec![];
                        let mut remote: BTreeMap<String, std::result::Result<Vec<String>, String>> =
                            known
                                .into_iter()
                                .map(|(name, projects)| (name, Ok(projects)))
                                .collect();
                        for (target, result) in targets.iter().zip(results) {
                            let result = result.map_err(|error| format!("{error:#}"));
                            if let Ok(projects) = &result {
                                cloned.push((target.name.clone(), projects.clone()));
                            }
                            remote.insert(target.name.clone(), result);
                        }
                        activity("Counting unprocessed previews...".into());
                        let tree = config
                            .datasources
                            .iter()
                            .filter(|(_, source)| source.enabled)
                            .filter_map(|(name, _)| {
                                let projects = remote.remove(name)?.map(|projects| {
                                    projects
                                        .into_iter()
                                        .map(|project| {
                                            let directory = cache_root.join(name).join(&project);
                                            TreeProject {
                                                unprocessed: cache::unprocessed_previews(
                                                    &directory, &user, &cancel,
                                                )
                                                .map_err(|error| format!("{error:#}")),
                                                name: project,
                                            }
                                        })
                                        .collect()
                                });
                                Some(TreeSource {
                                    name: name.clone(),
                                    projects,
                                })
                            })
                            .collect();
                        anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
                        Ok(Outcome::Remote { cloned, tree })
                    }
                    Action::Sync => {
                        let config = config.context("Sync requires a valid rBlink.json")?;
                        let destination = cache_root.context("no OS cache directory")?;
                        let user = user.context("no OS username")?;
                        remote::sync(
                            &config,
                            &destination,
                            None,
                            &user,
                            &cancel,
                            &activity,
                            &sync_progress,
                        )?;
                        if root.is_empty() {
                            // Nothing was open: keep the empty state instead of picking
                            // some target from the whole cache.
                            return Ok(Outcome::Synced);
                        }
                        let dataset =
                            cache::load_with_progress(&root, Some(&user), &cancel, &|_, _, _| {})?;
                        Ok(Outcome::Loaded(root, dataset))
                    }
                    Action::SyncProject(project, local) => {
                        let config = config.context("Sync requires a valid rBlink.json")?;
                        let destination = cache_root.context("no OS cache directory")?;
                        // Checked again here so no caller can sync a directory outside the cache.
                        let checked = project_in_cache(Some(&destination), &local)?;
                        anyhow::ensure!(
                            (checked.source.as_str(), checked.name.as_str())
                                == (project.source.as_str(), project.name.as_str()),
                            "project {}/{} does not match {}",
                            project.source,
                            project.name,
                            local.display()
                        );
                        let user = user.context("no OS username")?;
                        remote::sync(
                            &config,
                            &destination,
                            Some((&project.source, &project.name, &local)),
                            &user,
                            &cancel,
                            &activity,
                            &sync_progress,
                        )?;
                        Ok(Outcome::Loaded(
                            vec![local.clone()],
                            cache::load(&local, Some(&user), &cancel)?,
                        ))
                    }
                }
            })()
            .map_err(|error| format!("{error:#}"));
            let _ = tx.send(Event::Finished {
                statuses,
                merged,
                result,
            });
            ctx.request_repaint();
        }));
    }

    fn events(&mut self, ctx: &egui::Context) {
        for _ in 0..64 {
            let Ok(event) = self.events.try_recv() else {
                break;
            };
            match event {
                Event::Activity(message) => self.activity = message,
                Event::Stats(directory, result) => {
                    self.stats_loading = None;
                    // Results arriving after the tree closed are not needed any more.
                    if self.remote_tree.is_some() {
                        self.stats.insert(directory, result);
                    }
                }
                Event::Clone(index, event) => {
                    let row = self
                        .clone_dialog
                        .iter_mut()
                        .flatten()
                        .find(|row| row.target == Some(index));
                    if let Some(row) = row {
                        row.state = match event {
                            remote::CloneEvent::Copying => CloneState::Copying(None),
                            remote::CloneEvent::Stats(stats) => {
                                CloneState::Copying(stats.fraction())
                            }
                        };
                    }
                }
                Event::Progress(progress) => {
                    if let Some(dialog) = self.progress_dialog.as_mut().filter(|_| self.busy) {
                        // The title is fixed when the operation starts.
                        *dialog = ProgressDialog {
                            title: std::mem::take(&mut dialog.title),
                            ..progress
                        };
                    }
                }
                Event::LastDirectory(path) => {
                    if let Some(config) = &mut self.config {
                        config.last_dir = path;
                    }
                }
                Event::Update(result) => match result {
                    Ok(update::Progress::Downloading {
                        version,
                        done,
                        total,
                    }) => {
                        self.update_progress =
                            Some(match done.saturating_mul(100).checked_div(total) {
                                Some(percent) => {
                                    format!(
                                        "Downloading rBlink {version}... {} %",
                                        percent.min(100)
                                    )
                                }
                                None => format!("Downloading rBlink {version}..."),
                            });
                    }
                    Ok(update::Progress::Ready {
                        version,
                        notes,
                        path,
                    }) => {
                        self.update_progress = None;
                        let installed = std::env::current_exe()
                            .is_ok_and(|executable| update::installed(&executable));
                        if installed {
                            self.update_offer = Some(UpdateOffer {
                                version,
                                notes,
                                path,
                            });
                        } else {
                            // A development build or a copy outside the installer's
                            // place: only say where the new release is.
                            self.error(format!(
                                "rBlink {version} is available; it was downloaded to {}.",
                                path.display()
                            ));
                        }
                    }
                    Err(message) => {
                        self.update_progress = None;
                        self.error(message);
                    }
                },
                Event::Folder(path) => {
                    self.folder_dialog = false;
                    if let Some(path) = path {
                        self.start(Action::Open(path), ctx);
                    }
                }
                Event::Aligned {
                    frame,
                    reference,
                    transform,
                } => {
                    if self.aligning.as_ref() == Some(&frame) {
                        self.aligning = None;
                    }
                    if self.reference.as_ref() == Some(&reference) {
                        self.alignments.insert(frame, transform);
                    }
                }
                Event::Image(path, result) => {
                    self.decoding = None;
                    if !self.dataset.frames.iter().any(|frame| frame.path == path) {
                        continue;
                    }
                    match result {
                        Ok(image) => {
                            let bytes = image.len();
                            let size = Vec2::new(image.width() as f32, image.height() as f32);
                            let limit = ctx.input(|i| i.max_texture_side).max(1);
                            let mut tiles = vec![];
                            for y in (0..image.height()).step_by(limit) {
                                for x in (0..image.width()).step_by(limit) {
                                    let width = (image.width() - x).min(limit as u32);
                                    let height = (image.height() - y).min(limit as u32);
                                    let crop =
                                        image::imageops::crop_imm(&image, x, y, width, height)
                                            .to_image();
                                    let color = egui::ColorImage::from_rgba_unmultiplied(
                                        [width as usize, height as usize],
                                        crop.as_raw(),
                                    );
                                    let bounds = Rect::from_min_max(
                                        Pos2::new(x as f32 / size.x, y as f32 / size.y),
                                        Pos2::new(
                                            (x + width) as f32 / size.x,
                                            (y + height) as f32 / size.y,
                                        ),
                                    );
                                    tiles.push((
                                        bounds,
                                        ctx.load_texture(
                                            "preview",
                                            color,
                                            egui::TextureOptions::LINEAR,
                                        ),
                                    ));
                                }
                            }
                            while !self.textures.is_empty()
                                && (self.textures.len() >= 3
                                    || self.textures.iter().map(|t| t.bytes).sum::<usize>() + bytes
                                        > 128 * 1024 * 1024)
                            {
                                self.textures.pop_front();
                            }
                            self.textures.push_back(Texture {
                                path,
                                tiles,
                                size,
                                bytes,
                            });
                        }
                        Err(error) => {
                            self.failed_image = Some(path);
                            self.error(error);
                        }
                    }
                }
                Event::Finished {
                    statuses,
                    merged,
                    result,
                } => {
                    self.busy = false;
                    self.progress_dialog = None;
                    self.clone_dialog = None;
                    self.table_focused = true;
                    if let Some(worker) = self.worker.take() {
                        if worker.is_finished() && worker.join().is_err() {
                            self.error("Background operation panicked");
                        }
                    }
                    self.dataset.statuses = statuses;
                    // Only the close that Upgrade now started runs the upgrade.
                    let upgrade = self.upgrade_after_close.take();
                    if !merged.is_empty() {
                        // Decisions another program wrote are shown, too.
                        status::refresh(&mut self.dataset.frames, &self.dataset.statuses);
                        for message in merged {
                            self.error(message);
                        }
                    }
                    match result {
                        Ok(Outcome::Saved) => {
                            self.autosave_paused = false;
                            self.activity = if self.autosaving {
                                "Decisions saved automatically.".into()
                            } else {
                                "Decisions saved.".into()
                            };
                        }
                        Ok(Outcome::Synced) => {
                            self.activity = "Sync complete. Open a folder to review.".into();
                        }
                        Ok(Outcome::Close) => match upgrade.map(|p| update::start_upgrade(&p)) {
                            Some(Err(error)) => {
                                // Decisions are saved; rBlink stays open to say why.
                                self.error(format!("Cannot start the upgrade: {error:#}"));
                            }
                            _ => {
                                self.allow_close = true;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        },
                        Ok(Outcome::DeletePlan(plan)) => {
                            if plan.files.is_empty() {
                                for problem in &plan.problems {
                                    self.error(problem.clone());
                                }
                                self.activity = "Nothing to delete; see diagnostics.".into();
                            } else {
                                self.delete_plan = Some(plan);
                            }
                        }
                        Ok(Outcome::Deleted { deleted, failures }) => {
                            for frame in &mut self.dataset.frames {
                                if deleted.contains(&frame.path) {
                                    frame.original = None;
                                }
                            }
                            for failure in &failures {
                                self.error(failure.clone());
                            }
                            self.activity = format!(
                                "Deleted {} FITS original(s){}.",
                                deleted.len(),
                                if failures.is_empty() {
                                    String::new()
                                } else {
                                    format!("; {} failed, see diagnostics", failures.len())
                                }
                            );
                        }
                        Ok(Outcome::Remote { cloned, tree }) => {
                            for (name, projects) in cloned {
                                self.cloned.insert(name, projects);
                            }
                            for source in &tree {
                                if let Err(error) = &source.projects {
                                    self.error(format!("Remote Open, {}: {error}", source.name));
                                }
                            }
                            self.remote_tree = Some(RemoteTree::open(tree, &self.remote_memory));
                            self.activity = "Choose a project to open.".into();
                        }
                        Ok(Outcome::Loaded(root, dataset)) => {
                            for message in &dataset.diagnostics {
                                self.error(message.clone());
                            }
                            // A different target replaces everything: grid, statuses,
                            // selection, zoom focus and cached textures.
                            let same_target = self.root == root;
                            let old = self.selected.take().filter(|_| same_target);
                            if !same_target {
                                self.focus = None;
                            }
                            let mut dataset = dataset;
                            if same_target && !self.opening {
                                // Syncs keep the originals linked by the FITS open;
                                // an Open... only has the links it found itself.
                                let known: std::collections::HashMap<&PathBuf, &PathBuf> = self
                                    .dataset
                                    .frames
                                    .iter()
                                    .filter_map(|f| Some((&f.path, f.original.as_ref()?)))
                                    .collect();
                                for frame in &mut dataset.frames {
                                    if frame.original.is_none() {
                                        frame.original =
                                            known.get(&frame.path).map(|p| (*p).clone());
                                    }
                                }
                            }
                            self.dataset = dataset;
                            self.root = root;
                            self.pinned.clear();
                            // A different target gets its default reference; loading the
                            // same target again keeps the chosen one while it still exists.
                            let keep = same_target
                                && self.reference.as_ref().is_some_and(|reference| {
                                    self.dataset.frames.iter().any(|f| &f.path == reference)
                                });
                            if !keep {
                                self.set_reference(default_reference(&self.dataset.frames));
                            }
                            // Previews may have changed on disk: align again.
                            self.alignments.clear();
                            self.selected = old
                                .filter(|path| self.dataset.frames.iter().any(|f| &f.path == path))
                                .or_else(|| self.dataset.frames.first().map(|f| f.path.clone()));
                            self.textures.clear();
                            self.shown = None;
                            self.failed_image = None;
                            let target = self
                                .dataset
                                .target
                                .as_ref()
                                .map(|target| format!(" of {}", target.label()))
                                .unwrap_or_default();
                            self.activity = match self.root.as_slice() {
                                [directory] => format!(
                                    "{} previews{target} loaded from {}",
                                    self.dataset.frames.len(),
                                    directory.display()
                                ),
                                directories => format!(
                                    "{} previews{target} loaded from {} directories",
                                    self.dataset.frames.len(),
                                    directories.len()
                                ),
                            };
                            if same_target {
                                self.reconcile_selection();
                            } else {
                                // A newly opened target starts with the useful filter.
                                self.set_filter(preset_filter(&self.dataset.frames));
                            }
                            self.scroll_to_selected = true;
                        }
                        Err(error) => {
                            self.activity = "Operation stopped; see diagnostics.".into();
                            if self.autosaving {
                                self.autosave_paused = true;
                                self.error(format!(
                                    "Automatic save failed; decisions are still unsaved: {error}"
                                ));
                            } else {
                                self.error(error);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Saves unsaved decisions once they are [`AUTOSAVE_AFTER`] old and the user
    /// has been idle for [`AUTOSAVE_IDLE`], unless an operation or dialog is
    /// active or the last autosave failed. A crash then loses at most about a
    /// minute of decisions.
    fn autosave(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        if ctx.input(|i| {
            i.events.iter().any(|event| {
                matches!(event, egui::Event::Key { pressed: true, .. })
                    || matches!(event, egui::Event::PointerButton { pressed: true, .. })
            })
        }) {
            self.last_input = now;
        }
        let dirty = self.dataset.statuses.values().any(|status| status.dirty);
        match (dirty, self.dirty_since) {
            (false, _) => self.dirty_since = None,
            (true, None) => self.dirty_since = Some(now),
            (true, Some(_)) => {}
        }
        let Some(since) = self.dirty_since else {
            return;
        };
        let blocked = self.busy
            || self.autosave_paused
            || self.close_prompt
            || self.folder_dialog
            || self.remote_tree.is_some()
            || self.delete_plan.is_some()
            || self.update_shown();
        let due = now.duration_since(since) >= AUTOSAVE_AFTER
            && now.duration_since(self.last_input) >= AUTOSAVE_IDLE;
        if !blocked && due {
            self.start(Action::Save, ctx);
            self.autosaving = true;
            self.activity = "Saving decisions automatically...".into();
        } else if !blocked {
            // Wake up when the save becomes due, even without input.
            let wait = (since + AUTOSAVE_AFTER)
                .max(self.last_input + AUTOSAVE_IDLE)
                .saturating_duration_since(now);
            ctx.request_repaint_after(wait.max(std::time::Duration::from_millis(100)));
        }
    }

    /// The FITS originals of the frames the current user discarded.
    fn delete_candidates(&self) -> Vec<DeleteFile> {
        self.dataset
            .frames
            .iter()
            .filter(|frame| frame.own == Decision::Discarded)
            .filter_map(|frame| {
                Some(DeleteFile {
                    preview: frame.path.clone(),
                    original: frame.original.clone()?,
                    size: 0,
                    kept_by_others: frame.others == Decision::Kept,
                })
            })
            .collect()
    }

    /// Confirmation of a delete: folder, count, size, the exact files, and a
    /// warning for frames other reviewers kept.
    fn delete_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(plan) = self.delete_plan.clone() else {
            return;
        };
        let mut confirmed = false;
        let mut cancelled = false;
        theme::modal("delete-dialog").show(ctx, |ui| {
            theme::dialog_widgets(ui);
            ui.set_width(620.0);
            ui.label(
                egui::RichText::new("Delete FITS originals permanently?")
                    .strong()
                    .size(16.0)
                    .color(Color32::WHITE),
            );
            ui.add_space(4.0);
            let bytes: u64 = plan.files.iter().map(|file| file.size).sum();
            let folders: std::collections::BTreeSet<_> = plan
                .files
                .iter()
                .filter_map(|file| file.original.parent())
                .collect();
            ui.label(format!(
                "{} file(s), {:.1} MiB, in {}",
                plan.files.len(),
                bytes as f64 / 1_048_576.0,
                folders
                    .iter()
                    .map(|folder| folder.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            ui.label(
                egui::RichText::new(
                    "These files are deleted from disk and cannot be restored. Previews and \
                         decisions are kept.",
                )
                .color(theme::WARNING),
            );
            let kept = plan.files.iter().filter(|file| file.kept_by_others).count();
            if kept > 0 {
                ui.label(
                    egui::RichText::new(format!("{kept} of them were kept by another reviewer."))
                        .color(theme::WARNING),
                );
            }
            for problem in &plan.problems {
                ui.label(
                    egui::RichText::new(format!("Skipped: {problem}"))
                        .small()
                        .color(theme::MUTED),
                );
            }
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("delete-files")
                .max_height(180.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for file in &plan.files {
                        let text = egui::RichText::new(file.original.display().to_string()).small();
                        let text = if file.kept_by_others {
                            text.color(theme::WARNING)
                        } else {
                            text
                        };
                        ui.label(text);
                    }
                });
            ui.separator();
            // The FITS files that stay, grouped like the statistics page.
            ui.label(
                egui::RichText::new("REMAINING AFTER DELETION")
                    .size(STATISTICS_FONT_SIZE)
                    .strong()
                    .color(theme::ACCENT),
            );
            let remaining = remaining_after_delete(&self.dataset.frames, &plan);
            egui::ScrollArea::vertical()
                .id_salt("delete-remaining")
                .max_height(220.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    statistics_grid(ui, "delete-remaining-grid", &remaining, None);
                });
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
                if ui
                    .button(
                        egui::RichText::new(format!("Delete {} files", plan.files.len()))
                            .color(theme::WARNING),
                    )
                    .clicked()
                {
                    confirmed = true;
                }
            });
        });
        if cancelled {
            self.delete_plan = None;
        } else if confirmed {
            self.delete_plan = None;
            // Only frames that are still discarded and still linked.
            let current = self.delete_candidates();
            let files = plan
                .files
                .into_iter()
                .filter(|file| {
                    current
                        .iter()
                        .any(|c| c.preview == file.preview && c.original == file.original)
                })
                .collect();
            self.start(Action::Delete(files), ctx);
        }
    }

    /// Remote Open: clone every enabled datasource not yet cloned this session,
    /// then show the project tree.
    fn remote_open(&mut self, ctx: &egui::Context) {
        let (Some(config), Some(cache_root)) = (&self.config, &self.cache_root) else {
            self.error("Remote Open requires a valid rBlink.json and an OS cache directory");
            return;
        };
        let targets = config
            .datasources
            .iter()
            .filter(|(name, source)| source.enabled && !self.cloned.contains_key(*name))
            .map(|(name, source)| remote::CloneTarget {
                name: name.clone(),
                remote: source.cache.clone(),
                local: cache_root.join(name),
            })
            .collect();
        self.start(Action::RemoteOpen(targets), ctx);
    }

    /// One clone-dialog row per enabled datasource, in configuration order.
    fn clone_rows(&self, targets: &[remote::CloneTarget]) -> Vec<CloneRow> {
        let Some(config) = &self.config else {
            return vec![];
        };
        config
            .datasources
            .iter()
            .filter(|(_, source)| source.enabled)
            .map(|(name, _)| {
                let target = targets.iter().position(|target| &target.name == name);
                CloneRow {
                    name: name.clone(),
                    target,
                    state: if target.is_some() {
                        CloneState::Listing
                    } else {
                        CloneState::Skipped
                    },
                }
            })
            .collect()
    }

    /// Modal dialog while Remote Open clones: one row per datasource with its
    /// name and a progress bar.
    fn clone_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(rows) = self.clone_dialog.clone() else {
            return;
        };
        theme::modal("clone-dialog").show(ctx, |ui| {
            theme::dialog_widgets(ui);
            ui.set_width(460.0);
            ui.label(
                egui::RichText::new("Cloning remote previews")
                    .strong()
                    .size(16.0)
                    .color(Color32::WHITE),
            );
            ui.add_space(6.0);
            egui::Grid::new("clone-rows")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    for row in &rows {
                        ui.label(&row.name);
                        let bar = match row.state {
                            CloneState::Listing => egui::ProgressBar::new(0.0)
                                .animate(true)
                                .text("Listing projects"),
                            CloneState::Copying(Some(fraction)) => {
                                egui::ProgressBar::new(fraction).show_percentage()
                            }
                            CloneState::Copying(None) => egui::ProgressBar::new(0.0)
                                .animate(true)
                                .text("Copying previews"),
                            CloneState::Skipped => {
                                egui::ProgressBar::new(1.0).text("Already cloned in this session")
                            }
                        };
                        ui.add(bar.desired_width(320.0));
                        ui.end_row();
                    }
                });
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cancel").clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            });
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }

    /// Whether the upgrade offer is on screen: it waits until no operation
    /// runs and no other dialog is open.
    fn update_shown(&self) -> bool {
        self.update_offer.is_some()
            && !self.busy
            && self.progress_dialog.is_none()
            && self.clone_dialog.is_none()
            && self.remote_tree.is_none()
            && self.delete_plan.is_none()
            && !self.close_prompt
            && !self.folder_dialog
    }

    /// The upgrade offer: version, release notes, where the package is, and
    /// Upgrade now (macOS and Windows) or Later.
    fn update_dialog_ui(&mut self, ctx: &egui::Context) {
        if !self.update_shown() {
            return;
        }
        let Some(offer) = self.update_offer.clone() else {
            return;
        };
        let mut upgrade = false;
        let mut later = false;
        theme::modal("update-offer").show(ctx, |ui| {
                theme::dialog_widgets(ui);
                ui.set_width(520.0);
                ui.label(dialog_title(&format!("rBlink {} is available", offer.version)));
                ui.label(format!(
                    "You have rBlink {}. The new version was downloaded to {}.",
                    env!("CARGO_PKG_VERSION"),
                    offer.path.display()
                ));
                if !offer.notes.trim().is_empty() {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(&offer.notes).small());
                        });
                }
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(if cfg!(target_os = "macos") {
                        "Upgrade now saves your decisions, opens the disk image and quits                          rBlink. Drag rBlink into Applications to replace the old version."
                    } else if cfg!(windows) {
                        "Upgrade now saves your decisions, starts the installer and closes                          rBlink. Click through the installer to replace the old version."
                    } else {
                        "Unpack the archive and replace the old rBlink folder with it."
                    })
                    .small()
                    .color(theme::MUTED),
                );
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Later").clicked() {
                        later = true;
                    }
                    if update::CAN_UPGRADE && ui.button("Upgrade now").clicked() {
                        upgrade = true;
                    }
                });
            });
        if upgrade {
            self.update_offer = None;
            self.upgrade_after_close = Some(offer.path);
            self.start(Action::Close, ctx);
        } else if later {
            // Asked again at the next start.
            self.update_offer = None;
        }
    }

    /// Modal project tree after cloning. Double-clicking a row, or selecting it
    /// and pressing OK, syncs and opens that project.
    fn remote_tree_ui(&mut self, ctx: &egui::Context) {
        let Some(mut tree) = self.remote_tree.take() else {
            return;
        };
        let mut chosen = None;
        let mut close = false;
        // Keyboard: Up/Down move the selection (every queued press counts),
        // Enter opens the selected project, Escape cancels.
        let (steps, enter, escape) = ctx.input_mut(|input| {
            let mut steps = 0;
            let (mut enter, mut escape) = (false, false);
            input.events.retain(|event| match event {
                egui::Event::Key {
                    key: key @ (Key::ArrowUp | Key::ArrowDown | Key::Enter | Key::Escape),
                    pressed: true,
                    modifiers,
                    ..
                } if !(modifiers.ctrl || modifiers.alt || modifiers.command) => {
                    match key {
                        Key::ArrowUp => steps -= 1,
                        Key::ArrowDown => steps += 1,
                        Key::Enter => enter = true,
                        _ => escape = true,
                    }
                    false
                }
                _ => true,
            });
            (steps, enter, escape)
        });
        if steps != 0 {
            tree.step(steps);
            // Keep egui's arrow-key focus navigation from moving to the buttons.
            ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        }
        if enter {
            chosen = tree.selected.clone();
        }
        close |= escape;
        let mut rows = vec![];
        let mut toggled: Option<String> = None;
        let scroll = std::mem::take(&mut tree.scroll);
        let restore_offset = std::mem::take(&mut tree.restore_offset);
        let mut offset = self.remote_memory.offset;
        let cache_root = self.cache_root.clone();
        let directory = |project: &remote::Project| {
            cache_root
                .as_ref()
                .map(|root| root.join(&project.source).join(&project.name))
        };
        let selected_dir = tree.selected.as_ref().and_then(directory);
        self.request_stats(selected_dir.as_deref());
        let stats = &self.stats;
        let memory = &self.remote_memory;
        theme::modal("remote-tree").show(ctx, |ui| {
            theme::dialog_widgets(ui);
            ui.set_width(460.0);
            // (The dark list fills come from `dialog_widgets`: headers and
            // hovered rows stay dark so bold rows stand out.)
            ui.label(dialog_title("Remote projects"));
            ui.label(
                egui::RichText::new("Bold: previews without your decision")
                    .small()
                    .color(theme::MUTED),
            );
            ui.add_space(6.0);
            // The tree keeps one height; the statistics get their own area.
            let mut area = egui::ScrollArea::vertical()
                .id_salt("remote-tree-scroll")
                .min_scrolled_height(REMOTE_TREE_HEIGHT)
                .max_height(REMOTE_TREE_HEIGHT)
                .auto_shrink([false, false]);
            if restore_offset {
                area = area.vertical_scroll_offset(memory.offset);
            }
            let output = area.show(ui, |ui| {
                for source in &tree.sources {
                    let open = RemoteTree::is_open(source, memory);
                    let header = egui::CollapsingHeader::new(
                        egui::RichText::new(&source.name)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .id_salt(("remote-source", &source.name))
                    .open(Some(open))
                    .show(ui, |ui| match &source.projects {
                        Err(error) => {
                            ui.label(
                                egui::RichText::new(format!("Clone failed: {error}"))
                                    .color(theme::WARNING),
                            );
                        }
                        Ok(projects) if projects.is_empty() => {
                            ui.label(egui::RichText::new("No projects").color(theme::MUTED));
                        }
                        Ok(projects) => {
                            for project in projects {
                                let id = remote::Project {
                                    source: source.name.clone(),
                                    name: project.name.clone(),
                                };
                                // Once its statistics are loaded, the exact number of
                                // undecided frames replaces the estimate.
                                let exact = directory(&id)
                                    .and_then(|dir| stats.get(&dir))
                                    .and_then(|stats| stats.as_ref().ok())
                                    .map(|stats| stats.new);
                                let count = exact.or(project.unprocessed.as_ref().ok().copied());
                                let (count, open) = match count {
                                    Some(count) => (count.to_string(), count > 0),
                                    None => ("?".to_string(), false),
                                };
                                let response = project_row(
                                    ui,
                                    &project.name,
                                    &count,
                                    open,
                                    tree.selected.as_ref() == Some(&id),
                                );
                                let response = match &project.unprocessed {
                                    Err(error) => response.on_hover_text(error),
                                    Ok(_) => response,
                                };
                                if scroll && tree.selected.as_ref() == Some(&id) {
                                    response.scroll_to_me(None);
                                }
                                if response.clicked() {
                                    tree.selected = Some(id.clone());
                                }
                                rows.push(id.clone());
                                if response.double_clicked() {
                                    chosen = Some(id);
                                }
                            }
                        }
                    });
                    // A failed clone stays open so its error remains visible.
                    if header.header_response.clicked() && source.projects.is_ok() {
                        toggled = Some(source.name.clone());
                    }
                }
            });
            offset = output.state.offset.y;
            ui.separator();
            // On a low window the statistics area gives up rows (they
            // scroll), so OK and Cancel stay on screen.
            let spacing = ui.spacing().item_spacing.y;
            let below = 6.0 + ui.spacing().interact_size.y + 2.0 * spacing;
            let limit = ui.ctx().content_rect().height()
                - 2.0
                    * (REMOTE_DIALOG_SCREEN_GAP + f32::from(theme::dark_dialog().inner_margin.top))
                - (ui.cursor().top() - ui.min_rect().top())
                - below;
            project_statistics(
                ui,
                tree.selected.as_ref(),
                selected_dir.as_ref().and_then(|dir| stats.get(dir)),
                limit,
            );
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Cancel").clicked() {
                    close = true;
                }
                if ui
                    .add_enabled(tree.selected.is_some(), egui::Button::new("OK"))
                    .clicked()
                {
                    chosen = tree.selected.clone();
                }
            });
        });
        tree.rows = rows;
        let memory = &mut self.remote_memory;
        if let Some(name) = toggled {
            if !memory.expanded.remove(&name) {
                memory.expanded.insert(name);
            }
        }
        memory.selected = tree.selected.clone();
        memory.offset = offset;
        if let Some(project) = chosen {
            self.stats.clear();
            self.open_remote_project(project, ctx);
        } else if close {
            self.stats.clear();
        } else {
            self.remote_tree = Some(tree);
        }
    }

    /// Asks the statistics thread for the selected project's statistics, unless
    /// they are known or a request is still running (then the next frame asks).
    fn request_stats(&mut self, directory: Option<&Path>) {
        let Some(directory) = directory else { return };
        if self.stats.contains_key(directory) || self.stats_loading.is_some() {
            return;
        }
        if let Some(tx) = &self.stats_requests {
            if tx
                .try_send((directory.to_path_buf(), self.user.clone()))
                .is_ok()
            {
                self.stats_loading = Some(directory.to_path_buf());
            }
        }
    }

    /// Syncs a project picked in Remote Open and opens it as the new target.
    fn open_remote_project(&mut self, project: remote::Project, ctx: &egui::Context) {
        let Some(root) = &self.cache_root else {
            self.error("No OS cache directory available");
            return;
        };
        let local = root.join(&project.source).join(&project.name);
        self.start(Action::SyncProject(project, local), ctx);
    }

    fn visible(&self) -> Vec<usize> {
        self.dataset
            .frames
            .iter()
            .enumerate()
            .filter(|(_, f)| self.filter.matches(f) || self.pinned.contains(&f.path))
            .map(|(i, _)| i)
            .collect()
    }

    /// Applies `filter` to the current decisions: this is the only place, apart
    /// from loading, where the visible list is recalculated.
    fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.pinned.clear();
        self.reconcile_selection();
    }

    fn reconcile_selection(&mut self) {
        let visible = self.visible();
        if self
            .selected
            .as_ref()
            .is_some_and(|p| visible.iter().any(|i| self.dataset.frames[*i].path == *p))
        {
            return;
        }
        let old_index = self
            .selected
            .as_ref()
            .and_then(|p| self.dataset.frames.iter().position(|f| &f.path == p))
            .unwrap_or(0);
        let next = visible
            .iter()
            .copied()
            .find(|i| *i >= old_index)
            .or_else(|| visible.last().copied());
        self.selected = next.map(|i| self.dataset.frames[i].path.clone());
    }

    fn decide(&mut self, toggle: bool, direction: i32) {
        let before = self.visible();
        let Some(index) = self
            .selected
            .as_ref()
            .and_then(|p| self.dataset.frames.iter().position(|f| &f.path == p))
        else {
            return;
        };
        let Some(position) = before.iter().position(|i| *i == index) else {
            return;
        };
        let frame = &mut self.dataset.frames[index];
        if frame.writable {
            let decision = if toggle {
                if frame.own == Decision::Discarded {
                    Decision::Kept
                } else {
                    Decision::Discarded
                }
            } else if frame.own == Decision::Discarded {
                Decision::Discarded
            } else {
                Decision::Kept
            };
            status::set(frame, &mut self.dataset.statuses, decision);
            self.autosave_paused = false;
            self.pinned.insert(frame.path.clone());
        } else {
            // Navigation still works; only the decision is refused. The cause was
            // already reported per file when loading, so only update the status line.
            self.activity = format!(
                "Decision not changed: {} has a missing/ambiguous status identity or an unreadable status file.",
                frame.path.file_name().unwrap_or_default().to_string_lossy()
            );
        }
        if direction != 0 {
            let target = (position as i32 + direction).clamp(0, before.len() as i32 - 1) as usize;
            self.selected = Some(self.dataset.frames[before[target]].path.clone());
        }
        self.reconcile_selection();
        self.scroll_to_selected = true;
    }

    fn keyboard(&mut self, ctx: &egui::Context) {
        let table = egui::Id::new("review-table-focus");
        let (tab, pressed) = ctx.input(|i| {
            (
                i.key_pressed(Key::Tab),
                i.pointer.any_pressed() || i.pointer.any_released(),
            )
        });
        if tab {
            // Tab must be able to leave the table.
            self.table_focused = false;
        } else if pressed {
            // A click elsewhere (toolbar, filters, empty space) returns focus to the table.
            self.table_focused = true;
        }
        // Comparison applies only while review keys do; set again below.
        self.comparing = false;
        self.inspecting = false;
        if self.busy
            || self.remote_tree.is_some()
            || self.delete_plan.is_some()
            || self.clone_dialog.is_some()
            || self.folder_dialog
            || self.close_prompt
            || self.update_shown()
        {
            return;
        }
        // rBlink's own `table_focused` state decides whether review keys apply, not
        // egui's focus memory: clicking a window, its close button or a toolbar
        // button can leave egui focus on another widget without the user leaving
        // the table. (rBlink has no text editors that would need these keys.)
        if !self.table_focused {
            return;
        }
        if ctx.memory(|memory| memory.focused()) != Some(table) {
            ctx.memory_mut(|memory| memory.request_focus(table));
        }
        // Holding C shows the comparison frame; releasing it shows the
        // selected frame again. Shift is ignored, other modifiers are not C.
        let (comparing, inspecting) = ctx.input(|input| {
            let modifiers = input.modifiers;
            let plain =
                !(modifiers.ctrl || modifiers.alt || modifiers.command || modifiers.mac_cmd);
            (
                plain && input.key_down(Key::C),
                plain && input.key_down(Key::A),
            )
        });
        // Holding A shows the aberration inspector of the selected frame; it
        // wins over C.
        self.inspecting = inspecting;
        self.comparing = comparing && !inspecting;
        // Handle every queued key press in order, so fast key repeats are not collapsed.
        let mut keys = vec![];
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                egui::Event::Key {
                    key: key @ (Key::X | Key::ArrowUp | Key::ArrowDown),
                    pressed: true,
                    modifiers,
                    ..
                } if !(modifiers.ctrl
                    || modifiers.alt
                    || modifiers.command
                    || modifiers.mac_cmd) =>
                {
                    keys.push(*key);
                    false
                }
                _ => true,
            });
        });
        if keys.iter().any(|key| *key != Key::X) {
            // egui only honours the table's focus-lock filter one frame after focus
            // is gained; cancel its arrow-key focus navigation explicitly.
            ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        }
        for key in keys {
            match key {
                Key::X => self.decide(true, 0),
                Key::ArrowUp => self.decide(false, -1),
                _ => self.decide(false, 1),
            }
        }
    }

    fn folder(&mut self, ctx: &egui::Context) {
        if self.folder_dialog || self.busy {
            return;
        }
        self.folder_dialog = true;
        let directory = self
            .config
            .as_ref()
            .map(|c| c.last_dir.clone())
            .or_else(|| self.root.first().cloned());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // A missing or invalid start directory silently becomes the home directory.
            let home = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
            let start = config::dialog_start_directory(directory.as_deref(), home.as_deref());
            let mut dialog = rfd::FileDialog::new().set_title("Open preview or FITS directory");
            if let Some(path) = start {
                dialog = dialog.set_directory(path);
            }
            let path = dialog.pick_folder();
            let _ = tx.send(Event::Folder(path));
            ctx.request_repaint();
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("rBlink")
                    .size(21.0)
                    .strong()
                    .color(theme::ACCENT),
            );
            ui.separator();
            ui.label(
                egui::RichText::new("IMAGE REVIEW")
                    .small()
                    .color(theme::MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label =
                    egui::RichText::new(format!("Diagnostics ({})", self.diagnostics.len()));
                let label = if self.unseen_diagnostics > 0 {
                    label.color(theme::WARNING).strong()
                } else {
                    label
                };
                let response = ui.button(label);
                let response = if self.unseen_diagnostics > 0 {
                    response.on_hover_text(format!("{} new message(s)", self.unseen_diagnostics))
                } else {
                    response
                };
                if response.clicked() {
                    self.show_diagnostics = !self.show_diagnostics;
                }
            });
        });
        ui.add_space(3.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !self.busy && !self.folder_dialog,
                    egui::Button::new("Open..."),
                )
                .clicked()
            {
                self.folder(ctx);
            }
            if ui
                .add_enabled(
                    !self.busy && self.config.is_some(),
                    egui::Button::new("Remote Open..."),
                )
                .clicked()
            {
                self.remote_open(ctx);
            }
            ui.separator();
            if ui
                .add_enabled(
                    !self.busy && self.config.is_some(),
                    egui::Button::new("Sync all"),
                )
                .clicked()
            {
                self.start(Action::Sync, ctx);
            }
            // Sync project acts on the project directory of the selected image, and
            // only when that directory belongs to the OS cache.
            let local = self
                .selected
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf);
            let project = local
                .as_deref()
                .map(|local| project_in_cache(self.cache_root.as_deref(), local));
            let button = ui.add_enabled(
                !self.busy && self.config.is_some() && matches!(project, Some(Ok(_))),
                egui::Button::new("Sync project"),
            );
            ui.separator();
            ui.checkbox(
                &mut self.align_stars,
                egui::RichText::new("Align stars").color(Color32::WHITE),
            )
            .on_hover_text("Shift and rotate every frame onto the reference frame's stars");
            let can_set =
                self.align_stars && self.selected.is_some() && self.selected != self.reference;
            let set = ui.add_enabled(can_set, egui::Button::new("Set as reference"));
            let set = match self.reference.as_ref().and_then(|path| path.file_name()) {
                Some(name) => set
                    .on_hover_text(format!("Reference: {}", name.to_string_lossy()))
                    .on_disabled_hover_text(format!("Reference: {}", name.to_string_lossy())),
                None => set,
            };
            if set.clicked() {
                self.set_reference(self.selected.clone());
            }
            let button = match &project {
                Some(Err(error)) => button.on_disabled_hover_text(format!("{error:#}")),
                None => button.on_disabled_hover_text("Select an image of the project to sync."),
                Some(Ok(_)) => button,
            };
            if button.clicked() {
                if let (Some(Ok(project)), Some(local)) = (project, local) {
                    self.start(Action::SyncProject(project, local), ctx);
                }
            }
            ui.separator();
            let candidates = self.delete_candidates();
            let reason = if self.dataset.frames.iter().all(|f| f.original.is_none()) {
                Some(
                    "Deletion needs the target's FITS originals: open its FITS folder with Open...",
                )
            } else if candidates.is_empty() {
                Some("No frame discarded by you has a FITS original to delete.")
            } else {
                None
            };
            let delete =
                ui.add_enabled(!self.busy && reason.is_none(), egui::Button::new("Delete"));
            let delete = match reason {
                Some(reason) => delete.on_disabled_hover_text(reason),
                None => delete.on_hover_text(format!(
                    "Delete the FITS originals of {} discarded frame(s)",
                    candidates.len()
                )),
            };
            if delete.clicked() {
                self.start(Action::PrepareDelete(candidates), ctx);
            }
            if self.busy && ui.button("Cancel").clicked() {
                self.cancel.store(true, Ordering::Relaxed);
            }
        });
    }

    fn filters(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("SHOW").small().color(theme::MUTED));
            for filter in Filter::ALL {
                // Clicking the active filter again also refreshes the list.
                if ui
                    .selectable_label(self.filter == filter, filter.label())
                    .clicked()
                {
                    self.set_filter(filter);
                }
            }
        });
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let visible = self.visible();
        let selected = self.selected.clone();
        let mut clicked = None;
        // The selected row is grey rather than blue, so the green status icons
        // stay visible.
        ui.visuals_mut().selection.bg_fill = theme::TABLE_SELECTION;
        // Text of the selected row in white instead of the theme's light blue.
        ui.visuals_mut().selection.stroke = egui::Stroke::new(1.0_f32, Color32::WHITE);
        // Only the selected row is highlighted; no separate row-hover highlight.
        ui.visuals_mut().widgets.hovered.bg_fill = Color32::TRANSPARENT;
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .auto_shrink([false, false])
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            // Rows are clickable but not focusable, so arrow-key focus navigation
            // cannot move keyboard focus from the table onto a row cell.
            .sense(Sense::CLICK)
            .min_scrolled_height(TABLE_ROW_HEIGHT * MIN_TABLE_ROWS as f32)
            .max_scroll_height(TABLE_ROW_HEIGHT * MIN_TABLE_ROWS as f32);
        for index in 0..model::COLUMNS.len() {
            table = table.column(if index == 0 {
                Column::initial(130.0).at_least(70.0)
            } else {
                Column::initial(100.0).at_least(50.0)
            });
        }
        if self.scroll_to_selected {
            if let Some(position) = visible
                .iter()
                .position(|i| Some(&self.dataset.frames[*i].path) == selected.as_ref())
            {
                table = table.scroll_to_row(position, None);
            }
            self.scroll_to_selected = false;
        }
        table
            .header(30.0, |mut header| {
                for key in model::COLUMNS {
                    header.col(|ui| {
                        ui.label(egui::RichText::new(key).strong().color(theme::MUTED));
                    });
                }
            })
            .body(|body| {
                body.rows(
                    TABLE_ROW_HEIGHT,
                    visible.len().max(MIN_TABLE_ROWS),
                    |mut row| {
                        let Some(&frame_index) = visible.get(row.index()) else {
                            // Empty placeholder row keeps the layout stable.
                            for _ in 0..model::COLUMNS.len() {
                                row.col(|_| {});
                            }
                            return;
                        };
                        let frame = &self.dataset.frames[frame_index];
                        row.set_selected(Some(&frame.path) == selected.as_ref());
                        for column in 0..model::COLUMNS.len() {
                            row.col(|ui| {
                                if frame.own == Decision::Discarded {
                                    ui.painter().rect_filled(
                                        ui.max_rect(),
                                        0.0,
                                        Color32::from_rgba_unmultiplied(210, 30, 30, 85),
                                    );
                                } else if frame.others == Decision::Discarded {
                                    ui.painter().rect_filled(
                                        ui.max_rect(),
                                        0.0,
                                        Color32::from_rgba_unmultiplied(255, 130, 130, 45),
                                    );
                                }
                                let text = frame.column(column);
                                let text = if column >= model::STATUS_COLUMN {
                                    let decision = if column == model::STATUS_COLUMN {
                                        frame.own
                                    } else {
                                        frame.others
                                    };
                                    egui::RichText::new(text).strong().color(match decision {
                                        Decision::Kept => Color32::from_rgb(120, 213, 171),
                                        Decision::Discarded => Color32::from_rgb(255, 158, 158),
                                        Decision::New => theme::MUTED,
                                    })
                                } else {
                                    egui::RichText::new(text)
                                };
                                ui.label(text)
                                    .on_hover_text(frame.path.display().to_string());
                            });
                        }
                        if row.response().clicked() {
                            clicked = Some(frame.path.clone());
                        }
                    },
                );
            });
        if let Some(path) = clicked {
            self.selected = Some(path);
            self.table_focused = true;
            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("review-table-focus")));
        }
        let _ = ui.interact(
            ui.min_rect(),
            egui::Id::new("review-table-focus"),
            Sense::focusable_noninteractive(),
        );
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                egui::Id::new("review-table-focus"),
                egui::EventFilter {
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
    }

    /// Frames not discarded by the current user, per filter and exposure time.
    /// Computed from the current decisions on every repaint, so it follows each
    /// change immediately and is independent of the table filter.
    fn statistics(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("NOT DISCARDED")
                .size(STATISTICS_FONT_SIZE)
                .strong()
                .color(theme::ACCENT),
        );
        // Filter/duration groups whose frames are all discarded are left out here.
        let mut rows = model::overview(&self.dataset.frames);
        rows.retain(|row| row.count > 0);
        if rows.is_empty() {
            ui.label(
                egui::RichText::new("No frames")
                    .size(STATISTICS_FONT_SIZE)
                    .color(theme::MUTED),
            );
            return;
        }
        // The row of the selected frame's group is highlighted.
        let selected = self
            .selected
            .as_ref()
            .and_then(|path| self.dataset.frames.iter().find(|frame| &frame.path == path));
        let active = selected.map(|frame| (frame.text("FilterName"), frame.number("Duration")));
        let picking = RowPicking {
            active: active
                .as_ref()
                .map(|(filter, duration)| (filter.as_str(), *duration)),
        };
        // Header, INFO_STATISTICS_ROWS filter rows, Total and Integration; more
        // rows scroll. The area shrinks to fewer rows.
        let picked = egui::ScrollArea::vertical()
            .id_salt("frame-statistics")
            .max_height(statistics_line_height(ui) * (INFO_STATISTICS_ROWS + 3) as f32)
            .show(ui, |ui| {
                statistics_grid(ui, "frame-statistics-grid", &rows, Some(picking))
            })
            .inner;
        if let Some(row) = picked.and_then(|index| rows.get(index)) {
            self.show_first_of_group(&row.filter.clone(), row.duration);
        }
    }

    /// Click on a statistics row: selects the first frame of the group
    /// in grid order among the frames the table shows, whether it was decided
    /// or not, and scrolls the grid to it. If the current filter shows none
    /// of the group, the filter that shows the group's first not-discarded
    /// frame is applied first (`filter_showing`, as for a quality-graph click).
    fn show_first_of_group(&mut self, filter: &str, duration: Option<f64>) {
        let in_group = |frame: &model::Frame| {
            frame.text("FilterName") == filter && frame.number("Duration") == duration
        };
        let first_shown = |app: &Self| {
            app.visible()
                .into_iter()
                .map(|index| &app.dataset.frames[index])
                .find(|frame| in_group(frame))
                .map(|frame| frame.path.clone())
        };
        let mut target = first_shown(self);
        if target.is_none() {
            let Some(own) = self
                .dataset
                .frames
                .iter()
                .find(|frame| in_group(frame) && frame.own != Decision::Discarded)
                .map(|frame| frame.own)
            else {
                return;
            };
            self.set_filter(filter_showing(own));
            target = first_shown(self);
        }
        if let Some(path) = target {
            self.selected = Some(path);
            self.scroll_to_selected = true;
            self.table_focused = true;
        }
    }

    /// Frame-quality graphs: one per statistics row, with ADUMedian, HFR,
    /// Eccentricity and DetectedStars of its frames in exposure order. Each line
    /// is scaled to its own range; discarded frames are red dots; the selected
    /// frame is marked; a click selects the nearest frame.
    fn quality_graphs(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("FRAME QUALITY")
                .size(STATISTICS_FONT_SIZE)
                .strong()
                .color(theme::ACCENT),
        );
        ui.horizontal_wrapped(|ui| {
            // Legend in the order of the two graphs; the second line of each
            // graph is dashed, so lines differ by more than their color. The
            // samples are drawn, because the bundled fonts have no line or
            // cross symbols.
            for panel in QUALITY_PANELS {
                for (position, field) in panel.iter().enumerate() {
                    let name = ["Median", "HFR", "Eccentricity", "Stars", "SignalWeight"][*field];
                    let color = theme::QUALITY_COLORS[*field];
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(18.0, 10.0), Sense::hover());
                    let ends = [rect.left_center(), rect.right_center()];
                    let stroke = egui::Stroke::new(1.6_f32, color);
                    if position == 0 {
                        ui.painter().line_segment(ends, stroke);
                    } else {
                        ui.painter()
                            .extend(egui::Shape::dashed_line(&ends, stroke, 4.0, 3.0));
                    }
                    ui.label(egui::RichText::new(name).small().color(color));
                }
            }
            let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
            draw_cross(ui.painter(), rect.center());
            ui.label(
                egui::RichText::new("discarded")
                    .small()
                    .color(theme::DISCARDED_POINT),
            );
        });
        // Only the group (filter and exposure time) of the selected frame, with
        // all its frames; discarded ones are marked with a cross.
        let Some(current) = self
            .selected
            .as_ref()
            .and_then(|path| self.dataset.frames.iter().find(|frame| &frame.path == path))
        else {
            ui.label(
                egui::RichText::new("Select a frame to see the quality of its filter")
                    .small()
                    .color(theme::MUTED),
            );
            return;
        };
        let (filter, duration) = (current.text("FilterName"), current.number("Duration"));
        let graphs: Vec<_> = model::quality_graphs(&self.dataset.frames, |frame| {
            frame.text("FilterName") == filter && frame.number("Duration") == duration
        });
        let mut clicked = None;
        let selected = self.selected.clone();
        for graph in &graphs {
            ui.label(
                egui::RichText::new(format!(
                    "{} {}",
                    graph.row.filter,
                    graph.row.duration_text()
                ))
                .small()
                .color(Color32::WHITE),
            );
            for fields in QUALITY_PANELS {
                if let Some(path) = quality_graph(ui, graph, fields, selected.as_deref()) {
                    clicked = Some(path);
                }
                ui.add_space(2.0);
            }
            ui.add_space(4.0);
        }
        if let Some(path) = clicked {
            // A frame the current filter hides switches to the filter that shows
            // it, instead of being added to a list it does not belong to.
            let hidden = !self
                .visible()
                .iter()
                .any(|i| self.dataset.frames[*i].path == path);
            let own = self
                .dataset
                .frames
                .iter()
                .find(|frame| frame.path == path)
                .map(|frame| frame.own);
            if let (true, Some(own)) = (hidden, own) {
                self.set_filter(filter_showing(own));
            }
            self.selected = Some(path);
            self.scroll_to_selected = true;
            self.table_focused = true;
        }
    }

    /// Target and site position of the loaded target: from the first frame
    /// that has them, preferring `ObjectRA`/`ObjectDEC` over the solved ones.
    fn target_place(&self) -> Option<sky::Place> {
        self.dataset
            .frames
            .iter()
            .find_map(|frame| sky::place_of(&frame.metadata))
    }

    /// Tonight's altitudes, computed once per target and night.
    fn tonight(&mut self, now: i64) -> Option<&sky::Night> {
        let Some(place) = self.target_place() else {
            self.night = None;
            return None;
        };
        let stale = self
            .night
            .as_ref()
            .is_none_or(|(known, night)| *known != place || now >= night.end());
        if stale {
            self.night = Some((place, sky::tonight(place, now)));
        }
        self.night.as_ref().map(|(_, night)| night)
    }

    /// "Target availability": tonight's altitude of the target (blue) and the
    /// Moon (grey) over twilight shading, in estimated site time, with a marker
    /// for now.
    fn availability(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("Target availability")
                .size(STATISTICS_FONT_SIZE)
                .strong()
                .color(theme::ACCENT),
        );
        let now = unix_now();
        let Some(night) = self.tonight(now).cloned() else {
            ui.label(
                egui::RichText::new("No target or site coordinates in the metadata")
                    .small()
                    .color(theme::MUTED),
            );
            return;
        };
        let (rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), AVAILABILITY_PLOT_HEIGHT),
            Sense::hover(),
        );
        let plot = Rect::from_min_max(
            Pos2::new(rect.left() + 24.0, rect.top()),
            Pos2::new(rect.right() - 2.0, rect.bottom() - 14.0),
        );
        let painter = ui.painter_at(rect);
        let duration = (night.end() - night.start) as f32;
        let x = |unix: i64| plot.left() + (unix - night.start) as f32 / duration * plot.width();
        let sample_x = |index: usize| x(night.start + index as i64 * sky::STEP_SECONDS);
        let y = |altitude: f64| plot.bottom() - altitude as f32 / 90.0 * plot.height();
        for (index, sun) in night.sun.iter().enumerate().skip(1) {
            let color = match sky::Light::of_sun_altitude(*sun) {
                sky::Light::Day => Color32::from_rgb(52, 66, 88),
                sky::Light::Civil => Color32::from_rgb(40, 51, 70),
                sky::Light::Nautical => Color32::from_rgb(30, 39, 55),
                sky::Light::Astronomical => Color32::from_rgb(21, 27, 40),
                sky::Light::Night => theme::CANVAS,
            };
            painter.rect_filled(
                Rect::from_x_y_ranges(sample_x(index - 1)..=sample_x(index), plot.y_range()),
                0.0,
                color,
            );
        }
        let font = egui::FontId::proportional(10.0);
        for altitude in [30.0, 60.0] {
            painter.line_segment(
                [
                    Pos2::new(plot.left(), y(altitude)),
                    Pos2::new(plot.right(), y(altitude)),
                ],
                egui::Stroke::new(1.0_f32, theme::BORDER),
            );
            painter.text(
                Pos2::new(plot.left() - 3.0, y(altitude)),
                egui::Align2::RIGHT_CENTER,
                format!("{altitude}°"),
                font.clone(),
                theme::MUTED,
            );
        }
        let curve = |altitudes: &[f64], stroke: egui::Stroke| {
            let clipped = painter.with_clip_rect(plot);
            for (index, pair) in altitudes.windows(2).enumerate() {
                if pair[0] > 0.0 || pair[1] > 0.0 {
                    clipped.line_segment(
                        [
                            Pos2::new(sample_x(index), y(pair[0])),
                            Pos2::new(sample_x(index + 1), y(pair[1])),
                        ],
                        stroke,
                    );
                }
            }
        };
        curve(&night.moon, egui::Stroke::new(1.0_f32, theme::MUTED));
        curve(&night.target, egui::Stroke::new(2.0_f32, theme::ACCENT));
        if (night.start..night.end()).contains(&now) {
            painter.line_segment(
                [
                    Pos2::new(x(now), plot.top()),
                    Pos2::new(x(now), plot.bottom()),
                ],
                egui::Stroke::new(1.0_f32, theme::WARNING),
            );
        }
        painter.rect_stroke(
            plot,
            0.0,
            egui::Stroke::new(1.0_f32, theme::BORDER),
            egui::StrokeKind::Inside,
        );
        for hours in (0..=24).step_by(6) {
            let unix = night.start + hours * 3600;
            painter.text(
                Pos2::new(x(unix), plot.bottom() + 2.0),
                egui::Align2::CENTER_TOP,
                format!("{:02}", night.site_hour(unix)),
                font.clone(),
                theme::MUTED,
            );
        }
        // Highest altitude while the Sun is down.
        let highest = night
            .target
            .iter()
            .zip(&night.sun)
            .enumerate()
            .filter(|(_, (_, sun))| sky::Light::of_sun_altitude(**sun) != sky::Light::Day)
            .max_by(|a, b| a.1 .0.total_cmp(b.1 .0));
        let summary = match highest {
            Some((index, (altitude, _))) if *altitude > 0.0 => {
                let unix = night.start + index as i64 * sky::STEP_SECONDS;
                let minutes =
                    (unix + i64::from(night.utc_offset_hours) * 3600).rem_euclid(3600) / 60;
                format!(
                    "Highest after sunset: {altitude:.0}° at {:02}:{minutes:02}",
                    night.site_hour(unix)
                )
            }
            _ => "Below the horizon after sunset".into(),
        };
        ui.label(egui::RichText::new(summary).small());
        ui.label(
            egui::RichText::new(format!(
                "Site time UTC{:+} (estimated from longitude)",
                night.utc_offset_hours
            ))
            .small()
            .color(theme::MUTED),
        );
        // Move the "now" marker and roll over to the next night.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(60));
    }

    /// Red behind the selected image when the current user discarded it.
    fn canvas_fill(&self) -> Color32 {
        let discarded = self.selected.as_ref().is_some_and(|path| {
            self.dataset
                .frames
                .iter()
                .any(|frame| &frame.path == path && frame.own == Decision::Discarded)
        });
        if discarded {
            theme::DISCARDED_CANVAS
        } else {
            theme::CANVAS
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.selected.clone() else {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() * 0.35).max(0.0));
                    ui.label(egui::RichText::new("Your next clear night, in focus.").size(24.0));
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new("Open a preview or FITS directory to begin reviewing.")
                            .color(theme::MUTED),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Select a frame  /  Up & Down to review  /  X to discard",
                        )
                        .small()
                        .color(theme::MUTED),
                    );
                });
            });
            return;
        };
        // While C is held, the comparison frame is shown instead (if it is
        // decoded; until then the selected frame stays).
        let comparison = comparison_frame(&self.dataset.frames, &path);
        let wanted = comparison
            .clone()
            .filter(|_| self.comparing)
            .unwrap_or_else(|| path.clone());
        // While the selected image decodes, keep showing the previous one to avoid flicker.
        let failed = self.failed_image.as_ref() == Some(&path);
        let found = self
            .textures
            .iter()
            .position(|t| t.path == wanted)
            .or_else(|| self.textures.iter().position(|t| t.path == path))
            .or_else(|| {
                if failed {
                    return None;
                }
                let shown = self.shown.as_ref()?;
                self.textures.iter().position(|t| &t.path == shown)
            });
        if let Some(index) = found {
            let Some(texture) = self.textures.remove(index) else {
                return;
            };
            self.shown = Some(texture.path.clone());
            let available = ui.available_size();
            let (rect, response) = ui.allocate_exact_size(available, Sense::click());
            let dimensions = texture.size;
            let view = preview_viewport(rect, self.one_to_one);
            let image_rect = if self.inspecting {
                // The nine panels, unaligned; zoom mode and 1:1 focus stay as they were.
                draw_inspector(ui.painter(), rect, dimensions, &texture.tiles);
                Rect::NOTHING
            } else {
                let (image_rect, focus) = image_rect(view, dimensions, self.one_to_one, self.focus);
                self.focus = focus;
                let transform = self.alignment_of(&texture.path);
                draw_preview(
                    ui.painter(),
                    view,
                    image_rect,
                    dimensions,
                    &texture.tiles,
                    transform,
                );
                image_rect
            };
            if response.clicked() && !self.inspecting {
                if let Some(position) = response
                    .interact_pointer_pos()
                    .filter(|p| view.contains(*p) && image_rect.contains(*p))
                {
                    if !self.one_to_one {
                        let pixel = (position - image_rect.min) / image_rect.size() * dimensions;
                        self.focus = Some([pixel.x, pixel.y]);
                    }
                    self.one_to_one = !self.one_to_one;
                    self.table_focused = true;
                    ui.memory_mut(|memory| {
                        memory.request_focus(egui::Id::new("review-table-focus"))
                    });
                }
            }
            let current = texture.path == path || texture.path == wanted;
            let shown_comparison = texture.path != path;
            // Keep the comparison frame's texture away from the eviction end,
            // so the frame being reviewed and its comparison stay cached.
            if let Some(index) = comparison
                .as_ref()
                .and_then(|c| self.textures.iter().position(|t| &t.path == c))
            {
                if let Some(cached) = self.textures.remove(index) {
                    self.textures.push_back(cached);
                }
            }
            self.textures.push_back(texture);
            if !current {
                self.request_decode(&path);
            } else if wanted != path && shown_comparison {
                // The comparison frame is shown; nothing else to load.
            } else if wanted != path {
                self.request_decode(&wanted);
            } else if let Some(comparison) = comparison.filter(|c| {
                c != &path
                    && !self.textures.iter().any(|t| &t.path == c)
                    && self.failed_image.as_ref() != Some(c)
            }) {
                // Load (and align) the comparison frame in the background, so it
                // is ready when C is pressed.
                self.request_decode(&comparison);
            }
        } else {
            ui.centered_and_justified(|ui| {
                ui.label(if self.failed_image.as_ref() == Some(&path) {
                    "Cannot decode preview; see diagnostics"
                } else {
                    "Loading preview..."
                });
            });
            self.request_decode(&path);
        }
    }

    /// The reference frame and its orientation while "Align stars" is on.
    fn alignment_reference(&self) -> Option<(PathBuf, model::Orientation)> {
        let reference = self.reference.as_ref().filter(|_| self.align_stars)?;
        let frame = self
            .dataset
            .frames
            .iter()
            .find(|frame| &frame.path == reference)?;
        Some((frame.path.clone(), frame.orientation()))
    }

    /// The transform for drawing `path`: only while aligning, and only when the
    /// frame could be aligned. Asks the worker when it is not known yet.
    fn alignment_of(&mut self, path: &Path) -> Option<align::Transform> {
        let reference = self.alignment_reference()?;
        if let Some(known) = self.alignments.get(path) {
            return *known;
        }
        if self.aligning.is_none() && self.decoding.is_none() {
            let orientation = self
                .dataset
                .frames
                .iter()
                .find(|frame| frame.path == path)
                .map(|frame| frame.orientation())
                .unwrap_or_default();
            let request = ImageRequest::Align {
                path: path.to_path_buf(),
                orientation,
                reference,
            };
            if let Some(tx) = &self.image_requests {
                if tx.try_send(request).is_ok() {
                    self.aligning = Some(path.to_path_buf());
                }
            }
        }
        None
    }

    /// Makes `path` the alignment reference; all transforms are recomputed.
    fn set_reference(&mut self, path: Option<PathBuf>) {
        if self.reference != path {
            self.reference = path;
            self.alignments.clear();
        }
    }

    fn request_decode(&mut self, path: &Path) {
        if self.decoding.is_none() && self.failed_image.as_deref() != Some(path) {
            let orientation = self
                .dataset
                .frames
                .iter()
                .find(|frame| frame.path == path)
                .map(|frame| frame.orientation())
                .unwrap_or_default();
            let reference = self
                .alignment_reference()
                .filter(|_| !self.alignments.contains_key(path));
            let aligns = reference.is_some();
            let request = ImageRequest::Decode {
                path: path.to_path_buf(),
                orientation,
                reference,
            };
            if let Some(tx) = &self.image_requests {
                if tx.try_send(request).is_ok() {
                    self.decoding = Some(path.to_path_buf());
                    if aligns {
                        self.aligning = Some(path.to_path_buf());
                    }
                }
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.show_diagnostics {
            self.unseen_diagnostics = 0;
            egui::Window::new(dialog_title("Diagnostics"))
                .open(&mut self.show_diagnostics)
                .default_width(650.0)
                .show(ctx, |ui| {
                    theme::dialog_widgets(ui);
                    egui::ScrollArea::vertical()
                        .max_height(400.0)
                        .show(ui, |ui| {
                            for message in &self.diagnostics {
                                // The first line says what is wrong; further lines
                                // (file excerpts with a "^" marker, hints) are
                                // monospace so the marker lines up.
                                let (first, rest) =
                                    message.split_once('\n').unwrap_or((message, ""));
                                ui.label(first);
                                if !rest.is_empty() {
                                    ui.label(egui::RichText::new(rest).monospace());
                                }
                                ui.separator();
                            }
                        });
                });
        }
        self.clone_dialog_ui(ctx);
        self.remote_tree_ui(ctx);
        self.delete_dialog_ui(ctx);
        self.update_dialog_ui(ctx);
        if let Some(progress) = self.progress_dialog.clone() {
            theme::modal("progress-dialog").show(ctx, |ui| {
                theme::dialog_widgets(ui);
                ui.set_width(460.0);
                ui.label(dialog_title(&progress.title));
                ui.add_space(6.0);
                let counter = match progress.total {
                    Some(total) if total > 0 => {
                        format!("  ({} of {total})", (progress.done + 1).min(total))
                    }
                    _ => String::new(),
                };
                ui.label(
                    egui::RichText::new(format!("{}{counter}", progress.phase)).color(theme::MUTED),
                );
                ui.add(
                    egui::Label::new(if progress.file.is_empty() {
                        "\u{a0}".to_string()
                    } else {
                        progress.file.clone()
                    })
                    .truncate(),
                )
                .on_hover_text(&progress.file);
                ui.add_space(4.0);
                let bar = match progress.fraction {
                    Some(fraction) => egui::ProgressBar::new(fraction).show_percentage(),
                    None => egui::ProgressBar::new(0.0).animate(true),
                };
                ui.add(bar);
                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                });
            });
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.close_prompt {
            egui::Window::new(dialog_title("Operation in progress")).collapsible(false).resizable(false).frame(theme::dark_dialog()).show(ctx, |ui| {
                theme::dialog_widgets(ui);
                ui.label("Cancel the current operation before closing. Unsaved decisions will be retained.");
                if ui.button("Cancel operation").clicked() { self.cancel.store(true,Ordering::Relaxed); self.close_prompt = false; }
                if ui.button("Keep working").clicked() { self.close_prompt = false; }
            });
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.show(ctx);
    }
}

impl App {
    fn show(&mut self, ctx: &egui::Context) {
        self.events(ctx);
        self.autosave(ctx);
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.busy {
                // The open-progress dialog has its own Cancel button.
                self.close_prompt = self.progress_dialog.is_none() && self.clone_dialog.is_none();
            } else {
                self.start(Action::Close, ctx);
            }
        }
        self.keyboard(ctx);
        egui::TopBottomPanel::top("toolbar")
            .frame(egui::Frame::new().fill(theme::SURFACE).inner_margin(12.0))
            .show(ctx, |ui| self.toolbar(ui, ctx));
        egui::TopBottomPanel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(theme::BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.busy {
                        ui.spinner();
                    }
                    ui.label(
                        egui::RichText::new(&self.activity)
                            .small()
                            .color(theme::MUTED),
                    );
                    if let Some(progress) = &self.update_progress {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(egui::RichText::new(progress).small().color(theme::MUTED));
                        });
                    }
                });
            });
        egui::TopBottomPanel::bottom("table")
            .resizable(false)
            .frame(theme::dark_panel())
            .show(ctx, |ui| {
                ui.visuals_mut().faint_bg_color = theme::STRIPE;
                egui::ScrollArea::horizontal()
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        self.table(ui);
                    });
                ui.separator();
                self.filters(ui);
            });
        egui::SidePanel::right("frames-info")
            .resizable(false)
            .exact_width(INFO_PANEL_WIDTH)
            .frame(theme::dark_panel())
            .show(ctx, |ui| {
                // The panel content scrolls as one area when the window is too
                // low for all quality graphs.
                egui::ScrollArea::vertical()
                    .id_salt("info-panel")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(8.0);
                        // Frame counts on the left, the key hints on the right.
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("FRAMES")
                                        .small()
                                        .strong()
                                        .color(theme::ACCENT),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} visible / {} total{}",
                                        self.visible().len(),
                                        self.dataset.frames.len(),
                                        model::last_exposure_date(&self.dataset.frames)
                                            .map(|date| format!(" · last frame {date}"))
                                            .unwrap_or_default()
                                    ))
                                    .small()
                                    .color(theme::MUTED),
                                );
                                // Always laid out, invisible when everything is saved, so
                                // the area keeps its height when the note goes away.
                                let dirty =
                                    self.dataset.statuses.values().any(|status| status.dirty);
                                ui.label(egui::RichText::new("Unsaved decisions").small().color(
                                    if dirty {
                                        theme::WARNING
                                    } else {
                                        Color32::TRANSPARENT
                                    },
                                ));
                            });
                            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                                for hint in [
                                    "Up / Down  Review",
                                    "X  Keep / discard",
                                    "Hold C  Compare with best",
                                    "Hold A  Aberration inspector",
                                ] {
                                    ui.label(egui::RichText::new(hint).small().color(theme::MUTED));
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        // The statistics on the left, the target availability on the right.
                        ui.columns(2, |columns| {
                            self.statistics(&mut columns[0]);
                            self.availability(&mut columns[1]);
                        });
                        ui.separator();
                        self.quality_graphs(ui);
                    });
            });
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(self.canvas_fill())
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ctx, |ui| {
                self.preview(ui);
            });
        self.dialogs(ctx);
        if self.busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.image_requests.take();
        self.stats_cancel.store(true, Ordering::Relaxed);
        self.update_cancel.store(true, Ordering::Relaxed);
        self.stats_requests.take();
        // Drop queued image results before waiting, so a full channel cannot block shutdown.
        let (_, empty) = mpsc::sync_channel(1);
        self.events = empty;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(worker) = self.image_worker.take() {
            let _ = worker.join();
        }
        if let Some(worker) = self.stats_worker.take() {
            let _ = worker.join();
        }
    }
}

/// The statistics area below Remote Open's tree: a fixed-height block with room
/// for the table header, eight filter rows, Total and Integration; longer tables
/// scroll.
fn project_statistics(
    ui: &mut egui::Ui,
    project: Option<&remote::Project>,
    stats: Option<&std::result::Result<ProjectStats, String>>,
    max_height: f32,
) {
    let line = statistics_line_height(ui);
    let text_line = ui
        .fonts_mut(|fonts| fonts.row_height(&egui::FontId::proportional(STATISTICS_FONT_SIZE)))
        + ui.spacing().item_spacing.y;
    // Heading, one note line, then the table: header + 14 filter rows + Total +
    // Integration, at most `max_height` (then fewer rows are visible). The block
    // has this height whatever it shows, so the tree and the buttons never move.
    let height = (2.0 * text_line + line * (PROJECT_STATISTICS_ROWS + 3) as f32)
        .min(max_height)
        .max(2.0 * text_line + line);
    let size = Vec2::new(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        let text = |text: &str, color| {
            egui::RichText::new(text)
                .size(STATISTICS_FONT_SIZE)
                .color(color)
        };
        let heading = match project {
            Some(project) => format!("{} / {}", project.source, project.name),
            None => "NOT DISCARDED".into(),
        };
        ui.label(text(&heading, theme::ACCENT).strong());
        let table = |ui: &mut egui::Ui, content: &mut dyn FnMut(&mut egui::Ui)| {
            egui::ScrollArea::vertical()
                .id_salt("project-statistics")
                .max_height(ui.available_height())
                .auto_shrink([false, false])
                .show(ui, |ui| content(ui));
        };
        match (project, stats) {
            (None, _) => {
                ui.label(text("Select a project to see its statistics", theme::MUTED));
            }
            (Some(_), None) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(text("Loading statistics...", theme::MUTED));
                });
            }
            (Some(_), Some(Err(error))) => {
                ui.label(text("Cannot read this project", theme::WARNING));
                table(ui, &mut |ui| {
                    ui.label(text(error, theme::WARNING));
                });
            }
            (Some(_), Some(Ok(stats))) => {
                let color = if stats.new > 0 {
                    Color32::WHITE
                } else {
                    theme::MUTED
                };
                ui.label(text(
                    &format!("{} new (without your decision)", stats.new),
                    color,
                ));
                table(ui, &mut |ui| {
                    for problem in &stats.problems {
                        ui.label(text(problem, theme::WARNING));
                    }
                    if stats.rows.is_empty() {
                        ui.label(text("No frames", theme::MUTED));
                    } else {
                        statistics_grid(ui, "project-statistics-grid", &stats.rows, None);
                    }
                });
            }
        }
    });
}

/// Title text of a dialog: always white, whatever the theme's text colors.
fn dialog_title(text: &str) -> egui::RichText {
    egui::RichText::new(text)
        .strong()
        .size(16.0)
        .color(Color32::WHITE)
}

/// The marker of a discarded frame in the quality graphs.
fn draw_cross(painter: &egui::Painter, center: Pos2) {
    let stroke = egui::Stroke::new(1.8_f32, theme::DISCARDED_POINT);
    let d = 3.5;
    painter.line_segment(
        [center + Vec2::new(-d, -d), center + Vec2::new(d, d)],
        stroke,
    );
    painter.line_segment(
        [center + Vec2::new(-d, d), center + Vec2::new(d, -d)],
        stroke,
    );
}

/// Draws one frame-quality graph with the lines of `fields` and returns the
/// frame a click selected.
fn quality_graph(
    ui: &mut egui::Ui,
    graph: &model::QualityGraph,
    fields: &[usize],
    selected: Option<&Path>,
) -> Option<PathBuf> {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), QUALITY_GRAPH_HEIGHT),
        Sense::click(),
    );
    let plot = rect.shrink(4.0);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, theme::CANVAS);
    painter.rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(1.0_f32, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    let count = graph.points.len();
    let x = |index: usize| {
        if count < 2 {
            plot.center().x
        } else {
            plot.left() + index as f32 / (count - 1) as f32 * plot.width()
        }
    };
    if let Some(index) = graph
        .points
        .iter()
        .position(|point| Some(point.path.as_path()) == selected)
    {
        painter.line_segment(
            [
                Pos2::new(x(index), plot.top()),
                Pos2::new(x(index), plot.bottom()),
            ],
            egui::Stroke::new(1.5_f32, Color32::WHITE),
        );
    }
    let ranges = graph.ranges();
    for (position, &field) in fields.iter().enumerate() {
        let dashed = position > 0;
        let Some((low, high)) = ranges[field] else {
            continue;
        };
        let color = theme::QUALITY_COLORS[field];
        let y = |value: f64| {
            if high > low {
                plot.bottom() - ((value - low) / (high - low)) as f32 * plot.height()
            } else {
                plot.center().y
            }
        };
        let positions: Vec<Option<Pos2>> = graph
            .points
            .iter()
            .enumerate()
            .map(|(index, point)| point.values[field].map(|value| Pos2::new(x(index), y(value))))
            .collect();
        let stroke = egui::Stroke::new(1.4_f32, color);
        for pair in positions.windows(2) {
            if let [Some(a), Some(b)] = pair {
                if dashed {
                    painter.extend(egui::Shape::dashed_line(&[*a, *b], stroke, 4.0, 3.0));
                } else {
                    painter.line_segment([*a, *b], stroke);
                }
            }
        }
        for (position, point) in positions.iter().zip(&graph.points) {
            if let Some(position) = position {
                if point.discarded {
                    // A cross: discarded frames are recognisable by shape, not
                    // only by color.
                    draw_cross(&painter, *position);
                } else {
                    painter.circle_filled(*position, 1.6, color);
                }
            }
        }
    }
    let position = response
        .interact_pointer_pos()
        .filter(|_| response.clicked())?;
    let index = if count < 2 {
        0
    } else {
        (((position.x - plot.left()) / plot.width() * (count - 1) as f32).round() as usize)
            .min(count - 1)
    };
    graph.points.get(index).map(|point| point.path.clone())
}

/// Height of one `statistics_grid` row, including the grid's row spacing.
/// egui's grid makes every row at least `interact_size.y` high.
fn statistics_line_height(ui: &mut egui::Ui) -> f32 {
    let text =
        ui.fonts_mut(|fonts| fonts.row_height(&egui::FontId::proportional(STATISTICS_FONT_SIZE)));
    text.max(ui.spacing().interact_size.y) + STATISTICS_ROW_SPACING
}

/// Vertical spacing between `statistics_grid` rows.
const STATISTICS_ROW_SPACING: f32 = 2.0;

/// How the info panel's statistics table is interactive: the row of the
/// selected frame is highlighted and a click picks a row.
#[derive(Clone, Copy)]
struct RowPicking<'a> {
    /// FilterName and numeric Duration of the selected frame.
    active: Option<(&'a str, Option<f64>)>,
}

/// The Filter / Duration / Frames table with its Total and Integration rows,
/// as shown in the info panel, in Remote Open's project tree and in the delete
/// dialog. With `picking`, the row of the
/// selected frame's group is highlighted and the index in `rows` of a
/// clicked row is returned.
fn statistics_grid(
    ui: &mut egui::Ui,
    id: &str,
    rows: &[model::OverviewRow],
    picking: Option<RowPicking>,
) -> Option<usize> {
    let mut picked = None;
    // Grid row 0 is the header.
    let active = picking
        .and_then(|picking| picking.active)
        .and_then(|(filter, duration)| {
            rows.iter()
                .position(|row| row.filter == filter && row.duration == duration)
        })
        .map(|index| index + 1);
    let grid = egui::Grid::new(id)
        .num_columns(3)
        .spacing([12.0, STATISTICS_ROW_SPACING])
        .with_row_color(move |row, style| {
            if Some(row) == active {
                Some(theme::ACTIVE_ROW)
            } else if row % 2 == 1 {
                Some(style.visuals.faint_bg_color)
            } else {
                None
            }
        });
    // Vertical center of each row's cells, for the row-wide click areas below.
    let mut row_centers: Vec<f32> = vec![];
    let line = statistics_line_height(ui);
    let shown = grid.show(ui, |ui| {
        for header in ["Filter", "Duration", "Frames"] {
            ui.label(
                egui::RichText::new(header)
                    .size(STATISTICS_FONT_SIZE)
                    .color(theme::MUTED),
            );
        }
        ui.end_row();
        for row in rows {
            // Filter, duration and count share one style: white, strong.
            let value = |text: String| {
                egui::RichText::new(text)
                    .size(STATISTICS_FONT_SIZE)
                    .strong()
                    .color(Color32::WHITE)
            };
            let mut center = 0.0;
            for text in [
                row.filter.clone(),
                row.duration_text(),
                row.count.to_string(),
            ] {
                // Not selectable when picking: a click must not select the text.
                let cell = ui.add(egui::Label::new(value(text)).selectable(picking.is_none()));
                center = cell.rect.center().y;
            }
            row_centers.push(center);
            ui.end_row();
        }
        ui.label(
            egui::RichText::new("Total")
                .size(STATISTICS_FONT_SIZE)
                .color(theme::MUTED),
        );
        ui.label("");
        ui.label(
            egui::RichText::new(rows.iter().map(|row| row.count).sum::<usize>().to_string())
                .size(STATISTICS_FONT_SIZE)
                .strong()
                .color(Color32::WHITE),
        );
        ui.end_row();
        // Exposure time of the not-discarded frames, all filters together.
        ui.label(
            egui::RichText::new("Integration")
                .size(STATISTICS_FONT_SIZE)
                .color(theme::MUTED),
        );
        ui.label("");
        ui.label(
            egui::RichText::new(model::hours_minutes(model::integration_seconds(rows)))
                .size(STATISTICS_FONT_SIZE)
                .strong()
                .color(Color32::WHITE),
        );
        ui.end_row();
    });
    // A click anywhere on a row, also where there is no text.
    if picking.is_some() {
        let width = shown.response.rect.x_range();
        for (index, center) in row_centers.into_iter().enumerate() {
            let area = Rect::from_x_y_ranges(width, center - line / 2.0..=center + line / 2.0);
            let response = ui.interact(area, ui.id().with((id, "pick-row", index)), Sense::click());
            if response.clicked() {
                picked = Some(index);
            }
        }
    }
    picked
}

/// The default alignment reference: among the frames not discarded by the
/// current user, the one with the most `DetectedStars`, then the lowest `HFR`;
/// frames without these values come last, ties keep the grid order.
fn default_reference(frames: &[model::Frame]) -> Option<PathBuf> {
    best_frame(frames)
}

/// The frame C compares with: the best not-discarded frame (as for
/// [`default_reference`]) among those with the selected frame's FilterName and
/// numeric Duration. `None` when the selected frame is not loaded or no frame
/// of its group is left.
fn comparison_frame(frames: &[model::Frame], selected: &Path) -> Option<PathBuf> {
    let current = frames.iter().find(|frame| frame.path == selected)?;
    let (filter, duration) = (current.text("FilterName"), current.number("Duration"));
    best_frame(
        frames.iter().filter(|frame| {
            frame.text("FilterName") == filter && frame.number("Duration") == duration
        }),
    )
}

/// Among the frames not discarded by the current user, the one with the most
/// `DetectedStars`, then the lowest `HFR`; frames without these values come
/// last, ties keep the order of `frames`.
fn best_frame<'a>(frames: impl IntoIterator<Item = &'a model::Frame>) -> Option<PathBuf> {
    let rank = |frame: &model::Frame| {
        (
            frame.number("DetectedStars").unwrap_or(f64::NEG_INFINITY),
            -frame.number("HFR").unwrap_or(f64::INFINITY),
        )
    };
    frames
        .into_iter()
        .filter(|frame| frame.own != Decision::Discarded)
        .reduce(|best, frame| {
            let (a, b) = (rank(frame), rank(best));
            if a.0 > b.0 || (a.0 == b.0 && a.1 > b.1) {
                frame
            } else {
                best
            }
        })
        .map(|frame| frame.path.clone())
}

/// The filter a frame with the user's decision `own` is shown under when it
/// is picked in a quality graph while the current filter hides it.
fn filter_showing(own: Decision) -> Filter {
    match own {
        Decision::Discarded => Filter::Discarded,
        Decision::Kept | Decision::New => Filter::NotDiscarded,
    }
}

/// Filter preset for a newly loaded target: New while some previews have no
/// own decision yet, otherwise Not discarded.
fn preset_filter(frames: &[model::Frame]) -> Filter {
    if frames.iter().any(|frame| frame.own == Decision::New) {
        Filter::New
    } else {
        Filter::NotDiscarded
    }
}

/// One clickable row of the Remote Open tree: the project name on the left,
/// its unprocessed count on the right, the whole row width clickable. egui's
/// default fonts have no bold face, so `bold` text is drawn twice, offset by
/// a fraction of a pixel.
fn project_row(
    ui: &mut egui::Ui,
    name: &str,
    count: &str,
    bold: bool,
    selected: bool,
) -> egui::Response {
    let height = ui.spacing().interact_size.y.max(22.0);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let visuals = ui.visuals();
    if selected {
        ui.painter()
            .rect_filled(rect, 3.0, visuals.selection.bg_fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 3.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let font = egui::FontId::proportional(13.0);
    let color = if bold {
        Color32::WHITE
    } else {
        theme::DONE_TEXT
    };
    let offsets: &[f32] = if bold { &[0.0, 0.6] } else { &[0.0] };
    for dx in offsets {
        ui.painter().text(
            Pos2::new(rect.left() + 6.0 + dx, rect.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            font.clone(),
            color,
        );
        ui.painter().text(
            Pos2::new(rect.right() - 6.0 + dx, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            count,
            font.clone(),
            color,
        );
    }
    response
}

/// Per filter and duration, the FITS originals that remain once `plan` is
/// deleted: frames with a linked original that is not in the plan, whatever
/// their decision. Groups that lose all their files are listed with 0.
fn remaining_after_delete(frames: &[model::Frame], plan: &DeletePlan) -> Vec<model::OverviewRow> {
    let linked: Vec<model::Frame> = frames
        .iter()
        .filter(|frame| frame.original.is_some())
        .cloned()
        .collect();
    model::overview_by(&linked, |frame| {
        !plan
            .files
            .iter()
            .any(|file| Some(&file.original) == frame.original.as_ref())
    })
}

/// Size of `path` if it is a regular file (not a directory or symbolic link).
fn regular_file_size(path: &Path) -> Result<u64> {
    let metadata =
        std::fs::symlink_metadata(path).with_context(|| format!("checking {}", path.display()))?;
    anyhow::ensure!(
        metadata.is_file(),
        "{} is not a regular file",
        path.display()
    );
    Ok(metadata.len())
}

/// Current time in Unix seconds (0 if the clock is before 1970).
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// The datasource and project of `path`, which must be a project directory of
/// the OS cache: exactly `<cache_root>/<datasource>/<project>`. Sync project never
/// touches directories opened from elsewhere (for example `test/`).
fn project_in_cache(cache_root: Option<&Path>, path: &Path) -> Result<remote::Project> {
    let cache_root = cache_root.context("no OS cache directory")?;
    anyhow::ensure!(
        path.parent().and_then(Path::parent) == Some(cache_root),
        "Sync project only works on project directories of the OS cache ({}); {} is not one. \
         Open the project from the cache or use Remote Open.",
        cache_root.display(),
        path.display()
    );
    project_from_path(path)
}

fn project_from_path(path: &Path) -> Result<remote::Project> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("project name is not UTF-8")?;
    let source = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .context("project has no datasource directory")?;
    config::validate_component(name)?;
    config::validate_component(source)?;
    Ok(remote::Project {
        name: name.into(),
        source: source.into(),
    })
}

/// Draws the preview tiles into `image_rect`, clipped to `view`. With a
/// transform the frame is shifted and rotated onto its reference within the
/// same rectangle; preview pixels it does not cover stay black.
fn draw_preview(
    painter: &egui::Painter,
    view: Rect,
    image_rect: Rect,
    pixels: Vec2,
    tiles: &[(Rect, TextureHandle)],
    transform: Option<align::Transform>,
) {
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let Some(transform) = transform else {
        for (bounds, handle) in tiles {
            let tile_rect = Rect::from_min_max(
                image_rect.min + bounds.min.to_vec2() * image_rect.size(),
                image_rect.min + bounds.max.to_vec2() * image_rect.size(),
            );
            painter
                .with_clip_rect(view)
                .image(handle.id(), tile_rect, uv, Color32::WHITE);
        }
        return;
    };
    let clip = view.intersect(image_rect);
    let painter = painter.with_clip_rect(clip);
    painter.rect_filled(image_rect, 0.0, Color32::BLACK);
    let scale = image_rect.size() / pixels;
    let screen = |x: f32, y: f32| {
        let (rx, ry) = transform.apply(f64::from(x), f64::from(y));
        image_rect.min + Vec2::new(rx as f32 * scale.x, ry as f32 * scale.y)
    };
    for (bounds, handle) in tiles {
        let (min, max) = (bounds.min.to_vec2() * pixels, bounds.max.to_vec2() * pixels);
        let mut mesh = egui::Mesh::with_texture(handle.id());
        for (corner, uv) in [
            ((min.x, min.y), uv.left_top()),
            ((max.x, min.y), uv.right_top()),
            ((max.x, max.y), uv.right_bottom()),
            ((min.x, max.y), uv.left_bottom()),
        ] {
            mesh.vertices.push(egui::epaint::Vertex {
                pos: screen(corner.0, corner.1),
                uv,
                color: Color32::WHITE,
            });
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3]);
        painter.add(egui::Shape::mesh(mesh));
    }
}

/// Gap between the inspector's panels and its margin to the canvas edge, in points.
const INSPECTOR_GAP: f32 = 4.0;
const INSPECTOR_MARGIN: f32 = 8.0;

/// The nine panels of the aberration inspector for a canvas and a preview of
/// `pixels` size, in reading order (top-left, top-middle, ... bottom-right):
/// the part of the preview (image pixels) and where it is drawn (points).
/// Each panel is about a third of the canvas; its part of the preview is cut at
/// one preview pixel per point, at the corner, edge middle or center it is
/// named after, and snapped to whole pixels so the mapping is exactly 1:1.
fn inspector_panels(canvas: Rect, pixels: Vec2) -> [(Rect, Rect); 9] {
    let area = canvas.shrink(INSPECTOR_MARGIN);
    let cell = Vec2::new(
        ((area.width() - 2.0 * INSPECTOR_GAP) / 3.0)
            .floor()
            .max(1.0),
        ((area.height() - 2.0 * INSPECTOR_GAP) / 3.0)
            .floor()
            .max(1.0),
    );
    // A preview smaller than a panel is shown whole in a smaller panel.
    let size = Vec2::new(cell.x.min(pixels.x.floor()), cell.y.min(pixels.y.floor()));
    let total = cell * 3.0 + Vec2::splat(2.0 * INSPECTOR_GAP);
    let origin = (canvas.center() - total / 2.0).round();
    std::array::from_fn(|index| {
        let (column, row) = ((index % 3) as f32, (index / 3) as f32);
        let anchor = |position: f32, extent: f32, source: f32| match position as u8 {
            0 => 0.0,
            1 => ((extent - source) / 2.0).floor(),
            _ => extent - source,
        };
        let from = Pos2::new(
            anchor(column, pixels.x.floor(), size.x),
            anchor(row, pixels.y.floor(), size.y),
        );
        let cell_min = origin
            + Vec2::new(
                column * (cell.x + INSPECTOR_GAP),
                row * (cell.y + INSPECTOR_GAP),
            );
        let to = cell_min + ((cell - size) / 2.0).floor();
        (
            Rect::from_min_size(from, size),
            Rect::from_min_size(to, size),
        )
    })
}

/// Draws the aberration inspector: the nine panels of [`inspector_panels`],
/// each cut out of the preview tiles without scaling.
fn draw_inspector(
    painter: &egui::Painter,
    canvas: Rect,
    pixels: Vec2,
    tiles: &[(Rect, TextureHandle)],
) {
    let painter = painter.with_clip_rect(canvas);
    for (source, target) in inspector_panels(canvas, pixels) {
        for (bounds, handle) in tiles {
            // The tile in image pixels, and the part of the panel it covers.
            let tile = Rect::from_min_max(
                (bounds.min.to_vec2() * pixels).to_pos2(),
                (bounds.max.to_vec2() * pixels).to_pos2(),
            );
            let part = tile.intersect(source);
            if part.width() <= 0.0 || part.height() <= 0.0 {
                continue;
            }
            let uv = Rect::from_min_max(
                ((part.min - tile.min) / tile.size()).to_pos2(),
                ((part.max - tile.min) / tile.size()).to_pos2(),
            );
            let at = Rect::from_min_max(
                target.min + (part.min - source.min),
                target.min + (part.max - source.min),
            );
            painter.image(handle.id(), at, uv, Color32::WHITE);
        }
    }
}

/// Horizontal space kept free on each side of a 1:1 preview, so the canvas
/// color (red for discarded images) stays visible.
const ONE_TO_ONE_SIDE_MARGIN: f32 = 50.0;

/// The area a preview is drawn and clipped in: the whole canvas in fit mode,
/// minus [`ONE_TO_ONE_SIDE_MARGIN`] left and right in 1:1 mode.
fn preview_viewport(canvas: Rect, one_to_one: bool) -> Rect {
    if one_to_one {
        let margin = ONE_TO_ONE_SIDE_MARGIN.min(canvas.width() / 4.0);
        canvas.shrink2(Vec2::new(margin, 0.0))
    } else {
        canvas
    }
}

fn image_rect(
    viewport: Rect,
    pixels: Vec2,
    one_to_one: bool,
    focus: Option<[f32; 2]>,
) -> (Rect, Option<[f32; 2]>) {
    if !one_to_one {
        let scale = (viewport.width() / pixels.x).min(viewport.height() / pixels.y);
        return (
            Rect::from_center_size(viewport.center(), pixels * scale),
            focus,
        );
    }
    let mut focal = focus.map(|p| Vec2::new(p[0], p[1])).unwrap_or(pixels / 2.0);
    let half = viewport.size() / 2.0;
    for (f, size, extent) in [
        (&mut focal.x, pixels.x, half.x),
        (&mut focal.y, pixels.y, half.y),
    ] {
        *f = if extent * 2.0 >= size {
            size / 2.0
        } else {
            f.clamp(extent, size - extent)
        };
    }
    let min = viewport.center() - focal;
    (Rect::from_min_size(min, pixels), Some([focal.x, focal.y]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// createImageCache used by the tests (see AGENTS.md).
    const TEST_CREATE_IMAGE_CACHE: &str =
        "/Users/ring/devel/createImageCache/target/debug/createImageCache";

    fn test_options(directory: Option<PathBuf>) -> Options {
        Options {
            directory,
            create_image_cache: Some(PathBuf::from(TEST_CREATE_IMAGE_CACHE)),
        }
    }

    #[test]
    fn dark_workspace_keeps_actions_visible() {
        for size in [Vec2::new(900.0, 700.0), Vec2::new(1280.0, 900.0)] {
            let ctx = egui::Context::default();
            let mut app = App::new(&ctx, test_options(None));
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
            app.dataset = cache::load(&root, None, &AtomicBool::new(false)).unwrap();
            app.selected = Some(app.dataset.frames[0].path.clone());
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let mut output = None;
            for _ in 0..3 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                ));
            }
            assert_eq!(ctx.style().visuals.panel_fill, theme::SURFACE);
            let output = output.unwrap();
            for label in [
                "Open...",
                "Remote Open...",
                "Sync all",
                "Sync project",
                "Delete",
                "SHOW",
                "FRAMES",
            ] {
                let text = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.job.text == label => Some(text),
                    _ => None,
                });
                let text = text.unwrap_or_else(|| panic!("missing {label} at {size:?}"));
                assert!(
                    screen.contains_rect(text.galley.rect.translate(text.pos.to_vec2())),
                    "{label} is outside the viewport at {size:?}: {:?}",
                    text.galley.rect.translate(text.pos.to_vec2())
                );
            }
            let label_y = |label| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::epaint::Shape::Text(text) if text.galley.job.text == label => {
                            Some(text.pos.y)
                        }
                        _ => None,
                    })
                    .unwrap()
            };
            assert!(label_y("FRAMES") < label_y("SHOW"));
        }
    }

    #[test]
    fn progress_dialog_shows_current_file_and_progress() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let texts = |app: &mut App, dialog: ProgressDialog| -> Vec<String> {
            app.busy = true;
            app.progress_dialog = Some(dialog);
            let mut output = None;
            for _ in 0..2 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                ));
            }
            output
                .unwrap()
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => Some(text.galley.job.text.clone()),
                    _ => None,
                })
                .collect()
        };
        let expect = |texts: &[String], expected: &[&str]| {
            for expected in expected {
                assert!(
                    texts.iter().any(|t| t == expected),
                    "missing {expected:?} in {texts:?}"
                );
            }
        };

        let open = ProgressDialog {
            title: "Opening folder".into(),
            ..ProgressDialog::counted(
                "Loading previews",
                Path::new("dir/frame 01.jpg"),
                2,
                Some(8),
            )
        };
        let shown = texts(&mut app, open);
        expect(
            &shown,
            &[
                "Opening folder",
                "Loading previews  (3 of 8)",
                "frame 01.jpg",
                "25%",
            ],
        );

        // Sync project, step 3 of 4: the bar covers the whole sync, so two finished
        // steps plus 75 % of the third make (2 + 0.75) / 4.
        let stats = process::TransferStats {
            bytes: 3 * 1024,
            total_bytes: 4 * 1024,
            speed: 0.0,
            active: vec![("Abell 85/night 1.jpg".into(), 40)],
        };
        let local = Path::new("cache").join("speedy").join("Abell 85");
        let sync = ProgressDialog {
            title: "Syncing speedy / Abell 85".into(),
            ..ProgressDialog::sync(&remote::SyncProgress {
                step: 2,
                target: 0,
                targets: 1,
                datasource: None,
                local: &local,
                stats: Some(&stats),
            })
        };
        let shown = texts(&mut app, sync);
        expect(
            &shown,
            &[
                "Syncing speedy / Abell 85",
                "Step 3 of 4: Downloading missing previews",
                "Abell 85/night 1.jpg (40%)",
                // egui truncates: 68.75 % shows as 68 %.
                "68%",
            ],
        );
        // Sync all names the datasource. Before rclone reports, the bar stands at
        // the finished share: step 2, second of two datasources = 3 of 8 transfers.
        let local = Path::new("cache").join("speedy");
        let all = ProgressDialog {
            title: "Syncing all datasources".into(),
            ..ProgressDialog::sync(&remote::SyncProgress {
                step: 1,
                target: 1,
                targets: 2,
                datasource: Some("speedy"),
                local: &local,
                stats: None,
            })
        };
        assert_eq!(all.fraction, Some(3.0 / 8.0));
        assert_eq!(all.file, "Checking speedy");
        let shown = texts(&mut app, all);
        expect(
            &shown,
            &[
                "Syncing all datasources",
                "Step 2 of 4: Uploading own decisions · speedy (2 of 2)",
                "37%",
            ],
        );
        let last = ProgressDialog::sync(&remote::SyncProgress {
            step: 3,
            target: 1,
            targets: 2,
            datasource: Some("vst"),
            local: &local,
            stats: Some(&process::TransferStats {
                bytes: 10,
                total_bytes: 10,
                ..Default::default()
            }),
        });
        assert_eq!(last.fraction, Some(1.0));
        assert_eq!(
            ProgressDialog::counted("x", Path::new(""), 0, None).fraction,
            None
        );
        assert_eq!(
            ProgressDialog::counted("x", Path::new(""), 9, Some(8)).fraction,
            Some(1.0)
        );
    }

    #[test]
    fn one_to_one_previews_keep_side_margins_for_the_canvas_color() {
        let canvas = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(800.0, 600.0));
        assert_eq!(preview_viewport(canvas, false), canvas);
        let view = preview_viewport(canvas, true);
        assert_eq!(view.left(), 60.0);
        assert_eq!(view.right(), 760.0);
        assert_eq!((view.top(), view.bottom()), (20.0, 620.0));
        let (image, _) = image_rect(view, Vec2::new(3112.0, 2084.0), true, Some([0.0, 0.0]));
        // Clamped at the image's left edge, the image starts at the inner viewport.
        assert_eq!(image.left(), view.left());
        let narrow = Rect::from_min_size(Pos2::ZERO, Vec2::new(120.0, 100.0));
        assert_eq!(preview_viewport(narrow, true).width(), 60.0);
    }

    #[test]
    fn sync_project_only_accepts_project_directories_of_the_os_cache() {
        let cache = Path::new("cache-root");
        let project =
            project_in_cache(Some(cache), &cache.join("speedy").join("Abell 85")).unwrap();
        assert_eq!(
            (project.source.as_str(), project.name.as_str()),
            ("speedy", "Abell 85")
        );
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        for outside in [
            fixtures.join("speedy").join("Abell 85"),
            cache.join("speedy"),
            cache.join("speedy").join("Abell 85").join("nested"),
            Path::new("elsewhere").join("speedy").join("Abell 85"),
        ] {
            let error = project_in_cache(Some(cache), &outside).unwrap_err();
            assert!(
                format!("{error:#}").contains("only works on project directories"),
                "{outside:?}"
            );
        }
        assert!(project_in_cache(None, &cache.join("speedy").join("Abell 85")).is_err());
    }

    #[test]
    fn sync_all_with_nothing_open_keeps_the_empty_state() {
        if process::executable("rclone").is_err() {
            eprintln!("rclone not installed; skipping");
            return;
        }
        // A "remote" that is just a temporary directory, holding one project.
        let remote = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        std::fs::create_dir_all(remote.path().join("Abell 85")).unwrap();
        for entry in std::fs::read_dir(&fixture).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(
                    &path,
                    remote
                        .path()
                        .join("Abell 85")
                        .join(path.file_name().unwrap()),
                )
                .unwrap();
            }
        }
        let cache_root = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.cache_root = Some(cache_root.path().to_path_buf());
        app.config = Some(Config {
            datasources: [(
                "speedy".to_string(),
                config::Source {
                    enabled: true,
                    cache: remote.path().to_str().unwrap().into(),
                    images: remote.path().to_str().unwrap().into(),
                },
            )]
            .into(),
            last_dir: PathBuf::new(),
        });
        app.start(Action::Sync, &ctx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.busy {
            assert!(std::time::Instant::now() < deadline, "{}", app.activity);
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The previews were downloaded, but no target was opened.
        assert!(
            cache_root
                .path()
                .join("speedy/Abell 85")
                .read_dir()
                .unwrap()
                .count()
                >= 3
        );
        assert!(app.root.is_empty(), "{:?}", app.diagnostics);
        assert!(app.dataset.frames.is_empty());
        assert_eq!(app.activity, "Sync complete. Open a folder to review.");
    }

    #[test]
    fn remote_open_clones_once_counts_previews_and_opens_the_picked_project() {
        if process::executable("rclone").is_err() {
            eprintln!("rclone not installed; skipping");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote");
        for (file, bytes) in [
            ("speedy/Abell 85/a.jpg", &b"a"[..]),
            ("speedy/Abell 85/b.jpg", b"b"),
            ("speedy/Abell 85/c.jpg", b"c"),
            ("speedy/M 31/d.jpg", b"d"),
        ] {
            let path = remote.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let cache_root = temp.path().join("cache");
        // One decision already made locally for Abell 85; M 31 is fully decided.
        std::fs::create_dir_all(cache_root.join("speedy/Abell 85")).unwrap();
        std::fs::write(
            cache_root.join("speedy/Abell 85/status-review-test.json"),
            br#"{"x":{"status":"\u2714"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(cache_root.join("speedy/M 31")).unwrap();
        std::fs::write(
            cache_root.join("speedy/M 31/status-review-test.json"),
            br#"{"y":{"status":"\u2718"}}"#,
        )
        .unwrap();
        // A local-only project is not on the remote and not listed.
        std::fs::create_dir_all(cache_root.join("speedy/Local only")).unwrap();
        let source = |cache: &Path| config::Source {
            enabled: true,
            cache: cache.to_str().unwrap().into(),
            images: cache.to_str().unwrap().into(),
        };
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.cache_root = Some(cache_root.clone());
        app.config = Some(Config {
            datasources: [
                ("speedy".to_string(), source(&remote.join("speedy"))),
                ("broken".to_string(), source(&temp.path().join("nowhere"))),
                (
                    "disabled".to_string(),
                    config::Source {
                        enabled: false,
                        ..source(&remote)
                    },
                ),
            ]
            .into(),
            last_dir: PathBuf::new(),
        });
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        // `run` advances egui's clock by `dt` seconds per frame.
        let clock = std::cell::Cell::new(0.0);
        let run = |app: &mut App, events: Vec<egui::Event>, dt: f64| {
            clock.set(clock.get() + dt);
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    time: Some(clock.get()),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            )
        };
        let wait = |app: &mut App| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while app.busy {
                assert!(std::time::Instant::now() < deadline, "{}", app.activity);
                run(app, vec![], 0.01);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        app.remote_open(&ctx);
        let rows = app.clone_dialog.clone().unwrap();
        let names: Vec<_> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["broken", "speedy"]);
        assert!(rows.iter().all(|row| row.state == CloneState::Listing));
        wait(&mut app);
        assert!(app.clone_dialog.is_none());
        let tree = app
            .remote_tree
            .clone()
            .expect("tree opens despite a failed datasource");
        assert_eq!(tree.sources.len(), 2);
        assert!(tree.sources[0].projects.is_err());
        let speedy = tree.sources[1].projects.as_ref().unwrap();
        let counts: Vec<_> = speedy
            .iter()
            .map(|p| (p.name.as_str(), p.unprocessed.clone().unwrap()))
            .collect();
        assert_eq!(counts, [("Abell 85", 2), ("M 31", 0)]);
        assert!(cache_root.join("speedy/Abell 85/c.jpg").is_file());
        assert_eq!(app.cloned.keys().collect::<Vec<_>>(), ["speedy"]);
        assert!(app
            .diagnostics
            .iter()
            .any(|d| d.starts_with("Remote Open, broken")));

        // The tree: click selects, OK opens through Sync project.
        let find = |output: &egui::FullOutput, wanted: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.job.text == wanted => {
                        Some(text.pos + text.galley.rect.center().to_vec2())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {wanted:?}"))
        };
        let click = |pos: Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };
        // The datasources start collapsed; a click on a header expands it. A
        // failed clone is always expanded, so its error is visible.
        run(&mut app, vec![], 1.0);
        let output = run(&mut app, vec![], 1.0);
        assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::epaint::Shape::Text(text) if text.galley.job.text == "M 31")));
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::epaint::Shape::Text(text) if text.galley.job.text.starts_with("Clone failed"))));
        let broken = find(&output, "broken");
        run(&mut app, click(broken), 1.0);
        let output = run(&mut app, vec![], 1.0);
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::epaint::Shape::Text(text) if text.galley.job.text.starts_with("Clone failed"))));
        let header = find(&output, "speedy");
        run(&mut app, click(header), 1.0);
        let output = run(&mut app, vec![], 1.0);
        let row = find(&output, "M 31");
        run(&mut app, click(row), 1.0);
        let output = run(&mut app, vec![], 1.0);
        assert_eq!(
            app.remote_tree.as_ref().unwrap().selected,
            Some(remote::Project {
                source: "speedy".into(),
                name: "M 31".into()
            })
        );
        let ok = find(&output, "OK");
        run(&mut app, click(ok), 1.0);
        assert!(app.remote_tree.is_none());
        assert_eq!(
            app.progress_dialog.as_ref().map(|d| d.title.as_str()),
            Some("Syncing speedy / M 31")
        );
        wait(&mut app);

        // Second Remote Open: speedy was cloned this session and is skipped; only
        // the failed datasource is tried again. A double-click opens a project.
        app.remote_open(&ctx);
        let rows = app.clone_dialog.clone().unwrap();
        assert_eq!(rows[0].state, CloneState::Listing);
        assert_eq!(rows[1].state, CloneState::Skipped);
        wait(&mut app);
        // The tree remembers for the session: speedy is still expanded and the
        // last picked project is still selected.
        assert_eq!(
            app.remote_tree.as_ref().unwrap().selected,
            Some(remote::Project {
                source: "speedy".into(),
                name: "M 31".into()
            })
        );
        run(&mut app, vec![], 1.0);
        let output = run(&mut app, vec![], 1.0);
        let row = find(&output, "Abell 85");
        run(&mut app, click(row), 1.0);
        run(&mut app, click(row), 0.1);
        assert!(app.remote_tree.is_none());
        assert_eq!(
            app.progress_dialog.as_ref().map(|d| d.title.as_str()),
            Some("Syncing speedy / Abell 85")
        );
        wait(&mut app);
    }

    #[test]
    fn remote_tree_is_navigated_with_up_down_enter_and_escape() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.cache_root = Some(PathBuf::from("no-such-cache"));
        let project = |name: &str| TreeProject {
            name: name.into(),
            unprocessed: Ok(1),
        };
        let open = || {
            Some(RemoteTree {
                sources: vec![
                    TreeSource {
                        name: "speedy".into(),
                        projects: Ok(vec![project("Abell 85"), project("M 31")]),
                    },
                    TreeSource {
                        name: "broken".into(),
                        projects: Err("unreachable".into()),
                    },
                    TreeSource {
                        name: "vst".into(),
                        projects: Ok(vec![project("IC 5070")]),
                    },
                ],
                ..Default::default()
            })
        };
        app.remote_memory.expanded = ["speedy", "vst"].map(String::from).into();
        let press = |app: &mut App, keys: &[Key]| {
            let events = keys
                .iter()
                .map(|key| egui::Event::Key {
                    key: *key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                })
                .collect();
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
        };
        let selected = |app: &App| {
            app.remote_tree
                .as_ref()
                .and_then(|tree| tree.selected.clone())
                .map(|project| format!("{}/{}", project.source, project.name))
        };
        app.remote_tree = open();
        press(&mut app, &[]);
        press(&mut app, &[Key::ArrowDown]);
        assert_eq!(selected(&app).as_deref(), Some("speedy/Abell 85"));
        // Several presses in one frame all count; the failed datasource has no rows.
        press(&mut app, &[Key::ArrowDown, Key::ArrowDown]);
        assert_eq!(selected(&app).as_deref(), Some("vst/IC 5070"));
        press(&mut app, &[Key::ArrowDown]);
        assert_eq!(selected(&app).as_deref(), Some("vst/IC 5070"));
        press(&mut app, &[Key::ArrowUp]);
        assert_eq!(selected(&app).as_deref(), Some("speedy/M 31"));
        // Escape closes the tree without opening anything.
        press(&mut app, &[Key::Escape]);
        assert!(app.remote_tree.is_none());
        assert!(!app.busy);
        // Enter opens the selected project through Sync project.
        app.remote_tree = open();
        press(&mut app, &[]);
        press(&mut app, &[Key::ArrowDown, Key::Enter]);
        assert!(app.remote_tree.is_none());
        assert_eq!(
            app.progress_dialog.as_ref().map(|d| d.title.as_str()),
            Some("Syncing speedy / Abell 85")
        );
    }

    #[test]
    fn remote_tree_reopens_at_the_remembered_scroll_position() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.cache_root = Some(PathBuf::from("no-such-cache"));
        let sources = vec![TreeSource {
            name: "speedy".into(),
            projects: Ok((0..40)
                .map(|i| TreeProject {
                    name: format!("Project {i:02}"),
                    unprocessed: Ok(0),
                })
                .collect()),
        }];
        app.remote_memory.expanded = ["speedy".to_string()].into();
        app.remote_memory.offset = 120.0;
        app.remote_tree = Some(RemoteTree::open(sources, &app.remote_memory));
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        for _ in 0..3 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
        }
        assert!(app.remote_tree.is_some());
        assert_eq!(app.remote_memory.offset, 120.0);
    }

    #[test]
    fn remote_tree_dialog_fits_the_window_and_grows_on_tall_ones() {
        let ctx = egui::Context::default();
        // (title top, OK bottom) of the tree dialog on a window of this height.
        let layout = |height: f32| -> (f32, f32) {
            let mut app = App::new(&ctx, test_options(None));
            app.remote_tree = Some(RemoteTree {
                sources: vec![TreeSource {
                    name: "speedy".into(),
                    projects: Ok(vec![TreeProject {
                        name: "M 31".into(),
                        unprocessed: Ok(1),
                    }]),
                }],
                ..Default::default()
            });
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, height));
            let mut output = None;
            for _ in 0..3 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                ));
            }
            let rect = |wanted: &str| {
                output
                    .as_ref()
                    .unwrap()
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::epaint::Shape::Text(text) if text.galley.job.text == wanted => {
                            Some(text.galley.rect.translate(text.pos.to_vec2()))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing {wanted:?}"))
            };
            (rect("Remote projects").top(), rect("OK").bottom())
        };
        let (top, ok) = layout(900.0);
        assert!(
            top >= 0.0 && ok <= 900.0 - REMOTE_DIALOG_SCREEN_GAP,
            "{top} {ok}"
        );
        // A tall window shows the full area: 14 filter rows of 30 px more than
        // the 900 px window could.
        let (top, ok) = layout(2000.0);
        let full = ok - top;
        assert!(full > 900.0, "{full}");
        assert!(ok <= 2000.0);
    }

    #[test]
    fn remote_tree_shows_statistics_of_the_selected_project() {
        let cache_root = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        for (from, to) in [
            ("speedy/Abell 85", "speedy/Abell 85"),
            ("vst/Collinder 69", "vst/Collinder 69"),
            ("speedy/Abell 85", "speedy/Broken"),
        ] {
            let target = cache_root.path().join(to);
            std::fs::create_dir_all(&target).unwrap();
            for entry in std::fs::read_dir(fixtures.join(from)).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|ext| ext == "jpg") {
                    std::fs::copy(&path, target.join(path.file_name().unwrap())).unwrap();
                }
            }
        }
        // Abell 85: one of three 600 s frames discarded.
        let abell = cache_root.path().join("speedy/Abell 85");
        let key = cache::load(&abell, None, &AtomicBool::new(false))
            .unwrap()
            .frames[0]
            .key
            .clone()
            .unwrap();
        std::fs::write(
            abell.join("status-review-test.json"),
            serde_json::to_vec(&serde_json::json!({ key: {"status": "\u{2718}"} })).unwrap(),
        )
        .unwrap();
        std::fs::write(
            cache_root
                .path()
                .join("speedy/Broken/status-review-test.json"),
            b"not json",
        )
        .unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.cache_root = Some(cache_root.path().to_path_buf());
        let project = |name: &str, unprocessed| TreeProject {
            name: name.into(),
            unprocessed: Ok(unprocessed),
        };
        app.remote_tree = Some(RemoteTree {
            sources: vec![
                TreeSource {
                    name: "speedy".into(),
                    projects: Ok(vec![project("Abell 85", 99), project("Broken", 1)]),
                },
                TreeSource {
                    name: "vst".into(),
                    projects: Ok(vec![project("Collinder 69", 5)]),
                },
            ],
            ..Default::default()
        });
        app.remote_memory.expanded = ["speedy", "vst"].map(String::from).into();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let clock = std::cell::Cell::new(0.0);
        let render = |app: &mut App, events: Vec<egui::Event>| {
            clock.set(clock.get() + 1.0);
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    time: Some(clock.get()),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => Some((
                        text.galley.job.text.clone(),
                        text.pos + text.galley.rect.center().to_vec2(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let at = |texts: &[(String, Pos2)], wanted: &str| {
            texts
                .iter()
                .find(|(text, _)| text == wanted)
                .map(|(_, pos)| *pos)
                .unwrap_or_else(|| panic!("missing {wanted:?} in {texts:?}"))
        };
        let click = |pos: Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };
        let wait = |app: &mut App, wanted: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let texts = render(app, vec![]);
                if texts.iter().any(|(text, _)| text.starts_with(wanted)) {
                    return texts;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{wanted:?}: {texts:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        render(&mut app, vec![]);
        let texts = render(&mut app, vec![]);
        at(&texts, "Select a project to see its statistics");
        let ok_before = at(&texts, "OK");
        // Select Collinder 69, then Abell 85 before Collinder's numbers can matter:
        // only the selected project's statistics are shown.
        render(&mut app, click(at(&texts, "Collinder 69")));
        render(&mut app, click(at(&texts, "Abell 85")));
        let texts = wait(&mut app, "2 new");
        at(&texts, "speedy / Abell 85");
        at(&texts, "2 new (without your decision)");
        at(&texts, "00:20");
        let total = at(&texts, "Total");
        assert!(texts
            .iter()
            .any(|(text, pos)| text == "2" && (pos.y - total.y).abs() < 2.0));
        // The exact count replaced the tree's estimate of 99.
        assert!(!texts.iter().any(|(text, _)| text == "99"));
        // The tree and the buttons keep their place.
        assert_eq!(at(&texts, "OK"), ok_before);
        // A broken status file shows its error in the area.
        render(&mut app, click(at(&texts, "Broken")));
        let texts = wait(&mut app, "parsing");
        at(&texts, "speedy / Broken");
        assert_eq!(at(&texts, "OK"), ok_before);
        // Closing the tree forgets the statistics.
        render(&mut app, click(at(&texts, "Cancel")));
        assert!(app.remote_tree.is_none());
        assert!(app.stats.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn delete_removes_only_confirmed_fits_originals_of_a_fits_open() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test/speedy/Abell 85/ATR2600M_Lacerta FN1506c_Sii_100_600.00_2025-12-07_22-50-44_0.00°C_High Conversion Gain.jpg");
        let base = serde_json::Value::Object(cache::metadata(&fixture).unwrap());
        let lights = tempfile::tempdir().unwrap();
        let cache_root = tempfile::tempdir().unwrap();
        let project = cache_root.path().join("speedy").join("Abell 85");
        // Three FITS frames with complete previews; distinct exposure times give
        // distinct status keys.
        for (index, name) in ["one", "two", "three"].iter().enumerate() {
            std::fs::write(
                lights.path().join(format!("{name}.fits")),
                vec![7u8; 100 + index],
            )
            .unwrap();
            let mut metadata = base.clone();
            metadata["Alias"] = "speedy".into();
            metadata["ExposureStart"] = format!("2025-12-07 22:5{index}:00").into();
            retagged_fixture(&fixture, &project.join(format!("{name}.jpg")), &metadata);
        }
        let tools = tempfile::tempdir().unwrap();
        let program = tools.path().join("createImageCache");
        std::fs::write(
            &program,
            "#!/bin/sh\n[ \"$3\" = --detect-alias-object ] && echo 'speedy/Abell 85'\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(
            &ctx,
            Options {
                directory: None,
                create_image_cache: Some(program),
            },
        );
        app.user = Some("review-test".into());
        app.config = None;
        app.cache_root = Some(cache_root.path().to_path_buf());
        let wait = |app: &mut App| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.busy {
                assert!(std::time::Instant::now() < deadline, "{}", app.activity);
                let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        open_and_wait(&mut app, &ctx, lights.path());
        assert_eq!(app.dataset.frames.len(), 3);
        for frame in &app.dataset.frames {
            let stem = frame.path.file_stem().unwrap().to_owned();
            assert_eq!(
                frame
                    .original
                    .as_deref()
                    .map(|p| p.file_stem().unwrap().to_owned()),
                Some(stem)
            );
        }
        // Nothing discarded yet: nothing to delete.
        assert!(app.delete_candidates().is_empty());
        // Discard "one" and "two" and save them.
        let index = |app: &App, name: &str| {
            app.dataset
                .frames
                .iter()
                .position(|f| f.path.file_stem().unwrap() == name)
                .unwrap()
        };
        for name in ["one", "two"] {
            let i = index(&app, name);
            app.selected = Some(app.dataset.frames[i].path.clone());
            app.decide(true, 0);
        }
        app.start(Action::Save, &ctx);
        wait(&mut app);
        assert_eq!(app.delete_candidates().len(), 2);
        // "two" turned into a symbolic link: it is never deleted.
        let two = lights.path().join("two.fits");
        let elsewhere = tools.path().join("elsewhere.fits");
        std::fs::rename(&two, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &two).unwrap();
        app.start(Action::PrepareDelete(app.delete_candidates()), &ctx);
        wait(&mut app);
        let plan = app.delete_plan.clone().expect("confirmation");
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.files[0].original, lights.path().join("one.fits"));
        assert_eq!(plan.files[0].size, 100);
        assert_eq!(plan.problems.len(), 1);
        // What stays: "two" (skipped symlink) and "three" (kept); all three
        // fixture copies are Sii 600 s, so one group of 2 files, 20 minutes.
        let remaining = remaining_after_delete(&app.dataset.frames, &plan);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].count, 2);
        assert_eq!(
            model::hours_minutes(model::integration_seconds(&remaining)),
            "00:20"
        );
        // Confirm through the dialog's button.
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let render = |app: &mut App, events: Vec<egui::Event>| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            )
        };
        render(&mut app, vec![]);
        let output = render(&mut app, vec![]);
        assert!(
            output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::epaint::Shape::Text(text) if text.galley.job.text == "REMAINING AFTER DELETION"))
        );
        let button = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.job.text == "Delete 1 files" => {
                    Some(text.pos + text.galley.rect.center().to_vec2())
                }
                _ => None,
            })
            .expect("delete button");
        render(
            &mut app,
            vec![
                egui::Event::PointerMoved(button),
                egui::Event::PointerButton {
                    pos: button,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos: button,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        wait(&mut app);
        assert!(!lights.path().join("one.fits").exists());
        assert!(elsewhere.exists() && two.exists());
        assert!(lights.path().join("three.fits").exists());
        // Previews and decisions are kept; the deleted frame has no original any more.
        assert!(project.join("one.jpg").exists());
        let one = index(&app, "one");
        assert_eq!(app.dataset.frames[one].own, Decision::Discarded);
        assert_eq!(app.dataset.frames[one].original, None);
        let saved = std::fs::read_to_string(project.join("status-review-test.json")).unwrap();
        assert_eq!(saved.matches('\u{2718}').count(), 2);

        // A target opened from the cache, not its FITS folder, has no originals.
        open_and_wait(&mut app, &ctx, &project);
        assert!(app.dataset.frames.iter().all(|f| f.original.is_none()));
        assert!(app.delete_candidates().is_empty());
    }

    #[test]
    fn sync_project_is_refused_for_the_supplied_test_tree() {
        // Even with a configuration, a project opened from test/ is never synced.
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        let cache_root = tempfile::tempdir().unwrap();
        app.cache_root = Some(cache_root.path().to_path_buf());
        app.config = Some(Config {
            datasources: Default::default(),
            last_dir: PathBuf::new(),
        });
        let local = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        app.start(
            Action::SyncProject(project_from_path(&local).unwrap(), local.clone()),
            &ctx,
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.busy {
            assert!(std::time::Instant::now() < deadline, "{}", app.activity);
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            app.diagnostics
                .iter()
                .any(|d| d.contains("only works on project directories")),
            "{:?}",
            app.diagnostics
        );
    }

    #[test]
    fn logical_point_zoom_and_clamping() {
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
        let pixels = Vec2::new(2400.0, 1600.0);
        let (fit, _) = image_rect(viewport, pixels, false, None);
        assert_eq!(fit.width(), 400.0);
        let (zoom, focus) = image_rect(viewport, pixels, true, Some([0.0, 1600.0]));
        assert_eq!(zoom.size(), pixels);
        assert_eq!(focus, Some([200.0, 1450.0]));
        assert_eq!(zoom.left(), 0.0);
        assert_eq!(zoom.bottom(), 300.0);
    }

    #[test]
    fn logical_point_zoom_centers_focus_and_small_images() {
        let viewport = Rect::from_min_size(Pos2::new(50.0, 100.0), Vec2::new(400.0, 300.0));
        let pixels = Vec2::new(2400.0, 1600.0);
        let (zoom, focus) = image_rect(viewport, pixels, true, Some([900.0, 600.0]));
        assert_eq!(zoom.min + Vec2::new(900.0, 600.0), viewport.center());
        assert_eq!(focus, Some([900.0, 600.0]));

        let small = Vec2::new(200.0, 100.0);
        let (zoom, focus) = image_rect(viewport, small, true, Some([0.0, 100.0]));
        assert_eq!(zoom.size(), small);
        assert_eq!(zoom.center(), viewport.center());
        assert_eq!(focus, Some([100.0, 50.0]));
    }

    #[test]
    fn headless_gui_loads_supplied_previews_and_decodes_selection() {
        let ctx = egui::Context::default();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        let mut app = App::new(&ctx, test_options(Some(root)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.busy || app.textures.is_empty() {
            assert!(std::time::Instant::now() < deadline, "{}", app.activity);
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0))),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The whole fixture root holds three objects; only the first one loads.
        assert_eq!(app.dataset.frames.len(), 5);
        // The filter preset depends on this user's status file in test/.
        let new = app
            .dataset
            .frames
            .iter()
            .filter(|f| f.own == Decision::New)
            .count();
        assert_eq!(app.filter, preset_filter(&app.dataset.frames));
        assert_eq!(app.visible().len(), if new > 0 { new } else { 5 });
        assert!(app
            .dataset
            .frames
            .iter()
            .all(|frame| frame.text("Object") == "NGC 2467"));
        assert_eq!(app.dataset.statuses.len(), 1);
        assert!(app.selected.is_some());
        assert!(app.dataset.statuses.values().all(|s| !s.dirty));
    }

    #[test]
    fn missing_configuration_is_reported_in_diagnostics_at_startup() {
        let ctx = egui::Context::default();
        let app = App::new(&ctx, test_options(None));
        // The test executable has no rBlink.json beside it or two levels above.
        let executable = std::env::current_exe().unwrap();
        if config::locate(&executable).is_ok() {
            return;
        }
        assert!(app.config.is_none());
        let message = app
            .diagnostics
            .iter()
            .find(|d| d.starts_with("rBlink.json not found (searched "))
            .unwrap_or_else(|| panic!("{:?}", app.diagnostics));
        for candidate in config::candidates(&executable) {
            assert!(message.contains(&candidate.display().to_string()));
        }
        assert!(app.unseen_diagnostics >= 1);
        assert!(!app.show_diagnostics);
        assert!(
            app.activity.starts_with("rBlink.json not found"),
            "{}",
            app.activity
        );
    }

    #[test]
    fn diagnostics_do_not_open_the_window_or_steal_table_focus() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        app.dataset = cache::load(&root, None, &AtomicBool::new(false)).unwrap();
        for frame in &mut app.dataset.frames {
            frame.writable = true;
        }
        app.selected = Some(app.dataset.frames[0].path.clone());
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        app.table_focused = true;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("review-table-focus")));
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        app.unseen_diagnostics = 0;
        let before = app.diagnostics.len();
        app.error("example.jpg: unsupported preview\nsecond line");
        assert!(!app.show_diagnostics);
        assert_eq!(app.unseen_diagnostics, 1);
        assert_eq!(app.diagnostics.len(), before + 1);
        assert_eq!(app.activity, "example.jpg: unsupported preview");
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        assert_eq!(app.selected, Some(app.dataset.frames[1].path.clone()));
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(egui::Id::new("review-table-focus"))
        );
        app.show_diagnostics = true;
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        assert_eq!(app.unseen_diagnostics, 0);
        // Closing the window (or clicking any button) can leave egui focus on
        // another widget; review keys must still reach the table.
        app.show_diagnostics = false;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("diagnostics-close")));
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::ArrowUp,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        assert_eq!(app.selected, Some(app.dataset.frames[0].path.clone()));
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(egui::Id::new("review-table-focus"))
        );
    }

    #[test]
    fn up_down_navigate_over_read_only_frames_without_changing_decisions() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        let mut names: Vec<_> = std::fs::read_dir(&source)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jpg"))
            .collect();
        names.sort();
        for path in &names {
            std::fs::copy(path, temp.path().join(path.file_name().unwrap())).unwrap();
        }
        // A second preview of the first exposure gives two frames the same status key,
        // as when a cache holds two naming variants of one FITS file.
        std::fs::copy(&names[0], temp.path().join("duplicate variant.jpg")).unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        assert_eq!(app.dataset.frames.len(), 4);
        let read_only: Vec<bool> = app.dataset.frames.iter().map(|f| !f.writable).collect();
        assert_eq!(read_only.iter().filter(|r| **r).count(), 2);
        let first = read_only.iter().position(|r| *r).unwrap();
        app.selected = Some(app.dataset.frames[first].path.clone());
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        app.table_focused = true;
        let diagnostics = app.diagnostics.len();
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        assert_eq!(
            app.selected,
            Some(app.dataset.frames[first + 1].path.clone())
        );
        assert_eq!(app.dataset.frames[first].own, Decision::New);
        assert!(app.dataset.statuses.values().all(|s| !s.dirty));
        assert_eq!(app.diagnostics.len(), diagnostics);
        assert!(app.activity.starts_with("Decision not changed"));
        app.selected = Some(app.dataset.frames[first].path.clone());
        app.decide(true, 0);
        assert_eq!(app.dataset.frames[first].own, Decision::New);
    }

    #[test]
    fn info_panel_shows_frames_and_hints_then_statistics_beside_availability() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        // Tall enough that the info panel does not need to scroll.
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 2000.0));
        let render = |app: &mut App| {
            let mut output = None;
            for _ in 0..3 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                ));
            }
            output
                .unwrap()
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => Some((
                        text.galley.job.text.clone(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let find = |texts: &[(String, Rect)], wanted: &str| {
            texts
                .iter()
                .find(|(text, _)| text.starts_with(wanted))
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("missing {wanted:?}"))
        };
        let empty = render(&mut app);
        find(&empty, "Target availability");
        find(&empty, "No target or site coordinates in the metadata");

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/vst/Collinder 69");
        app.dataset = cache::load(&root, None, &AtomicBool::new(false)).unwrap();
        let place = app.target_place().unwrap();
        assert!((place.longitude - -99.382_222).abs() < 1e-5);
        assert!((place.ra - 15.0 * (5.0 + 39.0 / 60.0 + 4.0 / 3600.0)).abs() < 1e-6);
        let texts = render(&mut app);
        let heading = find(&texts, "Target availability");
        let integration = find(&texts, "Integration");
        let caption = find(&texts, "Site time UTC-7 (estimated from longitude)");
        let hints = find(&texts, "X  Keep / discard");
        assert!(
            texts
                .iter()
                .any(|(text, _)| text.starts_with("Highest after sunset")
                    || text.starts_with("Below"))
        );
        // The frame count also names the date of the latest frame.
        assert!(
            texts
                .iter()
                .any(|(text, _)| text.ends_with("total · last frame 2026-11-30")),
            "{texts:?}"
        );
        // Row 1: frame counts left, key hints right.
        let frames = find(&texts, "FRAMES");
        let up = find(&texts, "Up / Down  Review");
        assert!(
            hints.left() > frames.right() + 100.0,
            "{hints:?} {frames:?}"
        );
        assert!((up.top() - frames.top()).abs() < 4.0, "{up:?} {frames:?}");
        // Row 2: statistics left, target availability right, side by side.
        let table = find(&texts, "Total");
        let statistics = find(&texts, "NOT DISCARDED");
        assert!(statistics.top() > hints.bottom());
        assert!(heading.left() > table.right(), "{heading:?} {table:?}");
        assert!(
            (heading.top() - statistics.top()).abs() < 4.0,
            "{heading:?} {statistics:?}"
        );
        assert!(heading.bottom() < caption.top());
        // Below both: the frame-quality area.
        let quality = find(&texts, "FRAME QUALITY");
        assert!(integration.bottom() < quality.top() && caption.bottom() < quality.top());
        assert!(screen.contains_rect(hints), "{hints:?}");
        // The night is cached and reused for the same target.
        let night = app.night.clone().unwrap();
        render(&mut app);
        assert_eq!(app.night.as_ref(), Some(&night));
    }

    #[test]
    fn a_new_target_selects_new_or_not_discarded_and_reopening_keeps_the_filter() {
        let temp = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        for project in ["speedy/Abell 85", "vst/Collinder 69"] {
            let target = temp.path().join(project);
            std::fs::create_dir_all(&target).unwrap();
            for entry in std::fs::read_dir(fixtures.join(project)).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|ext| ext == "jpg") {
                    std::fs::copy(&path, target.join(path.file_name().unwrap())).unwrap();
                }
            }
        }
        let abell = temp.path().join("speedy/Abell 85");
        let collinder = temp.path().join("vst/Collinder 69");
        // Abell 85: every preview decided. Collinder 69: no decisions.
        let decided: serde_json::Map<String, serde_json::Value> =
            cache::load(&abell, None, &AtomicBool::new(false))
                .unwrap()
                .frames
                .iter()
                .map(|f| {
                    (
                        f.key.clone().unwrap(),
                        serde_json::json!({"status": "\u{2718}"}),
                    )
                })
                .collect();
        std::fs::write(
            abell.join("status-review-test.json"),
            serde_json::to_vec(&decided).unwrap(),
        )
        .unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.config = None;
        open_and_wait(&mut app, &ctx, &collinder);
        assert!(app.filter == Filter::New);
        assert_eq!(app.visible().len(), 5);
        open_and_wait(&mut app, &ctx, &abell);
        assert!(app.filter == Filter::NotDiscarded);
        // All discarded: the list is empty and nothing is selected.
        assert!(app.visible().is_empty());
        assert_eq!(app.selected, None);
        // Loading the same target again keeps the user's filter.
        app.set_filter(Filter::All);
        open_and_wait(&mut app, &ctx, &abell);
        assert!(app.filter == Filter::All);
        assert_eq!(preset_filter(&[]), Filter::NotDiscarded);
    }

    #[test]
    fn decisions_keep_the_filtered_list_until_the_filter_changes() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/vst/Collinder 69");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        assert_eq!(app.dataset.frames.len(), 5);
        let key = |key| egui::RawInput {
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        app.set_filter(Filter::New);
        app.selected = Some(app.dataset.frames[0].path.clone());
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        app.table_focused = true;
        let path = |app: &App, index: usize| Some(app.dataset.frames[index].path.clone());
        // Down marks each frame kept and moves on; no frame leaves the New list.
        for step in 1..5 {
            let _ = ctx.run(key(Key::ArrowDown), |ctx| app.show(ctx));
            assert_eq!(app.visible().len(), 5);
            assert_eq!(app.selected, path(&app, step));
        }
        assert_eq!(app.dataset.frames[4].own, Decision::New);
        // Up marks the last frame kept too and walks back over frames that are no
        // longer new.
        let _ = ctx.run(key(Key::ArrowUp), |ctx| app.show(ctx));
        assert_eq!(app.dataset.frames[4].own, Decision::Kept);
        assert_eq!(app.selected, path(&app, 3));
        // X discards without removing the frame either.
        let _ = ctx.run(key(Key::X), |ctx| app.show(ctx));
        assert_eq!(app.dataset.frames[3].own, Decision::Discarded);
        assert_eq!(app.visible().len(), 5);
        // Only a filter change recalculates the list: nothing is new any more.
        app.set_filter(Filter::New);
        assert!(app.visible().is_empty());
        assert_eq!(app.selected, None);
        app.set_filter(Filter::Discarded);
        assert_eq!(app.visible(), vec![3]);
        let _ = ctx.run(key(Key::X), |ctx| app.show(ctx));
        assert_eq!(app.dataset.frames[3].own, Decision::Kept);
        assert_eq!(app.visible(), vec![3]);
        app.set_filter(Filter::Discarded);
        assert!(app.visible().is_empty());
    }

    #[test]
    fn unsaved_decisions_are_saved_automatically_after_a_minute_of_idle_time() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.config = None;
        open_and_wait(&mut app, &ctx, temp.path());
        let file = temp.path().join("status-review-test.json");
        let frame = |app: &mut App| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        };
        let wait = |app: &mut App| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                frame(app);
                if !app.busy {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let ago = |seconds| std::time::Instant::now() - std::time::Duration::from_secs(seconds);
        app.selected = Some(app.dataset.frames[0].path.clone());
        app.decide(true, 0);
        frame(&mut app);
        assert!(app.dirty_since.is_some());
        // Not yet a minute: nothing is written.
        app.last_input = ago(10);
        frame(&mut app);
        assert!(!app.busy && !file.exists());
        // A minute old, but the user just pressed a key: still waiting.
        app.dirty_since = Some(ago(61));
        app.last_input = std::time::Instant::now();
        frame(&mut app);
        assert!(!app.busy && !file.exists());
        // A minute old and idle: saved, and the status line says so.
        app.last_input = ago(5);
        frame(&mut app);
        assert!(app.busy);
        wait(&mut app);
        assert!(file.exists());
        assert_eq!(app.activity, "Decisions saved automatically.");
        assert!(app.dataset.statuses.values().all(|s| !s.dirty));
        assert_eq!(app.dirty_since, None);
        // Another program changes the file: the autosave merges into it and
        // reports that once.
        app.selected = Some(app.dataset.frames[1].path.clone());
        app.decide(true, 0);
        std::fs::write(&file, br#"{"external":{"status":"\u2714"}}"#).unwrap();
        frame(&mut app);
        app.dirty_since = Some(ago(61));
        app.last_input = ago(5);
        let diagnostics = app.diagnostics.len();
        frame(&mut app);
        wait(&mut app);
        assert!(!app.autosave_paused);
        assert_eq!(app.diagnostics.len(), diagnostics + 1);
        assert!(app.diagnostics.last().unwrap().contains("merged"));
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved.as_object().unwrap().len(), 2, "{saved}");
        // A failing autosave (the changed file is not valid JSON) is reported
        // once and then paused until the next decision.
        app.decide(true, 0);
        std::fs::write(&file, b"broken").unwrap();
        frame(&mut app);
        app.dirty_since = Some(ago(61));
        app.last_input = ago(5);
        let diagnostics = app.diagnostics.len();
        frame(&mut app);
        wait(&mut app);
        assert!(app.autosave_paused);
        assert_eq!(app.diagnostics.len(), diagnostics + 1);
        assert!(app
            .diagnostics
            .last()
            .unwrap()
            .starts_with("Automatic save failed"));
        frame(&mut app);
        assert!(!app.busy, "no retry while paused");
        assert_eq!(app.diagnostics.len(), diagnostics + 1);
        app.decide(true, 0);
        assert!(!app.autosave_paused);
    }

    #[test]
    fn the_frames_area_keeps_its_height_when_decisions_are_saved() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        app.selected = Some(app.dataset.frames[0].path.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        // Top of the statistics heading below the frames area.
        let statistics_top = |app: &mut App| {
            let mut top = None;
            for _ in 0..2 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                );
                top = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.job.text == "NOT DISCARDED" => {
                        Some(text.pos.y)
                    }
                    _ => None,
                });
            }
            top.unwrap()
        };
        let clean = statistics_top(&mut app);
        app.decide(true, 0);
        assert!(app.dataset.statuses.values().any(|s| s.dirty));
        assert_eq!(statistics_top(&mut app), clean);
        status::save(&mut app.dataset.statuses, Some("review-test")).unwrap();
        assert_eq!(statistics_top(&mut app), clean);
    }

    #[test]
    fn statistics_highlight_the_selected_group_and_a_click_shows_its_first_frame() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/vst/Collinder 69");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        app.set_filter(Filter::All);
        let group = |app: &App, filter: &str| -> Vec<PathBuf> {
            app.dataset
                .frames
                .iter()
                .filter(|f| f.text("FilterName") == filter)
                .map(|f| f.path.clone())
                .collect()
        };
        let (oiii, red) = (group(&app, "Oiii"), group(&app, "R"));
        assert_eq!((oiii.len(), red.len()), (2, 2));
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 2000.0));
        let clock = std::cell::Cell::new(0.0);
        // (statistics row positions by filter name, y of the highlight, if any)
        let render = |app: &mut App, events: Vec<egui::Event>, dt: f64| {
            clock.set(clock.get() + dt);
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    time: Some(clock.get()),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            let mut rows = std::collections::BTreeMap::new();
            let mut highlight = None;
            for shape in &output.shapes {
                match &shape.shape {
                    // The statistics table is in the info panel, right of x = 730.
                    egui::epaint::Shape::Text(text)
                        if text.pos.x > 730.0
                            && ["HaOiii", "Oiii", "R", "Total"]
                                .contains(&text.galley.job.text.as_str()) =>
                    {
                        rows.insert(
                            text.galley.job.text.clone(),
                            text.galley.rect.translate(text.pos.to_vec2()).center(),
                        );
                    }
                    egui::epaint::Shape::Rect(rect) if rect.fill == theme::ACTIVE_ROW => {
                        highlight = Some(rect.rect.center().y);
                    }
                    _ => {}
                }
            }
            (rows, highlight)
        };
        let click = |pos: Pos2| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };
        // No selection: no highlight. Then the row of the selected frame is lit.
        app.selected = None;
        render(&mut app, vec![], 1.0);
        assert_eq!(render(&mut app, vec![], 1.0).1, None);
        app.selected = Some(red[1].clone());
        render(&mut app, vec![], 1.0);
        let (rows, highlight) = render(&mut app, vec![], 1.0);
        assert!(
            (highlight.unwrap() - rows["R"].y).abs() < 3.0,
            "{highlight:?} {rows:?}"
        );
        app.selected = Some(oiii[1].clone());
        let (rows, highlight) = render(&mut app, vec![], 1.0);
        assert!(
            (highlight.unwrap() - rows["Oiii"].y).abs() < 3.0,
            "{highlight:?} {rows:?}"
        );
        // A click on a row: the first frame of its group in grid order, even if
        // it was decided, and the grid scrolls to it.
        app.selected = Some(oiii[1].clone());
        app.decide(true, 0);
        app.selected = Some(red[1].clone());
        app.scroll_to_selected = false;
        let (rows, _) = render(&mut app, vec![], 1.0);
        let pos = rows["Oiii"];
        render(&mut app, click(pos), 1.0);
        assert_eq!(app.selected, Some(oiii[0].clone()));
        assert!(app.scroll_to_selected);
        assert!(app.filter == Filter::All);
        // Also on the row that is already active: back to its first frame.
        app.selected = Some(oiii[1].clone());
        render(&mut app, vec![], 1.0);
        render(&mut app, click(pos), 1.0);
        assert_eq!(app.selected, Some(oiii[0].clone()));
        // The Total row does nothing.
        app.selected = Some(red[1].clone());
        let (rows, _) = render(&mut app, vec![], 1.0);
        render(&mut app, click(rows["Total"]), 1.0);
        assert_eq!(app.selected, Some(red[1].clone()));
        // Anywhere on the row counts, also where there is no text: right of the
        // short filter name "R", inside its (wider) column.
        app.selected = Some(oiii[1].clone());
        let (rows, _) = render(&mut app, vec![], 1.0);
        let empty = rows["R"] + Vec2::new(22.0, 0.0);
        render(&mut app, click(empty), 1.0);
        assert_eq!(app.selected, Some(red[0].clone()));
        // Under New, a group without new frames switches to the filter that shows it.
        for path in &oiii {
            app.selected = Some(path.clone());
            app.decide(true, 0);
            app.decide(true, 0);
        }
        app.set_filter(Filter::New);
        assert!(!app.visible().is_empty());
        let (rows, _) = render(&mut app, vec![], 1.0);
        let pos = rows["Oiii"];
        render(&mut app, click(pos), 1.0);
        assert!(app.filter == Filter::NotDiscarded);
        assert_eq!(app.selected, Some(oiii[0].clone()));
    }

    #[test]
    fn quality_graphs_show_only_the_selected_frames_group() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/vst/Collinder 69");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        let of = |app: &App, filter: &str| -> Vec<PathBuf> {
            app.dataset
                .frames
                .iter()
                .filter(|f| f.text("FilterName") == filter)
                .map(|f| f.path.clone())
                .collect()
        };
        // Discard the later Oiii frame.
        let oiii = of(&app, "Oiii");
        let graph = model::quality_graphs(&app.dataset.frames, |f| f.text("FilterName") == "Oiii")
            .remove(0);
        let (earlier, later) = (graph.points[0].path.clone(), graph.points[1].path.clone());
        assert_eq!(oiii.len(), 2);
        app.selected = Some(later.clone());
        app.decide(true, 0);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 2000.0));
        let render = |app: &mut App, events: Vec<egui::Event>| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            let texts: Vec<(String, Rect)> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => Some((
                        text.galley.job.text.clone(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                    )),
                    _ => None,
                })
                .collect();
            let plots = output
                .shapes
                .iter()
                .filter(|shape| {
                    matches!(&shape.shape, egui::epaint::Shape::Rect(rect)
                        if rect.fill == theme::CANVAS
                            && (rect.rect.height() - QUALITY_GRAPH_HEIGHT).abs() < 0.5)
                })
                .count();
            (texts, plots)
        };
        let shown = |app: &mut App| {
            render(app, vec![]);
            render(app, vec![])
        };
        let click = |app: &mut App, target: Pos2| {
            render(
                app,
                vec![
                    egui::Event::PointerMoved(target),
                    egui::Event::PointerButton {
                        pos: target,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                    egui::Event::PointerButton {
                        pos: target,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                ],
            );
        };
        let has = |texts: &[(String, Rect)], wanted: &str| texts.iter().any(|(t, _)| t == wanted);
        // No selection: a hint, no graphs.
        app.set_filter(Filter::NotDiscarded);
        app.selected = None;
        let (texts, plots) = shown(&mut app);
        assert!(has(
            &texts,
            "Select a frame to see the quality of its filter"
        ));
        assert_eq!(plots, 0);
        // An R frame selected: only the three R graphs.
        app.selected = Some(of(&app, "R")[0].clone());
        let (texts, plots) = shown(&mut app);
        assert!(has(&texts, "R 120s"));
        assert!(!has(&texts, "Oiii 600s") && !has(&texts, "HaOiii 600s"));
        assert_eq!(plots, QUALITY_PANELS.len());
        for legend in [
            "Stars",
            "Eccentricity",
            "HFR",
            "Median",
            "SignalWeight",
            "discarded",
        ] {
            assert!(has(&texts, legend), "{legend}");
        }
        // The earlier Oiii frame selected: the Oiii graphs, with both frames.
        app.selected = Some(earlier.clone());
        let (texts, plots) = shown(&mut app);
        assert!(has(&texts, "Oiii 600s") && !has(&texts, "R 120s"));
        assert_eq!(plots, QUALITY_PANELS.len());
        // Under Not discarded, picking the discarded later frame switches to
        // Discarded and selects it there; nothing is pinned.
        let label = texts.iter().find(|(t, _)| t == "Oiii 600s").unwrap().1;
        click(
            &mut app,
            Pos2::new(
                label.left() + INFO_PANEL_WIDTH - 40.0,
                label.bottom() + 30.0,
            ),
        );
        assert_eq!(app.selected.as_ref(), Some(&later));
        assert_eq!(app.filter, Filter::Discarded);
        assert!(app.pinned.is_empty());
        // And back: picking the new earlier frame under Discarded switches to
        // Not discarded.
        let (texts, _) = shown(&mut app);
        let label = texts.iter().find(|(t, _)| t == "Oiii 600s").unwrap().1;
        click(
            &mut app,
            Pos2::new(label.left() + 10.0, label.bottom() + 30.0),
        );
        assert_eq!(app.selected.as_ref(), Some(&earlier));
        assert_eq!(app.filter, Filter::NotDiscarded);
        assert_eq!(filter_showing(Decision::Kept), Filter::NotDiscarded);
        assert_eq!(filter_showing(Decision::New), Filter::NotDiscarded);
    }

    #[test]
    fn info_statistics_show_fourteen_filter_rows_before_scrolling() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        let template = cache::load(&source, None, &AtomicBool::new(false))
            .unwrap()
            .frames[0]
            .clone();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 2000.0));
        // Whether each text is drawn inside its clip rectangle (not scrolled away).
        let visible = |groups: usize, wanted: &[&str]| -> Vec<bool> {
            let mut app = App::new(&ctx, test_options(None));
            app.dataset.frames = (0..groups)
                .map(|i| {
                    let mut frame = template.clone();
                    frame.path = PathBuf::from(format!("frame-{i:02}.jpg"));
                    frame
                        .metadata
                        .insert("FilterName".into(), format!("F{i:02}").into());
                    frame
                })
                .collect();
            let mut output = None;
            for _ in 0..3 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                ));
            }
            let output = output.unwrap();
            wanted
                .iter()
                .map(|wanted| {
                    output.shapes.iter().any(|shape| match &shape.shape {
                        egui::epaint::Shape::Text(text) if text.galley.job.text == *wanted => {
                            let rect = text.galley.rect.translate(text.pos.to_vec2());
                            shape.clip_rect.contains_rect(rect.shrink(1.0))
                        }
                        _ => false,
                    })
                })
                .collect()
        };
        assert_eq!(
            visible(
                INFO_STATISTICS_ROWS,
                &["F00", "F13", "Total", "Integration"]
            ),
            [true; 4]
        );
        // One row more: the table scrolls, the last lines are out of view.
        assert_eq!(
            visible(INFO_STATISTICS_ROWS + 1, &["F00", "Integration"]),
            [true, false]
        );
    }

    #[test]
    fn frame_statistics_follow_decisions_in_the_same_frame() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        app.selected = Some(app.dataset.frames[0].path.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        // (Total, Integration) as drawn in one and the same frame.
        let stats = |app: &mut App, events: Vec<egui::Event>| -> (String, String) {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            let texts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => {
                        Some((text.galley.job.text.clone(), text.pos))
                    }
                    _ => None,
                })
                .collect();
            let value = |name: &str| {
                let label = texts.iter().find(|(text, _)| text == name).unwrap().1;
                texts
                    .iter()
                    .filter(|(_, pos)| {
                        // Same table row; the panel's right-hand column (frame
                        // count, key hints) is further right.
                        (pos.y - label.y).abs() < 2.0 && pos.x > label.x && pos.x < label.x + 250.0
                    })
                    .max_by(|a, b| a.1.x.total_cmp(&b.1.x))
                    .unwrap()
                    .0
                    .clone()
            };
            (value("Total"), value("Integration"))
        };
        let pair = |total: &str, integration: &str| (total.to_string(), integration.to_string());
        let _ = stats(&mut app, vec![]);
        // Three 600 s frames are 30 minutes.
        assert_eq!(stats(&mut app, vec![]), pair("3", "00:30"));
        app.table_focused = true;
        let x = egui::Event::Key {
            key: Key::X,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        assert_eq!(app.canvas_fill(), theme::CANVAS);
        // The frame that handles X already shows both new values.
        assert_eq!(stats(&mut app, vec![x.clone()]), pair("2", "00:20"));
        assert_eq!(app.canvas_fill(), theme::DISCARDED_CANVAS);
        let down = egui::Event::Key {
            key: Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        assert_eq!(
            stats(&mut app, vec![down.clone(), x.clone()]),
            pair("1", "00:10")
        );
        assert_eq!(stats(&mut app, vec![x.clone()]), pair("2", "00:20"));
        let up = egui::Event::Key {
            key: Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        assert_eq!(stats(&mut app, vec![up, x]), pair("3", "00:30"));
        assert_eq!(app.canvas_fill(), theme::CANVAS);
        app.selected = None;
        assert_eq!(app.canvas_fill(), theme::CANVAS);
    }

    /// Copies a fixture preview to `to`, replacing its COM JSON with `metadata`.
    fn retagged_fixture(from: &Path, to: &Path, metadata: &serde_json::Value) {
        let bytes = std::fs::read(from).unwrap();
        let mut position = 2;
        loop {
            assert_eq!(bytes[position], 0xff);
            let marker = bytes[position + 1];
            let length = usize::from(u16::from_be_bytes([
                bytes[position + 2],
                bytes[position + 3],
            ]));
            if marker == 0xfe {
                let json = serde_json::to_vec(metadata).unwrap();
                let mut out = bytes[..position + 2].to_vec();
                out.extend(u16::try_from(json.len() + 2).unwrap().to_be_bytes());
                out.extend(json);
                out.extend(&bytes[position + 2 + length..]);
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                std::fs::write(to, out).unwrap();
                return;
            }
            position += 2 + length;
        }
    }

    #[test]
    fn real_create_image_cache_reports_alias_and_object_of_its_test_data() {
        // Contract test against the createImageCache used for testing; skipped
        // when the binary or its FITS test data is not on this machine.
        let program = Path::new(TEST_CREATE_IMAGE_CACHE);
        let data = program.ancestors().nth(3).map(|root| root.join("test"));
        let Some(data) = data.filter(|data| program.is_file() && data.is_dir()) else {
            return;
        };
        let none = AtomicBool::new(false);
        for (folder, alias, object) in [
            ("speedy", "speedy", "Abell 85"),
            ("cdk14", "cdk14", "NGC 2467"),
        ] {
            let found = process::detect_alias_object(program, &data.join(folder), &none).unwrap();
            assert_eq!(
                (found.alias.as_str(), found.object.as_str()),
                (alias, object)
            );
        }
    }

    /// Runs an open on the worker until it finishes; returns the dialog's phases.
    fn open_and_wait(app: &mut App, ctx: &egui::Context, path: &Path) -> Vec<String> {
        app.start(Action::Open(path.to_path_buf()), ctx);
        let mut phases: Vec<String> = vec![];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.busy {
            assert!(std::time::Instant::now() < deadline, "{}", app.activity);
            let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
            if let Some(progress) = &app.progress_dialog {
                if phases.last() != Some(&progress.phase) {
                    phases.push(progress.phase.clone());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        phases
    }

    #[cfg(unix)]
    #[test]
    fn fits_open_uses_the_detected_project_dir_and_generates_only_when_needed() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test/speedy/Abell 85/ATR2600M_Lacerta FN1506c_Sii_100_600.00_2025-12-07_22-50-44_0.00°C_High Conversion Gain.jpg");
        let mut metadata = serde_json::Value::Object(cache::metadata(&fixture).unwrap());
        metadata["Alias"] = "speedy".into();
        let lights = tempfile::tempdir().unwrap();
        std::fs::write(lights.path().join("night 1.fits"), b"").unwrap();
        // A JPEG in the FITS folder is ignored.
        std::fs::copy(&fixture, lights.path().join("stray.jpg")).unwrap();
        let cache_root = tempfile::tempdir().unwrap();
        let project = cache_root.path().join("speedy").join("Abell 85");
        retagged_fixture(&fixture, &project.join("night 1.jpg"), &metadata);
        // Same stem in another object's or another alias's directory: never
        // looked at, because createImageCache names the exact directory.
        retagged_fixture(
            &fixture,
            &cache_root.path().join("speedy/Other/night 1.jpg"),
            &metadata,
        );
        retagged_fixture(
            &fixture,
            &cache_root.path().join("vst/Abell 85/night 1.jpg"),
            &metadata,
        );

        // Stand-in for createImageCache that logs its arguments.
        let tools = tempfile::tempdir().unwrap();
        let log = tools.path().join("calls.log");
        let program = tools.path().join("createImageCache");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\n[ \"$3\" = --detect-alias-object ] && echo 'speedy/Abell 85'\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let calls = || std::fs::read_to_string(&log).unwrap_or_default();

        let ctx = egui::Context::default();
        let mut app = App::new(
            &ctx,
            Options {
                directory: None,
                create_image_cache: Some(program.clone()),
            },
        );
        app.config = None;
        app.cache_root = Some(cache_root.path().to_path_buf());
        let phases = open_and_wait(&mut app, &ctx, lights.path());
        assert!(
            !phases.iter().any(|phase| phase == "Generating previews"),
            "{phases:?}"
        );
        assert_eq!(
            calls(),
            format!(
                "--basedir {} --detect-alias-object\n",
                lights.path().display()
            )
        );
        assert_eq!(app.root, vec![project.clone()]);
        assert_eq!(app.dataset.frames.len(), 1);
        assert_eq!(app.dataset.frames[0].text("Alias"), "speedy");

        // A preview without the Alias key is incomplete: the generator runs once.
        metadata.as_object_mut().unwrap().remove("Alias");
        retagged_fixture(&fixture, &project.join("night 1.jpg"), &metadata);
        std::fs::remove_file(&log).unwrap();
        let phases = open_and_wait(&mut app, &ctx, lights.path());
        assert!(
            phases.iter().any(|phase| phase == "Generating previews"),
            "{phases:?}"
        );
        assert_eq!(
            calls(),
            format!(
                "--basedir {0} --detect-alias-object\n--basedir {0} --targetdir {1}\n",
                lights.path().display(),
                cache_root.path().display()
            )
        );
        // The stand-in wrote nothing, so the preview is still reported incomplete.
        assert!(app
            .diagnostics
            .iter()
            .any(|d| d.contains("still have no complete preview")));
        assert_eq!(app.dataset.frames.len(), 1);

        // Without a detectable alias the open fails instead of guessing a directory.
        std::fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
        let frames = app.dataset.frames.len();
        open_and_wait(&mut app, &ctx, lights.path());
        assert!(app
            .diagnostics
            .iter()
            .any(|d| d.contains("no telescope alias and object detected")));
        assert_eq!(app.dataset.frames.len(), frames);
    }

    #[test]
    fn upgrade_offer_waits_for_operations_and_later_dismisses_it() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let render = |app: &mut App, events: Vec<egui::Event>| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) => Some((
                        text.galley.job.text.clone(),
                        text.galley.rect.translate(text.pos.to_vec2()).center(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // Download progress goes to the right of the status line.
        app.tx
            .send(Event::Update(Ok(update::Progress::Downloading {
                version: "9.9.9".into(),
                done: 40,
                total: 100,
            })))
            .unwrap();
        let texts = render(&mut app, vec![]);
        assert!(texts
            .iter()
            .any(|(t, _)| t == "Downloading rBlink 9.9.9... 40 %"));
        app.update_offer = Some(UpdateOffer {
            version: "9.9.9".into(),
            notes: "Release notes".into(),
            path: PathBuf::from("rblink-9.9.9.dmg"),
        });
        // Not while an operation runs or another dialog is open.
        app.busy = true;
        assert!(!app.update_shown());
        app.busy = false;
        app.close_prompt = true;
        assert!(!app.update_shown());
        app.close_prompt = false;
        assert!(app.update_shown());
        render(&mut app, vec![]);
        let texts = render(&mut app, vec![]);
        assert!(texts.iter().any(|(t, _)| t == "rBlink 9.9.9 is available"));
        assert!(texts.iter().any(|(t, _)| t == "Release notes"));
        assert_eq!(
            texts.iter().any(|(t, _)| t == "Upgrade now"),
            update::CAN_UPGRADE
        );
        // Later closes it for this session; nothing is started.
        let later = texts.iter().find(|(t, _)| t == "Later").unwrap().1;
        let click = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };
        render(&mut app, click(later));
        assert!(app.update_offer.is_none());
        assert!(app.upgrade_after_close.is_none() && !app.busy);
        // A damaged download is reported.
        app.tx
            .send(Event::Update(Err("The download of x is damaged".into())))
            .unwrap();
        render(&mut app, vec![]);
        assert!(app.diagnostics.iter().any(|d| d.contains("is damaged")));
        assert!(app.update_progress.is_none());
    }

    #[test]
    fn the_table_shows_alt_and_az_before_the_status_columns() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/cdk14/NGC 2467");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        app.set_filter(Filter::All);
        // Wide enough that no column is scrolled out of view.
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(2400.0, 1400.0));
        let mut output = None;
        for _ in 0..3 {
            output = Some(ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            ));
        }
        let x_of = |wanted: &str| -> f32 {
            output
                .as_ref()
                .unwrap()
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.job.text == wanted => {
                        Some(text.pos.x)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {wanted:?}"))
        };
        let (rotation, alt, az, own) = (
            x_of("SolvedRotation"),
            x_of("Alt"),
            x_of("Az"),
            x_of("own-status"),
        );
        assert!(rotation < alt && alt < az && az < own);
        // The values of the first frame in the table (the Halpha one).
        let first = &app.dataset.frames[0];
        assert!(!first.column(12).is_empty());
        x_of(&first.column(12));
        x_of(&first.column(13));
    }

    #[test]
    fn every_dialog_uses_the_button_colors_of_the_remote_projects_dialog() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let clock = std::cell::Cell::new(0.0_f64);
        // Each dialog on its own, with the label of a button it has.
        type Dialog = (&'static str, fn(&mut App));
        let dialogs: [Dialog; 6] = [
            ("Cancel", |app| {
                app.remote_tree = Some(RemoteTree::default());
            }),
            ("Cancel", |app| {
                app.delete_plan = Some(DeletePlan {
                    files: vec![DeleteFile {
                        preview: PathBuf::from("a.jpg"),
                        original: PathBuf::from("a.fits"),
                        size: 1,
                        kept_by_others: false,
                    }],
                    problems: vec![],
                });
            }),
            ("Later", |app| {
                app.update_offer = Some(UpdateOffer {
                    version: "9.9.9".into(),
                    notes: String::new(),
                    path: PathBuf::from("x.dmg"),
                });
            }),
            ("Cancel", |app| {
                app.clone_dialog = Some(vec![CloneRow {
                    name: "speedy".into(),
                    target: None,
                    state: CloneState::Listing,
                }]);
            }),
            ("Cancel", |app| {
                app.progress_dialog = Some(ProgressDialog::default());
            }),
            ("Keep working", |app| app.close_prompt = true),
        ];
        for (label, open) in dialogs {
            let mut app = App::new(&ctx, test_options(None));
            open(&mut app);
            // A dialog fades in; let a few seconds pass so it is fully drawn.
            let mut output = None;
            for second in 1..=4 {
                output = Some(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(f64::from(second) * 2.0 + clock.get()),
                        ..Default::default()
                    },
                    |ctx| app.show(ctx),
                ));
            }
            clock.set(clock.get() + 10.0);
            let output = output.unwrap();
            fn flatten<'a>(shape: &'a egui::epaint::Shape, out: &mut Vec<&'a egui::epaint::Shape>) {
                if let egui::epaint::Shape::Vec(shapes) = shape {
                    shapes.iter().for_each(|shape| flatten(shape, out));
                } else {
                    out.push(shape);
                }
            }
            let mut shapes = vec![];
            output
                .shapes
                .iter()
                .for_each(|clipped| flatten(&clipped.shape, &mut shapes));
            let center = shapes
                .iter()
                .find_map(|shape| match shape {
                    egui::epaint::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.galley.rect.translate(text.pos.to_vec2()).center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no {label:?} button"));
            // The smallest filled rectangle around the label is the button.
            let button = shapes
                .iter()
                .filter_map(|shape| match shape {
                    egui::epaint::Shape::Rect(rect)
                        if rect.rect.contains(center) && rect.fill != Color32::TRANSPARENT =>
                    {
                        Some(rect)
                    }
                    _ => None,
                })
                .min_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
                .unwrap_or_else(|| panic!("no frame around {label:?}"));
            assert_eq!(button.fill, theme::BACKGROUND, "{label:?} fill");
            assert_eq!(
                button.stroke.color,
                Color32::from_rgb(112, 128, 148),
                "{label:?} frame"
            );
        }
    }

    #[test]
    fn inspector_panels_cover_corners_edges_and_center_at_one_to_one() {
        let canvas = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(700.0, 600.0));
        let pixels = Vec2::new(4000.0, 3000.0);
        let panels = inspector_panels(canvas, pixels);
        let (source, target) = (panels[0].0, panels[0].1);
        // One preview pixel per point, the same size everywhere.
        for (from, to) in panels {
            assert_eq!(from.size(), to.size());
            assert_eq!(from.size(), source.size());
            assert!(canvas.contains_rect(to), "{to:?}");
            assert_eq!(from.min, from.min.round(), "whole preview pixels");
        }
        assert_eq!(target.size(), Vec2::new(225.0, 192.0));
        // Corners touch the corners of the preview, the middle ones its edge
        // middles, the center the center.
        let (w, h) = (pixels.x, pixels.y);
        let min = |i: usize| panels[i].0.min;
        let max = |i: usize| panels[i].0.max;
        assert_eq!(min(0), Pos2::ZERO);
        assert_eq!(max(2), Pos2::new(w, 0.0 + source.height()));
        assert_eq!(max(8), Pos2::new(w, h));
        assert_eq!(min(6), Pos2::new(0.0, h - source.height()));
        // (Snapping to whole pixels may move a center by half a pixel.)
        let near = |a: f32, b: f32| (a - b).abs() <= 0.5;
        assert!(near(panels[4].0.center().x, w / 2.0) && near(panels[4].0.center().y, h / 2.0));
        assert!(near(panels[1].0.center().x, w / 2.0));
        assert!(near(panels[3].0.center().y, h / 2.0));
        // Laid out like the image, without overlaps.
        for index in 0..9 {
            for other in index + 1..9 {
                assert!(
                    !panels[index].1.intersects(panels[other].1),
                    "{index} {other}"
                );
            }
        }
        assert!(panels[0].1.max.x < panels[1].1.min.x && panels[1].1.max.x < panels[2].1.min.x);
        assert!(panels[0].1.max.y < panels[3].1.min.y && panels[3].1.max.y < panels[6].1.min.y);
        // A preview smaller than a panel is shown whole in each panel.
        let small = inspector_panels(canvas, Vec2::new(100.0, 80.0));
        assert!(small
            .iter()
            .all(|(from, _)| from.size() == Vec2::new(100.0, 80.0)));
        assert!(small.iter().all(|(from, _)| from.min == Pos2::ZERO));
    }

    #[test]
    fn holding_a_shows_the_inspector_and_wins_over_c() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/cdk14/NGC 2467");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.config = None;
        open_and_wait(&mut app, &ctx, temp.path());
        app.set_filter(Filter::All);
        let current = app.dataset.frames[1].path.clone();
        app.selected = Some(current.clone());
        app.table_focused = true;
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        };
        // The preview textures drawn on the canvas: the paths they belong to.
        let drawn = |app: &mut App, events: Vec<egui::Event>| -> Vec<PathBuf> {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Mesh(mesh)
                        if mesh.texture_id != egui::TextureId::default() =>
                    {
                        app.textures
                            .iter()
                            .find(|t| t.tiles.iter().any(|(_, tile)| tile.id() == mesh.texture_id))
                            .map(|t| t.path.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        // A large preview is split into tiles: one image per tile.
        let normal = loop {
            let shown = drawn(&mut app, vec![]);
            if !shown.is_empty() && shown.iter().all(|path| path == &current) {
                break shown.len();
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let (zoom, focus) = (app.one_to_one, app.focus);
        // Held: nine panels of the selected frame; C does not change that.
        let panels = drawn(&mut app, vec![key(Key::A, true), key(Key::C, true)]);
        assert!(app.inspecting && !app.comparing);
        // At least one image per panel, all of the selected frame.
        assert!(panels.len() >= 9 && panels.len() > normal, "{panels:?}");
        assert!(panels.iter().all(|path| path == &current));
        assert_eq!(drawn(&mut app, vec![]).len(), panels.len(), "still held");
        // Released: the frame is shown as before (C is still held, but it
        // shows the comparison frame only once decoded; either way one image).
        let after = drawn(&mut app, vec![key(Key::A, false), key(Key::C, false)]);
        assert_eq!(after.len(), normal);
        assert!(after.iter().all(|path| path == &current));
        assert!(!app.inspecting);
        assert_eq!((app.one_to_one, app.focus), (zoom, focus));
        assert_eq!(app.selected, Some(current.clone()));
        // Only while the table owns the review keys.
        app.close_prompt = true;
        assert_eq!(drawn(&mut app, vec![key(Key::A, true)]).len(), normal);
        app.close_prompt = false;
        let _ = drawn(&mut app, vec![key(Key::A, false)]);
    }

    #[test]
    fn holding_c_shows_the_best_frame_of_the_group_aligned() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/cdk14/NGC 2467");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.config = None;
        open_and_wait(&mut app, &ctx, temp.path());
        app.set_filter(Filter::All);
        let named = |app: &App, stamp: &str| {
            app.dataset
                .frames
                .iter()
                .find(|f| f.path.to_string_lossy().contains(stamp))
                .unwrap()
                .path
                .clone()
        };
        // OIII 1200 s: 02-09-11 has 3145 stars, 02-30-13 has 2319. The alignment
        // reference is the SII frame with the most stars of all.
        let (best, current) = (
            named(&app, "OIII_2750_1200.00_2026-11-30_02-09-11"),
            named(&app, "OIII_2750_1200.00_2026-11-30_02-30-13"),
        );
        assert_eq!(
            comparison_frame(&app.dataset.frames, &current),
            Some(best.clone())
        );
        assert_eq!(
            comparison_frame(&app.dataset.frames, &best),
            Some(best.clone())
        );
        assert_ne!(app.reference, Some(best.clone()));
        // A discarded best frame is not compared with: the other one is best.
        let mut frames = app.dataset.frames.clone();
        frames.iter_mut().find(|f| f.path == best).unwrap().own = Decision::Discarded;
        assert_eq!(comparison_frame(&frames, &current), Some(current.clone()));
        app.selected = Some(current.clone());
        app.table_focused = true;
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let c = |pressed| egui::Event::Key {
            key: Key::C,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        };
        // The texture drawn on the canvas, as the preview path it belongs to.
        let drawn = |app: &mut App, events: Vec<egui::Event>| -> Option<PathBuf> {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            let id = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Mesh(mesh)
                    if mesh.texture_id != egui::TextureId::default() =>
                {
                    Some(mesh.texture_id)
                }
                _ => None,
            })?;
            app.textures
                .iter()
                .find(|t| t.tiles.iter().any(|(_, tile)| tile.id() == id))
                .map(|t| t.path.clone())
        };
        // The comparison frame is decoded and aligned in the background.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !(app.textures.iter().any(|t| t.path == best)
            && app.alignments.contains_key(&best)
            && app.alignments.contains_key(&current))
        {
            assert!(std::time::Instant::now() < deadline);
            assert_eq!(drawn(&mut app, vec![]).filter(|p| p != &current), None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            app.alignments[&best].is_some(),
            "the comparison frame aligns"
        );
        let fill = app.canvas_fill();
        // Held: the best frame; released: the selected one again. Nothing else changes.
        assert_eq!(drawn(&mut app, vec![c(true)]), Some(best.clone()));
        assert_eq!(drawn(&mut app, vec![]), Some(best.clone()), "still held");
        assert_eq!(app.selected, Some(current.clone()));
        assert_eq!(app.canvas_fill(), fill);
        assert_eq!(drawn(&mut app, vec![c(false)]), Some(current.clone()));
        // Only while the table owns the review keys.
        app.close_prompt = true;
        assert_eq!(drawn(&mut app, vec![c(true)]), Some(current.clone()));
        app.close_prompt = false;
        let _ = drawn(&mut app, vec![c(false)]);
    }

    #[test]
    fn align_stars_draws_frames_shifted_onto_the_reference() {
        let temp = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/cdk14/NGC 2467");
        for entry in std::fs::read_dir(&source).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "jpg") {
                std::fs::copy(&path, temp.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.config = None;
        open_and_wait(&mut app, &ctx, temp.path());
        app.set_filter(Filter::All);
        // Default reference: most DetectedStars among the not-discarded frames.
        let best = app
            .dataset
            .frames
            .iter()
            .max_by(|a, b| {
                a.number("DetectedStars")
                    .unwrap_or(0.0)
                    .total_cmp(&b.number("DetectedStars").unwrap_or(0.0))
            })
            .unwrap()
            .path
            .clone();
        assert_eq!(app.reference, Some(best.clone()));
        // On by default; switched off here to capture the unaligned drawing.
        assert!(app.align_stars);
        app.align_stars = false;
        app.alignments.clear();
        let other = app
            .dataset
            .frames
            .iter()
            .find(|frame| frame.path != best)
            .unwrap()
            .path
            .clone();
        app.selected = Some(other.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        // First vertex of the preview's first tile, as drawn.
        let corner = |app: &mut App| -> Option<Pos2> {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Mesh(mesh)
                    if mesh.texture_id != egui::TextureId::default() =>
                {
                    mesh.vertices.first().map(|vertex| vertex.pos)
                }
                _ => None,
            })
        };
        let wait = |app: &mut App, done: &dyn Fn(&App) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !done(app) {
                assert!(std::time::Instant::now() < deadline);
                corner(app);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait(&mut app, &|app| {
            app.textures.iter().any(|t| t.path == other)
        });
        // With alignment off the frame is drawn as stored, whatever is cached.
        let plain = corner(&mut app).unwrap();
        app.align_stars = true;
        wait(&mut app, &|app| app.alignments.contains_key(&other));
        let transform = app.alignments[&other].expect("NGC 2467 frames align");
        let aligned = corner(&mut app).unwrap();
        // The tile corner moved by the transform of pixel (0, 0), at fit scale.
        let pixels = app.textures.iter().find(|t| t.path == other).unwrap().size;
        let shift = aligned - plain;
        let (tx, ty) = transform.apply(0.0, 0.0);
        let fit = shift.length() / (tx.hypot(ty) as f32);
        assert!(shift.length() > 0.0, "{plain:?} {aligned:?}");
        assert!(fit > 0.0 && fit < 1.0, "fit scale {fit} for {pixels:?}");
        assert!((shift.x / fit - tx as f32).abs() < 0.5 && (shift.y / fit - ty as f32).abs() < 0.5);
        // "Set as reference" makes the shown frame the reference: it draws as is.
        app.set_reference(Some(other.clone()));
        assert!(app.alignments.is_empty());
        wait(&mut app, &|app| app.alignments.contains_key(&other));
        assert_eq!(app.alignments[&other], Some(align::Transform::IDENTITY));
        assert_eq!(corner(&mut app).unwrap(), plain);
        app.align_stars = false;
        assert_eq!(corner(&mut app).unwrap(), plain);
    }

    #[test]
    fn opening_a_new_target_replaces_the_previous_grid() {
        let ctx = egui::Context::default();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        let run_until_idle = |app: &mut App| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
                if !app.busy {
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "{}", app.activity);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let mut app = App::new(&ctx, test_options(Some(fixtures.join("cdk14/NGC 2467"))));
        run_until_idle(&mut app);
        assert_eq!(app.dataset.frames.len(), 5);
        app.focus = Some([10.0, 10.0]);
        app.start(Action::Open(fixtures.join("speedy/Abell 85")), &ctx);
        run_until_idle(&mut app);
        assert_eq!(app.dataset.frames.len(), 3);
        assert!(app
            .dataset
            .frames
            .iter()
            .all(|frame| frame.text("Object") == "Abell 85"));
        assert_eq!(app.root, vec![fixtures.join("speedy/Abell 85")]);
        assert_eq!(app.dataset.statuses.len(), 1);
        assert_eq!(app.selected, Some(app.dataset.frames[0].path.clone()));
        assert_eq!(app.focus, None);
        assert!(app.textures.iter().all(|texture| app
            .dataset
            .frames
            .iter()
            .any(|frame| frame.path == texture.path)));
    }

    #[test]
    fn decisions_navigation_filters_and_overview_follow_review_rules() {
        let temp = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        for entry in std::fs::read_dir(root).unwrap() {
            let entry = entry.unwrap();
            if entry.path().extension().is_some_and(|s| s == "jpg") {
                std::fs::copy(entry.path(), temp.path().join(entry.file_name())).unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, test_options(None));
        app.user = Some("review-test".into());
        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        app.selected = Some(app.dataset.frames[0].path.clone());
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.show(ctx));
        app.table_focused = true;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("review-table-focus")));
        for key in [
            Key::ArrowDown,
            Key::ArrowDown,
            Key::ArrowDown,
            Key::ArrowUp,
            Key::ArrowDown,
            Key::ArrowUp,
            Key::ArrowUp,
            Key::ArrowUp,
        ] {
            let before = app
                .dataset
                .frames
                .iter()
                .position(|frame| Some(&frame.path) == app.selected.as_ref())
                .unwrap();
            let expected = if key == Key::ArrowDown {
                (before + 1).min(app.dataset.frames.len() - 1)
            } else {
                before.saturating_sub(1)
            };
            let _ = ctx.run(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: true,
                        modifiers: Default::default(),
                    }],
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            );
            assert_eq!(
                app.selected,
                Some(app.dataset.frames[expected].path.clone()),
                "review navigation lost focus for {key:?}"
            );
            assert_eq!(
                ctx.memory(|memory| memory.focused()),
                Some(egui::Id::new("review-table-focus"))
            );
        }
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        assert_ne!(
            ctx.memory(|memory| memory.focused()),
            Some(egui::Id::new("review-table-focus"))
        );
        let selected = app.selected.clone();
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::ArrowDown,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        assert_eq!(app.selected, selected);

        app.dataset =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        app.table_focused = true;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("review-table-focus")));
        let key = egui::Event::Key {
            key: Key::X,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        let _ = ctx.run(
            egui::RawInput {
                events: vec![key],
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        assert_eq!(app.dataset.frames[0].own, Decision::Discarded);
        app.decide(true, 0);
        app.decide(false, 1);
        assert_eq!(app.dataset.frames[0].own, Decision::Kept);
        assert_eq!(app.selected, Some(app.dataset.frames[1].path.clone()));
        app.decide(true, 0);
        assert_eq!(app.dataset.frames[1].own, Decision::Discarded);
        assert_eq!(
            model::overview(&app.dataset.frames)
                .iter()
                .map(|row| row.count)
                .sum::<usize>(),
            2
        );
        app.decide(false, 1);
        assert_eq!(app.dataset.frames[1].own, Decision::Discarded);
        app.set_filter(Filter::New);
        assert_eq!(app.visible().len(), 1);
        let only = app.selected.clone();
        app.decide(false, 1);
        // Deciding keeps the frame in the filtered list until the filter changes.
        assert_eq!(app.dataset.frames[2].own, Decision::Kept);
        assert_eq!(app.visible().len(), 1);
        assert_eq!(app.selected, only);
        app.set_filter(Filter::New);
        assert!(app.visible().is_empty());
        assert_eq!(app.selected, None);
        status::save(&mut app.dataset.statuses, Some("review-test")).unwrap();
        let loaded =
            cache::load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        assert_eq!(
            loaded
                .frames
                .iter()
                .filter(|f| f.own == Decision::Kept)
                .count(),
            2
        );
        assert_eq!(
            loaded
                .frames
                .iter()
                .filter(|f| f.own == Decision::Discarded)
                .count(),
            1
        );
    }
}

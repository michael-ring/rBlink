use std::collections::BTreeMap;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

use crate::model::{self, Frame, Orientation, FIELDS};
use crate::sky;
use crate::status::{self, Statuses};

#[derive(Clone, Default)]
pub struct Dataset {
    pub frames: Vec<Frame>,
    pub statuses: Statuses,
    pub diagnostics: Vec<String>,
    /// The telescope alias and object this dataset is limited to.
    pub target: Option<Target>,
    /// Readable previews left out because they belong to another target.
    pub skipped: usize,
}

/// One telescope's frames of one object: the unit a load is limited to, so that
/// decisions are only ever written to that project's status files.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// `Alias` as stored (`null` when the preview predates the field).
    pub alias: Value,
    pub object: Value,
}

impl Target {
    fn of(metadata: &Map<String, Value>) -> Self {
        let field = |key| metadata.get(key).cloned().unwrap_or(Value::Null);
        Self {
            alias: field("Alias"),
            object: field("Object"),
        }
    }

    pub fn label(&self) -> String {
        let text = |value: &Value| match value {
            Value::Null => "(none)".to_string(),
            value => model::display_value(value),
        };
        format!(
            "Object {} (Alias {})",
            text(&self.object),
            text(&self.alias)
        )
    }
}

/// The preview's metadata, with every field missing from [`FIELDS`] set to `null`.
pub fn metadata(path: &Path) -> Result<Map<String, Value>> {
    let mut data = comment_metadata(path)?;
    for key in FIELDS {
        data.entry(key).or_insert(Value::Null);
    }
    Ok(data)
}

/// True when the preview's COM JSON has a key for every field in [`FIELDS`]
/// (`null` values count). This is `createImageCache`'s own completeness rule.
pub fn has_all_fields(path: &Path) -> bool {
    comment_metadata(path).is_ok_and(|data| FIELDS.iter().all(|key| data.contains_key(*key)))
}

/// The JSON object in the preview's COM segment, as stored.
fn comment_metadata(path: &Path) -> Result<Map<String, Value>> {
    let mut reader = BufReader::new(std::fs::File::open(path)?);
    let mut two = [0; 2];
    reader.read_exact(&mut two)?;
    anyhow::ensure!(two == [0xff, 0xd8], "not a JPEG");
    loop {
        reader.read_exact(&mut two)?;
        anyhow::ensure!(two[0] == 0xff, "invalid JPEG segment");
        while two[1] == 0xff {
            reader.read_exact(&mut two[1..])?;
        }
        let marker = two[1];
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        reader.read_exact(&mut two)?;
        let length = usize::from(u16::from_be_bytes(two));
        anyhow::ensure!(length >= 2, "invalid JPEG segment length");
        if marker == 0xfe {
            let mut bytes = vec![0; length - 2];
            reader.read_exact(&mut bytes)?;
            let value: Value = serde_json::from_slice(&bytes).context("invalid JPEG COM JSON")?;
            if let Some(object) = value.as_object() {
                if object.contains_key("Object")
                    && object.contains_key("ExposureStart")
                    && object.contains_key("FilterName")
                {
                    return Ok(object.clone());
                }
            }
        } else {
            reader.seek(SeekFrom::Current((length - 2) as i64))?;
        }
    }
    bail!("unsupported preview; recreate with createImageCache (PascalCase JPEG COM JSON required)")
}

/// Returns the JPEG previews, the FITS files, and per-entry diagnostics.
pub fn discover(
    directory: &Path,
    cancel: &AtomicBool,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>, Vec<String>)> {
    anyhow::ensure!(
        directory.is_dir(),
        "{} is not a directory",
        directory.display()
    );
    let mut jpgs = vec![];
    let mut fits = vec![];
    let mut diagnostics = vec![];
    for entry in walkdir::WalkDir::new(directory).follow_links(false) {
        anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                if let Some(ext) = entry.path().extension().and_then(|s| s.to_str()) {
                    if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
                        jpgs.push(entry.into_path());
                    } else if ext.eq_ignore_ascii_case("fits") {
                        fits.push(entry.into_path());
                    }
                }
            }
            Ok(_) => {}
            Err(error) => diagnostics.push(error.to_string()),
        }
    }
    jpgs.sort();
    fits.sort();
    Ok((jpgs, fits, diagnostics))
}

/// The FITS files in `fits` whose preview `<project>/<FITS stem>.jpg` is
/// missing or lacks one of the metadata fields. `project` is the directory
/// reported by `createImageCache --detect-alias-object`, which writes the
/// previews with a lowercase `.jpg` extension.
/// `progress` receives `(done, total, fits file)` before each file is checked.
pub fn incomplete_previews(
    project: &Path,
    fits: &[PathBuf],
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize, &Path),
) -> Result<Vec<PathBuf>> {
    let mut incomplete = vec![];
    for (done, file) in fits.iter().enumerate() {
        anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
        progress(done, fits.len(), file);
        let complete = file.file_stem().is_some_and(|stem| {
            let mut name = stem.to_os_string();
            name.push(".jpg");
            has_all_fields(&project.join(name))
        });
        if !complete {
            incomplete.push(file.clone());
        }
    }
    Ok(incomplete)
}

/// Previews of a project the current user has not decided on yet: the number
/// of JPEG previews in `project` minus the number of decisions in the user's
/// status file (at least 0). The status file may hold records of previews that
/// are no longer there, so this is an estimate.
pub fn unprocessed_previews(project: &Path, user: &str, cancel: &AtomicBool) -> Result<usize> {
    let previews = if project.is_dir() {
        discover(project, cancel)?.0.len()
    } else {
        0
    };
    Ok(previews.saturating_sub(status::decision_count(project, user)?))
}

/// Links the previews of a FITS open to their originals. `createImageCache`
/// names each preview `<FITS stem>.jpg` (the stem unchanged), and `fits` are the
/// files actually found in the opened folder, so the link is verified, not
/// guessed. A stem shared by several FITS files is ambiguous: those previews
/// stay unlinked and are reported. Returns the diagnostics.
pub fn link_originals(frames: &mut [Frame], fits: &[PathBuf]) -> Vec<String> {
    let mut by_stem: BTreeMap<&std::ffi::OsStr, Vec<&PathBuf>> = BTreeMap::new();
    for file in fits {
        if let Some(stem) = file.file_stem() {
            by_stem.entry(stem).or_default().push(file);
        }
    }
    let mut diagnostics = vec![];
    for frame in frames {
        let is_jpg = frame
            .path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"));
        let Some(candidates) = frame
            .path
            .file_stem()
            .filter(|_| is_jpg)
            .and_then(|stem| by_stem.get(stem))
        else {
            continue;
        };
        match candidates.as_slice() {
            [original] => frame.original = Some((*original).clone()),
            several => diagnostics.push(format!(
                "{}: {} FITS files share its name ({}); it cannot be deleted",
                frame.path.display(),
                several.len(),
                several
                    .iter()
                    .map(|file| file.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    diagnostics
}

pub fn load(directory: &Path, user: Option<&str>, cancel: &AtomicBool) -> Result<Dataset> {
    load_with_progress(&[directory.to_path_buf()], user, cancel, &|_, _, _| {})
}

/// Loads only the previews below `directories` into a new dataset, reporting
/// `(done, total, path)` before each preview is read.
///
/// The first preview with readable metadata (in path order) fixes the target:
/// only previews with the same `Alias` and `Object` are loaded; the others are
/// counted in [`Dataset::skipped`] and reported once.
pub fn load_with_progress(
    directories: &[PathBuf],
    user: Option<&str>,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize, &Path),
) -> Result<Dataset> {
    let mut paths = std::collections::BTreeSet::new();
    let mut diagnostics = vec![];
    for directory in directories {
        let (found, _, notices) = discover(directory, cancel)?;
        paths.extend(found);
        diagnostics.extend(notices);
    }
    let total = paths.len();
    let mut dataset = Dataset {
        diagnostics,
        ..Default::default()
    };
    for (done, path) in paths.into_iter().enumerate() {
        anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
        progress(done, total, &path);
        let result = (|| -> Result<Option<Frame>> {
            let metadata = metadata(&path)?;
            let target = Target::of(&metadata);
            match &dataset.target {
                None => dataset.target = Some(target),
                Some(chosen) if *chosen != target => return Ok(None),
                Some(_) => {}
            }
            let key = model::status_key(&metadata);
            // Altitude and azimuth at the exposure, for the Alt and Az columns.
            let altaz = sky::altaz_of(&metadata);
            image::ImageReader::open(&path)?
                .with_guessed_format()?
                .into_dimensions()
                .context("reading JPEG dimensions")?;
            if key.is_none() {
                dataset.diagnostics.push(format!(
                    "{}: missing status identity fields",
                    path.display()
                ));
            }
            Ok(Some(Frame {
                path: path.clone(),
                metadata,
                key,
                own: Default::default(),
                others: Default::default(),
                writable: false,
                original: None,
                altaz,
            }))
        })();
        match result {
            Ok(Some(frame)) => dataset.frames.push(frame),
            Ok(None) => dataset.skipped += 1,
            Err(error) => dataset
                .diagnostics
                .push(format!("{}: {error:#}", path.display())),
        }
    }
    if let (Some(target), true) = (&dataset.target, dataset.skipped > 0) {
        dataset.diagnostics.push(format!(
            "Showing only {}: {} preview(s) of other objects or telescopes were not loaded.",
            target.label(),
            dataset.skipped
        ));
    }
    // Grid order: filter, then exposure time (numerically, missing last), then
    // exposure start; ties by path. A load holds one object, so it needs no key.
    dataset.frames.sort_by(|a, b| {
        a.text("FilterName")
            .cmp(&b.text("FilterName"))
            .then_with(|| match (a.number("Duration"), b.number("Duration")) {
                (Some(x), Some(y)) => x.total_cmp(&y),
                (x, y) => y.is_some().cmp(&x.is_some()),
            })
            .then_with(|| a.text("ExposureStart").cmp(&b.text("ExposureStart")))
            .then_with(|| a.path.cmp(&b.path))
    });
    dataset.statuses = status::load(&mut dataset.frames, user, &mut dataset.diagnostics);
    Ok(dataset)
}

/// Decodes a preview within fixed size limits and applies `orientation`.
pub fn decode(path: &Path, orientation: Orientation) -> Result<image::RgbaImage> {
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode()?.into_rgba8();
    if orientation == Orientation::Rotated180 {
        image::imageops::rotate180_in_place(&mut image);
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplied_previews_have_complete_schema_and_expected_sizes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        let mut frames = vec![];
        for (project, count) in [
            ("cdk14/NGC 2467", 5),
            ("speedy/Abell 85", 3),
            ("vst/Collinder 69", 5),
        ] {
            let dataset = load(
                &root.join(project),
                Some("fixture-test-user"),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(dataset.frames.len(), count, "{project}");
            assert_eq!(dataset.skipped, 0);
            assert!(dataset.diagnostics.is_empty(), "{:?}", dataset.diagnostics);
            frames.extend(dataset.frames);
        }
        assert_eq!(frames.len(), 13);
        for frame in &frames {
            assert!(FIELDS.iter().all(|key| frame.metadata.contains_key(*key)));
            // Fixtures predate the Alias field; it is filled with null, not guessed.
            assert_eq!(frame.metadata["Alias"], Value::Null);
            assert_eq!(frame.text("Alias"), "");
            let image = decode(&frame.path, Orientation::Normal).unwrap();
            match frame
                .path
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
            {
                "NGC 2467" => assert_eq!(image.dimensions(), (2916, 2187)),
                "Abell 85" => assert_eq!(image.dimensions(), (3112, 2084)),
                "Collinder 69" => {
                    assert!([(2394, 1597), (3032, 2020)].contains(&image.dimensions()))
                }
                other => panic!("unexpected project {other}"),
            }
        }
        let frame = frames
            .iter()
            .find(|f| {
                f.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains("02-09-11")
            })
            .unwrap();
        assert_eq!(frame.text("FilterName"), "OIII");
        assert_eq!(frame.number("Duration"), Some(1200.0));
        assert_eq!(frame.text("ExposureStart"), "2026-11-30 02:09:11");
    }

    #[test]
    fn load_reports_progress_for_every_preview_and_counts_fits() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
        let seen = std::cell::RefCell::new(vec![]);
        let dataset = load_with_progress(
            std::slice::from_ref(&root),
            None,
            &AtomicBool::new(false),
            &|done, total, path| {
                seen.borrow_mut().push((done, total, path.to_path_buf()));
            },
        )
        .unwrap();
        let seen = seen.into_inner();
        // Every preview is inspected; only the first object's are loaded.
        assert_eq!(dataset.frames.len(), 5);
        assert_eq!(dataset.skipped, 8);
        assert_eq!(seen.len(), 13);
        assert!(seen
            .iter()
            .enumerate()
            .all(|(i, (done, total, _))| *done == i && *total == 13));
        assert!(seen
            .iter()
            .all(|(_, _, path)| path.extension().is_some_and(|e| e == "jpg")));

        let temp = tempfile::tempdir().unwrap();
        for name in ["a.fits", "b.FITS", "notes.txt"] {
            std::fs::write(temp.path().join(name), b"").unwrap();
        }
        let (jpgs, fits, _) = discover(temp.path(), &AtomicBool::new(false)).unwrap();
        assert!(jpgs.is_empty());
        assert_eq!(fits.len(), 2);
    }

    /// A minimal JPEG whose COM segment holds `metadata`; enough for metadata checks.
    fn preview_with(path: &Path, metadata: &Value) {
        let json = serde_json::to_vec(metadata).unwrap();
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xfe];
        bytes.extend(u16::try_from(json.len() + 2).unwrap().to_be_bytes());
        bytes.extend(json);
        bytes.extend([0xff, 0xd9]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn incomplete_previews_are_missing_or_lack_metadata_fields() {
        let cache = tempfile::tempdir().unwrap();
        let project = cache.path().join("vst").join("IC 5070");
        let complete: Value = FIELDS
            .iter()
            .map(|key| (key.to_string(), Value::Null))
            .collect();
        let mut without_alias = complete.clone();
        without_alias.as_object_mut().unwrap().remove("Alias");
        preview_with(&project.join("frame_001.jpg"), &complete);
        preview_with(&project.join("frame_002.jpg"), &without_alias);
        // Same stem in another object's directory: not this target's preview.
        preview_with(&cache.path().join("vst/M 31/frame_004.jpg"), &complete);
        let fits = |names: &[&str]| -> Vec<PathBuf> {
            names
                .iter()
                .map(|name| PathBuf::from("lights").join(name))
                .collect()
        };
        let none = AtomicBool::new(false);
        let checked = std::cell::RefCell::new(vec![]);
        let incomplete = incomplete_previews(
            &project,
            &fits(&[
                "frame_001.fits",
                "frame_002.FITS",
                "frame_003.fits",
                "frame_004.fits",
            ]),
            &none,
            &|done, total, _| checked.borrow_mut().push((done, total)),
        )
        .unwrap();
        // frame_002 lacks the Alias key; frame_003 and frame_004 have no preview here.
        assert_eq!(
            incomplete,
            fits(&["frame_002.FITS", "frame_003.fits", "frame_004.fits"])
        );
        assert_eq!(checked.into_inner(), vec![(0, 4), (1, 4), (2, 4), (3, 4)]);
        let missing_dir = cache.path().join("speedy").join("Abell 85");
        assert_eq!(
            incomplete_previews(
                &missing_dir,
                &fits(&["frame_001.fits"]),
                &none,
                &|_, _, _| {}
            )
            .unwrap(),
            fits(&["frame_001.fits"])
        );
        assert!(has_all_fields(&project.join("frame_001.jpg")));
        assert!(!has_all_fields(&project.join("frame_002.jpg")));
        // Filling missing fields with null for the model does not make a preview complete.
        let filled = metadata(&project.join("frame_002.jpg")).unwrap();
        assert_eq!(filled["Alias"], Value::Null);
    }

    #[test]
    fn east_pier_side_previews_are_rotated_by_180_degrees() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        let dataset = load(&root, None, &AtomicBool::new(false)).unwrap();
        let frame = &dataset.frames[0];
        assert_eq!(frame.text("PierSide"), "East");
        assert_eq!(frame.orientation(), Orientation::Rotated180);
        let normal = decode(&frame.path, Orientation::Normal).unwrap();
        let rotated = decode(&frame.path, Orientation::Rotated180).unwrap();
        assert_eq!(rotated.dimensions(), (3112, 2084));
        let (w, h) = normal.dimensions();
        for (x, y) in [(0, 0), (17, 5), (w - 1, h - 1), (w / 2, h / 3)] {
            assert_eq!(
                rotated.get_pixel(x, y),
                normal.get_pixel(w - 1 - x, h - 1 - y)
            );
        }
    }

    #[test]
    fn loading_is_limited_to_the_first_previews_alias_and_object() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/speedy/Abell 85");
        let mut sources: Vec<_> = std::fs::read_dir(&fixture)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jpg"))
            .collect();
        sources.sort();
        let with = |source: &Path, to: &Path, alias: Value, object: &str| {
            let mut metadata = Value::Object(metadata(source).unwrap());
            metadata["Alias"] = alias;
            metadata["Object"] = object.into();
            retag(source, to, &metadata);
        };
        // Path order decides which preview comes first.
        with(
            &sources[0],
            &temp.path().join("a/Abell 85/1.jpg"),
            "speedy".into(),
            "Abell 85",
        );
        with(
            &sources[1],
            &temp.path().join("a/Abell 85/2.jpg"),
            "speedy".into(),
            "Abell 85",
        );
        with(
            &sources[2],
            &temp.path().join("a/Abell 85/3.jpg"),
            "sharpy".into(),
            "Abell 85",
        );
        with(
            &sources[2],
            &temp.path().join("b/M 31/4.jpg"),
            "speedy".into(),
            "M 31",
        );
        with(
            &sources[2],
            &temp.path().join("b/M 31/5.jpg"),
            Value::Null,
            "Abell 85",
        );
        std::fs::write(temp.path().join("0 broken.jpg"), b"not a jpeg").unwrap();
        let dataset = load(temp.path(), Some("review-test"), &AtomicBool::new(false)).unwrap();
        let names: Vec<_> = dataset
            .frames
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["1.jpg", "2.jpg"]);
        assert_eq!(dataset.skipped, 3);
        assert_eq!(
            dataset.target,
            Some(Target {
                alias: "speedy".into(),
                object: "Abell 85".into()
            })
        );
        assert_eq!(dataset.statuses.len(), 1);
        assert!(dataset
            .diagnostics
            .iter()
            .any(|d| d.contains("0 broken.jpg")));
        assert!(dataset
            .diagnostics
            .iter()
            .any(|d| d.starts_with("Showing only Object Abell 85 (Alias speedy): 3 preview(s)")));
    }

    /// Copies a fixture preview to `to`, replacing its COM JSON with `metadata`.
    fn retag(from: &Path, to: &Path, metadata: &Value) {
        let bytes = std::fs::read(from).unwrap();
        let mut position = 2;
        loop {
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
    fn unprocessed_previews_are_previews_minus_own_decisions() {
        let project = tempfile::tempdir().unwrap();
        let none = AtomicBool::new(false);
        for name in ["a.jpg", "b.JPG", "c.jpeg"] {
            std::fs::write(project.path().join(name), b"").unwrap();
        }
        std::fs::write(project.path().join("notes.txt"), b"").unwrap();
        assert_eq!(
            unprocessed_previews(project.path(), "me", &none).unwrap(),
            3
        );
        std::fs::write(
            project.path().join("status-me.json"),
            br#"{"x":{"status":"\u2714"},"y":{"status":"\u2718"}}"#,
        )
        .unwrap();
        // Other reviewers' decisions do not count.
        std::fs::write(project.path().join("status-other.json"), br#"{"z":{}}"#).unwrap();
        assert_eq!(
            unprocessed_previews(project.path(), "me", &none).unwrap(),
            1
        );
        // More decisions than previews (records of removed previews): 0, not negative.
        std::fs::write(
            project.path().join("status-me.json"),
            br#"{"1":{},"2":{},"3":{},"4":{}}"#,
        )
        .unwrap();
        assert_eq!(
            unprocessed_previews(project.path(), "me", &none).unwrap(),
            0
        );
        std::fs::write(project.path().join("status-me.json"), b"not json").unwrap();
        assert!(unprocessed_previews(project.path(), "me", &none).is_err());
        let missing = project.path().join("not cloned");
        assert_eq!(unprocessed_previews(&missing, "me", &none).unwrap(), 0);
    }

    #[test]
    fn previews_are_linked_to_their_fits_originals_only_when_unambiguous() {
        let frame = |name: &str| Frame {
            path: PathBuf::from("cache")
                .join("vst")
                .join("IC 5070")
                .join(name),
            metadata: Map::new(),
            key: None,
            own: Default::default(),
            others: Default::default(),
            writable: true,
            original: None,
            altaz: None,
        };
        let mut frames = vec![
            frame("night 1.jpg"),
            frame("twin.jpg"),
            frame("lonely.jpg"),
            frame("night 1.jpeg"),
        ];
        let lights = PathBuf::from("lights");
        let fits = [
            lights.join("night 1.fits"),
            lights.join("a").join("twin.fits"),
            lights.join("b").join("twin.FITS"),
        ];
        let diagnostics = link_originals(&mut frames, &fits);
        assert_eq!(frames[0].original, Some(lights.join("night 1.fits")));
        assert_eq!(frames[1].original, None);
        assert_eq!(frames[2].original, None);
        // Only createImageCache's `.jpg` previews are linked.
        assert_eq!(frames[3].original, None);
        assert_eq!(diagnostics.len(), 1);
        assert!(
            diagnostics[0].contains("2 FITS files share its name"),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn frames_are_ordered_by_filter_then_duration_then_exposure_start() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test/speedy/Abell 85/ATR2600M_Lacerta FN1506c_Sii_100_600.00_2025-12-07_22-50-44_0.00°C_High Conversion Gain.jpg");
        for (name, filter, duration, start) in [
            ("a.jpg", "Sii", json_number(600.0), "2025-12-07 23:00:00"),
            ("b.jpg", "Ha", json_number(600.0), "2025-12-07 22:00:00"),
            ("c.jpg", "Sii", json_number(60.0), "2025-12-08 01:00:00"),
            ("d.jpg", "Sii", json_number(600.0), "2025-12-07 21:00:00"),
            ("e.jpg", "Sii", Value::Null, "2025-12-07 20:00:00"),
            ("f.jpg", "Ha", json_number(1200.0), "2025-12-07 19:00:00"),
        ] {
            let mut data = Value::Object(metadata(&fixture).unwrap());
            data["FilterName"] = filter.into();
            data["Duration"] = duration;
            data["ExposureStart"] = start.into();
            retag(&fixture, &temp.path().join(name), &data);
        }
        let dataset = load(temp.path(), None, &AtomicBool::new(false)).unwrap();
        let names: Vec<_> = dataset
            .frames
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["b.jpg", "f.jpg", "c.jpg", "d.jpg", "a.jpg", "e.jpg"]
        );
    }

    fn json_number(value: f64) -> Value {
        serde_json::json!(value)
    }

    #[test]
    fn malformed_and_legacy_images_are_reported_without_hiding_good_images() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.jpg"), b"broken").unwrap();
        std::fs::write(dir.path().join("legacy.jpg"), [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        let dataset = load(dir.path(), Some("me"), &AtomicBool::new(false)).unwrap();
        assert!(dataset.frames.is_empty());
        assert_eq!(dataset.diagnostics.len(), 2);
        assert!(dataset.diagnostics.iter().any(|d| d.contains("recreate")));
    }
    #[test]
    fn altitude_and_azimuth_are_computed_when_the_previews_are_read() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test/cdk14/NGC 2467");
        let dataset = load(&root, None, &AtomicBool::new(false)).unwrap();
        assert_eq!(dataset.frames.len(), 5);
        assert!(dataset.frames.iter().all(|frame| frame.altaz.is_some()));
        let frame = dataset
            .frames
            .iter()
            .find(|frame| frame.text("ExposureStart") == "2026-11-30 02:51:18")
            .unwrap();
        // Chile, UTC-5 estimated from the longitude, middle of the 1200 s exposure;
        // NGC 2467 is close to the zenith there, in the north.
        assert_eq!(frame.column(12), "85.9");
        assert_eq!(frame.column(13), "356.2");
        // Not a stored metadata field: the 35 fields are unchanged.
        assert!(!frame.metadata.contains_key("Alt") && !frame.metadata.contains_key("Az"));
        // A preview without site coordinates leaves both cells empty.
        let mut blind = frame.clone();
        blind.metadata.remove("SiteLat");
        blind.altaz = crate::sky::altaz_of(&blind.metadata);
        assert_eq!(
            (blind.column(12), blind.column(13)),
            (String::new(), String::new())
        );
    }
}

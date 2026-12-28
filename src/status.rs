use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::config::atomic_write;
use crate::model::{Decision, Frame};

#[derive(Clone, Debug)]
pub struct ProjectStatus {
    records: Map<String, Value>,
    original: Option<Vec<u8>>,
    /// Keys whose decision changed since the last load or save; merged into
    /// the file on disk when another program changed it meanwhile.
    changed: BTreeSet<String>,
    pub blocked: bool,
    pub dirty: bool,
}

pub type Statuses = BTreeMap<PathBuf, ProjectStatus>;

pub fn filename(user: &str) -> String {
    format!("status-{user}.json")
}

fn read_with_bytes(path: &Path) -> Result<(Map<String, Value>, Vec<u8>)> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let value: Value =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?;
    let records = value
        .as_object()
        .cloned()
        .context("status file must contain an object")?;
    Ok((records, bytes))
}

/// Number of decisions (entries, kept or discarded) in the user's status file
/// in `directory`; 0 when the file does not exist.
pub fn decision_count(directory: &Path, user: &str) -> Result<usize> {
    let path = directory.join(filename(user));
    match std::fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        _ => Ok(read_with_bytes(&path)?.0.len()),
    }
}

#[cfg(test)]
fn read(path: &Path) -> Result<Map<String, Value>> {
    Ok(read_with_bytes(path)?.0)
}

pub fn load(frames: &mut [Frame], user: Option<&str>, diagnostics: &mut Vec<String>) -> Statuses {
    let directories: BTreeSet<PathBuf> = frames
        .iter()
        .filter_map(|f| f.path.parent().map(Path::to_path_buf))
        .collect();
    let mut projects = BTreeMap::new();
    for directory in directories {
        let mut own = ProjectStatus {
            records: Map::new(),
            original: None,
            changed: BTreeSet::new(),
            blocked: user.is_none(),
            dirty: false,
        };
        let mut others: BTreeMap<String, Decision> = BTreeMap::new();
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                diagnostics.push(format!(
                    "listing statuses in {}: {error}",
                    directory.display()
                ));
                own.blocked = true;
                projects.insert(directory, own);
                continue;
            }
        };
        for entry in entries {
            let result = (|| -> Result<()> {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    return Ok(());
                };
                if !name.starts_with("status-") || !name.ends_with(".json") {
                    return Ok(());
                }
                let is_own = user.is_some_and(|user| name == filename(user));
                if !entry.file_type()?.is_file() {
                    if is_own {
                        own.blocked = true;
                    }
                    anyhow::bail!(
                        "status file is not a regular file: {}",
                        entry.path().display()
                    );
                }
                let (records, bytes) = match read_with_bytes(&entry.path()) {
                    Ok(records) => records,
                    Err(error) => {
                        if is_own {
                            own.blocked = true;
                        }
                        return Err(error);
                    }
                };
                if is_own {
                    own.original = Some(bytes);
                    own.records = records;
                } else {
                    for (key, record) in records {
                        let decision = Decision::from_record(&record);
                        let value = others.entry(key).or_default();
                        *value = value.aggregate(decision);
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                diagnostics.push(format!("{error:#}"));
            }
        }
        let mut counts = BTreeMap::new();
        for frame in frames
            .iter()
            .filter(|f| f.path.parent() == Some(directory.as_path()))
        {
            if let Some(key) = &frame.key {
                *counts.entry(key.clone()).or_insert(0) += 1;
            }
        }
        for frame in frames
            .iter_mut()
            .filter(|f| f.path.parent() == Some(directory.as_path()))
        {
            if let Some(key) = &frame.key {
                frame.own = own
                    .records
                    .get(key)
                    .map(Decision::from_record)
                    .unwrap_or_default();
                frame.others = others.get(key).copied().unwrap_or_default();
                frame.writable = !own.blocked && counts.get(key) == Some(&1);
                if counts.get(key) != Some(&1) {
                    diagnostics.push(format!(
                        "ambiguous status key {key:?} in {}",
                        directory.display()
                    ));
                }
            }
        }
        projects.insert(directory, own);
    }
    projects
}

pub fn set(frame: &mut Frame, statuses: &mut Statuses, decision: Decision) {
    if !frame.writable || decision == Decision::New {
        return;
    }
    let Some(key) = &frame.key else { return };
    let Some(project) = frame.path.parent().and_then(|p| statuses.get_mut(p)) else {
        return;
    };
    let record = project
        .records
        .entry(key.clone())
        .or_insert_with(|| Value::Object(Map::new()));
    if !record.is_object() {
        *record = Value::Object(Map::new());
    }
    if let Some(record) = record.as_object_mut() {
        record.insert("status".into(), Value::String(decision.symbol().into()));
        project.changed.insert(key.clone());
        project.dirty = true;
        frame.own = decision;
    }
}

/// Per-image fields written by older versions that rBlink no longer uses.
/// They are dropped from every record when a status file is saved.
pub const OBSOLETE_FIELDS: [&str; 2] = ["statusothers", "startrails"];

fn has_obsolete_fields(records: &Map<String, Value>) -> bool {
    records.values().filter_map(Value::as_object).any(|record| {
        OBSOLETE_FIELDS
            .iter()
            .any(|field| record.contains_key(*field))
    })
}

impl ProjectStatus {
    /// Unsaved decisions, or a readable own file that still holds obsolete
    /// fields and is rewritten to clean them up.
    fn needs_save(&self) -> bool {
        self.dirty || (!self.blocked && has_obsolete_fields(&self.records))
    }
}

fn remove_obsolete_fields(records: &mut Map<String, Value>) {
    for record in records.values_mut().filter_map(Value::as_object_mut) {
        for field in OBSOLETE_FIELDS {
            record.remove(field);
        }
    }
}

/// Saves every own status file that needs it. When a file changed on disk
/// since it was loaded (another rBlink, a sync tool), it is read again and the
/// unsaved decisions are written on top of its current content, so neither
/// side is lost; the returned messages name these files. A changed file that
/// cannot be read is not overwritten, and its decisions stay unsaved.
pub fn save(statuses: &mut Statuses, user: Option<&str>) -> Result<Vec<String>> {
    let mut merged = vec![];
    if !statuses.values().any(ProjectStatus::needs_save) {
        return Ok(merged);
    }
    let user = user.context("cannot save decisions without an OS username")?;
    for (directory, project) in statuses.iter_mut().filter(|(_, s)| s.needs_save()) {
        anyhow::ensure!(
            !project.blocked,
            "invalid status file in {}",
            directory.display()
        );
        let path = directory.join(filename(user));
        let current = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("checking {}", path.display()))
            }
        };
        if current != project.original {
            let mut records = match &current {
                None => Map::new(),
                Some(bytes) => serde_json::from_slice::<Value>(bytes)
                    .ok()
                    .and_then(|value| value.as_object().cloned())
                    .with_context(|| {
                        format!(
                            "{} changed on disk and is no longer a valid status file; \
                             fix or remove it, your decisions are still unsaved",
                            path.display()
                        )
                    })?,
            };
            for key in &project.changed {
                let Some(status) = project.records.get(key).and_then(|r| r.get("status")) else {
                    continue;
                };
                let record = records
                    .entry(key.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !record.is_object() {
                    *record = Value::Object(Map::new());
                }
                if let Some(record) = record.as_object_mut() {
                    record.insert("status".into(), status.clone());
                }
            }
            project.records = records;
            merged.push(format!(
                "{} was changed by another program; your unsaved decisions were merged into it.",
                path.display()
            ));
        }
        remove_obsolete_fields(&mut project.records);
        let bytes = serde_json::to_vec_pretty(&project.records)?;
        atomic_write(&path, &bytes)
            .with_context(|| format!("saving decisions in {}", directory.display()))?;
        project.original = Some(bytes);
        project.changed.clear();
        project.dirty = false;
    }
    Ok(merged)
}

/// Sets each frame's own decision from the in-memory status records, after a
/// save merged decisions written by another program.
pub fn refresh(frames: &mut [Frame], statuses: &Statuses) {
    for frame in frames {
        let (Some(key), Some(project)) = (
            &frame.key,
            frame.path.parent().and_then(|p| statuses.get(p)),
        ) else {
            continue;
        };
        frame.own = project
            .records
            .get(key)
            .map(Decision::from_record)
            .unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame(directory: &Path, name: &str, key: &str) -> Frame {
        Frame {
            path: directory.join(name),
            metadata: Map::new(),
            key: Some(key.into()),
            own: Decision::New,
            others: Decision::New,
            writable: false,
            original: None,
            altaz: None,
        }
    }

    #[test]
    fn own_and_other_decisions_round_trip_without_destroying_records() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(
            a.join(filename("me")),
            br#"{"one":{"status":"","extra":7,"statusothers":"","startrails":"x"},
                "unloaded":{"status":"x","statusothers":"\u2714","startrails":""}}"#,
        )
        .unwrap();
        let other = serde_json::to_vec(&json!({"one":{"status":"\u{2718}"}})).unwrap();
        std::fs::write(a.join(filename("other")), &other).unwrap();
        let mut frames = vec![
            frame(&a, "one.jpg", "one"),
            frame(&b, "two.jpg", "two"),
            frame(&b, "new.jpg", "new"),
        ];
        let mut diagnostics = vec![];
        let mut statuses = load(&mut frames, Some("me"), &mut diagnostics);
        assert!(diagnostics.is_empty());
        assert_eq!(frames[0].own, Decision::Discarded);
        assert_eq!(frames[0].others, Decision::Discarded);
        set(&mut frames[0], &mut statuses, Decision::Kept);
        set(&mut frames[1], &mut statuses, Decision::Discarded);
        save(&mut statuses, Some("me")).unwrap();
        let saved = read(&a.join(filename("me"))).unwrap();
        assert_eq!(saved["one"], json!({"status": "\u{2714}", "extra": 7}));
        // Records of images that are not loaded are kept, minus the obsolete fields.
        assert_eq!(saved["unloaded"], json!({"status": "x"}));
        assert!(!read(&b.join(filename("me"))).unwrap().contains_key("new"));
        assert_eq!(std::fs::read(a.join(filename("other"))).unwrap(), other);
        load(&mut frames, Some("me"), &mut diagnostics);
        assert_eq!(frames[0].own, Decision::Kept);
        assert_eq!(frames[1].own, Decision::Discarded);
        assert_eq!(frames[2].own, Decision::New);
    }

    #[test]
    fn corrupt_own_file_and_duplicate_keys_block_edits() {
        let temp = tempfile::tempdir().unwrap();
        let mut frames = vec![
            frame(temp.path(), "a.jpg", "one"),
            frame(temp.path(), "b.jpg", "one"),
        ];
        std::fs::write(temp.path().join(filename("me")), b"invalid").unwrap();
        let mut diagnostics = vec![];
        let mut statuses = load(&mut frames, Some("me"), &mut diagnostics);
        assert!(!frames[0].writable);
        set(&mut frames[0], &mut statuses, Decision::Kept);
        save(&mut statuses, Some("me")).unwrap();
        assert_eq!(
            std::fs::read(temp.path().join(filename("me"))).unwrap(),
            b"invalid"
        );
        assert!(!diagnostics.is_empty());
    }

    #[test]
    fn saving_cleans_obsolete_fields_even_without_unsaved_decisions() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(filename("me"));
        std::fs::write(
            &path,
            br#"{"one":{"status":"\u2714","statusothers":"","startrails":""},
                "unloaded":{"status":"\u2718","startrails":"x","note":1}}"#,
        )
        .unwrap();
        let other = br#"{"one":{"status":"\u2718","startrails":""}}"#;
        std::fs::write(temp.path().join(filename("other")), other).unwrap();
        let mut frames = vec![frame(temp.path(), "one.jpg", "one")];
        let mut statuses = load(&mut frames, Some("me"), &mut vec![]);
        assert!(statuses.values().all(|s| !s.dirty));
        save(&mut statuses, Some("me")).unwrap();
        assert_eq!(
            Value::Object(read(&path).unwrap()),
            json!({"one": {"status": "\u{2714}"}, "unloaded": {"status": "\u{2718}", "note": 1}})
        );
        // Other reviewers' files are never rewritten.
        assert_eq!(
            std::fs::read(temp.path().join(filename("other"))).unwrap(),
            other
        );
        // Once clean, saving again writes nothing.
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        save(&mut statuses, Some("me")).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            written
        );
    }

    #[test]
    fn repeated_saves_work_and_external_edits_are_merged() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(filename("me"));
        let mut frames = vec![
            frame(temp.path(), "one.jpg", "one"),
            frame(temp.path(), "two.jpg", "two"),
        ];
        let mut statuses = load(&mut frames, Some("me"), &mut vec![]);
        set(&mut frames[0], &mut statuses, Decision::Kept);
        assert!(save(&mut statuses, Some("me")).unwrap().is_empty());
        set(&mut frames[0], &mut statuses, Decision::Discarded);
        save(&mut statuses, Some("me")).unwrap();
        assert_eq!(read(&path).unwrap()["one"]["status"], "\u{2718}");
        // Another program writes the file: its records stay, the unsaved
        // decision is written on top, and the merge is reported.
        std::fs::write(
            &path,
            br#"{"external":{"status":"\u2714"},"one":{"status":"\u2718","note":1},"two":{"status":"\u2718"}}"#,
        )
        .unwrap();
        set(&mut frames[0], &mut statuses, Decision::Kept);
        let notes = save(&mut statuses, Some("me")).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(statuses.values().all(|s| !s.dirty));
        assert_eq!(
            Value::Object(read(&path).unwrap()),
            json!({
                "external": {"status": "\u{2714}"},
                "one": {"status": "\u{2714}", "note": 1},
                "two": {"status": "\u{2718}"}
            })
        );
        // The frames show the merged decisions, including the external one.
        refresh(&mut frames, &statuses);
        assert_eq!(frames[0].own, Decision::Kept);
        assert_eq!(frames[1].own, Decision::Discarded);
        // A deleted file is recreated with the unsaved decisions.
        std::fs::remove_file(&path).unwrap();
        set(&mut frames[1], &mut statuses, Decision::Kept);
        assert_eq!(save(&mut statuses, Some("me")).unwrap().len(), 1);
        assert_eq!(
            Value::Object(read(&path).unwrap()),
            json!({"two": {"status": "\u{2714}"}})
        );
        // A changed file that is not valid JSON is not overwritten.
        std::fs::write(&path, b"broken").unwrap();
        set(&mut frames[0], &mut statuses, Decision::Discarded);
        assert!(save(&mut statuses, Some("me")).is_err());
        assert!(statuses.values().any(|s| s.dirty));
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
    }
}

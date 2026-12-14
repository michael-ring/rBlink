use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::config::{validate_component, Config};
use crate::{process, status};

/// A project directory of a datasource's remote cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub source: String,
    pub name: String,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "Path")]
    path: String,
    #[serde(rename = "IsDir")]
    is_dir: bool,
}

pub fn join(root: &str, relative: &str) -> Result<String> {
    for component in relative.split('/') {
        validate_component(component)?;
    }
    if root.ends_with(':') || root.ends_with('/') {
        Ok(format!("{root}{relative}"))
    } else {
        Ok(format!("{root}/{relative}"))
    }
}

/// The project directories directly below the remote cache `root`
/// (`rclone lsjson --dirs-only`), sorted and validated as directory names.
fn list_projects(program: &Path, root: &str, cancel: &AtomicBool) -> Result<Vec<String>> {
    let output = process::run(
        program,
        &["lsjson".into(), root.into(), "--dirs-only".into()],
        cancel,
        &|_| {},
        process::Errors::Hidden,
    )?;
    parse_projects(&output)
}

fn parse_projects(output: &[u8]) -> Result<Vec<String>> {
    let entries: Vec<Entry> =
        serde_json::from_slice(output).context("invalid rclone lsjson output")?;
    let mut projects = vec![];
    for entry in entries.into_iter().filter(|entry| entry.is_dir) {
        validate_component(&entry.path)?;
        projects.push(entry.path);
    }
    projects.sort();
    Ok(projects)
}

/// `rclone copy` of the JPEG previews of a remote cache into the local cache:
/// missing previews only, nothing is overwritten or deleted.
pub fn clone_args(remote: &str, local: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["copy".into(), remote.into(), local.as_os_str().into()];
    args.extend(
        [
            "--transfers",
            "4",
            "--use-json-log",
            "--stats",
            "1s",
            "--stats-log-level",
            "NOTICE",
            "--ignore-existing",
            "--include",
            "*.[jJ][pP][gG]",
            "--include",
            "*.[jJ][pP][eE][gG]",
            "--exclude",
            "*",
        ]
        .map(Into::into),
    );
    args
}

/// A datasource to clone: its name, remote `CachePath` and local directory.
#[derive(Clone, Debug)]
pub struct CloneTarget {
    pub name: String,
    pub remote: String,
    pub local: PathBuf,
}

/// What a running clone reports for one datasource (by index).
#[derive(Clone, Debug, PartialEq)]
pub enum CloneEvent {
    /// The remote project listing is done; previews are being copied.
    Copying,
    Stats(process::TransferStats),
}

/// Clones all `targets` at the same time, one owned rclone process each: first
/// lists the remote projects, then copies the missing JPEG previews. Returns,
/// per target, the remote project names or the error. Cancellation stops every
/// running rclone process; a failed target does not stop the others.
pub fn clone_datasources(
    targets: &[CloneTarget],
    cancel: &AtomicBool,
    report: &(dyn Fn(usize, CloneEvent) + Sync),
) -> Vec<Result<Vec<String>>> {
    let program = match process::executable("rclone") {
        Ok(program) => program,
        Err(error) => {
            let message = format!("{error:#}");
            return targets
                .iter()
                .map(|_| Err(anyhow::anyhow!("{message}")))
                .collect();
        }
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .iter()
            .enumerate()
            .map(|(index, target)| {
                let program = &program;
                scope.spawn(move || -> Result<Vec<String>> {
                    let projects = list_projects(program, &target.remote, cancel)
                        .with_context(|| format!("listing {}", target.remote))?;
                    report(index, CloneEvent::Copying);
                    std::fs::create_dir_all(&target.local)
                        .with_context(|| format!("creating {}", target.local.display()))?;
                    process::transfer(
                        program,
                        &clone_args(&target.remote, &target.local),
                        cancel,
                        &|_| {},
                        &|stats| report(index, CloneEvent::Stats(stats.clone())),
                    )
                    .with_context(|| format!("copying previews of {}", target.name))?;
                    Ok(projects)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("clone thread panicked")))
            })
            .collect()
    })
}

pub fn copy_args(
    from: &std::ffi::OsStr,
    to: &std::ffi::OsStr,
    phase: usize,
    user: &str,
) -> Result<Vec<OsString>> {
    validate_component(user)?;
    let mut args: Vec<OsString> = vec![
        "copy".into(),
        from.into(),
        to.into(),
        "--transfers".into(),
        "4".into(),
        "--use-json-log".into(),
        "--stats".into(),
        "1s".into(),
        "--stats-log-level".into(),
        "NOTICE".into(),
    ];
    match phase {
        // Uploads compare sizes only: a local preview replaces a remote one of a
        // different size (for example after createImageCache completed its
        // metadata). Downloads never overwrite existing local previews.
        0 | 2 => args.extend(
            [
                if phase == 0 {
                    "--size-only"
                } else {
                    "--ignore-existing"
                },
                "--include",
                "*.[jJ][pP][gG]",
                "--include",
                "*.[jJ][pP][eE][gG]",
                "--exclude",
                "*",
            ]
            .map(Into::into),
        ),
        1 => {
            args.push("--ignore-times".into());
            let escaped: String = status::filename(user)
                .chars()
                .flat_map(|c| {
                    if "[]{}\\*?".contains(c) {
                        vec!['\\', c]
                    } else {
                        vec![c]
                    }
                })
                .collect();
            args.extend([
                "--include".into(),
                escaped.into(),
                "--exclude".into(),
                "*".into(),
            ]);
        }
        3 => {
            args.extend(["--ignore-times", "--include", "*.json", "--exclude", "*"].map(Into::into))
        }
        _ => anyhow::bail!("invalid transfer phase"),
    }
    Ok(args)
}

/// Where a sync is: which of the four steps, for which local directory, and
/// rclone's latest stats for it (`None` until rclone reports).
pub struct SyncProgress<'a> {
    /// 0 to 3, see [`SYNC_STEPS`].
    pub step: usize,
    /// Index of the current target within the step, and the number of targets
    /// (one for Sync project, one per enabled datasource for Sync all).
    pub target: usize,
    pub targets: usize,
    /// Datasource name for Sync all; `None` for Sync project.
    pub datasource: Option<&'a str>,
    pub local: &'a Path,
    pub stats: Option<&'a process::TransferStats>,
}

/// The four sync steps, in order.
pub const SYNC_STEPS: [&str; 4] = [
    "Uploading missing previews",
    "Uploading own decisions",
    "Downloading missing previews",
    "Downloading decisions",
];

pub fn sync(
    config: &Config,
    cache_root: &Path,
    selected: Option<(&str, &str, &Path)>,
    user: &str,
    cancel: &AtomicBool,
    activity: &dyn Fn(String),
    progress: &dyn Fn(SyncProgress),
) -> Result<()> {
    let program = process::executable("rclone")?;
    let mut targets: Vec<(Option<&str>, PathBuf, String)> = vec![];
    if let Some((source, project, local)) = selected {
        let settings = config
            .datasources
            .get(source)
            .filter(|s| s.enabled)
            .context("selected project has no enabled datasource")?;
        targets.push((None, local.into(), join(&settings.cache, project)?));
    } else {
        for (name, source) in config.datasources.iter().filter(|(_, s)| s.enabled) {
            targets.push((Some(name), cache_root.join(name), source.cache.clone()));
        }
    }
    for (phase, label) in SYNC_STEPS.iter().enumerate() {
        for (target, (datasource, local, remote)) in targets.iter().enumerate() {
            let report = |stats: Option<&process::TransferStats>| {
                progress(SyncProgress {
                    step: phase,
                    target,
                    targets: targets.len(),
                    datasource: *datasource,
                    local,
                    stats,
                })
            };
            anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
            if phase <= 1 && !local.exists() {
                continue;
            }
            if phase == 1 {
                let expected = status::filename(user);
                let mut found = false;
                for entry in walkdir::WalkDir::new(local).follow_links(false) {
                    let entry = entry?;
                    if entry.file_type().is_file() && entry.file_name() == expected.as_str() {
                        found = true;
                        break;
                    }
                }
                if !found {
                    continue;
                }
            }
            if phase >= 2 {
                std::fs::create_dir_all(local)?;
            }
            activity(format!("{label}: {}", local.display()));
            report(None);
            let (from, to) = if phase < 2 {
                (local.as_os_str(), std::ffi::OsStr::new(remote))
            } else {
                (std::ffi::OsStr::new(remote), local.as_os_str())
            };
            process::transfer(
                &program,
                &copy_args(from, to, phase, user)?,
                cancel,
                activity,
                &|stats| report(Some(stats)),
            )
            .with_context(|| format!("{label} for {}", local.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn remote_join_preserves_colons_and_rejects_traversal() {
        assert_eq!(join("cache:", "NGC 2467").unwrap(), "cache:NGC 2467");
        assert_eq!(
            join("cache:cache/cdk14/", "NGC 2467").unwrap(),
            "cache:cache/cdk14/NGC 2467"
        );
        assert!(join("cache:", "../other").is_err());
        assert!(join("cache:", "/other").is_err());
    }

    #[test]
    fn clone_copies_only_missing_jpegs_and_lists_valid_projects() {
        let local = Path::new("cache root").join("vst");
        let args = clone_args("cache:cache/vst/", &local);
        let text: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            text[..3],
            ["copy", "cache:cache/vst/", local.to_str().unwrap()]
        );
        for flag in [
            "--ignore-existing",
            "--use-json-log",
            "*.[jJ][pP][gG]",
            "*.[jJ][pP][eE][gG]",
        ] {
            assert!(text.contains(&flag), "{flag}");
        }
        assert_eq!(text[text.len() - 2..], ["--exclude", "*"]);
        assert!(!text
            .iter()
            .any(|arg| arg.contains("json") && *arg != "--use-json-log"));
        let projects = parse_projects(
            br#"[{"Path":"M 31","IsDir":true},{"Path":"Abell 85","IsDir":true},
                 {"Path":"notes.txt","IsDir":false}]"#,
        )
        .unwrap();
        assert_eq!(projects, ["Abell 85", "M 31"]);
        assert!(parse_projects(br#"[{"Path":"a/../b","IsDir":true}]"#).is_err());
        assert!(parse_projects(b"not json").is_err());
    }

    #[test]
    fn optional_real_rclone_clones_datasources_in_parallel() {
        if process::executable("rclone").is_err() {
            eprintln!("rclone not installed; skipping optional local integration test");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let remote = |name: &str, files: &[(&str, &[u8])]| {
            let root = temp.path().join("remote").join(name);
            for (file, bytes) in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }
            root.to_str().unwrap().to_string()
        };
        let cdk = remote(
            "cdk14",
            &[
                ("NGC 2467/a.jpg", b"remote a"),
                ("NGC 2467/b.JPG", b"remote b"),
                ("NGC 2467/status-other.json", b"{}"),
                ("NGC 2467/original.fits", b"never"),
            ],
        );
        let vst = remote(
            "vst",
            &[("IC 5070/c.jpeg", b"remote c"), ("M 31/d.jpg", b"remote d")],
        );
        let cache = temp.path().join("cache");
        // An existing local preview is never overwritten by the clone.
        std::fs::create_dir_all(cache.join("cdk14/NGC 2467")).unwrap();
        std::fs::write(cache.join("cdk14/NGC 2467/a.jpg"), b"local").unwrap();
        let target = |name: &str, remote: String| CloneTarget {
            name: name.into(),
            remote,
            local: cache.join(name),
        };
        let targets = [
            target("cdk14", cdk),
            target("vst", vst),
            target(
                "missing",
                temp.path().join("no such remote").to_str().unwrap().into(),
            ),
        ];
        let events = std::sync::Mutex::new(vec![]);
        let results = clone_datasources(&targets, &AtomicBool::new(false), &|index, event| {
            events.lock().unwrap().push((index, event));
        });
        assert_eq!(results[0].as_ref().unwrap(), &["NGC 2467"]);
        assert_eq!(results[1].as_ref().unwrap(), &["IC 5070", "M 31"]);
        assert!(results[2].is_err());
        assert_eq!(
            std::fs::read(cache.join("cdk14/NGC 2467/a.jpg")).unwrap(),
            b"local"
        );
        assert_eq!(
            std::fs::read(cache.join("cdk14/NGC 2467/b.JPG")).unwrap(),
            b"remote b"
        );
        assert!(!cache.join("cdk14/NGC 2467/status-other.json").exists());
        assert!(!cache.join("cdk14/NGC 2467/original.fits").exists());
        assert_eq!(
            std::fs::read(cache.join("vst/M 31/d.jpg")).unwrap(),
            b"remote d"
        );
        assert!(!cache.join("missing").exists());
        let events = events.into_inner().unwrap();
        for index in [0, 1] {
            assert!(events.contains(&(index, CloneEvent::Copying)), "{events:?}");
        }
        assert!(!events.contains(&(2, CloneEvent::Copying)));
    }

    #[test]
    fn sync_arguments_are_separate_and_only_own_status_uploads() {
        let from = std::ffi::OsStr::new("/cache with spaces");
        let to = std::ffi::OsStr::new("remote:cache");
        for phase in 0..4 {
            let args = copy_args(from, to, phase, "reviewer").unwrap();
            assert_eq!(args[1], from);
            assert_eq!(args[2], to);
            let text: Vec<_> = args.iter().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(text.contains(&"--ignore-existing"), phase == 2);
            assert_eq!(text.contains(&"--size-only"), phase == 0);
            if phase == 1 {
                assert!(text.contains(&"status-reviewer.json"));
                assert!(!text.contains(&"*.json"));
            }
        }
    }

    #[test]
    fn optional_real_rclone_sync_uses_only_temporary_local_directories() {
        if process::executable("rclone").is_err() {
            eprintln!("rclone not installed; skipping optional local integration test");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("local");
        let remote = temp.path().join("remote");
        let project = local.join("scope").join("target");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(remote.join("target")).unwrap();
        std::fs::write(project.join("local.jpg"), b"local preview").unwrap();
        std::fs::write(project.join("original.fits"), b"original must not transfer").unwrap();
        std::fs::write(project.join("status-me.json"), b"my decision").unwrap();
        std::fs::write(project.join("status-other.json"), b"do not upload").unwrap();
        std::fs::write(remote.join("target/remote.jpg"), b"remote preview").unwrap();
        // Different size: the local preview replaces it on upload.
        std::fs::write(remote.join("target/local.jpg"), b"existing preview").unwrap();
        // Same size, different content: not uploaded (sizes are compared only).
        std::fs::write(project.join("same.jpg"), b"local 1").unwrap();
        std::fs::write(remote.join("target/same.jpg"), b"other 1").unwrap();
        // Differing sizes on both sides: the upload wins, and the later download
        // does not replace the existing local preview.
        std::fs::write(project.join("mine.jpg"), b"mine").unwrap();
        std::fs::write(remote.join("target/mine.jpg"), b"remote longer").unwrap();
        std::fs::write(remote.join("target/status-other.json"), b"other decision").unwrap();
        let config = Config {
            last_dir: temp.path().into(),
            datasources: BTreeMap::from([(
                "scope".into(),
                crate::config::Source {
                    enabled: true,
                    cache: remote.to_str().unwrap().into(),
                    images: remote.to_str().unwrap().into(),
                },
            )]),
        };
        let steps = std::cell::RefCell::new(vec![]);
        let stats_seen = std::cell::Cell::new(false);
        sync(
            &config,
            &local,
            None,
            "me",
            &AtomicBool::new(false),
            &|_| {},
            &|progress| {
                match progress.stats {
                    None => steps.borrow_mut().push(progress.step),
                    Some(_) => stats_seen.set(true),
                }
                assert!(progress.local.ends_with("local/scope"));
            },
        )
        .unwrap();
        // Every step is announced once, in order, before rclone runs.
        assert_eq!(steps.into_inner(), vec![0, 1, 2, 3]);
        // rclone's --stats 1s may not fire for such small transfers; just log it.
        eprintln!("rclone stats reported: {}", stats_seen.get());
        assert_eq!(
            std::fs::read(project.join("remote.jpg")).unwrap(),
            b"remote preview"
        );
        assert_eq!(
            std::fs::read(project.join("local.jpg")).unwrap(),
            b"local preview"
        );
        assert_eq!(
            std::fs::read(remote.join("target/local.jpg")).unwrap(),
            b"local preview"
        );
        assert_eq!(
            std::fs::read(remote.join("target/same.jpg")).unwrap(),
            b"other 1"
        );
        assert_eq!(std::fs::read(project.join("same.jpg")).unwrap(), b"local 1");
        // The upload replaced the remote copy, so both sides now hold the local one.
        assert_eq!(
            std::fs::read(remote.join("target/mine.jpg")).unwrap(),
            b"mine"
        );
        assert_eq!(std::fs::read(project.join("mine.jpg")).unwrap(), b"mine");
        assert_eq!(
            std::fs::read(remote.join("target/status-me.json")).unwrap(),
            b"my decision"
        );
        assert_eq!(
            std::fs::read(project.join("status-other.json")).unwrap(),
            b"other decision"
        );
        assert!(!remote.join("target/original.fits").exists());
    }
}

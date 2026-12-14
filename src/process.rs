use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use anyhow::{bail, Context, Result};

const OUTPUT_LIMIT: usize = 32 * 1024 * 1024;
const TAIL_LIMIT: usize = 16 * 1024;

pub fn executable(name: &str) -> Result<PathBuf> {
    let names = executable_names(name, env!("RBLINK_TARGET"));
    let application = std::env::current_exe()?;
    let mut directories = vec![application
        .parent()
        .context("application has no directory")?
        .to_path_buf()];
    if let Some(paths) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&paths));
    }
    find_executable(&names, &directories).with_context(|| {
        format!(
            "{} is missing; install it beside rBlink or on PATH",
            names.join(" or ")
        )
    })
}

/// An executable given explicitly by the user (for example on the command
/// line). It is used as is, without searching; a missing file is an error.
pub fn explicit_executable(path: &Path) -> Result<PathBuf> {
    anyhow::ensure!(
        path.is_file(),
        "{} does not exist or is not a file",
        path.display()
    );
    Ok(path.to_path_buf())
}

/// The cache directory of a set of FITS files, as `createImageCache` names it:
/// `<cache root>/<alias>/<object>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectDir {
    pub alias: String,
    pub object: String,
}

impl ProjectDir {
    pub fn below(&self, cache_root: &Path) -> PathBuf {
        cache_root.join(&self.alias).join(&self.object)
    }
}

/// Asks `createImageCache --detect-alias-object` for the cache directory of the
/// FITS files below `basedir`.
pub fn detect_alias_object(
    program: &Path,
    basedir: &Path,
    cancel: &AtomicBool,
) -> Result<ProjectDir> {
    let output = run(
        program,
        &[
            "--basedir".into(),
            basedir.as_os_str().into(),
            "--detect-alias-object".into(),
        ],
        cancel,
        &|_| {},
        Errors::Shown,
    )
    .map_err(|error| {
        if cancel.load(Ordering::Relaxed) {
            anyhow::anyhow!("operation cancelled")
        } else {
            error.context(format!(
                "no telescope alias and object detected for the FITS files in {}; check \
                 that their telescope is configured in createImageCache.json and that they \
                 have an Object",
                basedir.display()
            ))
        }
    })?;
    parse_alias_object(&output)
}

/// The `<alias>/<object>` line printed by `--detect-alias-object`. The separator
/// is always `/`; both parts must be valid directory names.
fn parse_alias_object(output: &[u8]) -> Result<ProjectDir> {
    const FLAG: &str = "createImageCache --detect-alias-object";
    let text =
        std::str::from_utf8(output).with_context(|| format!("{FLAG} output is not UTF-8"))?;
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines
        .next()
        .with_context(|| format!("{FLAG} printed nothing"))?;
    anyhow::ensure!(lines.next().is_none(), "{FLAG} printed more than one line");
    let (alias, object) = line
        .split_once('/')
        .with_context(|| format!("{FLAG} printed {line:?}, not <alias>/<object>"))?;
    for part in [alias, object] {
        crate::config::validate_component(part)
            .with_context(|| format!("{FLAG} printed {line:?}"))?;
    }
    Ok(ProjectDir {
        alias: alias.into(),
        object: object.into(),
    })
}

fn executable_names(name: &str, target: &str) -> Vec<String> {
    let extension = if target.contains("-windows-") {
        ".exe"
    } else {
        ""
    };
    let mut names = vec![format!("{name}{extension}")];
    if name == "createImageCache" {
        names.push(format!("{name}-{target}{extension}"));
    }
    names
}

fn find_executable(names: &[String], directories: &[PathBuf]) -> Option<PathBuf> {
    // Exhaust the short-name search before trying the platform-specific fallback.
    for name in names {
        for directory in directories {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn pump(
    mut pipe: impl Read + Send + 'static,
    stdout: bool,
    tx: mpsc::SyncSender<(bool, Vec<u8>)>,
) -> std::thread::JoinHandle<std::io::Result<()>> {
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        loop {
            let length = pipe.read(&mut buffer)?;
            if length == 0 {
                return Ok(());
            }
            if tx.send((stdout, buffer[..length].to_vec())).is_err() {
                return Ok(());
            }
        }
    })
}

/// Whether a failing helper's error output (stderr) goes into the error
/// message. createImageCache's messages are meant for the user (for example
/// where its configuration file is broken); rclone's output can contain
/// credentials and stays hidden.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Errors {
    Hidden,
    Shown,
}

/// At most this many of the last stderr lines are shown with [`Errors::Shown`].
const SHOWN_ERROR_LINES: usize = 40;

pub fn run(
    program: &std::path::Path,
    args: &[OsString],
    cancel: &AtomicBool,
    activity: &dyn Fn(String),
    errors: Errors,
) -> Result<Vec<u8>> {
    execute(program, args, cancel, activity, &|_| {}, true, errors)
}

pub fn stream(
    program: &std::path::Path,
    args: &[OsString],
    cancel: &AtomicBool,
    activity: &dyn Fn(String),
    errors: Errors,
) -> Result<()> {
    execute(program, args, cancel, activity, &|_| {}, false, errors).map(|_| ())
}

/// Like [`stream`], also reporting each parsed rclone stats line to `stats`.
pub fn transfer(
    program: &std::path::Path,
    args: &[OsString],
    cancel: &AtomicBool,
    activity: &dyn Fn(String),
    stats: &dyn Fn(&TransferStats),
) -> Result<()> {
    execute(
        program,
        args,
        cancel,
        activity,
        stats,
        false,
        Errors::Hidden,
    )
    .map(|_| ())
}

fn execute(
    program: &std::path::Path,
    args: &[OsString],
    cancel: &AtomicBool,
    activity: &dyn Fn(String),
    on_stats: &dyn Fn(&TransferStats),
    capture: bool,
    errors: Errors,
) -> Result<Vec<u8>> {
    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;
    let stdout = child.stdout.take().context("missing child stdout")?;
    let stderr = child.stderr.take().context("missing child stderr")?;
    let (tx, rx) = mpsc::sync_channel(32);
    let a = pump(stdout, true, tx.clone());
    let b = pump(stderr, false, tx);
    let mut output = vec![];
    let mut tail = vec![];
    let mut lines = [Vec::new(), Vec::new()];
    let mut failure = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            failure = Some("operation cancelled");
            break;
        }
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok((is_stdout, bytes)) => {
                if is_stdout && capture {
                    if output.len() + bytes.len() > OUTPUT_LIMIT {
                        failure = Some("helper output exceeds 32 MiB");
                        break;
                    }
                    output.extend_from_slice(&bytes);
                } else if !is_stdout {
                    tail.extend_from_slice(&bytes);
                    if tail.len() > TAIL_LIMIT {
                        tail.drain(..tail.len() - TAIL_LIMIT);
                    }
                }
                let line = &mut lines[usize::from(is_stdout)];
                for byte in bytes {
                    if byte == b'\n' || byte == b'\r' {
                        if !line.is_empty() {
                            let text = String::from_utf8_lossy(line);
                            // Never forward arbitrary helper logs (which can contain credentials).
                            // rclone's numeric stats and filenames are sufficient for progress.
                            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                                if let Some(stats) = value.get("stats") {
                                    let stats = TransferStats::parse(stats);
                                    activity(stats.summary());
                                    on_stats(&stats);
                                }
                            } else if is_stdout && text.starts_with("Working on ") {
                                activity(text.chars().take(240).collect());
                            } else if is_stdout && text.starts_with("Writing preview for ") {
                                activity("Writing preview".into());
                            }
                            line.clear();
                        }
                    } else if line.len() < TAIL_LIMIT {
                        line.push(byte);
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    if failure.is_some() {
        // Only this operation's child is ever terminated.
        if child.try_wait()?.is_none() {
            child.kill().context("cancelling helper process")?;
        }
    }
    let exit = child.wait().context("waiting for helper process")?;
    drop(rx);
    for handle in [a, b] {
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("helper pipe reader panicked"))??;
    }
    if let Some(failure) = failure {
        bail!("{failure}")
    }
    if !exit.success() {
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        if errors == Errors::Shown {
            if let Some(text) = shown_errors(&tail) {
                bail!("{name} exited with {exit}. Its message:\n{text}");
            }
        }
        // Keep secrets out of UI/logs; expose status and identify the failing tool.
        bail!("{name} exited with {exit}; check its configuration and access permissions ({} bytes of diagnostic output)",
            tail.len());
    }
    Ok(output)
}

/// The last [`SHOWN_ERROR_LINES`] lines of a helper's stderr tail, without a
/// line cut off at the start of the tail; `None` when it printed nothing.
fn shown_errors(tail: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(tail);
    let text = if tail.len() >= TAIL_LIMIT {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    let lines: Vec<&str> = text.trim_end().lines().collect();
    if lines.iter().all(|line| line.trim().is_empty()) {
        return None;
    }
    let skipped = lines.len().saturating_sub(SHOWN_ERROR_LINES);
    let mut shown = lines[skipped..].join("\n");
    if skipped > 0 || tail.len() >= TAIL_LIMIT {
        shown = format!("(earlier lines left out)\n{shown}");
    }
    Some(shown)
}

/// One rclone `--stats` report, parsed from its JSON log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransferStats {
    pub bytes: u64,
    pub total_bytes: u64,
    /// Bytes per second.
    pub speed: f64,
    /// Files being transferred right now, with their percentage.
    pub active: Vec<(String, i64)>,
}

impl TransferStats {
    fn parse(stats: &serde_json::Value) -> Self {
        let active = stats["transferring"]
            .as_array()
            .map(|tasks| {
                tasks
                    .iter()
                    .map(|task| {
                        let name = task["name"].as_str().unwrap_or("file");
                        (
                            name.chars().take(240).collect(),
                            task["percentage"].as_i64().unwrap_or(0),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            bytes: stats["bytes"].as_u64().unwrap_or(0),
            total_bytes: stats["totalBytes"].as_u64().unwrap_or(0),
            speed: stats["speed"].as_f64().unwrap_or(0.0),
            active,
        }
    }

    /// Transferred share of the bytes known so far; `None` while nothing is known.
    pub fn fraction(&self) -> Option<f32> {
        (self.total_bytes > 0)
            .then(|| (self.bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32)
    }

    /// Status-line text: overall bytes and speed, plus up to four active files.
    pub fn summary(&self) -> String {
        let tasks = self
            .active
            .iter()
            .take(4)
            .map(|(name, percent)| {
                format!(
                    "{} ({percent}%)",
                    name.chars().take(120).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");
        format!(
            "{:.1}/{:.1} MiB - {:.1} MiB/s {tasks}",
            self.bytes as f64 / 1048576.0,
            self.total_bytes as f64 / 1048576.0,
            self.speed / 1048576.0
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detected_alias_object_is_two_valid_directory_names() {
        let dir = |alias: &str, object: &str| ProjectDir {
            alias: alias.into(),
            object: object.into(),
        };
        assert_eq!(
            parse_alias_object(b"cdk14/NGC 2467\n").unwrap(),
            dir("cdk14", "NGC 2467")
        );
        assert_eq!(
            parse_alias_object(b"  speedy/Abell 85 \r\n\n").unwrap(),
            dir("speedy", "Abell 85")
        );
        assert_eq!(
            dir("vst", "IC 5070").below(Path::new("cache")),
            Path::new("cache").join("vst").join("IC 5070")
        );
        for bad in [
            &b""[..],
            b"\n",
            b"speedy\n",
            b"a/b\nc/d\n",
            b"../x\n",
            b"a/b/c\n",
            b"a/..\n",
            b"/x\n",
            b"a\\b/c\n",
            b"\xff/x\n",
        ] {
            assert!(parse_alias_object(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn detect_alias_object_runs_create_image_cache_and_reports_failure() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let lights = dir.path().join("my lights");
        let ok = script(
            "ok",
            r#"[ "$1" = --basedir ] && [ "$3" = --detect-alias-object ] && [ -n "$2" ] && echo 'speedy/Abell 85'"#,
        );
        let none = AtomicBool::new(false);
        assert_eq!(
            detect_alias_object(&ok, &lights, &none).unwrap(),
            ProjectDir {
                alias: "speedy".into(),
                object: "Abell 85".into()
            }
        );
        let unknown = script("unknown", "echo 'error: no scope alias' >&2; exit 1");
        let error = format!(
            "{:#}",
            detect_alias_object(&unknown, &lights, &none).unwrap_err()
        );
        assert!(
            error.contains("no telescope alias and object detected"),
            "{error}"
        );
    }

    #[test]
    fn explicit_executable_is_used_as_given_or_reported_missing() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("create Image Cache");
        assert!(explicit_executable(&tool).is_err());
        assert!(explicit_executable(dir.path()).is_err());
        std::fs::write(&tool, b"").unwrap();
        assert_eq!(explicit_executable(&tool).unwrap(), tool);
    }

    #[test]
    fn platform_names_match_release_artifacts() {
        for target in [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-pc-windows-gnu",
        ] {
            let ext = if target.contains("windows") {
                ".exe"
            } else {
                ""
            };
            assert_eq!(
                executable_names("createImageCache", target),
                vec![
                    format!("createImageCache{ext}"),
                    format!("createImageCache-{target}{ext}"),
                ]
            );
            assert_eq!(
                executable_names("rclone", target),
                vec![format!("rclone{ext}")]
            );
        }
    }

    #[test]
    fn short_name_precedes_fallback_and_application_directory_precedes_path() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("app");
        let path = temp.path().join("path with spaces");
        std::fs::create_dir(&app).unwrap();
        std::fs::create_dir(&path).unwrap();
        let names = executable_names("createImageCache", "aarch64-apple-darwin");
        let directories = vec![app.clone(), path.clone()];
        assert_eq!(find_executable(&names, &directories), None);
        std::fs::write(path.join(&names[1]), b"").unwrap();
        assert_eq!(
            find_executable(&names, &directories),
            Some(path.join(&names[1]))
        );
        std::fs::write(app.join(&names[1]), b"").unwrap();
        assert_eq!(
            find_executable(&names, &directories),
            Some(app.join(&names[1]))
        );
        std::fs::write(path.join(&names[0]), b"").unwrap();
        assert_eq!(
            find_executable(&names, &directories),
            Some(path.join(&names[0]))
        );
        std::fs::write(app.join(&names[0]), b"").unwrap();
        assert_eq!(
            find_executable(&names, &directories),
            Some(app.join(&names[0]))
        );
    }

    #[test]
    fn missing_process_is_an_error_and_precancel_does_not_spawn() {
        let cancel = AtomicBool::new(false);
        assert!(run(
            std::path::Path::new("nonexistent-rblink-helper"),
            &[],
            &cancel,
            &|_| {},
            Errors::Hidden
        )
        .is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(run(
            std::path::Path::new("nonexistent-rblink-helper"),
            &[],
            &cancel,
            &|_| {},
            Errors::Hidden
        )
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
    }

    #[test]
    fn numeric_progress_is_parsed() {
        let stats = TransferStats::parse(&serde_json::json!({"bytes":1048576,"totalBytes":2097152,
            "speed":1048576,"transferring":[{"name":"a file.jpg","percentage":50}]}));
        let text = stats.summary();
        assert!(text.contains("1.0/2.0"));
        assert!(text.contains("a file.jpg (50%)"));
        assert_eq!(stats.fraction(), Some(0.5));
        assert_eq!(stats.active, vec![("a file.jpg".to_string(), 50)]);
        let empty = TransferStats::parse(&serde_json::json!({}));
        assert_eq!(empty.fraction(), None);
        assert!(empty.active.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn process_drains_both_pipes_checks_exit_and_cancels() {
        // Controlled shell fixtures are used only in tests; application commands never use a shell.
        let program = std::path::Path::new("/bin/sh");
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let output = run(program, &["-c".into(),
            "i=0; while [ \"$i\" -lt 2000 ]; do printf 'output\\n'; printf 'diagnostic\\n' >&2; i=$((i+1)); done".into()],
            &cancel, &|_| {}, Errors::Hidden).unwrap();
        assert_eq!(output.len(), 14000);
        assert!(run(
            program,
            &["-c".into(), "exit 3".into()],
            &cancel,
            &|_| {},
            Errors::Hidden
        )
        .is_err());
        // Hidden: only the status and the size; shown: the helper's own words.
        let failing = |errors| {
            format!("{:#}", run(program, &["-c".into(),
                "printf 'warning one\\n' >&2; printf 'invalid JSON in x.json at line 3\\n  3 | bad\\n' >&2; exit 1".into()],
                &cancel, &|_| {}, errors).unwrap_err())
        };
        let hidden = failing(Errors::Hidden);
        assert!(
            !hidden.contains("invalid JSON") && hidden.contains("bytes of diagnostic output"),
            "{hidden}"
        );
        let shown = failing(Errors::Shown);
        assert!(
            shown
                .contains("Its message:\nwarning one\ninvalid JSON in x.json at line 3\n  3 | bad"),
            "{shown}"
        );
        // Long output: only the last lines, marked as shortened.
        let long = format!("{:#}", run(program, &["-c".into(),
            "i=0; while [ \"$i\" -lt 100 ]; do echo \"line $i\" >&2; i=$((i+1)); done; exit 2".into()],
            &cancel, &|_| {}, Errors::Shown).unwrap_err());
        assert!(
            long.contains("(earlier lines left out)\nline 60\n") && long.ends_with("line 99"),
            "{long}"
        );
        assert!(!long.contains("line 59"));
        let c = cancel.clone();
        let timer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.store(true, Ordering::Relaxed);
        });
        let start = std::time::Instant::now();
        assert!(run(
            program,
            &["-c".into(), "while :; do :; done".into()],
            &cancel,
            &|_| {},
            Errors::Hidden
        )
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
        timer.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}

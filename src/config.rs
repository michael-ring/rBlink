use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

#[derive(Clone)]
pub struct Source {
    pub enabled: bool,
    /// `CachePath`.
    pub cache: String,
    /// `ImagesPath`: required, but reserved for deleting remote originals.
    #[allow(dead_code)]
    pub images: String,
}

#[derive(Clone)]
pub struct Config {
    pub datasources: BTreeMap<String, Source>,
    /// `lastUsedLocalDir`; empty when missing or unusable (see [`Config::load`]).
    pub last_dir: PathBuf,
}

/// Advice appended to every problem with `rBlink.json`.
const FIX_ADVICE: &str = "Fix the file or replace it with a copy of rBlink.json.sample.";

impl Config {
    /// Reads `rBlink.json`. Syntax errors and wrong content are reported in the
    /// words of the file (keys, line, the line itself, a hint), not as Rust
    /// types. A missing or unusable `lastUsedLocalDir` is only a warning
    /// (returned next to the configuration): the Open... dialog then starts in
    /// the home directory.
    pub fn load(path: &Path) -> Result<(Self, Vec<String>)> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let text = String::from_utf8(bytes).map_err(|_| {
            anyhow::anyhow!(
                "{} is not UTF-8 text; save it as UTF-8. {FIX_ADVICE}",
                path.display()
            )
        })?;
        let root: Value = serde_json::from_str(&text)
            .map_err(|error| anyhow::anyhow!(describe_json_error(path, &text, &error)))?;
        let mut warnings = vec![];
        let config = read_config(&root, &text)
            .map_err(|(line, message)| anyhow::anyhow!(located(path, &text, line, &message)))?;
        let (config, warning) = config;
        if let Some((line, message)) = warning {
            warnings.push(located(path, &text, line, &message));
        }
        Ok((config, warnings))
    }
}

/// A problem in a JSON file: the line it is on (if known) and what is wrong.
type Problem = (Option<usize>, String);

/// The configuration in `root`, and a warning about `lastUsedLocalDir`.
fn read_config(
    root: &Value,
    text: &str,
) -> std::result::Result<(Config, Option<Problem>), Problem> {
    let root = root.as_object().ok_or((
        Some(1),
        "the file must contain one object: { \"datasources\": { ... }, \"lastUsedLocalDir\": \"...\" }"
            .to_string(),
    ))?;
    let sources_line = key_line(text, 0, "datasources");
    let sources = match root.get("datasources") {
        None => {
            return Err((
                None,
                "\"datasources\" is missing; it lists the remotes, see rBlink.json.sample".into(),
            ))
        }
        Some(Value::Object(sources)) => sources,
        Some(other) => {
            return Err((
                sources_line,
                format!(
                    "\"datasources\" must be an object with one entry per datasource, not {}",
                    kind(other)
                ),
            ))
        }
    };
    let mut datasources = BTreeMap::new();
    for (name, value) in sources {
        let line = key_line(text, sources_line.unwrap_or(0), name);
        let Some(source) = value.as_object() else {
            let message = if root_key(name) {
                format!(
                    "\"{name}\" is inside \"datasources\"; it belongs at the top level \
                     (is a \"}}\" missing before it?)"
                )
            } else {
                format!(
                    "datasource \"{name}\" must be an object with \"enabled\", \"CachePath\" \
                     and \"ImagesPath\", not {}",
                    kind(value)
                )
            };
            return Err((line, message));
        };
        validate_component(name).map_err(|error| {
            (
                line,
                format!("datasource name \"{name}\" cannot be a directory name: {error}"),
            )
        })?;
        let field_line = |field: &str| key_line(text, line.unwrap_or(0), field).or(line);
        let enabled = match source.get("enabled") {
            Some(Value::Bool(enabled)) => *enabled,
            None => return Err((line, format!("datasource \"{name}\": \"enabled\" is missing"))),
            Some(other) => {
                return Err((
                    field_line("enabled"),
                    format!(
                        "datasource \"{name}\": \"enabled\" must be true or false (without quotes), not {}",
                        kind(other)
                    ),
                ))
            }
        };
        let remote = |field: &str| -> std::result::Result<String, Problem> {
            match source.get(field) {
                Some(Value::String(value)) if value.trim().is_empty() => Err((
                    field_line(field),
                    format!("datasource \"{name}\": \"{field}\" is empty"),
                )),
                Some(Value::String(value)) => match control_character(value) {
                    Some(hint) => Err((
                        field_line(field),
                        format!("datasource \"{name}\": \"{field}\" {hint}"),
                    )),
                    None => Ok(value.clone()),
                },
                None => Err((
                    line,
                    format!("datasource \"{name}\": \"{field}\" is missing"),
                )),
                Some(other) => Err((
                    field_line(field),
                    format!(
                        "datasource \"{name}\": \"{field}\" must be text in double quotes, not {}",
                        kind(other)
                    ),
                )),
            }
        };
        let source = Source {
            enabled,
            cache: remote("CachePath")?,
            images: remote("ImagesPath")?,
        };
        datasources.insert(name.clone(), source);
    }
    let dir_line = key_line(text, 0, "lastUsedLocalDir");
    let (last_dir, warning) = match root.get("lastUsedLocalDir") {
        Some(Value::String(value)) => match control_character(value) {
            Some(hint) => (
                PathBuf::new(),
                Some((
                    dir_line,
                    format!("\"lastUsedLocalDir\" {hint}; Open... starts in your home directory"),
                )),
            ),
            None => (expand_home(Path::new(value)), None),
        },
        None => (
            PathBuf::new(),
            Some((
                None,
                "\"lastUsedLocalDir\" is missing at the top level; Open... starts in your home \
                 directory and adds it when you pick a folder"
                    .to_string(),
            )),
        ),
        Some(other) => (
            PathBuf::new(),
            Some((
                dir_line,
                format!(
                    "\"lastUsedLocalDir\" must be text in double quotes, not {}; Open... starts \
                     in your home directory",
                    kind(other)
                ),
            )),
        ),
    };
    Ok((
        Config {
            datasources,
            last_dir,
        },
        warning,
    ))
}

/// Keys of the top level of `rBlink.json`, to recognize one that slipped into
/// `datasources`.
fn root_key(name: &str) -> bool {
    name == "lastUsedLocalDir"
}

/// A hint when `value` contains a control character, which in practice comes
/// from a single backslash in a Windows path (`"D:\test"` holds a tab).
fn control_character(value: &str) -> Option<String> {
    let c = value.chars().find(|c| c.is_control())?;
    let name = match c {
        '\t' => "a tab (written \\t)".to_string(),
        '\n' => "a line break (written \\n)".to_string(),
        '\r' => "a carriage return (written \\r)".to_string(),
        '\u{8}' => "a backspace (written \\b)".to_string(),
        '\u{c}' => "a form feed (written \\f)".to_string(),
        other => format!("the control character U+{:04X}", other as u32),
    };
    Some(format!(
        "contains {name}: in JSON a single \"\\\" starts an escape. Write backslashes \
         twice or use \"/\", for example \"D:\\\\test\" or \"D:/test\""
    ))
}

/// What a JSON value is, in words.
fn kind(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(value) => format!("{value}"),
        Value::Number(value) => format!("the number {value}"),
        Value::String(value) => format!("the text {value:?}"),
        Value::Array(_) => "a list [ ... ]".into(),
        Value::Object(_) => "an object { ... }".into(),
    }
}

/// The 1-based line on which `"key"` followed by `:` first appears at or after
/// line `after` (1-based; 0 searches from the start).
fn key_line(text: &str, after: usize, key: &str) -> Option<usize> {
    let quoted = serde_json::to_string(key).ok()?;
    text.lines()
        .enumerate()
        .skip(after.saturating_sub(1))
        .find(|(_, line)| {
            line.match_indices(&quoted)
                .any(|(at, _)| line[at + quoted.len()..].trim_start().starts_with(':'))
        })
        .map(|(index, _)| index + 1)
}

/// `<path>, line N: message`, the line with its number, and the advice.
fn located(path: &Path, text: &str, line: Option<usize>, message: &str) -> String {
    match line.and_then(|n| Some((n, text.lines().nth(n.checked_sub(1)?)?))) {
        Some((number, source)) => format!(
            "{}, line {number}: {message}.\n{number:>5} | {source}\n{FIX_ADVICE}",
            path.display()
        ),
        None => format!("{}: {message}. {FIX_ADVICE}", path.display()),
    }
}

/// Explains a JSON syntax error in `text` (the content of `path`): the
/// position, the offending line with a marker under the position, and a hint
/// for the usual causes.
pub fn describe_json_error(path: &Path, text: &str, error: &serde_json::Error) -> String {
    let reason = error.to_string();
    // serde appends " at line L column C"; the position is shown separately.
    let reason = reason
        .rfind(" at line ")
        .map_or(reason.as_str(), |at| &reason[..at])
        .to_string();
    let lines: Vec<&str> = text.lines().collect();
    let number = error.line().clamp(1, lines.len().max(1));
    let source = lines.get(number - 1).copied().unwrap_or("");
    let column = error.column().max(1);
    // Keep tabs so the marker lines up under the right character.
    let before: String = source
        .chars()
        .take(column - 1)
        .map(|c| if c == '\t' { '\t' } else { ' ' })
        .collect();
    let hint = if reason.contains("invalid escape") {
        "A single \"\\\" starts an escape in JSON. Write backslashes twice or use \"/\" in \
         paths, for example \"D:\\\\test\" or \"D:/test\"."
    } else if reason.contains("control character") {
        "Text in double quotes must end on the same line; a quote is probably missing."
    } else if reason.contains("trailing comma") {
        "Remove the comma after the last entry of the object or list."
    } else if reason.starts_with("EOF while parsing") {
        "The file ends too early: a closing \"}\" or \"]\" (or a quote) is missing."
    } else if reason.contains("key must be a string") {
        "Keys must be in double quotes, for example \"enabled\": true; single quotes do not work."
    } else if reason.contains("expected `,` or `}`") || reason.contains("expected `,` or `]`") {
        "A comma is probably missing at the end of the previous entry (or a quote or bracket)."
    } else if reason.contains("expected value") || reason.contains("expected ident") {
        "Text must be in double quotes (not single quotes); true, false and numbers without quotes."
    } else {
        "Check the marked spot and the line before it: a missing or extra comma, quote or \
         bracket is the usual cause."
    };
    format!(
        "{}, line {number}, column {column}: invalid JSON ({reason}).\n{number:>5} | {source}\n      | {before}^\n{hint} {FIX_ADVICE}",
        path.display()
    )
}

pub const FILE_NAME: &str = "rBlink.json";

/// Replaces a leading `~` (alone or followed by a separator) with the user's
/// home directory, as a shell would; for paths given where no shell expands
/// them (`--option=~/...`, quoted arguments, `rBlink.json`). `~user` and paths
/// without a leading `~` are returned unchanged, as is everything when the home
/// directory is unknown.
pub fn expand_home(path: &Path) -> PathBuf {
    let home = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    expand_home_with(path, home.as_deref())
}

fn expand_home_with(path: &Path, home: Option<&Path>) -> PathBuf {
    let mut components = path.components();
    match (components.next(), home) {
        (Some(std::path::Component::Normal(first)), Some(home)) if first == "~" => {
            home.join(components.as_path())
        }
        _ => path.to_path_buf(),
    }
}

/// Where `rBlink.json` may be, in search order: the executable's directory,
/// the directory above it, the one above that, and the per-user configuration
/// directory ([`user_dir`]).
pub fn candidates(executable: &Path) -> Vec<PathBuf> {
    candidates_with(executable, user_dir(APP_DIR).as_deref())
}

fn candidates_with(executable: &Path, user: Option<&Path>) -> Vec<PathBuf> {
    executable
        .parent()
        .into_iter()
        .flat_map(Path::ancestors)
        .take(3)
        .chain(user)
        .map(|directory| directory.join(FILE_NAME))
        .collect()
}

/// The first existing `rBlink.json` among [`candidates`], or the list of
/// searched paths when there is none.
pub fn locate(executable: &Path) -> std::result::Result<PathBuf, Vec<PathBuf>> {
    first_file(candidates(executable))
}

fn first_file(candidates: Vec<PathBuf>) -> std::result::Result<PathBuf, Vec<PathBuf>> {
    candidates
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .ok_or(candidates)
}

/// rBlink's per-user configuration directory name.
pub const APP_DIR: &str = "rBlink";
/// The bundled `createImageCache`'s per-user configuration directory name and file.
pub const IMAGE_CACHE_DIR: &str = "createImageCache";
pub const IMAGE_CACHE_FILE: &str = "createImageCache.json";

/// A per-user configuration directory: `~/Library/Application Support/<name>`
/// on macOS, `%APPDATA%\<name>` on Windows, `~/.config/<name>` on Linux
/// (createImageCache uses the same directories for its configuration).
pub fn user_dir(name: &str) -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.config_dir().join(name))
}

/// Directories that may hold the sample files shipped with rBlink: the
/// executable's directory and, inside a macOS application bundle,
/// `Contents/Resources`.
fn sample_dirs(executable: &Path) -> Vec<PathBuf> {
    let Some(directory) = executable.parent() else {
        return vec![];
    };
    let mut dirs = vec![directory.to_path_buf()];
    if let Some(contents) = directory.parent() {
        dirs.push(contents.join("Resources"));
    }
    dirs
}

/// First start of an installed copy: when no configuration file is found,
/// copies the shipped samples (`rBlink.json.sample`, and
/// `createImageCache.json.sample` for the bundled createImageCache) into the
/// per-user configuration directories, so only the placeholders need editing.
/// Nothing is copied without a sample beside the executable, and no existing
/// file is overwritten. Returns one message per copied file or failure.
pub fn install_samples(executable: &Path) -> Vec<String> {
    let samples = sample_dirs(executable);
    let mut messages = vec![];
    if locate(executable).is_err() {
        if let Some(dir) = user_dir(APP_DIR) {
            messages.extend(install_sample(&samples, FILE_NAME, &dir, "your remotes"));
        }
    }
    // The bundled createImageCache sits beside rBlink, so it searches the same
    // three directories before its per-user one.
    let beside = executable
        .parent()
        .into_iter()
        .flat_map(Path::ancestors)
        .take(3)
        .any(|dir| dir.join(IMAGE_CACHE_FILE).is_file());
    if !beside {
        if let Some(dir) = user_dir(IMAGE_CACHE_DIR) {
            messages.extend(install_sample(
                &samples,
                IMAGE_CACHE_FILE,
                &dir,
                "your telescope aliases",
            ));
        }
    }
    messages
}

/// Copies `<name>.sample` from the first of `samples` that has it to
/// `<target>/<name>` unless that exists; `None` when nothing was done.
fn install_sample(samples: &[PathBuf], name: &str, target: &Path, what: &str) -> Option<String> {
    let destination = target.join(name);
    if destination.exists() {
        return None;
    }
    let sample_name = format!("{name}.sample");
    let sample = samples
        .iter()
        .map(|dir| dir.join(&sample_name))
        .find(|path| path.is_file())?;
    let result = std::fs::read(&sample)
        .with_context(|| format!("reading {}", sample.display()))
        .and_then(|bytes| {
            std::fs::create_dir_all(target)
                .with_context(|| format!("creating {}", target.display()))?;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)
                .with_context(|| format!("creating {}", destination.display()))?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            Ok(())
        });
    Some(match result {
        Ok(()) => format!(
            "Created {} from {sample_name}. It contains placeholders; edit it to configure {what}.",
            destination.display()
        ),
        Err(error) => format!(
            "Cannot create {} from {sample_name}: {error:#}",
            destination.display()
        ),
    })
}

pub fn validate_component(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        || name.starts_with([' ', '.'])
        || name.ends_with([' ', '.'])
    {
        bail!("invalid filename component: {name:?}");
    }
    let device = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str())
        || (device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.as_bytes()[3].is_ascii_digit())
    {
        bail!("reserved filename component: {name:?}");
    }
    Ok(())
}

pub fn username() -> Result<String> {
    let name = whoami::fallible::username().context("resolving current OS username")?;
    let name = name
        .rsplit('\\')
        .next()
        .context("missing OS username")?
        .to_owned();
    validate_component(&name)?;
    Ok(name)
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("destination has no parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("creating temporary file in {}", parent.display()))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// The folder the Open... dialog starts in: `preferred` (normally
/// `lastUsedLocalDir`) when it is an existing directory, else `home` when that
/// is one, else none (the dialog's own default). The path is rebuilt from its
/// components, so on Windows forward slashes become backslashes, which the
/// system dialog needs.
pub fn dialog_start_directory(preferred: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    [preferred, home]
        .into_iter()
        .flatten()
        .find(|path| !path.as_os_str().is_empty() && path.is_dir())
        .map(|path| path.components().collect())
}

pub fn save_last_dir(path: &Path, directory: &Path) -> Result<()> {
    let mut value: Value = serde_json::from_slice(
        &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    let object = value
        .as_object_mut()
        .context("configuration must be a JSON object")?;
    object.insert(
        "lastUsedLocalDir".into(),
        Value::String(
            directory
                .to_str()
                .context("selected directory is not UTF-8")?
                .into(),
        ),
    );
    atomic_write(path, &serde_json::to_vec_pretty(&value)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_tilde_expands_to_the_home_directory() {
        let home = Path::new("/home/me");
        let expand = |path: &str| expand_home_with(Path::new(path), Some(home));
        assert_eq!(expand("~"), home);
        assert_eq!(
            expand("~/Astro/IC 5070"),
            home.join("Astro").join("IC 5070")
        );
        for unchanged in ["~other/x", "a/~/b", "/abs/path", "relative", "~x"] {
            assert_eq!(expand(unchanged), Path::new(unchanged));
        }
        assert_eq!(expand_home_with(Path::new("~/x"), None), Path::new("~/x"));
        // The real home directory is used by default.
        if let Some(dirs) = directories::BaseDirs::new() {
            assert_eq!(expand_home(Path::new("~/x")), dirs.home_dir().join("x"));
        }
    }

    #[test]
    fn shipped_sample_configuration_is_valid() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("rBlink.json.sample");
        let (config, warnings) = Config::load(&sample).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(config.datasources.values().any(|source| source.enabled));
    }

    #[test]
    fn config_is_found_beside_the_executable_or_up_to_two_directories_above() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("a").join("b").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("rblink");
        let expected = [
            bin.join(FILE_NAME),
            root.path().join("a/b").join(FILE_NAME),
            root.path().join("a").join(FILE_NAME),
        ];
        let user = root.path().join("user");
        let search = |exe: &Path| first_file(candidates_with(exe, Some(&user)));
        let mut with_user = expected.to_vec();
        with_user.push(user.join(FILE_NAME));
        assert_eq!(candidates_with(&exe, None), expected);
        assert_eq!(candidates_with(&exe, Some(&user)), with_user);
        assert_eq!(search(&exe), Err(with_user.clone()));
        // Three levels up is out of range.
        std::fs::write(root.path().join(FILE_NAME), b"{}").unwrap();
        assert!(search(&exe).is_err());
        // The per-user file is used only when none is beside the executable.
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(&with_user[3], b"{}").unwrap();
        assert_eq!(search(&exe), Ok(with_user[3].clone()));
        std::fs::write(&expected[2], b"{}").unwrap();
        assert_eq!(search(&exe), Ok(expected[2].clone()));
        std::fs::write(&expected[1], b"{}").unwrap();
        assert_eq!(search(&exe), Ok(expected[1].clone()));
        std::fs::write(&expected[0], b"{}").unwrap();
        assert_eq!(search(&exe), Ok(expected[0].clone()));
        // A directory with the file's name is not a configuration file.
        let other = root.path().join("x/y/bin");
        std::fs::create_dir_all(other.join(FILE_NAME)).unwrap();
        assert!(first_file(candidates_with(&other.join("rblink"), None)).is_err());
    }

    #[test]
    fn samples_are_copied_once_from_the_bundle_without_overwriting() {
        let root = tempfile::tempdir().unwrap();
        // A macOS bundle: the executable in Contents/MacOS, samples in Resources.
        let exe = root.path().join("rBlink.app/Contents/MacOS/rblink");
        let resources = root.path().join("rBlink.app/Contents/Resources");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(resources.join("rBlink.json.sample"), b"sample").unwrap();
        let samples = sample_dirs(&exe);
        assert_eq!(samples[1], resources);
        let target = root.path().join("config/rBlink");
        let message = install_sample(&samples, FILE_NAME, &target, "x").unwrap();
        assert!(message.starts_with("Created "), "{message}");
        assert_eq!(std::fs::read(target.join(FILE_NAME)).unwrap(), b"sample");
        // An existing file is kept, and a missing sample copies nothing.
        std::fs::write(target.join(FILE_NAME), b"edited").unwrap();
        assert_eq!(install_sample(&samples, FILE_NAME, &target, "x"), None);
        assert_eq!(std::fs::read(target.join(FILE_NAME)).unwrap(), b"edited");
        assert_eq!(
            install_sample(&samples, IMAGE_CACHE_FILE, &target, "x"),
            None
        );
        assert!(!target.join(IMAGE_CACHE_FILE).exists());
    }

    #[test]
    fn configuration_errors_name_the_place_in_the_file_and_the_fix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let load = |text: &str| {
            std::fs::write(&path, text).unwrap();
            Config::load(&path)
        };
        let error = |text: &str| format!("{:#}", load(text).err().expect("an error"));
        // The customer's file: "}" of datasources missing before lastUsedLocalDir.
        let customer = r#"{
  "datasources": {
    "telescope1": {
      "enabled": true,
      "CachePath": "cacheremote:cache/telescope1/",
      "ImagesPath": "imagesremote:images/telescope1/"
    },
    "telescope2": {
      "enabled": false,
      "CachePath": "cacheremote:cache/telescope2/",
      "ImagesPath": "imagesremote:images/telescope2/"
    },
  "lastUsedLocalDir": "D:\test"
  }
}"#;
        let message = error(customer);
        assert!(
            message.contains(", line 13: \"lastUsedLocalDir\" is inside \"datasources\""),
            "{message}"
        );
        assert!(
            message.contains("   13 |   \"lastUsedLocalDir\""),
            "{message}"
        );
        assert!(
            message.ends_with("replace it with a copy of rBlink.json.sample."),
            "{message}"
        );
        // Syntax errors: position, the line with a marker, and a hint.
        let message = error("{\n  \"datasources\": {},\n  \"lastUsedLocalDir\": \"D:\\x\"\n}");
        assert!(
            message.contains("line 3, column 27: invalid JSON (invalid escape)"),
            "{message}"
        );
        assert!(
            message.contains(
                "    3 |   \"lastUsedLocalDir\": \"D:\\x\"\n      |                           ^"
            ),
            "{message}"
        );
        assert!(message.contains("Write backslashes twice"), "{message}");
        for (text, hint) in [
            ("{\"datasources\": {},}", "Remove the comma"),
            ("{\"datasources\": {}", "The file ends too early"),
            (
                "{\"datasources\": {}\n \"lastUsedLocalDir\": \"\"}",
                "A comma is probably missing",
            ),
            ("{'datasources': {}}", "Keys must be in double quotes"),
            (
                "{\"datasources\": {\"a\": {\"enabled\": yes}}}",
                "Text must be in double quotes",
            ),
        ] {
            let message = error(text);
            assert!(message.contains(hint), "{text}: {message}");
        }
        // Content errors name the keys of the file, not Rust types.
        let source = |body: &str| {
            format!("{{\"datasources\": {{\"t1\": {{{body}}}}}, \"lastUsedLocalDir\": \"\"}}")
        };
        for (body, wanted) in [
            (
                r#""CachePath": "a:", "ImagesPath": "b:""#,
                "datasource \"t1\": \"enabled\" is missing",
            ),
            (
                r#""enabled": "true", "CachePath": "a:", "ImagesPath": "b:""#,
                "\"enabled\" must be true or false",
            ),
            (
                r#""enabled": true, "ImagesPath": "b:""#,
                "\"CachePath\" is missing",
            ),
            (
                r#""enabled": true, "CachePath": " ", "ImagesPath": "b:""#,
                "\"CachePath\" is empty",
            ),
            (
                r#""enabled": true, "CachePath": 5, "ImagesPath": "b:""#,
                "must be text in double quotes, not the number 5",
            ),
            (
                r#""enabled": true, "CachePath": "a:\tb", "ImagesPath": "b:""#,
                "contains a tab",
            ),
        ] {
            let message = error(&source(body));
            assert!(message.contains(wanted), "{body}: {message}");
            assert!(!message.contains("struct"), "{message}");
        }
        assert!(error("[]").contains("must contain one object"));
        assert!(error("{}").contains("\"datasources\" is missing"));
        assert!(
            error("{\"datasources\": {\"t1\": 3}}").contains("datasource \"t1\" must be an object")
        );
        // A bad lastUsedLocalDir is only a warning; the rest is used.
        let good = r#""enabled": true, "CachePath": "a:", "ImagesPath": "b:""#;
        let with_dir = |dir: &str| {
            format!("{{\"datasources\": {{\"t1\": {{{good}}}}}, \"lastUsedLocalDir\": {dir}}}")
        };
        for (dir, wanted) in [(r#""D:\test""#, "contains a tab"), ("3", "must be text")] {
            let (config, warnings) = load(&with_dir(dir)).unwrap();
            assert_eq!(config.datasources.len(), 1);
            assert_eq!(config.last_dir, PathBuf::new());
            assert!(
                warnings.len() == 1 && warnings[0].contains(wanted),
                "{warnings:?}"
            );
        }
        let (_, warnings) = load(&format!("{{\"datasources\": {{\"t1\": {{{good}}}}}}}")).unwrap();
        assert!(
            warnings[0].contains("\"lastUsedLocalDir\" is missing"),
            "{warnings:?}"
        );
        let (config, warnings) = load(&with_dir(r#""D:\\test""#)).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(config.last_dir, PathBuf::from("D:\\test"));
    }

    #[test]
    fn dialog_starts_in_the_last_directory_or_else_home() {
        let root = tempfile::tempdir().unwrap();
        let last = root.path().join("last");
        let home = root.path().join("home");
        std::fs::create_dir_all(&last).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let file = root.path().join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        let start = |preferred: &Path| dialog_start_directory(Some(preferred), Some(&home));
        assert_eq!(start(&last), Some(last.clone()));
        // Missing, empty, a file, the shipped placeholder: the home directory.
        for invalid in [
            root.path().join("missing"),
            PathBuf::new(),
            file,
            PathBuf::from("/path/to/fits"),
        ] {
            assert_eq!(start(&invalid), Some(home.clone()), "{invalid:?}");
        }
        assert_eq!(
            dialog_start_directory(None, Some(&home)),
            Some(home.clone())
        );
        assert_eq!(
            dialog_start_directory(Some(Path::new("missing")), Some(&root.path().join("gone"))),
            None
        );
    }

    #[test]
    fn updating_config_preserves_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rBlink.json");
        std::fs::write(
            &file,
            br#"{"datasources":{},"lastUsedLocalDir":"old","extra":3}"#,
        )
        .unwrap();
        save_last_dir(&file, Path::new("new")).unwrap();
        let value: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(value["extra"], 3);
        assert_eq!(value["lastUsedLocalDir"], "new");
        for bad in ["../other", "", "a\\b", "CON", "a:"] {
            assert!(validate_component(bad).is_err());
        }
    }
}

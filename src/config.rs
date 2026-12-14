use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Deserialize)]
pub struct Source {
    pub enabled: bool,
    #[serde(rename = "CachePath")]
    pub cache: String,
    #[serde(rename = "ImagesPath")]
    pub images: String,
}

#[derive(Clone, Deserialize)]
pub struct Config {
    pub datasources: BTreeMap<String, Source>,
    #[serde(rename = "lastUsedLocalDir")]
    pub last_dir: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let config: Self = serde_json::from_slice(
            &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("parsing {}", path.display()))?;
        let mut config = config;
        config.last_dir = expand_home(&config.last_dir);
        for (name, source) in &config.datasources {
            validate_component(name)?;
            if source.cache.trim().is_empty() || source.images.trim().is_empty() {
                bail!("datasource {name} has an empty CachePath or ImagesPath");
            }
        }
        Ok(config)
    }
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
        let config = Config::load(&sample).unwrap();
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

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
/// the directory above it, and the one above that.
pub fn candidates(executable: &Path) -> Vec<PathBuf> {
    executable
        .parent()
        .into_iter()
        .flat_map(Path::ancestors)
        .take(3)
        .map(|directory| directory.join(FILE_NAME))
        .collect()
}

/// The first existing `rBlink.json` among [`candidates`], or the list of
/// searched paths when there is none.
pub fn locate(executable: &Path) -> std::result::Result<PathBuf, Vec<PathBuf>> {
    let candidates = candidates(executable);
    candidates
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .ok_or(candidates)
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
        assert_eq!(candidates(&exe), expected);
        assert_eq!(locate(&exe), Err(expected.to_vec()));
        // Three levels up is out of range.
        std::fs::write(root.path().join(FILE_NAME), b"{}").unwrap();
        assert!(locate(&exe).is_err());
        std::fs::write(&expected[2], b"{}").unwrap();
        assert_eq!(locate(&exe), Ok(expected[2].clone()));
        std::fs::write(&expected[1], b"{}").unwrap();
        assert_eq!(locate(&exe), Ok(expected[1].clone()));
        std::fs::write(&expected[0], b"{}").unwrap();
        assert_eq!(locate(&exe), Ok(expected[0].clone()));
        // A directory with the file's name is not a configuration file.
        let other = root.path().join("x/y/bin");
        std::fs::create_dir_all(other.join(FILE_NAME)).unwrap();
        assert!(locate(&other.join("rblink")).is_err());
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

//! Release check at startup, without egui: asks GitHub for the latest
//! release, downloads this platform's package into the user's Downloads
//! folder, checks it against the release's `SHA256SUMS.txt`, and starts the
//! upgrade (open the DMG on macOS, run the installer on Windows).
//!
//! Network problems are silent (`check` returns `Ok(None)` or an error the
//! caller ignores); only a checksum mismatch is reported.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;

/// The latest release of rBlink on GitHub.
const LATEST_RELEASE: &str = "https://api.github.com/repos/michael-ring/rBlink/releases/latest";
/// Largest accepted API answer and checksum file.
const SMALL_LIMIT: u64 = 1024 * 1024;
/// Largest accepted package.
const PACKAGE_LIMIT: u64 = 1024 * 1024 * 1024;

/// A download whose SHA-256 sum does not match the release's
/// `SHA256SUMS.txt`: the one problem of the check that is reported.
#[derive(Debug)]
pub struct Damaged(pub String);

impl std::fmt::Display for Damaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Damaged {}

/// A newer release and the file of it that fits this platform.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Version without the leading `v`, for example `1.5.0`.
    pub version: String,
    /// Release notes (Markdown as written on GitHub).
    pub notes: String,
    pub asset: Asset,
    /// `SHA256SUMS.txt` of the release.
    pub sums: Asset,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// What the check reports to the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// Downloading `version`: bytes so far and the total.
    Downloading {
        version: String,
        done: u64,
        total: u64,
    },
    /// The package of `version` is complete and checked.
    Ready {
        version: String,
        notes: String,
        path: PathBuf,
    },
}

/// `(major, minor, patch)` of a version such as `v1.4.0` or `1.4.0-beta`;
/// `None` when it is not one.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.trim().trim_start_matches('v');
    let core = text.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// The package name of `version` for the platform rBlink was built for;
/// `None` where no package is published.
pub fn asset_name(version: &str) -> Option<String> {
    let suffix = if cfg!(target_os = "macos") {
        "macos-universal.dmg"
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x86_64-setup.exe"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64.tar.gz"
    } else {
        return None;
    };
    Some(format!("rblink-{version}-{suffix}"))
}

/// The newer release in a GitHub "latest release" answer, or `None` when it
/// is not newer than `current` or has no package for this platform.
pub fn newer_release(answer: &Value, current: &str) -> Option<Release> {
    let tag = answer.get("tag_name")?.as_str()?;
    if answer.get("draft").and_then(Value::as_bool) == Some(true)
        || answer.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    if parse_version(tag)? <= parse_version(current)? {
        return None;
    }
    let version = tag.trim_start_matches('v').to_string();
    let assets = answer.get("assets")?.as_array()?;
    let find = |name: &str| {
        assets.iter().find_map(|asset| {
            if asset.get("name")?.as_str()? != name {
                return None;
            }
            Some(Asset {
                name: name.to_string(),
                url: asset.get("browser_download_url")?.as_str()?.to_string(),
                size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
            })
        })
    };
    Some(Release {
        notes: answer
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        asset: find(&asset_name(&version)?)?,
        sums: find("SHA256SUMS.txt")?,
        version,
    })
}

/// The SHA-256 sum (lowercase hex) listed for `name` in a `shasum -a 256`
/// file (`<hex>  <name>`, a `*` before the name marks binary mode).
pub fn listed_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (sum, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && sum.len() == 64 && sum.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| sum.to_ascii_lowercase())
    })
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// SHA-256 (lowercase hex) of a file.
pub fn file_sum(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex(context.finish().as_ref()));
        }
        context.update(&buffer[..read]);
    }
}

// rustls marks the ring provider deprecated because it lacks post-quantum key
// exchange; the classic exchanges it offers are what GitHub accepts today.
#[allow(deprecated)]
fn agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent(concat!("rBlink/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn get_text(agent: &ureq::Agent, url: &str) -> Result<String> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("requesting {url}"))?;
    Ok(response
        .body_mut()
        .with_config()
        .limit(SMALL_LIMIT)
        .read_to_string()?)
}

/// Checks for a newer release than this build and, if there is one,
/// downloads its package for this platform into `downloads` (unless a checked
/// copy is already there). Reports progress through `report`; `Ok(None)` when
/// there is nothing to do. Stops early when `cancel` is set.
pub fn check(
    downloads: &Path,
    cancel: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<Option<PathBuf>> {
    check_against(env!("CARGO_PKG_VERSION"), downloads, cancel, report)
}

fn check_against(
    current: &str,
    downloads: &Path,
    cancel: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<Option<PathBuf>> {
    let agent = agent();
    let answer: Value = serde_json::from_str(&get_text(&agent, LATEST_RELEASE)?)?;
    let Some(release) = newer_release(&answer, current) else {
        return Ok(None);
    };
    let sums = get_text(&agent, &release.sums.url)?;
    let expected = listed_sum(&sums, &release.asset.name).with_context(|| {
        format!(
            "{} lists no sum for {}",
            release.sums.name, release.asset.name
        )
    })?;
    let path = downloads.join(&release.asset.name);
    let ready = |path: PathBuf| {
        report(Progress::Ready {
            version: release.version.clone(),
            notes: release.notes.clone(),
            path: path.clone(),
        });
        Ok(Some(path))
    };
    // Downloaded at an earlier start: use it if it is complete.
    if path.is_file() && file_sum(&path).ok().as_deref() == Some(expected.as_str()) {
        return ready(path);
    }
    let partial = downloads.join(format!("{}.part", release.asset.name));
    let result = download(&agent, &release, &partial, cancel, report).and_then(|actual| {
        if actual != expected {
            return Err(Damaged(format!(
                "The download of {} is damaged (SHA-256 {actual}, expected {expected}); it was \
                 deleted and is downloaded again at the next start.",
                release.asset.name
            ))
            .into());
        }
        std::fs::rename(&partial, &path).with_context(|| format!("saving {}", path.display()))
    });
    if let Err(error) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    ready(path)
}

/// Downloads `release.asset` to `partial`; returns its SHA-256.
fn download(
    agent: &ureq::Agent,
    release: &Release,
    partial: &Path,
    cancel: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<String> {
    let mut response = agent
        .get(&release.asset.url)
        .call()
        .with_context(|| format!("downloading {}", release.asset.name))?;
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(PACKAGE_LIMIT)
        .reader();
    let mut file = std::fs::File::create(partial)
        .with_context(|| format!("creating {}", partial.display()))?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    let mut done = 0u64;
    let mut reported = 0u64;
    loop {
        anyhow::ensure!(!cancel.load(Ordering::Relaxed), "download cancelled");
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        context.update(&buffer[..read]);
        done += read as u64;
        // About every megabyte, so the status line moves without flooding events.
        if done - reported >= 1 << 20 {
            reported = done;
            report(Progress::Downloading {
                version: release.version.clone(),
                done,
                total: release.asset.size,
            });
        }
    }
    file.sync_all()?;
    Ok(hex(context.finish().as_ref()))
}

/// Whether this copy was installed from a package, so it can be upgraded from
/// one: inside a macOS application bundle, or in the Windows installer's
/// per-user folder. Linux archives can be unpacked anywhere and count, too.
pub fn installed(executable: &Path) -> bool {
    if cfg!(target_os = "macos") {
        executable
            .parent()
            .filter(|dir| dir.ends_with("Contents/MacOS"))
            .and_then(|dir| dir.parent()?.parent())
            .is_some_and(|bundle| bundle.extension().is_some_and(|ext| ext == "app"))
    } else if cfg!(windows) {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else {
            return false;
        };
        let expected = Path::new(&local).join("Programs").join("rBlink");
        executable.parent().is_some_and(|dir| {
            dir.to_string_lossy()
                .eq_ignore_ascii_case(&expected.to_string_lossy())
        })
    } else {
        executable.file_name().is_some_and(|name| name == "rblink")
            && executable.with_file_name("createImageCache").is_file()
    }
}

/// Starts the upgrade from the downloaded package: opens the DMG on macOS (the
/// user drags rBlink into Applications), runs the installer on Windows (the
/// user clicks through it). rBlink closes afterwards. Not available on Linux.
pub fn start_upgrade(package: &Path) -> Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("/usr/bin/open");
        command.arg(package);
        command
    } else if cfg!(windows) {
        std::process::Command::new(package)
    } else {
        bail!(
            "upgrading is not available on this platform; unpack {}",
            package.display()
        );
    };
    command
        .spawn()
        .with_context(|| format!("starting {}", package.display()))?;
    Ok(())
}

/// Whether [`start_upgrade`] can install on this platform.
pub const CAN_UPGRADE: bool = cfg!(any(target_os = "macos", windows));

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(parse_version("v1.4.0"), Some((1, 4, 0)));
        assert_eq!(parse_version("1.10.2-beta"), Some((1, 10, 2)));
        assert_eq!(parse_version("1.4"), None);
        assert_eq!(parse_version("1.4.0.1"), None);
        assert_eq!(parse_version("latest"), None);
        assert!(parse_version("1.10.0") > parse_version("1.9.9"));
    }

    #[test]
    fn only_a_newer_release_with_this_platforms_package_is_offered() {
        let name = asset_name("1.5.0").expect("a published platform");
        let answer = |tag: &str, assets: Value| {
            json!({"tag_name": tag, "body": "Notes", "draft": false, "prerelease": false,
                   "assets": assets})
        };
        let assets = json!([
            {"name": name, "browser_download_url": "https://example/p", "size": 5},
            {"name": "SHA256SUMS.txt", "browser_download_url": "https://example/s", "size": 1},
            {"name": "rblink-1.5.0-other.zip", "browser_download_url": "https://example/o"}
        ]);
        let release = newer_release(&answer("v1.5.0", assets.clone()), "1.4.0").unwrap();
        assert_eq!(release.version, "1.5.0");
        assert_eq!(release.notes, "Notes");
        assert_eq!(release.asset.name, name);
        assert_eq!(release.asset.url, "https://example/p");
        assert_eq!(release.asset.size, 5);
        assert_eq!(release.sums.url, "https://example/s");
        // Same or older version, a pre-release, or no package: nothing.
        assert_eq!(
            newer_release(&answer("v1.4.0", assets.clone()), "1.4.0"),
            None
        );
        assert_eq!(
            newer_release(&answer("v1.3.9", assets.clone()), "1.4.0"),
            None
        );
        let mut pre = answer("v1.5.0", assets.clone());
        pre["prerelease"] = json!(true);
        assert_eq!(newer_release(&pre, "1.4.0"), None);
        let without = json!([{"name": "SHA256SUMS.txt", "browser_download_url": "https://e/s"}]);
        assert_eq!(newer_release(&answer("v1.5.0", without), "1.4.0"), None);
        assert_eq!(
            newer_release(&json!({"message": "rate limited"}), "1.4.0"),
            None
        );
    }

    #[test]
    fn sums_are_read_from_the_checksum_file_and_files_are_hashed() {
        let a = "a".repeat(64);
        let sums = format!(
            "{a}  rblink-1.5.0-macos-universal.dmg\n{}  *other.exe\n",
            "B".repeat(64)
        );
        assert_eq!(
            listed_sum(&sums, "rblink-1.5.0-macos-universal.dmg"),
            Some(a)
        );
        assert_eq!(listed_sum(&sums, "other.exe"), Some("b".repeat(64)));
        assert_eq!(listed_sum(&sums, "missing"), None);
        assert_eq!(listed_sum("short  x", "x"), None);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("abc");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            file_sum(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// Downloads the latest release from GitHub as if this were rBlink 0.0.1;
    /// run with `cargo test live_release_download -- --ignored`.
    #[test]
    #[ignore = "uses the network"]
    fn live_release_download() {
        let dir = tempfile::tempdir().unwrap();
        let events = std::sync::Mutex::new(vec![]);
        let path = check_against("0.0.1", dir.path(), &AtomicBool::new(false), &|p| {
            events.lock().unwrap().push(p)
        })
        .unwrap()
        .expect("a newer release");
        assert!(path.is_file());
        let events = events.into_inner().unwrap();
        assert!(matches!(events.last(), Some(Progress::Ready { .. })));
        assert!(events.len() > 2, "progress was reported");
        // A second check finds the checked file and does not download again.
        let again = std::sync::Mutex::new(vec![]);
        check_against("0.0.1", dir.path(), &AtomicBool::new(false), &|p| {
            again.lock().unwrap().push(p)
        })
        .unwrap();
        assert_eq!(again.into_inner().unwrap().len(), 1);
    }

    #[test]
    fn installed_copies_are_recognized() {
        if cfg!(target_os = "macos") {
            assert!(installed(Path::new(
                "/Applications/rBlink.app/Contents/MacOS/rblink"
            )));
            assert!(!installed(Path::new(
                "/Users/me/rBlink/target/release/rblink"
            )));
        }
        assert!(!installed(Path::new("/tmp/cargo/target/debug/rblink")));
    }
}

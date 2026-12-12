#![forbid(unsafe_code)]
mod align;
mod app;
mod cache;
mod config;
mod model;
mod process;
mod remote;
mod sky;
mod status;
mod theme;

use std::ffi::OsString;
use std::path::Path;

use eframe::egui;

const USAGE: &str = "usage: rBlink [--create-image-cache <path>] [directory]";

fn main() -> eframe::Result {
    let options = match parse_args(std::env::args_os().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("rBlink: {message}\n{USAGE}");
            std::process::exit(2);
        }
    };
    eframe::run_native(
        "rBlink",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([1280.0, 900.0]),
            ..Default::default()
        },
        Box::new(move |cc| Ok(Box::new(app::App::new(&cc.egui_ctx, options)))),
    )
}

/// Parses `[--create-image-cache <path>] [directory]` (also
/// `--create-image-cache=<path>`). Arguments are kept as `OsString`, so paths
/// need not be UTF-8.
fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<app::Options, String> {
    const FLAG: &str = "--create-image-cache";
    let mut options = app::Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if text == FLAG {
            let path = args.next().ok_or(format!("{FLAG} needs a path"))?;
            options.create_image_cache = Some(config::expand_home(Path::new(&path)));
        } else if let Some(path) = text.strip_prefix(&format!("{FLAG}=")) {
            if path.is_empty() {
                return Err(format!("{FLAG} needs a path"));
            }
            options.create_image_cache = Some(config::expand_home(Path::new(path)));
        } else if text.starts_with("--") {
            return Err(format!("unknown option {text}"));
        } else if options.directory.is_some() {
            return Err(format!("unexpected argument {text}"));
        } else {
            options.directory = Some(config::expand_home(Path::new(&arg)));
        }
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn parse(args: &[&str]) -> Result<app::Options, String> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn command_line_accepts_directory_and_create_image_cache_path() {
        let options = parse(&[]).unwrap();
        assert_eq!(
            (options.directory, options.create_image_cache),
            (None, None)
        );
        let options = parse(&[
            "--create-image-cache",
            "/opt/cic dir/createImageCache",
            "test",
        ])
        .unwrap();
        assert_eq!(options.directory, Some(PathBuf::from("test")));
        assert_eq!(
            options.create_image_cache,
            Some(PathBuf::from("/opt/cic dir/createImageCache"))
        );
        // `~` is expanded even where the shell does not (after `=`, quoted).
        if let Some(dirs) = directories::BaseDirs::new() {
            let options = parse(&["--create-image-cache=~/bin/cic", "~/Astro"]).unwrap();
            assert_eq!(
                options.create_image_cache,
                Some(dirs.home_dir().join("bin/cic"))
            );
            assert_eq!(options.directory, Some(dirs.home_dir().join("Astro")));
        }
        let options = parse(&["my dir", "--create-image-cache=tool"]).unwrap();
        assert_eq!(options.directory, Some(PathBuf::from("my dir")));
        assert_eq!(options.create_image_cache, Some(PathBuf::from("tool")));
        for bad in [
            &["--create-image-cache"][..],
            &["--create-image-cache="],
            &["--unknown"],
            &["a", "b"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}

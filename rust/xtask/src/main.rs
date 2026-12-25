//! Builds a Glide release: `cargo xtask release [--sign] [--out <folder>]`.
//!
//! This tool is never shipped. It tests, builds, packs and, when asked, signs.

mod release;
mod sign;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub type Result<T> = std::result::Result<T, String>;

const HELP: &str = "\
Usage: cargo xtask release [--sign] [--out <folder>]

  release         Test, build and pack Glide
  --sign          Sign as Neonex AB with Azure Trusted Signing (needs `az login`)
  --out <folder>  Put the files here instead of in dist";

#[derive(Debug, Default, PartialEq)]
struct Options {
    sign: bool,
    out: Option<PathBuf>,
}

/// `None` means that the person asked for help.
fn parse(args: &[String]) -> Result<Option<Options>> {
    let mut args = args.iter().map(String::as_str);
    match args.next() {
        Some("release") => {}
        None | Some("help" | "--help" | "-h") => return Ok(None),
        Some(other) => return Err(format!("Unknown command: {other}\n\n{HELP}")),
    }
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        match arg {
            "--sign" => options.sign = true,
            "--out" => match args.next() {
                Some(folder) if !folder.starts_with("--") => options.out = Some(folder.into()),
                _ => return Err("--out needs a folder".into()),
            },
            "--help" | "-h" => return Ok(None),
            other => return Err(format!("Unknown option: {other}\n\n{HELP}")),
        }
    }
    Ok(Some(options))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match parse(&args) {
        Ok(None) => {
            println!("{HELP}");
            Ok(())
        }
        Ok(Some(options)) => release::build(options.sign, options.out.as_deref()),
        Err(e) => Err(e),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Runs a program to its end. Anything but exit code 0 is an error.
fn run(what: &str, command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .map_err(|e| format!("{what} couldn't start: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed ({status})"))
    }
}

/// The first of these names that is a file in one of the folders on PATH.
fn on_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|file| file.is_file())
}

/// Everything directly in a folder, sorted by name. Empty if the folder can't be read.
fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// Every file in a folder and the folders in it.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    entries(dir)
        .into_iter()
        .flat_map(|path| {
            if path.is_dir() {
                files_in(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

/// A folder of its own in the temp folder, removed when the value goes away.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("{name}-{}-{nanos}", std::process::id()));
        // `create_dir` fails if the folder exists, so nobody else's files are ever in it
        std::fs::create_dir(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Option<Options>> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn signs_only_when_asked() {
        assert_eq!(parsed(&["release"]), Ok(Some(Options::default())));
        assert_eq!(
            parsed(&["release", "--out", "x y", "--sign"]),
            Ok(Some(Options {
                sign: true,
                out: Some("x y".into())
            }))
        );
        assert_eq!(parsed(&[]), Ok(None));
    }

    #[test]
    fn a_misspelled_option_stops_the_build() {
        assert!(parsed(&["release", "--sing"]).is_err());
        assert!(parsed(&["release", "-Sign"]).is_err());
        assert!(parsed(&["release", "--out"]).is_err());
        assert!(parsed(&["release", "--out", "--sign"]).is_err());
        assert!(parsed(&["relase"]).is_err());
    }

    #[test]
    fn the_temp_folder_is_removed() {
        let dir = TempDir::new("glide-xtask-test").unwrap();
        let path = dir.0.clone();
        std::fs::create_dir(path.join("inner")).unwrap();
        std::fs::write(path.join("inner").join("file"), "x").unwrap();
        assert_eq!(files_in(&path), [path.join("inner").join("file")]);
        drop(dir);
        assert!(!path.exists());
    }
}

//! Tests, builds and packs Glide into a folder, an installer, a ZIP and `SHA256SUMS`.

use crate::sign::Signer;
use crate::{entries, files_in, on_path, run, Result, TempDir};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn build(sign: bool, out: Option<&Path>) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .ok_or("Couldn't find the project folder")?;
    let rust = root.join("rust");
    let whisper = root.join(r"vendor\whisper\win-x64");
    let nsi = root.join(r"scripts\glide-installer.nsi");
    let version = version_in(&read(&rust.join(r"glide-app\Cargo.toml"))?)?;
    let dist = absolute(out.unwrap_or(&root.join("dist")))?;
    let name = format!("Glide-{version}-win-x64");

    // A signed build is for other people, so it must be whole. Find out before the long build.
    let makensis = find_makensis();
    let signer = if sign { Some(Signer::find()?) } else { None };
    if makensis.is_none() {
        missing(
            sign,
            "NSIS (makensis.exe) isn't installed, so there is no Setup.exe",
        )?;
    }
    if !whisper.is_dir() {
        missing(
            sign,
            r"vendor\whisper\win-x64 is missing, so there is no local speech",
        )?;
    }

    println!("Building Glide {version}...");
    let target = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => absolute(Path::new(&dir))?,
        None => rust.join("target"),
    };
    let cargo = |args: &[&str]| {
        let program = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
        let mut command = Command::new(program);
        command
            .args(args)
            .arg("--target-dir")
            .arg(&target)
            .current_dir(&rust);
        run(&format!("cargo {}", args[0]), &mut command)
    };
    // Windows can't replace a program that runs, so this tool leaves itself out
    cargo(&["test", "--workspace", "--exclude", "xtask"])?;
    cargo(&[
        "build",
        "--release",
        "--package",
        "glide-app",
        "--package",
        "glide-uia",
    ])?;

    let folder = dist.join(&name);
    let setup = dist.join(format!("{name}-Setup.exe"));
    let zip = dist.join(format!("{name}.zip"));
    let sums = dist.join("SHA256SUMS");
    // Old files go first, so a build that fails halfway never leaves a mix
    if folder.exists() {
        std::fs::remove_dir_all(&folder)
            .map_err(|e| format!("Couldn't remove {}: {e}", folder.display()))?;
    }
    for file in [&setup, &zip, &sums] {
        if file.exists() {
            std::fs::remove_file(file)
                .map_err(|e| format!("Couldn't remove {}: {e}", file.display()))?;
        }
    }

    for exe in ["Glide.exe", "glide-uia.exe"] {
        copy(&target.join("release").join(exe), &folder.join(exe))?;
    }
    copy(&root.join("LICENSE"), &folder.join("LICENSE"))?;
    for file in files_in(&whisper) {
        copy(
            &file,
            &folder.join("whisper").join(relative(&file, &whisper)?),
        )?;
    }

    let shipped = files_in(&folder)
        .iter()
        .map(|file| relative(file, &folder))
        .collect::<Result<Vec<_>>>()?;
    let left = left_behind(&shipped, &read(&nsi)?);
    if !left.is_empty() {
        return Err(format!(
            "The uninstaller doesn't remove {}. Add it to glide-installer.nsi.",
            left.join(", ")
        ));
    }
    if let Some(signer) = &signer {
        let programs: Vec<PathBuf> = files_in(&folder)
            .into_iter()
            .filter(|file| file.extension().is_some_and(|ext| ext == "exe"))
            .collect();
        signer.sign(&programs)?;
    }
    run(
        "Glide.exe --check",
        Command::new(folder.join("Glide.exe")).arg("--check"),
    )?;
    if let Some(makensis) = &makensis {
        let icon = root.join(r"assets\icon.ico");
        let installer = Installer {
            makensis,
            nsi: &nsi,
            icon: &icon,
            version: &version,
        };
        installer.build(&folder, &setup, signer.as_ref())?;
    }
    make_zip(&folder, &zip)?;

    let mut summed = vec![
        (zip.clone(), format!("{name}.zip")),
        (folder.join("Glide.exe"), format!("{name}/Glide.exe")),
        (
            folder.join("glide-uia.exe"),
            format!("{name}/glide-uia.exe"),
        ),
    ];
    if makensis.is_some() {
        summed.insert(0, (setup.clone(), format!("{name}-Setup.exe")));
    }
    let mut lines = String::new();
    for (file, shown) in &summed {
        lines.push_str(&checksum_line(file, shown)?);
    }
    std::fs::write(&sums, lines).map_err(|e| format!("Couldn't write {}: {e}", sums.display()))?;

    let state = if sign { "signed" } else { "not signed" };
    println!("Glide {version} is ready in {} ({state})", dist.display());
    Ok(())
}

struct Installer<'a> {
    makensis: &'a Path,
    nsi: &'a Path,
    icon: &'a Path,
    version: &'a str,
}

impl Installer<'_> {
    fn build(&self, folder: &Path, setup: &Path, signer: Option<&Signer>) -> Result<()> {
        let temp = TempDir::new("glide-uninst")?;
        let mut defines = vec![define("SOURCE_DIR", folder)];
        if let Some(signer) = signer {
            // The uninstaller is made and signed first, so the one inside Setup.exe is signed too
            let maker = temp.0.join("gen-uninst.exe");
            let uninstaller = temp.0.join("Uninstall Glide.exe");
            self.compile(
                &maker,
                &[
                    "/DGENERATE_UNINST".into(),
                    define("UNINST_OUT", &uninstaller),
                ],
            )?;
            // It stops itself after writing the uninstaller, so check both exit status and output file
            let status = Command::new(&maker)
                .status()
                .map_err(|e| format!("gen-uninst.exe couldn't start: {e}"))?;
            if !status.success() {
                return Err(format!("gen-uninst.exe failed ({status})"));
            }
            if !uninstaller.is_file() {
                return Err("gen-uninst.exe didn't write the uninstaller".into());
            }
            signer.sign(std::slice::from_ref(&uninstaller))?;
            defines.push(define("SIGNED_UNINST", &uninstaller));
        }
        self.compile(setup, &defines)?;
        match signer {
            Some(signer) => signer.sign(&[setup.to_path_buf()]),
            None => Ok(()),
        }
    }

    fn compile(&self, out: &Path, defines: &[OsString]) -> Result<()> {
        let mut command = Command::new(self.makensis);
        command
            .arg("/V2")
            .arg(define("APP_VERSION", self.version))
            .arg(define("ICON_FILE", self.icon))
            .arg(define("OUT_FILE", out))
            .args(defines)
            .arg(self.nsi);
        run("makensis", &mut command)
    }
}

fn define(name: &str, value: impl AsRef<std::ffi::OsStr>) -> OsString {
    let mut arg = OsString::from(format!("/D{name}="));
    arg.push(value);
    arg
}

/// Something a release needs isn't there. Fine for a try, but not for a signed build.
fn missing(sign: bool, what: &str) -> Result<()> {
    if sign {
        return Err(format!("{what}. A signed build needs it."));
    }
    println!("Note: {what}.");
    Ok(())
}

fn find_makensis() -> Option<PathBuf> {
    let mut places = vec![
        PathBuf::from(r"C:\Program Files (x86)\NSIS\makensis.exe"),
        PathBuf::from(r"C:\Program Files\NSIS\makensis.exe"),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let cache = Path::new(&local).join(r"electron-builder\Cache\nsis");
        places.extend(
            entries(&cache)
                .into_iter()
                .map(|dir| dir.join("makensis.exe")),
        );
    }
    on_path(&["makensis.exe"]).or_else(|| places.into_iter().find(|file| file.is_file()))
}

/// Windows has its own `tar.exe`, which writes ZIP files too.
fn make_zip(folder: &Path, zip: &Path) -> Result<()> {
    let windows = std::env::var_os("SystemRoot").ok_or("SystemRoot isn't set")?;
    let mut tar = Command::new(Path::new(&windows).join(r"System32\tar.exe"));
    tar.args(["-a", "-c", "-f"]).arg(zip).arg("-C").arg(folder).arg("--");
    tar.args(entries(folder).iter().filter_map(|path| path.file_name()));
    run("tar", &mut tar)
}

fn version_in(manifest: &str) -> Result<String> {
    let version = manifest
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "version")
        .map(|(_, value)| value.trim().trim_matches('"'))
        .ok_or("No version in glide-app/Cargo.toml")?;
    let numbers: Vec<&str> = version.split('.').collect();
    let plain = |n: &&str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    if numbers.len() == 3 && numbers.iter().all(plain) {
        Ok(version.to_string())
    } else {
        Err(format!("The version must look like 1.2.3, not {version}"))
    }
}

/// The shipped files that the uninstaller has no line for. It deletes files by name.
fn left_behind(shipped: &[String], nsi: &str) -> Vec<String> {
    let deleted: Vec<&str> = nsi.lines().map(str::trim).collect();
    shipped
        .iter()
        .filter(|file| !deleted.contains(&format!(r#"Delete "$INSTDIR\{file}""#).as_str()))
        .cloned()
        .collect()
}

/// The form that `sha256sum -c` and `verify-downloads.yml` read.
fn checksum_line(file: &Path, shown: &str) -> Result<String> {
    let path = file.to_str().ok_or("A path that isn't text")?;
    let hash = glide_core::input_guard::hash_file(path, "sha256", "hex")
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(format!("{hash}  {shown}\n"))
}

fn relative(file: &Path, folder: &Path) -> Result<String> {
    file.strip_prefix(folder)
        .ok()
        .and_then(Path::to_str)
        .map(str::to_string)
        .ok_or_else(|| format!("Unexpected path: {}", file.display()))
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn read(file: &Path) -> Result<String> {
    std::fs::read_to_string(file).map_err(|e| format!("Couldn't read {}: {e}", file.display()))
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("Couldn't create {}: {e}", folder.display()))?;
    }
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("Couldn't copy {}: {e}", from.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_package_version() {
        let manifest = "[package]\nname = \"glide-app\"\nversion = \"2.1.0\"\n\n[dependencies]\nserde = { version = \"1.0\" }\n";
        assert_eq!(version_in(manifest).unwrap(), "2.1.0");
        assert!(version_in("[package]\nname = \"x\"\n").is_err());
        assert!(version_in("version = \"2.1\"").is_err());
        assert!(version_in("version = \"2.1.0\\\\..\"").is_err());
    }

    #[test]
    fn a_file_the_uninstaller_forgets_is_found() {
        let nsi = "Section\n  Delete \"$INSTDIR\\Glide.exe\"\n  Delete \"$INSTDIR\\whisper\\LICENSE\"\n  ; Delete \"$INSTDIR\\old.dll\"\n";
        let shipped = [r"Glide.exe", r"whisper\LICENSE", "LICENSE", "old.dll"].map(String::from);
        // The LICENSE in whisper isn't the one in the main folder, and a comment deletes nothing
        assert_eq!(left_behind(&shipped, nsi), ["LICENSE", "old.dll"]);
    }

    #[test]
    fn checksums_look_like_sha256sum() {
        let temp = TempDir::new("glide-sum-test").unwrap();
        let file = temp.0.join("abc.txt");
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(
            checksum_line(&file, "Glide-1.2.3-win-x64/abc.txt").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  Glide-1.2.3-win-x64/abc.txt\n"
        );
    }

    #[test]
    fn the_zip_has_the_files_without_a_folder_around_them() {
        let temp = TempDir::new("glide-zip-test").unwrap();
        let folder = temp.0.join("in put");
        std::fs::create_dir_all(folder.join("whisper")).unwrap();
        std::fs::write(folder.join("whisper").join(".build"), "x").unwrap();
        std::fs::write(folder.join("Glide.exe"), "x").unwrap();
        let zip = temp.0.join("out.zip");
        make_zip(&folder, &zip).unwrap();
        let bytes = std::fs::read(&zip).unwrap();
        assert!(bytes.starts_with(b"PK"));
        let has = |name: &[u8]| bytes.windows(name.len()).any(|part| part == name);
        assert!(has(b"Glide.exe") && has(b"whisper/.build"));
        assert!(!has(b"in put") && !has(b"./Glide.exe") && !has(b"whisper\\"));
    }

    #[test]
    fn a_signed_build_must_be_whole() {
        assert!(missing(true, "No installer").is_err());
        assert!(missing(false, "No installer").is_ok());
    }
}

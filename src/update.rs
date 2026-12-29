//! Replaces this program with the latest release.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

const REPO: &str = "https://github.com/rakunlabs/giti";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const PROGRAM: &str = if cfg!(windows) { "giti.exe" } else { "giti" };

pub fn update() -> Result<()> {
    let program = std::env::current_exe().and_then(|p| p.canonicalize());
    let program = program.context("could not find the giti program file")?;
    let folder = program.parent().context("giti is not in a folder")?;
    if is_from_cargo(folder) {
        bail!(
            "cargo installed this giti, update it with:\n\n    cargo install --locked --git {REPO}"
        );
    }
    let archive = archive_name()?;

    println!("Looking for a new version");
    let page = curl(&["--head", "--write-out", "\n%{url_effective}"])
        .arg(format!("{REPO}/releases/latest"))
        .output()
        .context("could not run curl, is it installed?")?;
    if !page.status.success() {
        let reason = String::from_utf8_lossy(&page.stderr);
        bail!("could not look for a new version: {}", reason.trim());
    }
    let page = String::from_utf8_lossy(&page.stdout);
    let latest = page.trim().rsplit_once("/v").map(|(_, version)| version);
    let latest = latest
        .filter(|version| parse_version(version).is_some())
        .context("could not find out the latest version")?;
    if parse_version(latest) <= parse_version(CURRENT) {
        println!("giti {CURRENT} is up to date");
        return Ok(());
    }

    // In the same folder, the new file can take the place of the old one in one step.
    let staging = Staging::new(folder)?;
    let base = format!("{REPO}/releases/download/v{latest}");
    let file = staging.0.join(&archive);
    println!("Downloading giti {latest}");
    download(&format!("{base}/{archive}"), &file)?;
    let sums = staging.0.join("SHA256SUMS");
    download(&format!("{base}/SHA256SUMS"), &sums)?;
    verify(
        &std::fs::read(&file)?,
        &std::fs::read_to_string(&sums)?,
        &archive,
    )?;

    let new = staging.0.join(PROGRAM);
    unpack(&file, &staging.0)?;
    let version = Command::new(&new).arg("--version").output();
    let version = version.context("the new version does not run here")?;
    if String::from_utf8_lossy(&version.stdout).trim() != format!("giti {latest}") {
        bail!("the new version does not run here");
    }
    replace(&new, &program)?;
    println!("Updated giti {CURRENT} to {latest}");
    println!("{REPO}/releases/tag/v{latest}");
    Ok(())
}

fn is_from_cargo(folder: &Path) -> bool {
    // Cargo keeps its list of installed programs next to their folder.
    folder.ends_with("bin")
        && folder
            .parent()
            .and_then(|root| std::fs::read_to_string(root.join(".crates.toml")).ok())
            .is_some_and(|list| list.lines().any(|line| line.starts_with("\"giti ")))
}

fn archive_name() -> Result<String> {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        arch => arch,
    };
    match (std::env::consts::OS, arch) {
        (os @ ("linux" | "macos"), "x86_64" | "arm64") => Ok(format!("giti-{os}-{arch}.tar.gz")),
        ("windows", "x86_64") => Ok("giti-windows-x86_64.zip".into()),
        (os, arch) => bail!("there is no release for {os} on {arch}, see {REPO}#install"),
    }
}

/// Numbers of a version such as `0.2.1`.
fn parse_version(text: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = text.split('.').map(|part| part.parse().ok()).collect();
    parts?.try_into().ok()
}

fn curl(args: &[&str]) -> Command {
    let mut command = Command::new("curl");
    command
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--connect-timeout", "20"])
        .args(args)
        .stdin(Stdio::null());
    command
}

fn download(url: &str, to: &Path) -> Result<()> {
    let status = curl(&["--output"]).arg(to).arg(url).status();
    if !status
        .context("could not run curl, is it installed?")?
        .success()
    {
        bail!("could not download {url}");
    }
    Ok(())
}

fn verify(archive: &[u8], sums: &str, name: &str) -> Result<()> {
    let mut entries = sums.lines().filter_map(|line| line.split_once("  "));
    let expected = entries.find(|(_, file)| *file == name).map(|(sum, _)| sum);
    let actual: String = Sha256::digest(archive)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if expected != Some(&actual) {
        bail!("the checksum of {name} does not match");
    }
    Ok(())
}

fn unpack(archive: &Path, folder: &Path) -> Result<()> {
    // Windows has a tar that reads zip files, but Git can put another one before it.
    let tar = match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => PathBuf::from(root).join("System32").join("tar.exe"),
        _ => "tar".into(),
    };
    let mut command = Command::new(tar);
    command.arg("-xf").arg(archive).arg("-C").arg(folder);
    let status = command.arg(PROGRAM).status();
    if !status
        .context("could not run tar, is it installed?")?
        .success()
    {
        bail!("could not unpack the new version");
    }
    Ok(())
}

/// Puts `new` in the place of `program`, which can be running.
fn replace(new: &Path, program: &Path) -> Result<()> {
    let failed = || format!("could not replace {}", program.display());
    if !cfg!(windows) {
        return std::fs::rename(new, program).with_context(failed);
    }
    // Windows doesn't overwrite a running program, but lets it be renamed.
    let old = program.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(program, &old).with_context(failed)?;
    if let Err(e) = std::fs::rename(new, program) {
        let _ = std::fs::rename(&old, program);
        return Err(e).with_context(failed);
    }
    Ok(())
}

/// A folder for the download, which is deleted at the end.
struct Staging(PathBuf);

impl Staging {
    fn new(folder: &Path) -> Result<Self> {
        let path = folder.join(format!(".giti-update-{}", std::process::id()));
        std::fs::create_dir(&path).with_context(|| {
            let hint = if cfg!(windows) {
                "try it in a terminal that runs as administrator"
            } else {
                "if giti is installed for all users, try sudo giti --update"
            };
            format!("could not write to {}, {hint}", folder.display())
        })?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_number() {
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
        assert!(parse_version(CURRENT).is_some());
        for text in ["", "1.2", "1.2.3.4", "1.2.x", "latest"] {
            assert_eq!(parse_version(text), None, "{text}");
        }
    }

    #[test]
    fn only_the_right_checksum_is_accepted() {
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{}  other\n{sum}  giti.zip\n", "0".repeat(64));
        assert!(verify(b"abc", &sums, "giti.zip").is_ok());
        assert!(verify(b"abd", &sums, "giti.zip").is_err());
        assert!(verify(b"abc", &sums, "other").is_err());
        assert!(verify(b"abc", &sums, "missing").is_err());
    }

    #[test]
    fn programs_from_cargo_are_recognized() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let list = root.path().join(".crates.toml");
        std::fs::write(&list, "[v1]\n\"other 1.0.0 (x)\" = [\"other\"]\n").unwrap();
        assert!(!is_from_cargo(&bin));
        std::fs::write(&list, "[v1]\n\"giti 0.2.1 (x)\" = [\"giti\"]\n").unwrap();
        assert!(is_from_cargo(&bin));
    }

    #[test]
    fn a_program_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let (new, program) = (folder.path().join("new"), folder.path().join(PROGRAM));
        for text in ["one", "two"] {
            std::fs::write(&program, "old").unwrap();
            std::fs::write(&new, text).unwrap();
            replace(&new, &program).unwrap();
            assert_eq!(std::fs::read_to_string(&program).unwrap(), text);
            assert!(!new.exists());
        }
    }
}

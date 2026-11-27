//! Installs a newer Lanes.app a paired PC handed over (see `lanes_engine::update`): unpacks it,
//! checks it's newer and signed by the same certificate as this one (macOS keeps Lanes'
//! permissions only for that signature, and nothing else gets installed), moves the running
//! app's insides to the Bin and puts the new ones in their place. The caller restarts.

use anyhow::{Context, Result, anyhow, bail, ensure};
use lanes_engine::update::is_newer;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program).args(args).output().with_context(|| format!("can't run {program}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    ensure!(out.status.success(), "{program} {}: {}", args.join(" "), text.trim());
    Ok(text)
}

/// The "designated => …" requirement of a signed app (which certificate signs it).
fn designated_requirement(app: &Path) -> Result<String> {
    let text = run("/usr/bin/codesign", &["-d", "-r-", &app.to_string_lossy()])?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("designated =>").map(|r| r.trim().to_string()))
        .ok_or_else(|| anyhow!("{} has no designated requirement", app.display()))
}

fn bundle_version(app: &Path) -> Result<String> {
    let plist = app.join("Contents/Info.plist");
    Ok(run("/usr/bin/plutil", &["-extract", "CFBundleShortVersionString", "raw", &plist.to_string_lossy()])?
        .trim()
        .to_string())
}

/// Installs `zip` (a zipped Lanes.app) over the running app. Returns the installed version.
///
/// Unpacked in Lanes' cache folder; then only the inside of the running bundle (`Contents`) is
/// swapped: macOS lets an app change itself, while making or replacing other entries in
/// /Applications needs a permission Lanes doesn't have ("App Management").
pub fn install(zip: &Path) -> Result<String> {
    let running = super::firewall::app_path().filter(|p| p.extension().is_some_and(|e| e == "app"));
    let running = running.ok_or_else(|| anyhow!("Lanes isn't running from Lanes.app"))?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| anyhow!("no home folder"))?);
    let work = home.join("Library/Caches/Lanes/update");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).with_context(|| format!("can't write to {}", work.display()))?;
    let result = (|| {
        run("/usr/bin/ditto", &["-x", "-k", &zip.to_string_lossy(), &work.to_string_lossy()])?;
        let new = work.join("Lanes.app");
        ensure!(new.join("Contents/MacOS/lanes").is_file(), "the download holds no Lanes.app");
        let version = bundle_version(&new)?;
        let current = crate::cli::VERSION;
        if !is_newer(&version, current) {
            bail!("the download is {version}, not newer than {current}");
        }
        run("/usr/bin/codesign", &["--verify", "--deep", "--strict", &new.to_string_lossy()])
            .context("the download's signature doesn't check out")?;
        let (mine, theirs) = (designated_requirement(&running)?, designated_requirement(&new)?);
        if mine != theirs {
            bail!("the download is signed differently ({theirs}) than this Lanes ({mine})");
        }
        let trash = trash_path(&running, current)?;
        std::fs::create_dir_all(&trash)?;
        let (old_contents, new_contents) = (running.join("Contents"), new.join("Contents"));
        std::fs::rename(&old_contents, trash.join("Contents"))
            .with_context(|| format!("can't move {} to the Bin", old_contents.display()))?;
        if let Err(e) = std::fs::rename(&new_contents, &old_contents) {
            let _ = std::fs::rename(trash.join("Contents"), &old_contents); // put the old one back
            return Err(e).with_context(|| format!("can't put the new Lanes into {}", running.display()));
        }
        lanes_core::logging::info(format!("update: installed {version} (the old one is in the Bin)"));
        Ok(version)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// "~/.Trash/Lanes <version>.app" (numbered if taken).
fn trash_path(app: &Path, version: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("no home folder"))?;
    let trash = PathBuf::from(home).join(".Trash");
    let stem = app.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Lanes".into());
    let short = version.split('+').next().unwrap_or(version);
    let mut candidate = trash.join(format!("{stem} {short}.app"));
    for i in 2.. {
        if !candidate.exists() {
            break;
        }
        candidate = trash.join(format!("{stem} {short} {i}.app"));
    }
    Ok(candidate)
}

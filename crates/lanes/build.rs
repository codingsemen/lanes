//! Version stamping. Versions are never written by hand:
//! - CI sets `LD_VERSION` (from the release tag).
//! - Local builds: `<last release tag>-local+<git hash>.<UTC timestamp>`.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-env-changed=LD_VERSION");
    // Missing files make cargo rerun this script on every build, which keeps the timestamp fresh.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/index");
    let version = std::env::var("LD_VERSION").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(local_version);
    println!("cargo:rustc-env=LD_VERSION={version}");

    // Windows: embed the app icon into lanes.exe.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=lanes.rc");
        println!("cargo:rerun-if-changed=assets/lanes.ico");
        embed_resource::compile("lanes.rc", embed_resource::NONE).manifest_optional().expect("compiling lanes.rc");
    }
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

fn local_version() -> String {
    let release = git(&["describe", "--tags", "--abbrev=0", "--match", "v*"])
        .map(|t| t.trim_start_matches('v').to_string())
        .unwrap_or_else(|| "0.0.0".into());
    let hash = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "nogit".into());
    format!("{release}-local+{hash}.{}", utc_stamp())
}

/// `YYYYMMDDTHHMMSSZ`
fn utc_stamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

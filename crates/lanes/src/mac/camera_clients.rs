//! Which apps use a camera, from macOS's own log.
//!
//! OBS Virtual Camera can't say whether an app still watches it while Lanes feeds it (Lanes'
//! feed keeps it "running"). But every process that starts or stops a camera stream writes a
//! CoreMediaIO line to the system log ("CMIODeviceStartStream (device stream)" through the C API,
//! ":Start (streamID stream device …)" through AVFoundation). Lanes follows those lines with
//! `log stream` and keeps, per process, the streams it has running. The lines don't say which
//! camera (object ids differ per process), so the processes that start a stream just before or
//! while Lanes feeds the camera count as its watchers. When none of them has a stream left, the
//! one pause check confirms the camera is free (nobody watches then, so nobody sees OBS's picture).
//!
//! The idea comes from vcam-camera-gate (MIT, github.com/benjcrich/vcam-camera-gate).

use lanes_core::logging;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    /// Processes with camera streams running (stream ids, to pair starts with stops).
    streams: HashMap<i32, HashSet<u32>>,
    /// When each process last started a camera stream.
    last_start: HashMap<i32, Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Lines arrive (the log can be read on this Mac).
static WORKS: AtomicBool = AtomicBool::new(false);

const PREDICATE: &str = "subsystem == \"com.apple.cmio\" AND (eventMessage CONTAINS \"(streamID \" OR \
                         eventMessage CONTAINS \"CMIODeviceStartStream (\" OR eventMessage CONTAINS \"CMIODeviceStopStream (\")";

/// Starts following the log (once).
pub fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        *STATE.lock().expect("lock") = Some(State::default());
        let _ = std::thread::Builder::new().name("camera-clients".into()).spawn(|| {
            loop {
                if let Err(e) = follow() {
                    logging::warn(format!("camera: can't read which apps use a camera ({e})"));
                }
                std::thread::sleep(Duration::from_secs(10));
            }
        });
    });
}

/// Whether the log has shown camera lines (Lanes' own feed starting is one).
pub fn works() -> bool {
    WORKS.load(Ordering::Relaxed)
}

fn follow() -> std::io::Result<()> {
    let mut child = Command::new("/usr/bin/log")
        .args(["stream", "--style", "ndjson", "--level", "default", "--predicate", PREDICATE])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let out = child.stdout.take().expect("piped");
    for line in BufReader::new(out).lines() {
        let Some((pid, start, stream)) = parse(&line?) else { continue };
        WORKS.store(true, Ordering::Relaxed);
        let mut guard = STATE.lock().expect("lock");
        let state = guard.get_or_insert_with(State::default);
        if start {
            state.streams.entry(pid).or_default().insert(stream);
            state.last_start.insert(pid, Instant::now());
        } else if let Some(s) = state.streams.get_mut(&pid) {
            s.remove(&stream);
            if s.is_empty() {
                state.streams.remove(&pid);
            }
        }
    }
    let _ = child.wait();
    Ok(())
}

/// (process, started, stream) from a log line in ndjson.
fn parse(line: &str) -> Option<(i32, bool, u32)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let pid = v.get("processID")?.as_i64()? as i32;
    let (start, stream) = parse_message(v.get("eventMessage")?.as_str()?)?;
    Some((pid, start, stream))
}

/// "CMIODeviceStartStream (39 40)" (device, stream) or ":Start (streamID 40 39 0)" (stream, …).
fn parse_message(m: &str) -> Option<(bool, u32)> {
    let numbers = |rest: &str| -> Vec<u32> {
        rest.split(')').next().unwrap_or("").split_whitespace().filter_map(|n| n.parse().ok()).collect()
    };
    for (tag, start) in [("CMIODeviceStartStream (", true), ("CMIODeviceStopStream (", false)] {
        if let Some(i) = m.find(tag) {
            return numbers(&m[i + tag.len()..]).get(1).map(|&s| (start, s));
        }
    }
    for (tag, start) in [(":Start (streamID ", true), (":Stop (streamID ", false)] {
        if let Some(i) = m.find(tag) {
            return numbers(&m[i + tag.len()..]).first().map(|&s| (start, s));
        }
    }
    None
}

/// Processes (not Lanes) that started a camera stream since `since` and still have one running.
pub fn started_since(since: Instant) -> Vec<i32> {
    let own = std::process::id() as i32;
    let mut guard = STATE.lock().expect("lock");
    let Some(state) = guard.as_mut() else { return Vec::new() };
    reap(state);
    state
        .last_start
        .iter()
        .filter(|(pid, at)| **pid != own && **at >= since && state.streams.contains_key(pid))
        .map(|(pid, _)| *pid)
        .collect()
}

/// Whether a process still has a camera stream running (and still exists).
pub fn has_stream(pid: i32) -> bool {
    let mut guard = STATE.lock().expect("lock");
    let Some(state) = guard.as_mut() else { return false };
    reap(state);
    state.streams.contains_key(&pid)
}

/// Forgets processes that ended (an app that quits doesn't log its stop).
fn reap(state: &mut State) {
    // SAFETY: signal 0 only checks that the process exists.
    state.streams.retain(|pid, _| unsafe { libc_kill(*pid, 0) } == 0 || errno_is_permission());
    let now = Instant::now();
    state
        .last_start
        .retain(|pid, at| state.streams.contains_key(pid) || now.duration_since(*at) < Duration::from_secs(60));
}

unsafe extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

/// A process of another user exists but can't be signalled (EPERM).
fn errno_is_permission() -> bool {
    std::io::Error::last_os_error().raw_os_error() == Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_spellings() {
        assert_eq!(parse_message("CMIOHardware.cpp:741:CMIODeviceStartStream (39 40)"), Some((true, 40)));
        assert_eq!(parse_message("CMIOHardware.cpp:801:CMIODeviceStopStream (39 40)"), Some((false, 40)));
        assert_eq!(parse_message("CMIO_DAL_CMIOExtension_Stream.mm:3179:Start (streamID 40 39 0)"), Some((true, 40)));
        assert_eq!(parse_message("CMIO_DAL_CMIOExtension_Stream.mm:3201:Stop (streamID 40 39 0)"), Some((false, 40)));
        assert_eq!(parse_message("something else"), None);
        let line = r#"{"processID":123,"eventMessage":"CMIOHardware.cpp:741:CMIODeviceStartStream (39 40)"}"#;
        assert_eq!(parse(line), Some((123, true, 40)));
    }
}

//! Command line. The window is the main interface; these commands are for scripting, headless
//! hosts and testing (they work on every OS).

use crate::controller::{self, ClientState, Controller, Options};
use anyhow::{Context, Result};
use lanes_core::brand;
use lanes_core::settings::{MAX_DESKTOPS, MIN_DESKTOPS};
use lanes_core::store::SettingsStore;
use lanes_engine::trust::{format_code, short_fingerprint};
use std::io::BufRead;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const VERSION: &str = env!("LD_VERSION");

pub const USAGE: &str = "\
Lanes - your PCs, side by side (remote desktop on your LAN)

USAGE:
  lanes                               open the Lanes window
  lanes host [--synthetic] [--accept-new]
                                      share this PC from the console until Ctrl+C
                                      (--synthetic: test pattern; --accept-new: allow new devices)
  lanes discover [--seconds N]        list PCs running Lanes on the network
  lanes connect NAME|ADDRESS [--seconds N]
                                      connect without windows and print stream stats
  lanes devices                       list paired devices
  lanes forget NAME                   unpair a device
  lanes set-lanes <1-3>               number of lanes (a running window applies it live)
  lanes diagnose [--input]            check screen capture, permissions and the encoder here
                                      (--input: also move the pointer to check mouse control)
  lanes settings-path | --version | --help";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Window { elevated_relaunch: bool },
    Host { synthetic: bool, accept_new: bool },
    Discover { seconds: u64 },
    Connect { target: String, seconds: Option<u64> },
    Devices,
    Forget(String),
    SetLanes(u8),
    SettingsPath,
    Diagnose { input: bool },
    Version,
    Help,
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let flag = |name: &str| a.contains(&name);
    let seconds = || -> Result<Option<u64>, String> {
        match a.iter().position(|x| *x == "--seconds") {
            None => Ok(None),
            Some(i) => {
                let v = a.get(i + 1).ok_or("--seconds needs a value")?;
                v.parse().map(Some).map_err(|_| format!("invalid --seconds '{v}'"))
            }
        }
    };
    match a.first().copied() {
        None => Ok(Command::Window { elevated_relaunch: false }),
        Some("--elevated") => Ok(Command::Window { elevated_relaunch: true }),
        Some("host") => {
            known_flags(&a[1..], &["--synthetic", "--accept-new"])?;
            Ok(Command::Host { synthetic: flag("--synthetic"), accept_new: flag("--accept-new") })
        }
        Some("discover") => Ok(Command::Discover { seconds: seconds()?.unwrap_or(4) }),
        Some("connect") => {
            let target = a.get(1).filter(|t| !t.starts_with("--")).ok_or("connect needs a PC name or address")?;
            Ok(Command::Connect { target: target.to_string(), seconds: seconds()? })
        }
        Some("devices") => Ok(Command::Devices),
        Some("forget") => Ok(Command::Forget(a.get(1).ok_or("forget needs a device name")?.to_string())),
        Some("set-lanes" | "set-desktops") => a
            .get(1)
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|n| (MIN_DESKTOPS..=MAX_DESKTOPS).contains(n))
            .map(Command::SetLanes)
            .ok_or_else(|| format!("lanes must be {MIN_DESKTOPS}..={MAX_DESKTOPS}")),
        Some("settings-path") => Ok(Command::SettingsPath),
        Some("diagnose") => {
            known_flags(&a[1..], &["--input"])?;
            Ok(Command::Diagnose { input: flag("--input") })
        }
        Some("--version" | "-V" | "version") => Ok(Command::Version),
        Some("--help" | "-h" | "help") => Ok(Command::Help),
        Some(other) => Err(format!("unknown command '{other}'")),
    }
}

fn known_flags(args: &[&str], allowed: &[&str]) -> Result<(), String> {
    match args.iter().find(|a| !allowed.contains(a)) {
        Some(bad) => Err(format!("unknown option '{bad}'")),
        None => Ok(()),
    }
}

pub fn run(cmd: Command) -> i32 {
    match execute(cmd) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}

fn controller(synthetic: bool) -> Result<Controller> {
    make_controller(synthetic, false)
}

/// `page`: also serve the download page (only `host` does; quick commands shouldn't).
fn make_controller(synthetic: bool, page: bool) -> Result<Controller> {
    let platform = if synthetic { controller::test_pattern_platform() } else { native_platform() };
    let mut opts = Options::standard(platform, Box::new(controller::HeadlessViewer));
    if !page {
        opts.page_program = None;
    }
    Controller::new(opts, Arc::new(|| {}))
}

#[cfg(windows)]
pub fn native_platform() -> Arc<dyn lanes_engine::media::HostPlatform> {
    Arc::new(crate::win::capture::WinPlatform)
}

#[cfg(target_os = "macos")]
pub fn native_platform() -> Arc<dyn lanes_engine::media::HostPlatform> {
    Arc::new(crate::mac::capture::MacPlatform)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn native_platform() -> Arc<dyn lanes_engine::media::HostPlatform> {
    controller::test_pattern_platform()
}

fn ctrl_c() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            rt.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
            s.store(true, Ordering::Relaxed);
        }
    });
    stop
}

fn execute(cmd: Command) -> Result<()> {
    match cmd {
        Command::Window { .. } => unreachable!("handled by main"),
        Command::Version => println!("{} {VERSION}", brand::NAME),
        Command::Diagnose { input } => diagnose(input)?,
        Command::Help => println!("{USAGE}"),
        Command::SettingsPath => println!("{}", SettingsStore::default_path().display()),
        Command::SetLanes(n) => {
            let mut store = SettingsStore::new(SettingsStore::default_path());
            let (mut s, _) = store.load()?;
            s.set_desktop_count(n);
            store.save(&s)?;
            println!("Lanes set to {n}. A running window applies this within a second.");
        }
        Command::Devices => {
            let ctl = controller(true)?;
            let devices = ctl.trusted_devices();
            if devices.is_empty() {
                println!("No paired devices yet.");
            }
            for d in devices {
                let dir = match (d.can_connect_to, d.can_connect_here) {
                    (true, true) => "both ways",
                    (true, false) => "you connect to it",
                    _ => "it connects to you",
                };
                println!("{:<24} {}  ({dir})", d.name, short_fingerprint(&d.fingerprint));
            }
        }
        Command::Forget(name) => {
            let mut ctl = controller(true)?;
            let d = ctl
                .trusted_devices()
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(&name))
                .with_context(|| format!("no paired device named '{name}'"))?;
            ctl.forget(&d.fingerprint);
            println!("Unpaired {}.", d.name);
        }
        Command::Discover { seconds } => {
            let mut ctl = controller(true)?;
            if let Some(e) = ctl.discovery_error() {
                anyhow::bail!("{e}");
            }
            println!("Looking for PCs running {} for {seconds} s…", brand::NAME);
            std::thread::sleep(Duration::from_secs(seconds));
            ctl.tick();
            let peers = ctl.peers();
            if peers.is_empty() {
                println!("None found. Is {} open on the other PC, and are both on the same network?", brand::NAME);
            }
            for p in peers {
                println!(
                    "{:<24} {:<21} {:<12} {}",
                    p.name,
                    p.address,
                    if p.sharing { "sharing" } else { "not sharing" },
                    if p.paired { "paired" } else { "new" }
                );
            }
            ctl.shutdown();
        }
        Command::Host { synthetic, accept_new } => host(synthetic, accept_new)?,
        Command::Connect { target, seconds } => connect(&target, seconds)?,
    }
    Ok(())
}

/// What sharing this PC needs, checked step by step: permissions (Mac), each display, one real
/// frame, and the encoder. Fails if no display can be captured.
fn diagnose(input: bool) -> Result<()> {
    println!("{} {VERSION} on {} {}", brand::NAME, std::env::consts::OS, std::env::consts::ARCH);
    println!("settings: {}", SettingsStore::default_path().display());
    #[cfg(target_os = "macos")]
    {
        let p = crate::mac::permissions::status();
        let yes = |b: bool| if b { "allowed" } else { "NOT allowed" };
        println!("screen recording: {}", yes(p.screen_recording));
        println!("accessibility:    {}", yes(p.accessibility));
        let copies: Vec<String> = crate::mac::installed_copies().iter().map(|p| p.display().to_string()).collect();
        println!(
            "running:          {}",
            crate::mac::firewall::app_path().map(|p| p.display().to_string()).unwrap_or_default()
        );
        println!("installed copies: {}", if copies.is_empty() { "none".into() } else { copies.join(", ") });
        let fw = crate::mac::firewall::status();
        println!(
            "firewall:         {}",
            match (fw.enabled, fw.block_all, fw.lanes_allowed) {
                (false, _, _) => "off",
                (true, true, _) => "on, BLOCKS ALL incoming connections",
                (true, false, true) => "on, Lanes allowed",
                (true, false, false) => "on, Lanes NOT allowed (your PCs can't connect)",
            }
        );
        for (i, (id, r)) in crate::mac::capture::displays().iter().enumerate() {
            println!(
                "display {i}: id {id}, {}x{} points at ({}, {})",
                r.size.width, r.size.height, r.origin.x, r.origin.y
            );
        }
    }
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        if !iface.is_loopback() {
            println!("network: {} {}", iface.name, iface.ip());
        }
    }
    network_check();
    let platform = native_platform();
    let mut captured = 0;
    for index in 0..lanes_core::settings::MAX_DESKTOPS as u32 {
        let started = Instant::now();
        let mut cap = match platform.open_display(index) {
            Ok(c) => c,
            Err(e) if index > 0 && e.to_string().contains("does not exist") => break,
            Err(e) => {
                println!("display {index}: can't capture: {e:#}");
                continue;
            }
        };
        let (w, h) = cap.size();
        let opened = started.elapsed();
        let mut frame = None;
        let until = Instant::now() + Duration::from_secs(3);
        while frame.is_none() && Instant::now() < until {
            frame = cap.capture(Duration::from_millis(500))?;
        }
        let Some(frame) = frame else {
            println!("display {index}: {w}x{h}, opened in {opened:?}, but no frame within 3 s");
            continue;
        };
        let lit =
            frame.data.chunks(4).filter(|p| p[..3].iter().any(|&c| c > 16)).count() * 100 / (frame.data.len() / 4);
        let mut enc = lanes_engine::codec::H264Encoder::new(frame.width, frame.height, 30, 20_000)?;
        let t = Instant::now();
        let unit = enc.encode(&frame, true)?;
        println!(
            "display {index}: {}x{} captured (opened in {opened:?}, {lit}% non-black), H.264 keyframe {} KB in {:?}",
            frame.width,
            frame.height,
            unit.map_or(0, |u| u.data.len() / 1024),
            t.elapsed()
        );
        captured += 1;
    }
    if input {
        // Centre of display 0, then read back where the pointer is.
        let mut inj = platform.input();
        inj.inject(&lanes_engine::InputEvent::MouseMove { desktop: 0, x: 32768, y: 32768 }, Some(0));
        std::thread::sleep(Duration::from_millis(200));
        #[cfg(target_os = "macos")]
        {
            use objc2_core_graphics::CGEvent;
            let at = CGEvent::location(CGEvent::new(None).as_deref());
            let want = crate::mac::capture::displays()
                .first()
                .map(|(_, r)| (r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0));
            println!("pointer moved to ({:.0}, {:.0}), expected about {want:?}", at.x, at.y);
        }
        #[cfg(not(target_os = "macos"))]
        println!("pointer move sent to display 0");
    }
    anyhow::ensure!(captured > 0, "no display could be captured");
    Ok(())
}

/// Asks the network who's there and prints who answers.
fn network_check() {
    use lanes_core::settings::DISCOVERY_PORT;
    use lanes_engine::discovery::{self, Targets};
    // Its own port: other PCs answer a query directly to whoever asked.
    let socket = match discovery::bind(std::net::SocketAddr::from(([0, 0, 0, 0], 0))) {
        Ok(s) => s,
        Err(e) => return println!("network check: can't open a UDP socket: {e}"),
    };
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => return println!("network check: {e}"),
    };
    let name = format!("{} (network check)", controller::machine_name());
    let targets = Targets::Broadcast { port: DISCOVERY_PORT };
    match rt.block_on(discovery::probe(socket, &targets, &name, Duration::from_secs(3))) {
        Ok(heard) if heard.is_empty() => println!(
            "network check: no other Lanes answered within 3 s. If your other PC lists this one, \
             something here blocks incoming traffic (firewall, VPN, security software, or on a Mac \
             the Local Network permission)."
        ),
        Ok(heard) => {
            for (from, name) in heard {
                println!("network check: {name} answers from {}", from.ip());
            }
        }
        Err(e) => println!("network check: {e:#}"),
    }
}

fn host(synthetic: bool, accept_new: bool) -> Result<()> {
    let mut ctl = make_controller(synthetic, true)?;
    if !ctl.settings().host.enabled {
        ctl.set_sharing(true);
    }
    println!(
        "{} is sharing this PC as \"{}\" on UDP {}. Ctrl+C to stop.",
        brand::NAME,
        ctl.name(),
        ctl.settings().host.port
    );
    match (ctl.download_page_url(), ctl.download_page_error()) {
        (Some(url), _) => println!("Download page for your other PCs: {url}"),
        (None, Some(e)) => println!("{e}"),
        _ => {}
    }
    let stop = ctrl_c();
    let answers = stdin_lines();
    let mut asked = std::collections::HashSet::new();
    while !stop.load(Ordering::Relaxed) {
        ctl.tick();
        let pending: Vec<(u64, String, u32)> = ctl.incoming().iter().map(|r| (r.id, r.name.clone(), r.code)).collect();
        for (id, name, code) in pending {
            if accept_new {
                println!("Allowing {name} (code {}).", format_code(code));
                ctl.answer(id, true);
            } else if asked.insert(id) {
                println!("{name} wants to connect. Code {}. Allow? [y/N]", format_code(code));
            } else if let Ok(line) = answers.try_recv() {
                ctl.answer(id, line.trim().eq_ignore_ascii_case("y"));
            }
        }
        for t in ctl.toasts().to_vec() {
            println!("{}", t.text);
        }
        while !ctl.toasts().is_empty() {
            ctl.dismiss_toast(0);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    ctl.shutdown();
    Ok(())
}

fn stdin_lines() -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn connect(target: &str, seconds: Option<u64>) -> Result<()> {
    let mut ctl = controller(true)?;
    // Prefer a discovered PC with that name; otherwise treat it as an address.
    std::thread::sleep(Duration::from_millis(1600));
    ctl.tick();
    match ctl.peers().into_iter().find(|p| p.name.eq_ignore_ascii_case(target)) {
        Some(p) => ctl.connect_peer(&p),
        None => ctl.connect_address(target),
    }
    let stop = ctrl_c();
    let deadline = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    let mut last_print = Instant::now();
    let mut last_state = String::new();
    loop {
        ctl.tick();
        for t in ctl.toasts().to_vec() {
            println!("{}", t.text);
        }
        while !ctl.toasts().is_empty() {
            ctl.dismiss_toast(0);
        }
        let state = match ctl.client_state() {
            ClientState::Idle => break,
            ClientState::Connecting { to } => format!("Connecting to {to}…"),
            ClientState::AwaitingApproval { to, code } => {
                format!("Allow this PC on {to}. Code: {}", format_code(*code))
            }
            ClientState::Connected { host, lanes, stats } => {
                if last_print.elapsed() >= Duration::from_secs(1) {
                    last_print = Instant::now();
                    println!(
                        "{host}: {lanes} lane(s)  {:5.1} fps  {:6.0} kbit/s  {:5.1} ms  decode {:4.1} ms  lost {}",
                        stats.fps, stats.kbps, stats.rtt_ms, stats.decode_ms, stats.frames_lost
                    );
                }
                "connected".into()
            }
        };
        if state != last_state && state != "connected" {
            println!("{state}");
        }
        last_state = state;
        if stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
            ctl.disconnect();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    ctl.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Command, String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_commands() {
        assert_eq!(p(&[]), Ok(Command::Window { elevated_relaunch: false }));
        assert_eq!(p(&["host", "--synthetic"]), Ok(Command::Host { synthetic: true, accept_new: false }));
        assert_eq!(p(&["discover"]), Ok(Command::Discover { seconds: 4 }));
        assert_eq!(
            p(&["connect", "Desk PC", "--seconds", "5"]),
            Ok(Command::Connect { target: "Desk PC".into(), seconds: Some(5) })
        );
        assert_eq!(p(&["set-lanes", "3"]), Ok(Command::SetLanes(3)));
        assert_eq!(p(&["set-desktops", "1"]), Ok(Command::SetLanes(1)), "old name still works");
        assert_eq!(p(&["forget", "Laptop"]), Ok(Command::Forget("Laptop".into())));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(p(&["set-lanes", "4"]).is_err());
        assert!(p(&["connect"]).is_err());
        assert!(p(&["host", "--fast"]).is_err());
        assert_eq!(p(&["diagnose"]), Ok(Command::Diagnose { input: false }));
        assert_eq!(p(&["diagnose", "--input"]), Ok(Command::Diagnose { input: true }));
        assert!(p(&["discover", "--seconds", "x"]).is_err());
        assert!(p(&["bogus"]).is_err());
    }
}

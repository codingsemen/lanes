//! `lanes diagnose` and the window's "Check this PC": what sharing needs, step by step.

use crate::controller;
use lanes_core::brand;
use lanes_core::store::SettingsStore;
use std::time::{Duration, Instant};

const VERSION: &str = crate::cli::VERSION;

/// The most frames per second the last check measured this PC can send (0: not measured).
static MEASURED_TOP_FPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What the last check measured (once): the window saves it as `HostSettings::top_fps`.
pub fn take_measured_top_fps() -> Option<u32> {
    Some(MEASURED_TOP_FPS.swap(0, std::sync::atomic::Ordering::Relaxed)).filter(|&f| f > 0)
}

/// What to check besides the basics.
#[derive(Debug, Clone, Copy)]
pub struct Checks {
    /// Capture one frame per display and encode it (skip while someone is viewing this PC).
    pub capture: bool,
    /// Move the pointer to the middle of display 0 and read it back.
    pub input: bool,
}

/// What sharing this PC needs, checked step by step: permissions and firewall (Mac), network
/// interfaces, who answers on the network, each display with one real frame, and the encoder.
/// Writes one line at a time to `out`. Returns false if capture was asked for and failed.
pub fn report(checks: Checks, out: &mut dyn FnMut(&str)) -> bool {
    let mut say = |s: String| out(&s);
    say(format!("{} {VERSION} on {} {}", brand::NAME, std::env::consts::OS, std::env::consts::ARCH));
    say(format!("settings: {}", SettingsStore::default_path().display()));
    #[cfg(target_os = "macos")]
    {
        let p = crate::mac::permissions::status();
        let yes = |b: bool| if b { "allowed" } else { "NOT allowed" };
        say(format!("screen recording: {}", yes(p.screen_recording)));
        say(format!("accessibility:    {}", yes(p.accessibility)));
        let copies: Vec<String> = crate::mac::installed_copies().iter().map(|p| p.display().to_string()).collect();
        say(format!(
            "running:          {}",
            crate::mac::firewall::app_path().map(|p| p.display().to_string()).unwrap_or_default()
        ));
        say(format!("installed copies: {}", if copies.is_empty() { "none".into() } else { copies.join(", ") }));
        let can_virtual = objc2::runtime::AnyClass::get(c"CGVirtualDisplay").is_some();
        say(format!(
            "virtual screens:  {} ({} now)",
            if can_virtual { "possible" } else { "NOT possible on this macOS" },
            crate::mac::screens::sizes().len()
        ));
        say(format!(
            "microphone:       {}",
            if crate::mac::blackhole::installed() {
                "BlackHole installed"
            } else if crate::mac::blackhole::brew().is_some() {
                "BlackHole missing (Homebrew found: Settings → Install)"
            } else {
                "BlackHole missing (no Homebrew: Settings → Get BlackHole)"
            }
        ));
        say(format!(
            "camera:           OBS {}, OBS Virtual Camera {}",
            if crate::mac::obs_camera::obs_installed() { "installed" } else { "missing" },
            if crate::mac::obs_camera::find().is_some() { "there" } else { "not found" }
        ));
        let fw = crate::mac::firewall::status();
        say(format!(
            "firewall:         {}",
            match (fw.enabled, fw.block_all, fw.lanes_allowed) {
                (false, _, _) => "off",
                (true, true, _) => "on, BLOCKS ALL incoming connections",
                (true, false, true) => "on, Lanes allowed",
                (true, false, false) => "on, Lanes NOT allowed (your PCs can't connect)",
            }
        ));
        for (i, (id, r)) in crate::mac::capture::displays().iter().enumerate() {
            say(format!(
                "display {i}: id {id}, {}x{} points at ({}, {})",
                r.size.width, r.size.height, r.origin.x, r.origin.y
            ));
        }
    }
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        if !iface.is_loopback() {
            say(format!("network: {} {}", iface.name, iface.ip()));
        }
    }
    network_check(&mut say);
    #[cfg(windows)]
    for line in crate::win::viewer::video_report() {
        say(line);
    }
    // Also while viewed: it measures on a screen of its own (numbers run lower, the lanes share
    // the encoder).
    if !checks.capture {
        say("frame rate: measured while this PC is viewed, so the encoder numbers run lower".into());
    }
    #[cfg(target_os = "macos")]
    frame_rate_check(!checks.capture, &mut say);
    #[cfg(windows)]
    frame_rate_check_windows(!checks.capture, &mut say);
    if !checks.capture {
        say("screen capture: skipped (someone is viewing this PC right now)".into());
        return true;
    }
    let platform = crate::cli::native_platform();
    let mut captured = 0;
    for index in 0..lanes_core::settings::MAX_DESKTOPS as u32 {
        let started = Instant::now();
        let mut cap = match platform.open_display(index, Default::default()) {
            Ok(c) => c,
            Err(e) if index > 0 && e.to_string().contains("does not exist") => break,
            Err(e) => {
                say(format!("display {index}: can't capture: {e:#}"));
                continue;
            }
        };
        let (w, h) = cap.size();
        let opened = started.elapsed();
        let mut frame = None;
        let until = Instant::now() + Duration::from_secs(3);
        while frame.is_none() && Instant::now() < until {
            frame = cap.capture(Duration::from_millis(500)).unwrap_or_else(|e| {
                say(format!("display {index}: capture failed: {e:#}"));
                None
            });
        }
        let Some(frame) = frame else {
            say(format!("display {index}: {w}x{h}, opened in {opened:?}, but no frame within 3 s"));
            continue;
        };
        let lit =
            frame.data.chunks(4).filter(|p| p[..3].iter().any(|&c| c > 16)).count() * 100 / (frame.data.len() / 4);
        let spec = lanes_engine::media::EncoderSpec {
            width: frame.width,
            height: frame.height,
            fps: 60,
            bitrate_kbps: 20_000,
            codec: lanes_engine::Codec::H264,
            choice: lanes_engine::EncoderChoice::Auto,
        };
        let mut encoder = match platform.encoder(spec) {
            Ok(e) => e,
            Err(e) => {
                say(format!("display {index}: H.264 encoder failed: {e:#}"));
                continue;
            }
        };
        let _ = encoder.encode(&frame, true); // the first frame also sets the encoder up
        let t = Instant::now();
        let unit = match encoder.encode(&frame, true) {
            Ok(u) => u,
            Err(e) => {
                say(format!("display {index}: H.264 encoder failed: {e:#}"));
                continue;
            }
        };
        say(format!(
            "display {index}: {}x{} captured (opened in {opened:?}, {lit}% non-black), {} keyframe {} KB in {:?}",
            frame.width,
            frame.height,
            encoder.name(),
            unit.map_or(0, |u| u.data.len() / 1024),
            t.elapsed()
        ));
        captured += 1;
    }
    if checks.input {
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
            say(format!("pointer moved to ({:.0}, {:.0}), expected about {want:?}", at.x, at.y));
        }
        #[cfg(not(target_os = "macos"))]
        say("pointer move sent to display 0".to_string());
    }
    captured > 0
}

/// Asks the network who's there and reports who answers.
fn network_check(say: &mut dyn FnMut(String)) {
    use lanes_core::settings::DISCOVERY_PORT;
    use lanes_engine::discovery::{self, Targets};
    // This PC's own Lanes answers too when it runs: proof that listening here works.
    let me = lanes_engine::trust::Identity::load_or_create(&lanes_core::store::data_dir()).ok().map(|i| i.fingerprint);
    let lan = lanes_engine::lan::lan_interface();
    match &lan {
        Some((name, _, ip, pinned)) => say(format!(
            "LAN adapter: {name} ({ip}){}",
            if *pinned { ", sockets pinned to it (a VPN took the route)" } else { "" }
        )),
        None => say("LAN adapter: none found (no Wi-Fi/Ethernet with a local address)".to_string()),
    }
    #[cfg(target_os = "macos")]
    if let Some((_, _, ip, _)) = &lan {
        // Where the system sends traffic for the home network (a VPN may take it).
        let probe_ip = std::net::Ipv4Addr::from(u32::from(*ip) & 0xFFFF_FF00 | 1);
        let out = std::process::Command::new("/sbin/route").args(["-n", "get", &probe_ip.to_string()]).output();
        let iface = out
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("interface:").map(|v| v.trim().to_string()))
            })
            .unwrap_or_else(|| "unknown".into());
        let note = if iface.starts_with("utun") || iface.starts_with("ipsec") || iface.starts_with("ppp") {
            " (a VPN tunnel: without pinning, replies to your PCs would go there)"
        } else {
            ""
        };
        say(format!("route to your network ({probe_ip}): {iface}{note}"));
    }
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => return say(format!("network check: {e}")),
    };
    let name = format!("{} (network check)", controller::machine_name());
    let targets = Targets::Broadcast { port: DISCOVERY_PORT };
    // On a Mac, ask twice: as the system routes it, and pinned to the LAN adapter like Lanes does.
    let pinned = lan.as_ref().is_some_and(|l| l.3);
    let runs: &[(bool, &str)] =
        if pinned { &[(false, " (system route)"), (true, " (pinned to LAN adapter)")] } else { &[(true, "")] };
    for (pin, label) in runs {
        // Its own port: other PCs answer a query directly to whoever asked.
        let socket = match discovery::bind_with(std::net::SocketAddr::from(([0, 0, 0, 0], 0)), *pin) {
            Ok(s) => s,
            Err(e) => {
                say(format!("network check{label}: can't open a UDP socket: {e}"));
                continue;
            }
        };
        let heard = match rt.block_on(discovery::probe(socket, &targets, &name, Duration::from_secs(3))) {
            Ok(h) => h,
            Err(e) => {
                say(format!("network check{label}: {e:#}"));
                continue;
            }
        };
        let mut others = 0;
        for (from, name, id) in heard {
            if id.is_some() && id == me {
                say(format!("network check{label}: this PC's own Lanes answers (it's listening)"));
            } else {
                others += 1;
                say(format!("network check{label}: {name} answers from {}", from.ip()));
            }
        }
        if others == 0 {
            say(format!(
                "network check{label}: no other Lanes answered within 3 s. If your other PC lists this one, \
                 something here blocks incoming traffic (firewall, VPN, security software, or on a Mac the \
                 Local Network permission)."
            ));
        }
    }
}

/// How many frames per second this Mac can really send: how fast the encoder is, and what a
/// virtual screen at 60 and at 120 Hz delivers while the pointer moves across it.
#[cfg(target_os = "macos")]
fn frame_rate_check(viewed: bool, say: &mut dyn FnMut(String)) {
    use lanes_core::settings::{BASE_FPS, MAX_FPS};
    let mut encoder_fps = 0.0;
    let mut screen_fps = 0.0;
    match crate::mac::encode::speed(2560, 1440) {
        Ok((waiting_ms, background_fps)) => {
            encoder_fps = background_fps;
            say(format!(
                "frame rate: VideoToolbox at 2560x1440 takes {waiting_ms:.1} ms a frame (up to {:.0} fps waiting \
             for each), {background_fps:.0} fps in the background",
                1000.0 / waiting_ms.max(0.1)
            ))
        }
        Err(e) => say(format!("frame rate: encoder check failed: {e:#}")),
    }
    for hz in [60, 120] {
        match virtual_screen_rate(hz) {
            Ok((reported, fps)) => {
                if hz == 120 {
                    screen_fps = fps;
                }
                say(format!(
                    "frame rate: virtual screen asked for {hz} Hz: {}, capture delivered {fps:.0} fps while the pointer moved",
                    reported.map_or("macOS reports no rate".into(), |r| format!("macOS reports {r:.0} Hz"))
                ))
            }
            Err(e) => say(format!("frame rate: virtual screen at {hz} Hz: {e:#}")),
        }
    }
    // 120 only with room to spare on both: a lane that can't keep it up stutters.
    let top = if encoder_fps >= 110.0 && screen_fps >= 100.0 { MAX_FPS } else { BASE_FPS };
    // While viewed the lanes share the encoder: a low result there proves nothing.
    if !viewed || top == MAX_FPS {
        MEASURED_TOP_FPS.store(top, std::sync::atomic::Ordering::Relaxed);
    }
    say(format!(
        "frame rate: this Mac sends up to {top} fps{}",
        if top == MAX_FPS {
            " (one lane at 120, more lanes share the encoder)".to_string()
        } else if encoder_fps < 110.0 {
            format!(" (120 needs the encoder at 110 fps or more, it managed {encoder_fps:.0})")
        } else {
            format!(" (120 needs a 120 Hz virtual screen to deliver 100 fps or more, it gave {screen_fps:.0})")
        }
    ));
}

/// A screen of its own at `hz`: the rate macOS reports for it, and the frames per second capture
/// delivers while the pointer moves across it for two seconds (then the pointer goes back).
#[cfg(target_os = "macos")]
fn virtual_screen_rate(hz: u32) -> anyhow::Result<(Option<f64>, f32)> {
    use crate::mac::screens;
    use lanes_engine::media::Capturer;
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::CGEvent;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWarpMouseCursorPosition(point: CGPoint) -> i32;
    }
    let probe = screens::probe((1920, 1080), hz)?;
    let id = probe.id;
    let reported = screens::refresh_rate(id);
    let index = crate::mac::capture::displays()
        .iter()
        .position(|(d, _)| *d == id)
        .ok_or_else(|| anyhow::anyhow!("the measuring screen isn't listed"))?;
    let options = lanes_engine::media::CaptureOptions { fps: hz, show_cursor: true, ..Default::default() };
    let mut cap = crate::mac::capture::SckCapturer::open(index as u32, options)?;
    let rect = crate::mac::capture::displays()
        .into_iter()
        .find(|(d, _)| *d == id)
        .map(|(_, r)| r)
        .ok_or_else(|| anyhow::anyhow!("the virtual screen isn't listed"))?;
    let home = CGEvent::location(CGEvent::new(None).as_deref());
    std::thread::sleep(Duration::from_millis(300)); // let it settle
    while cap.capture(Duration::ZERO)?.is_some() {}
    let _ = cap.delivered();
    let started = Instant::now();
    let mut step = 0u32;
    while started.elapsed() < Duration::from_secs(2) {
        // Back and forth along the middle, 500 moves a second (faster than any refresh).
        let t = (step % 400) as f64 / 400.0;
        let x = rect.origin.x + rect.size.width * (0.1 + 0.8 * (1.0 - (2.0 * t - 1.0).abs()));
        let y = rect.origin.y + rect.size.height / 2.0;
        // SAFETY: plain value argument.
        unsafe { CGWarpMouseCursorPosition(CGPoint::new(x, y)) };
        step += 1;
        std::thread::sleep(Duration::from_millis(2));
        let _ = cap.capture(Duration::ZERO)?;
    }
    let secs = started.elapsed().as_secs_f32();
    // SAFETY: plain value argument.
    unsafe { CGWarpMouseCursorPosition(home) };
    let delivered = cap.delivered().unwrap_or(0);
    Ok((reported, delivered as f32 / secs))
}

/// How many frames per second this PC can really send: how fast the graphics card encodes at the
/// largest display's size, and how often the displays refresh (capture gets no more).
#[cfg(windows)]
fn frame_rate_check_windows(viewed: bool, say: &mut dyn FnMut(String)) {
    use lanes_core::settings::{BASE_FPS, MAX_FPS};
    let rects = crate::win::capture::display_rects();
    let rates = crate::win::capture::refresh_rates();
    for (i, hz) in rates.iter().enumerate() {
        say(format!("frame rate: display {i} refreshes at {hz:.0} Hz"));
    }
    let (w, h) = rects
        .iter()
        .map(|r| (r.width() as u32 & !1, r.height() as u32 & !1))
        .max_by_key(|(w, h)| w * h)
        .unwrap_or((1920, 1080));
    let encoder_fps = match crate::win::encode::speed(w, h) {
        Ok((waiting_ms, background_fps)) => {
            say(format!(
                "frame rate: the graphics card encodes {w}x{h} in {waiting_ms:.1} ms a frame, {background_fps:.0} fps \
                 in the background"
            ));
            background_fps
        }
        Err(e) => {
            say(format!("frame rate: the graphics card can't encode here ({e:#}), openh264 sends up to {BASE_FPS}"));
            0.0
        }
    };
    let slowest = rates.iter().copied().filter(|&r| r > 0.0).fold(f32::MAX, f32::min);
    let top = if encoder_fps >= 110.0 && slowest != f32::MAX && slowest >= 119.0 { MAX_FPS } else { BASE_FPS };
    // While viewed the lanes share the encoder: a low result there proves nothing.
    if !viewed || top == MAX_FPS {
        MEASURED_TOP_FPS.store(top, std::sync::atomic::Ordering::Relaxed);
    }
    say(format!(
        "frame rate: this PC sends up to {top} fps{}",
        if top == MAX_FPS {
            " (one lane at 120, more lanes share the encoder)".to_string()
        } else if encoder_fps < 110.0 {
            format!(" (120 needs the encoder at 110 fps or more, it managed {encoder_fps:.0})")
        } else {
            " (120 needs every display at 120 Hz or more)".to_string()
        }
    ));
}

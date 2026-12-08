//! Persisted user settings.
//!
//! The number of desktops is configurable at any time (1..=3, default 2). Three profiles are
//! always stored so lowering and raising the count never loses a profile's configuration.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MIN_DESKTOPS: u8 = 1;
pub const MAX_DESKTOPS: u8 = 3;
pub const DEFAULT_DESKTOPS: u8 = 2;
pub const SCHEMA_VERSION: u32 = 5;
pub const DISCOVERY_PORT: u16 = 47801;
pub const DEFAULT_PORT: u16 = 47800;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema: u32,
    /// How many desktops this PC opens when it connects (1..=3).
    pub desktop_count: u8,
    /// Always exactly `MAX_DESKTOPS` entries; only the first `desktop_count` are used.
    pub desktops: Vec<DesktopProfile>,
    pub host: HostSettings,
    pub client: ClientSettings,
    pub download_page: DownloadPageSettings,
    pub discovery: DiscoverySettings,
    pub ui: UiSettings,
    /// What to ask of each PC this one views, by its certificate fingerprint (hex).
    pub hosts: BTreeMap<String, HostPrefs>,
    /// Where each lane's window was last (left, top, width, height in screen pixels), when it
    /// wasn't full screen.
    pub lane_windows: BTreeMap<u8, [i32; 4]>,
    /// Lanes whose window was maximized (a lane without a saved place opens maximized too).
    pub lane_maximized: std::collections::BTreeSet<u8>,
}

/// Choices for viewing one particular PC (set from its card or the lane window's overlay).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostPrefs {
    /// Screens to open (None: the general lane count).
    pub lanes: Option<u8>,
    /// Largest picture height (the other PC scales down); 0 = full size.
    pub max_height: u32,
    /// Frames per second (None: each desktop's own setting).
    pub fps: Option<u32>,
    pub encoder: EncoderPref,
    pub codec: CodecPref,
    /// Lanes beyond the other PC's real screens get virtual ones (a Mac makes them).
    pub virtual_screens: VirtualScreens,
    /// Every lane is a virtual screen; the other PC's own screens mirror lane 1 (a Mac).
    pub virtual_only: bool,
}

/// The size of virtual screens the other PC makes for lanes it has no screen for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VirtualScreens {
    /// The size of the monitor the lane is shown on.
    #[default]
    MatchMonitor,
    Size(u32, u32),
    /// No virtual screens: such a lane stays empty.
    Off,
}

/// Fixed sizes offered for virtual screens.
pub const VIRTUAL_SIZES: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];

/// Which encoder the other PC uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderPref {
    #[default]
    Auto,
    Hardware,
    Software,
}

/// Video codec asked of the other PC.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecPref {
    #[default]
    H264,
    Hevc,
}

/// Which decoder this PC uses for the pictures it receives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecoderPref {
    /// The graphics card if it can, else software.
    #[default]
    Auto,
    Hardware,
    Software,
}

/// When a decoded frame is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pacing {
    /// The moment it's decoded (the screen may tear slightly).
    #[default]
    LowestLatency,
    /// At the screen's next refresh.
    Smooth,
}

/// Picture heights offered for `HostPrefs::max_height` (0 = full size).
pub const RESOLUTIONS: [u32; 4] = [0, 1440, 1080, 720];
/// The most a PC sends until "Check this PC" measured it can send more (`HostSettings::top_fps`).
pub const BASE_FPS: u32 = 60;
/// The most Lanes asks for and sends, from a PC that measured it can.
pub const MAX_FPS: u32 = 120;
/// Frame rates offered, each only up to what the PC being viewed can send.
pub const FRAME_RATES: [u32; 4] = [30, BASE_FPS, 90, MAX_FPS];
/// Room an encoder keeps above the frames it's given: a rate counts as served only if the
/// measured encoder speed is this much faster.
pub const ENCODER_HEADROOM: f32 = 1.1;

/// The frames per second one of `lanes` lanes gets when `asked`, from a PC that sends at most
/// `top` and whose encoder measured `encoder_fps` (0: not measured). Up to `BASE_FPS` every lane
/// gets what it asks. Above that the lanes share the encoder, so a rate needs room for all of
/// them, else the next lower one that fits.
pub fn lane_fps(asked: u32, top: u32, encoder_fps: u32, lanes: usize) -> u32 {
    let fps = asked.clamp(1, top.max(1));
    let fits = |f: u32| f as f32 * lanes.max(1) as f32 * ENCODER_HEADROOM <= encoder_fps as f32;
    if fps <= BASE_FPS || encoder_fps == 0 || fits(fps) {
        return fps;
    }
    FRAME_RATES.iter().rev().copied().find(|&f| f > BASE_FPS && f < fps && fits(f)).unwrap_or(BASE_FPS)
}

/// The highest rate an encoder `encoder_fps` fast serves one lane at, up to `limit`.
pub fn top_for(encoder_fps: f32, limit: u32) -> u32 {
    FRAME_RATES
        .iter()
        .copied()
        .filter(|&f| f > BASE_FPS && f <= limit && f as f32 * ENCODER_HEADROOM <= encoder_fps)
        .max()
        .unwrap_or(BASE_FPS)
}

/// Finding other PCs beyond broadcasts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscoverySettings {
    /// PCs to ask directly (IP or name), e.g. the PC this Mac got Lanes from. Their answers get
    /// through even where a VPN drops what this machine didn't ask for.
    pub addresses: Vec<String>,
}

/// At most this many remembered addresses.
pub const MAX_ADDRESSES: usize = 16;

/// The page other PCs and Macs open in a browser to get Lanes from this PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadPageSettings {
    /// Serve it (TCP, same number as the host port; the next free one if taken). LAN only.
    pub enabled: bool,
}

impl Default for DownloadPageSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// Closing the window keeps Lanes running in the tray (so this PC stays reachable).
    pub close_to_tray: bool,
    /// Start Lanes (in the background) when the user signs in.
    pub start_at_login: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self { close_to_tray: true, start_at_login: true }
    }
}

/// One lane = one remote desktop (a host display shown in a window on a local monitor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopProfile {
    pub name: String,
    /// Host display streamed for this desktop (0 = left-most). `None` = same index as the desktop.
    pub source_display: Option<u32>,
    /// Local monitor the viewer window goes to (0 = left-most). `None` = automatic: lane 1 on the
    /// main monitor, the next ones on the nearest.
    pub monitor: Option<u32>,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostSettings {
    /// Share this PC: visible on the network and accepting (paired) connections.
    pub enabled: bool,
    /// UDP port (QUIC).
    pub port: u16,
    /// Shown to other PCs. Empty = computer name.
    pub name: String,
    /// The most frames per second this PC sends: `BASE_FPS` until measuring showed more.
    pub top_fps: u32,
    /// How many frames per second the encoder managed when measured (0: not yet).
    pub encoder_fps: u32,
    /// The encoder setup measuring picked (platform-specific, 0: the default).
    pub encoder_tuning: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientSettings {
    /// Last address typed into "Connect by address" (name or IP, optionally `:port`).
    pub last_address: String,
    /// `true`: borderless fullscreen on the lane's monitor. `false`: normal window.
    pub fullscreen: bool,
    /// Show the other PC's mouse pointer in the picture. Off: only this PC's own pointer,
    /// which moves without delay.
    pub show_host_cursor: bool,
    /// Play the other PC's sound.
    pub sound: bool,
    /// Send this PC's microphone to the PC being viewed (it plays it into a virtual microphone).
    pub mic: bool,
    /// Send this PC's camera to the PC being viewed (a Mac shows it as OBS Virtual Camera).
    pub camera: bool,
    /// Which microphone to send (its name; empty: the system's default).
    pub mic_device: String,
    /// Which camera to send (its name; empty: the first one).
    pub camera_device: String,
    /// Largest camera picture height sent (720 or 1080; more is sent as 1080); the camera's nearest size below.
    pub camera_height: u32,
    /// Share the clipboard's text with the PC being viewed, both ways.
    pub clipboard: bool,
    /// On a Mac, Windows shortcuts do what they do on Windows (Home → start of the line,
    /// Ctrl+← → a word back, Alt+Tab → switch apps, …). Off: the Mac's own shortcuts.
    pub windows_shortcuts: bool,
    pub decoder: DecoderPref,
    pub pacing: Pacing,
}

impl DesktopProfile {
    pub fn default_for(index: usize) -> Self {
        Self {
            name: format!("Desktop {}", index + 1),
            source_display: None,
            monitor: None,
            fps: 60,
            bitrate_kbps: 20_000,
        }
    }

    pub fn source_display_for(&self, index: usize) -> u32 {
        self.source_display.unwrap_or(index as u32)
    }
}

impl Default for DesktopProfile {
    fn default() -> Self {
        Self::default_for(0)
    }
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: DEFAULT_PORT,
            name: String::new(),
            top_fps: BASE_FPS,
            encoder_fps: 0,
            encoder_tuning: 0,
        }
    }
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            last_address: String::new(),
            fullscreen: false,
            show_host_cursor: false,
            sound: true,
            mic: false,
            camera: false,
            mic_device: String::new(),
            camera_device: String::new(),
            camera_height: 1080,
            clipboard: true,
            windows_shortcuts: true,
            decoder: DecoderPref::Auto,
            pacing: Pacing::LowestLatency,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            desktop_count: DEFAULT_DESKTOPS,
            desktops: (0..MAX_DESKTOPS as usize).map(DesktopProfile::default_for).collect(),
            host: HostSettings::default(),
            client: ClientSettings::default(),
            download_page: DownloadPageSettings::default(),
            discovery: DiscoverySettings::default(),
            ui: UiSettings::default(),
            hosts: BTreeMap::new(),
            lane_windows: BTreeMap::new(),
            lane_maximized: Default::default(),
        }
    }
}

impl Settings {
    /// The profiles of the active desktops, in order.
    pub fn active_desktops(&self) -> &[DesktopProfile] {
        let n = (self.desktop_count as usize).min(self.desktops.len());
        &self.desktops[..n]
    }

    /// The choices for viewing the PC with this fingerprint (defaults if none were made).
    pub fn host_prefs(&self, host: &str) -> HostPrefs {
        self.hosts.get(host).cloned().unwrap_or_default()
    }

    /// Screens to open when viewing that PC.
    pub fn lanes_for(&self, host: Option<&str>) -> u8 {
        host.and_then(|h| self.hosts.get(h)?.lanes).unwrap_or(self.desktop_count).clamp(MIN_DESKTOPS, MAX_DESKTOPS)
    }

    /// The desktop profiles used when viewing that PC (its lane count).
    pub fn desktops_for(&self, host: Option<&str>) -> &[DesktopProfile] {
        let n = (self.lanes_for(host) as usize).min(self.desktops.len());
        &self.desktops[..n]
    }

    /// Sets the desktop count, clamped to the supported range. Returns the applied value.
    pub fn set_desktop_count(&mut self, count: u8) -> u8 {
        self.desktop_count = count.clamp(MIN_DESKTOPS, MAX_DESKTOPS);
        self.desktop_count
    }

    /// `host:port` for a typed address, adding the default port if none was given.
    pub fn with_default_port(address: &str) -> Option<String> {
        let a = address.trim();
        if a.is_empty() {
            return None;
        }
        let has_port =
            a.rsplit_once(':').is_some_and(|(h, p)| !h.is_empty() && !h.ends_with(':') && p.parse::<u16>().is_ok());
        Some(if has_port { a.to_string() } else { format!("{a}:{DEFAULT_PORT}") })
    }

    /// Display name of this PC.
    pub fn display_name(&self, machine: &str) -> String {
        if self.host.name.trim().is_empty() { machine.to_string() } else { self.host.name.trim().to_string() }
    }

    /// Repairs out-of-range values. Returns human-readable warnings for everything it changed.
    pub fn normalize(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();

        if self.schema != SCHEMA_VERSION {
            warnings.push(format!("settings schema {} migrated to {}", self.schema, SCHEMA_VERSION));
            if self.schema < 3 {
                // Lanes finds PCs on the network; sharing is on by default (connections need pairing).
                self.host.enabled = true;
            }
            if self.schema < 5 {
                // Lanes open as normal windows now (Ctrl+Alt+Shift+F for full screen); full
                // screen was the old default, not a choice.
                self.client.fullscreen = false;
            }
            if self.schema < 4 {
                // 60 fps is the new default; 30 was the old one, not a choice.
                self.desktops.iter_mut().filter(|d| d.fps == 30).for_each(|d| d.fps = 60);
            }
            self.schema = SCHEMA_VERSION;
        }

        for prefs in self.hosts.values_mut() {
            prefs.lanes = prefs.lanes.map(|n| n.clamp(MIN_DESKTOPS, MAX_DESKTOPS));
            prefs.fps = prefs.fps.map(|f| f.clamp(5, MAX_FPS));
            prefs.max_height = prefs.max_height.min(4320);
        }
        self.hosts.retain(|_, p| *p != HostPrefs::default());

        let mut seen = std::collections::BTreeSet::new();
        self.discovery.addresses.retain(|a| !a.trim().is_empty() && seen.insert(a.trim().to_lowercase()));
        self.discovery.addresses.iter_mut().for_each(|a| *a = a.trim().to_string());
        self.discovery.addresses.truncate(MAX_ADDRESSES);

        let clamped = self.desktop_count.clamp(MIN_DESKTOPS, MAX_DESKTOPS);
        if clamped != self.desktop_count {
            warnings.push(format!(
                "desktop_count {} out of range {MIN_DESKTOPS}..={MAX_DESKTOPS}, using {clamped}",
                self.desktop_count
            ));
            self.desktop_count = clamped;
        }

        let max = MAX_DESKTOPS as usize;
        if self.desktops.len() != max {
            warnings.push(format!("expected {max} desktop profiles, found {}; padded/truncated", self.desktops.len()));
            self.desktops.truncate(max);
            while self.desktops.len() < max {
                self.desktops.push(DesktopProfile::default_for(self.desktops.len()));
            }
        }

        for (i, d) in self.desktops.iter_mut().enumerate() {
            let label = format!("desktop {}", i + 1);
            clamp_field(&mut d.fps, 5, MAX_FPS, &label, "fps", &mut warnings);
            clamp_field(&mut d.bitrate_kbps, 1_000, 500_000, &label, "bitrate_kbps", &mut warnings);
            if d.name.trim().is_empty() {
                d.name = format!("Desktop {}", i + 1);
            }
        }

        self.host.top_fps = self.host.top_fps.clamp(BASE_FPS, MAX_FPS);
        if self.host.port < 1024 {
            warnings.push(format!("host port {} reserved, using {DEFAULT_PORT}", self.host.port));
            self.host.port = DEFAULT_PORT;
        }

        warnings
    }
}

fn clamp_field(v: &mut u32, min: u32, max: u32, label: &str, field: &str, warnings: &mut Vec<String>) {
    let c = (*v).clamp(min, max);
    if c != *v {
        warnings.push(format!("{label} {field} {v} out of range {min}..={max}, using {c}"));
        *v = c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_have_two_of_three_desktops() {
        let s = Settings::default();
        assert_eq!(s.desktop_count, 2);
        assert_eq!(s.desktops.len(), 3);
        assert_eq!(s.active_desktops().len(), 2);
        assert_eq!(s.desktops[2].source_display_for(2), 2);
    }

    #[test]
    fn desktop_count_is_clamped() {
        let mut s = Settings::default();
        assert_eq!(s.set_desktop_count(0), 1);
        assert_eq!(s.set_desktop_count(3), 3);
        assert_eq!(s.set_desktop_count(9), 3);
        assert_eq!(s.active_desktops().len(), 3);
    }

    #[test]
    fn lowering_count_keeps_profiles() {
        let mut s = Settings::default();
        s.desktops[2].name = "Gaming".into();
        s.set_desktop_count(1);
        s.set_desktop_count(3);
        assert_eq!(s.desktops[2].name, "Gaming");
    }

    #[test]
    fn typed_addresses_get_default_port() {
        assert_eq!(Settings::with_default_port("  "), None);
        assert_eq!(Settings::with_default_port("gaming-pc").as_deref(), Some("gaming-pc:47800"));
        assert_eq!(Settings::with_default_port("192.168.1.5:9000").as_deref(), Some("192.168.1.5:9000"));
        assert_eq!(Settings::with_default_port("[fe80::1]:9000").as_deref(), Some("[fe80::1]:9000"));
    }

    #[test]
    fn sharing_is_on_by_default_and_display_name_falls_back() {
        let mut s = Settings::default();
        assert!(s.host.enabled);
        assert!(s.download_page.enabled, "the download page is on by default");
        assert_eq!(s.display_name("PC-1"), "PC-1");
        s.host.name = " Studio ".into();
        assert_eq!(s.display_name("PC-1"), "Studio");
    }

    #[test]
    fn normalize_repairs_bad_values() {
        let mut s = Settings { desktop_count: 7, ..Default::default() };
        s.desktops.truncate(1);
        s.desktops[0].fps = 5000;
        s.host.port = 80;
        let w = s.normalize();
        assert_eq!(s.desktop_count, 3);
        assert_eq!(s.desktops.len(), 3);
        assert_eq!(s.desktops[0].fps, MAX_FPS);
        assert_eq!(s.host.port, DEFAULT_PORT);
        assert!(w.len() >= 3, "{w:?}");
    }

    #[test]
    fn normalize_is_silent_for_defaults() {
        let mut s = Settings::default();
        assert!(s.normalize().is_empty());
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn old_schema_migrates_and_unknown_keys_are_ignored() {
        let mut s: Settings =
            serde_json::from_str(r#"{"schema": 2, "desktop_count": 3, "host": {"enabled": false, "access_key": "X"}}"#)
                .unwrap();
        let w = s.normalize();
        assert_eq!(s.schema, SCHEMA_VERSION);
        assert_eq!(s.desktop_count, 3);
        assert!(s.host.enabled, "sharing switched on by the v3 migration");
        assert!(s.desktops.iter().all(|d| d.fps == 60), "the old 30 fps default became 60");
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn each_pc_keeps_its_own_lanes_and_quality() {
        let mut s = Settings::default();
        s.set_desktop_count(2);
        s.hosts
            .insert("mac".into(), HostPrefs { lanes: Some(3), max_height: 1080, fps: Some(120), ..Default::default() });
        s.hosts.insert("plain".into(), HostPrefs::default());
        s.hosts.insert(
            "wild".into(),
            HostPrefs { lanes: Some(9), max_height: 99_999, fps: Some(1), ..Default::default() },
        );
        s.normalize();
        assert_eq!(s.lanes_for(Some("mac")), 3);
        assert_eq!(s.desktops_for(Some("mac")).len(), 3);
        assert_eq!(s.lanes_for(Some("unknown")), 2, "others use the general count");
        assert_eq!(s.lanes_for(None), 2);
        assert!(!s.hosts.contains_key("plain"), "entries without a choice aren't kept");
        assert_eq!(s.hosts["wild"], HostPrefs { lanes: Some(3), max_height: 4320, fps: Some(5), ..Default::default() });
        assert_eq!(s.hosts["mac"].fps, Some(120), "120 fps stays (the PC being viewed sends what it can)");
        assert!(!s.client.show_host_cursor, "the other PC's pointer is hidden by default");
    }

    #[test]
    fn lanes_above_sixty_need_room_in_the_encoder() {
        // Not measured, or up to 60: as asked (within the top).
        assert_eq!(lane_fps(120, 120, 0, 3), 120);
        assert_eq!(lane_fps(60, 120, 70, 3), 60);
        assert_eq!(lane_fps(120, 60, 400, 1), 60, "never above the PC's top");
        // 355 fps: one lane at 120, two at 120 (264 needed), three only at 90 (297 needed).
        assert_eq!(lane_fps(120, 120, 355, 1), 120);
        assert_eq!(lane_fps(120, 120, 355, 2), 120);
        assert_eq!(lane_fps(120, 120, 355, 3), 90);
        assert_eq!(lane_fps(120, 120, 150, 2), 60, "nothing above 60 fits: 60");
    }

    #[test]
    fn the_top_rate_follows_the_encoder_and_the_limit() {
        assert_eq!(top_for(68.0, 120), BASE_FPS);
        assert_eq!(top_for(100.0, 120), 90);
        assert_eq!(top_for(355.0, 120), 120);
        assert_eq!(top_for(355.0, 100), 90, "a 100 Hz display allows 90");
    }
}

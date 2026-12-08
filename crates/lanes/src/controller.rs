//! App state shared by the window, the tray and the CLI.
//!
//! Owns settings, this PC's identity and trusted devices, LAN discovery, the host (sharing) and
//! the client session. The UI calls verbs (`connect_peer`, `set_lanes`, …) and renders `view()`;
//! everything long-running happens on a tokio runtime and wakes the UI through `repaint`.

use crate::download::{self, PageInfo};
use anyhow::{Context, Result};
use lanes_core::geometry;
use lanes_core::logging;
use lanes_core::settings::{
    BASE_FPS, CodecPref, DISCOVERY_PORT, DecoderPref, EncoderPref, HostPrefs, Pacing, Settings, VirtualScreens,
};
use lanes_core::store::{SettingsStore, data_dir, migrate_legacy_data_dir};
use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::discovery::{self, Announcement, Discovery, PeerTable, Targets};
use lanes_engine::host::{self, HostConfig, HostEvent, PairingRequest, StandbyRegistry};
use lanes_engine::media::{BgraFrame, FrameSink, HostPlatform, SessionStats};
use lanes_engine::trust::{self, Fingerprint, Identity, TrustStore, TrustedDevice};
use lanes_engine::{Codec, EncoderChoice};
use lanes_engine::{DesktopRequest, Welcome};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What a running client session reports to the controller.
pub enum SessionUpdate {
    Pairing {
        code: u32,
    },
    Connected {
        host: String,
        lanes: usize,
    },
    Notice(String),
    Ended(String),
    /// The user closed a lane window or pressed the disconnect hotkey.
    #[cfg_attr(not(windows), allow(dead_code))]
    DisconnectRequested,
    /// A choice from a lane window's overlay menu.
    #[cfg_attr(not(windows), allow(dead_code))]
    Overlay(OverlayChoice),
    /// A lane window was moved or resized (left, top, width, height): remembered for next time.
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowPlaced {
        lane: u8,
        rect: [i32; 4],
        maximized: bool,
    },
}

/// What the overlay menu in a lane window changes (for the PC being viewed).
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayChoice {
    Lanes(u8),
    MaxHeight(u32),
    /// `None`: each desktop's own setting.
    Fps(Option<u32>),
    ShowHostCursor(bool),
    Sound(bool),
    Mic(bool),
    Camera(bool),
    VirtualScreens(VirtualScreens),
    Encoder(EncoderPref),
    Codec(CodecPref),
    Decoder(DecoderPref),
    Pacing(Pacing),
}

pub trait ClientSession {
    fn pump(&mut self) -> Vec<SessionUpdate>;
    fn stats(&self) -> SessionStats;
    fn stop(&mut self);
}

/// Creates client sessions: viewer windows on Windows, stats-only elsewhere.
pub trait Viewer {
    fn start(
        &self,
        rt: &tokio::runtime::Handle,
        settings: &Settings,
        cfg: ClientConfig,
        wake: Wake,
    ) -> Box<dyn ClientSession>;
    /// Whether this PC can decode the codec (HEVC needs the system's hardware decoder).
    fn can_decode(&self, codec: Codec) -> bool {
        codec == Codec::H264
    }
}

pub struct Options {
    pub data_dir: PathBuf,
    pub discovery_bind: SocketAddr,
    pub discovery_targets: Targets,
    pub platform: Arc<dyn HostPlatform>,
    pub viewer: Box<dyn Viewer>,
    pub machine_name: String,
    /// Pin sockets to the LAN adapter so a VPN can't route Lanes' traffic into its tunnel
    /// (macOS). Off in tests and with `LANES_NO_PIN=1`: pinned sockets can't reach 127.0.0.1.
    pub pin_to_lan: bool,
    /// The program the download page hands out (`None` = no page: Macs, short CLI commands).
    pub page_program: Option<PathBuf>,
    /// Where the download page listens (all interfaces normally).
    pub page_ip: IpAddr,
}

impl Options {
    pub fn standard(platform: Arc<dyn HostPlatform>, viewer: Box<dyn Viewer>) -> Self {
        Self {
            data_dir: data_dir(),
            discovery_bind: SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT)),
            discovery_targets: Targets::Broadcast { port: DISCOVERY_PORT },
            platform,
            viewer,
            machine_name: machine_name(),
            pin_to_lan: std::env::var_os("LANES_NO_PIN").is_none(),
            // A Mac can't hand out anything useful yet (its own app would need zipping).
            page_program: if cfg!(target_os = "macos") { None } else { std::env::current_exe().ok() },
            page_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        }
    }
}

pub fn machine_name() -> String {
    // Macs don't export a host name variable; their name is what System Settings → General →
    // About → Name shows (e.g. "Alex's MacBook Pro").
    #[cfg(target_os = "macos")]
    if let Some(name) = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|n| !n.is_empty())
    {
        return name;
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "This PC".into())
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientState {
    Idle,
    Connecting {
        to: String,
    },
    /// The other PC asks its user; show the code. `confirm`: a PC this one never connected to,
    /// its user confirms the code here too.
    AwaitingApproval {
        to: String,
        code: u32,
        confirm: bool,
    },
    Connected {
        host: String,
        lanes: usize,
        stats: SessionStats,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostState {
    Off,
    Starting,
    Sharing,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub level: Level,
    pub text: String,
    pub at: Instant,
}

/// A device seen on the network, merged with trust info.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerView {
    pub id: Fingerprint,
    pub name: String,
    pub address: SocketAddr,
    pub sharing: bool,
    pub paired: bool,
    pub version: String,
    /// "windows", "macos", … (empty if its Lanes is older).
    pub os: String,
    /// The most frames per second it sends.
    pub top_fps: u32,
}

/// The most frames per second the PC being viewed sends (for the lane windows' menu).
static VIEWED_TOP_FPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(BASE_FPS);

#[cfg_attr(not(windows), allow(dead_code))] // the Mac's lane windows have no menu yet
pub fn viewed_top_fps() -> u32 {
    VIEWED_TOP_FPS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A new PC's code and where its user's answer goes.
type HostCheck = Arc<Mutex<Option<(u32, oneshot::Sender<bool>)>>>;

/// Someone wants to connect to this PC.
pub struct IncomingRequest {
    pub id: u64,
    pub name: String,
    pub code: u32,
    respond: Option<oneshot::Sender<bool>>,
    pub since: Instant,
}

/// A device currently viewing this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    pub id: Fingerprint,
    pub name: String,
    pub lanes: usize,
}

struct PageRunner {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<()>>,
    /// The port asked for (the host port); `port` is what it got.
    wanted: u16,
    port: u16,
}

struct HostRunner {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<()>>,
    port: u16,
    name: String,
}

pub struct Controller {
    rt: tokio::runtime::Runtime,
    opts_viewer: Box<dyn Viewer>,
    platform: Arc<dyn HostPlatform>,
    store: SettingsStore,
    settings: Settings,
    identity: Identity,
    trust: Arc<Mutex<TrustStore>>,
    machine: String,
    wake: Wake,

    peers: PeerTable,
    announce: watch::Sender<Announcement>,
    /// The most frames per second this PC sends, shared with the running host.
    top_fps: Arc<std::sync::atomic::AtomicU32>,
    /// How fast the encoder measured, shared with the running host (lanes share it).
    encoder_fps: Arc<std::sync::atomic::AtomicU32>,
    /// Measuring the encoder after start: when Lanes started, and the result on its way.
    started: Instant,
    measuring: Option<std::sync::mpsc::Receiver<anyhow::Result<crate::frame_rate::Calibration>>>,
    measured: bool,
    discovery_stop: watch::Sender<bool>,
    discovery_error: Option<String>,

    host: Option<HostRunner>,
    host_state: HostState,
    pairing_tx: mpsc::UnboundedSender<PairingRequest>,
    pairing_rx: mpsc::UnboundedReceiver<PairingRequest>,
    incoming: Vec<IncomingRequest>,
    next_request: u64,
    host_events_tx: mpsc::UnboundedSender<HostEvent>,
    host_events_rx: mpsc::UnboundedReceiver<HostEvent>,
    guests: Vec<Guest>,

    client: Option<Box<dyn ClientSession>>,
    client_state: ClientState,
    /// Where the current/last session goes, for reconnecting after a lanes change.
    client_target: Option<(String, Option<Fingerprint>, String)>,
    /// The PC being viewed is a Mac (as it says on the network).
    client_mac: bool,
    /// A new PC's code, waiting for this PC's user to confirm it (the session waits for the answer).
    host_check: HostCheck,

    toasts: Vec<Toast>,

    pin_to_lan: bool,
    /// Remembered PCs that discovery asks directly.
    direct_tx: watch::Sender<Vec<SocketAddr>>,
    /// PCs the host keeps a standby connection to (see `host::HostConfig::standby_to`).
    standby_tx: watch::Sender<Vec<(SocketAddr, Fingerprint)>>,
    /// Standby connections other PCs opened to this one.
    standby: StandbyRegistry,
    /// Standby connections this PC opened to others.
    standby_out: StandbyRegistry,
    page: Option<PageRunner>,
    page_info: watch::Sender<PageInfo>,
    page_program: Option<PathBuf>,
    page_ip: IpAddr,
    page_error: Option<String>,
    updates: Updates,
}

/// A background job's result, once it's done.
type Outcome = Arc<Mutex<Option<Result<String, String>>>>;

/// Updating from paired PCs that run a newer Lanes (see `lanes_engine::update`).
#[derive(Default)]
struct Updates {
    /// The download/install running now: its outcome once done (the installed version).
    running: Option<Outcome>,
    /// Versions that failed lately (not tried again for a while).
    failed: std::collections::HashMap<String, Instant>,
    last_check: Option<Instant>,
    /// Installed: the app restarts into it.
    restart: bool,
    /// When the paired PCs' logs were fetched last.
    logs_at: Option<Instant>,
}

const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(15);
const UPDATE_RETRY_AFTER: Duration = Duration::from_secs(600);

/// What this PC hands out to paired PCs: its own program (Windows) and the Mac app kept next to
/// it (the same CI build; the Mac checks the version inside before installing).
struct LocalUpdates;

impl lanes_engine::update::UpdateFiles for LocalUpdates {
    fn offer(&self, os: &str) -> Option<(String, PathBuf)> {
        if os == lanes_engine::update::LOG {
            let log = lanes_core::store::data_dir().join("logs").join("lanes.log");
            return log.is_file().then(|| (crate::cli::VERSION.to_string(), log));
        }
        if !cfg!(windows) {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let path = match os {
            "windows" => exe,
            "macos" => crate::download::server::mac_zip_path(&exe),
            _ => return None,
        };
        path.is_file().then(|| (crate::cli::VERSION.to_string(), path))
    }
}

const TOAST_TTL: Duration = Duration::from_secs(6);

impl Controller {
    pub fn new(opts: Options, wake: Wake) -> Result<Self> {
        if opts.data_dir == data_dir() && migrate_legacy_data_dir() {
            logging::info("moved settings from the old local-desktop folder");
        }
        let mut store = SettingsStore::new(opts.data_dir.join("settings.json"));
        let (settings, outcome) = store.load()?;
        logging::info(format!("settings {} ({outcome:?})", store.path().display()));
        let identity = Identity::load_or_create(&opts.data_dir).context("creating this PC's identity")?;
        let trust = TrustStore::shared(opts.data_dir.join("trusted.json"))?;
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let (pairing_tx, pairing_rx) = mpsc::unbounded_channel();
        let (host_events_tx, host_events_rx) = mpsc::unbounded_channel();

        let name = settings.display_name(&opts.machine_name);
        let (announce, announce_rx) = watch::channel(Announcement {
            name,
            port: settings.host.port,
            sharing: settings.host.enabled,
            top_fps: settings.host.top_fps,
        });
        let top_fps = Arc::new(std::sync::atomic::AtomicU32::new(settings.host.top_fps));
        let encoder_fps = Arc::new(std::sync::atomic::AtomicU32::new(settings.host.encoder_fps));
        crate::frame_rate::use_tuning(settings.host.encoder_tuning);
        let (direct_tx, direct_rx) = watch::channel(direct_addresses(&settings));
        let (discovery_stop, stop_rx) = watch::channel(false);
        let peers: PeerTable = Arc::default();
        let discovery_error = match discovery::bind_with(opts.discovery_bind, opts.pin_to_lan) {
            Ok(socket) => {
                let d = Discovery {
                    socket,
                    targets: opts.discovery_targets.clone(),
                    my_id: identity.fingerprint,
                    version: crate::cli::VERSION.to_string(),
                    direct: direct_rx,
                };
                let (peers, wake) = (peers.clone(), wake.clone());
                rt.spawn(async move {
                    if let Err(e) = d.run(announce_rx, peers, wake, stop_rx).await {
                        logging::error(format!("discovery stopped: {e:#}"));
                    }
                });
                None
            }
            Err(e) => {
                logging::error(format!("discovery unavailable on {}: {e}", opts.discovery_bind));
                Some(format!("Can't look for other PCs (UDP {}): {e}", opts.discovery_bind.port()))
            }
        };

        let page_info = watch::channel(PageInfo {
            name: settings.display_name(&opts.machine_name),
            version: crate::cli::VERSION.to_string(),
        })
        .0;
        let mut me = Self {
            pin_to_lan: opts.pin_to_lan,
            direct_tx,
            standby_tx: watch::channel(Vec::new()).0,
            standby: StandbyRegistry::default(),
            standby_out: StandbyRegistry::default(),
            page: None,
            page_info,
            page_program: opts.page_program,
            page_ip: opts.page_ip,
            page_error: None,
            updates: Updates::default(),
            rt,
            opts_viewer: opts.viewer,
            platform: opts.platform,
            store,
            settings,
            identity,
            trust,
            machine: opts.machine_name,
            wake,
            peers,
            announce,
            top_fps,
            encoder_fps,
            started: Instant::now(),
            measuring: None,
            measured: false,
            discovery_stop,
            discovery_error,
            host: None,
            host_state: HostState::Off,
            pairing_tx,
            pairing_rx,
            incoming: Vec::new(),
            next_request: 1,
            host_events_tx,
            host_events_rx,
            guests: Vec::new(),
            client: None,
            client_state: ClientState::Idle,
            client_target: None,
            client_mac: false,
            host_check: Arc::default(),
            toasts: Vec::new(),
        };
        me.apply_host();
        me.apply_page();
        Ok(me)
    }

    // ----- read side -------------------------------------------------------------------------

    pub fn settings(&self) -> &Settings {
        &self.settings
    }
    pub fn name(&self) -> String {
        self.settings.display_name(&self.machine)
    }
    pub fn machine_name(&self) -> &str {
        &self.machine
    }
    pub fn host_state(&self) -> &HostState {
        &self.host_state
    }
    pub fn client_state(&self) -> &ClientState {
        &self.client_state
    }
    pub fn incoming(&self) -> &[IncomingRequest] {
        &self.incoming
    }
    pub fn guests(&self) -> &[Guest] {
        &self.guests
    }
    pub fn toasts(&self) -> &[Toast] {
        &self.toasts
    }
    pub fn discovery_error(&self) -> Option<&str> {
        self.discovery_error.as_deref()
    }
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint
    }

    pub fn peers(&self) -> Vec<PeerView> {
        let trust = self.trust.lock().expect("lock");
        discovery::snapshot(&self.peers)
            .into_iter()
            .map(|p| PeerView {
                paired: trust.host(&p.id).is_some(),
                id: p.id,
                name: p.name,
                address: p.address,
                sharing: p.sharing,
                version: p.version,
                os: p.os,
                top_fps: p.top_fps,
            })
            .collect()
    }

    /// Address of this PC's download page (`None` while it's off or on a Mac).
    pub fn download_page_url(&self) -> Option<String> {
        let port = self.page.as_ref()?.port;
        download::server::url(port).or_else(|| Some(format!("http://{}:{port}", self.page_ip)))
    }

    /// The download page can't run (port problem); `None` when it runs or is off.
    pub fn download_page_error(&self) -> Option<&str> {
        self.page_error.as_deref()
    }

    /// Whether this PC can offer the Mac app (`Lanes-macOS.zip` next to the program).
    pub fn download_page_has_mac_app(&self) -> bool {
        self.page_program.as_ref().is_some_and(|p| download::server::mac_zip_path(p).is_file())
    }

    /// That PC opened a standby connection to this one (it may not be reachable otherwise).
    pub fn has_standby_from(&self, id: &Fingerprint) -> bool {
        host::standby_connection(&self.standby, id).is_some()
    }

    /// This PC holds a standby connection open to that one.
    pub fn has_standby_to(&self, id: &Fingerprint) -> bool {
        host::standby_connection(&self.standby_out, id).is_some()
    }

    pub fn trusted_devices(&self) -> Vec<TrustedDevice> {
        self.trust.lock().expect("lock").devices()
    }

    // ----- verbs -----------------------------------------------------------------------------

    pub fn set_sharing(&mut self, on: bool) {
        self.update_settings(|s| s.host.enabled = on);
        self.toast(Level::Info, if on { "This PC is visible and accepts paired devices" } else { "Sharing stopped" });
    }

    /// Number of lanes (desktops) to open. Applied live: an open session reconnects.
    pub fn set_lanes(&mut self, n: u8) {
        self.update_settings(|s| {
            s.set_desktop_count(n);
        });
    }

    /// What this PC asks of that PC when viewing it (lanes, resolution, frame rate).
    pub fn host_prefs(&self, host: &Fingerprint) -> HostPrefs {
        self.settings.host_prefs(&trust::hex(host))
    }

    /// Changes the choices for viewing that PC; an open session to it reconnects.
    pub fn set_host_prefs(&mut self, host: &Fingerprint, f: impl FnOnce(&mut HostPrefs)) {
        let key = trust::hex(host);
        self.update_settings(|s| f(s.hosts.entry(key).or_default()));
    }

    /// The PC this one is viewing (or connecting to), if any.
    pub fn viewing(&self) -> Option<Fingerprint> {
        self.client_target.as_ref().and_then(|(_, fp, _)| *fp)
    }

    /// Windows shortcuts on a Mac, from now on (also in the session running).
    pub fn set_windows_shortcuts(&mut self, on: bool) {
        self.update_settings(|s| s.client.windows_shortcuts = on);
        crate::keys::set_windows_shortcuts(self.client_mac && on);
    }

    pub fn set_show_host_cursor(&mut self, on: bool) {
        self.update_settings(|s| s.client.show_host_cursor = on);
    }

    /// Changes settings, saves them and applies what changed.
    pub fn update_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        let mut next = self.settings.clone();
        f(&mut next);
        next.normalize();
        if next == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, next);
        if let Err(e) = self.store.save(&self.settings) {
            self.toast(Level::Error, format!("Couldn't save settings: {e}"));
        }
        self.applied(&old);
    }

    /// Like `update_settings`, for what a running session already shows (where its windows are):
    /// saved for the next session, nothing restarts.
    fn update_settings_quietly(&mut self, f: impl FnOnce(&mut Settings)) {
        let mut next = self.settings.clone();
        f(&mut next);
        next.normalize();
        if next == self.settings {
            return;
        }
        self.settings = next;
        if let Err(e) = self.store.save(&self.settings) {
            self.toast(Level::Error, format!("Couldn't save settings: {e}"));
        }
    }

    fn applied(&mut self, old: &Settings) {
        let direct = direct_addresses(&self.settings);
        self.direct_tx.send_if_modified(|d| std::mem::replace(d, direct.clone()) != direct);
        self.top_fps.store(self.settings.host.top_fps, std::sync::atomic::Ordering::Relaxed);
        self.encoder_fps.store(self.settings.host.encoder_fps, std::sync::atomic::Ordering::Relaxed);
        self.apply_host();
        self.apply_page();
        self.announce.send_if_modified(|a| {
            let next = Announcement {
                name: self.settings.display_name(&self.machine),
                port: self.settings.host.port,
                sharing: self.settings.host.enabled,
                top_fps: self.settings.host.top_fps,
            };
            let changed = *a != next;
            *a = next;
            changed
        });
        let host = self.viewing().map(|fp| trust::hex(&fp));
        let session_relevant = (&old.client, desktop_requests(old, host.as_deref()))
            != (&self.settings.client, desktop_requests(&self.settings, host.as_deref()));
        if session_relevant && self.client.is_some() {
            self.reconnect();
        }
    }

    pub fn connect_peer(&mut self, peer: &PeerView) {
        self.connect(peer.address.to_string(), Some(peer.id), peer.name.clone());
    }

    pub fn connect_address(&mut self, address: &str) {
        let Some(target) = Settings::with_default_port(address) else {
            return self.toast(Level::Error, "Enter a PC name or IP address");
        };
        let typed = address.trim().to_string();
        self.update_settings(|s| s.client.last_address = typed);
        self.connect(target.clone(), None, target);
    }

    fn connect(&mut self, target: String, expected: Option<Fingerprint>, label: String) {
        self.stop_client();
        let mut desktops = desktop_requests(&self.settings, expected.map(|fp| trust::hex(&fp)).as_deref());
        if desktops.iter().any(|d| d.codec != Codec::H264) && !self.opts_viewer.can_decode(Codec::Hevc) {
            desktops.iter_mut().for_each(|d| d.codec = Codec::H264);
            self.toast(
                Level::Info,
                "This PC can't decode HEVC (Windows needs Microsoft's \"HEVC Video Extensions\"), so H.264 is used",
            );
        }
        let cfg = ClientConfig {
            target: target.clone(),
            expected_host: expected,
            client_name: self.name(),
            desktops,
            decoders: None, // the viewer brings its own
            identity: self.identity.clone(),
            trust: self.trust.clone(),
            // A standby connection between the two (that PC may be unreachable otherwise, e.g. behind
            // a VPN): the one it opened, else the one this PC opened; also if one opens meanwhile.
            audio: self.settings.client.sound,
            mic: self.settings.client.mic.then(|| mic_source(self.settings.client.mic_device.clone())).flatten(),
            camera: self
                .settings
                .client
                .camera
                // At most 1080p: the Mac's camera (OBS Virtual Camera) is 1080p, so a bigger
                // picture only costs encoding time here and decoding time there.
                .then(|| {
                    camera_source(
                        self.settings.client.camera_device.clone(),
                        self.settings.client.camera_height.min(1080),
                    )
                })
                .flatten(),
            // Only while an app on the other PC uses it, where that PC can tell (a Mac can).
            camera_on_demand: true,
            clipboard: self.settings.client.clipboard.then(crate::clipboard::source),
            confirm_new_host: Some({
                let (slot, wake) = (self.host_check.clone(), self.wake.clone());
                Arc::new(move |code| {
                    let (tx, rx) = oneshot::channel();
                    *slot.lock().expect("lock") = Some((code, tx));
                    wake();
                    rx
                })
            }),
            via: expected.map(|fp| {
                let (from, out) = (self.standby.clone(), self.standby_out.clone());
                Arc::new(move || host::standby_connection(&from, &fp).or_else(|| host::standby_connection(&out, &fp)))
                    as client::StandbyLookup
            }),
        };
        logging::info(format!(
            "connecting to {label} ({target}), {} lane(s){}",
            cfg.desktops.len(),
            match expected {
                Some(fp) if self.has_standby_from(&fp) => ", over the connection it opened",
                Some(fp) if self.has_standby_to(&fp) => ", over the connection this PC opened",
                _ => "",
            }
        ));
        // Windows shortcuts are turned into the Mac's only when the other PC is a Mac.
        self.client_mac = expected.is_some_and(|fp| self.peers().iter().any(|p| p.id == fp && p.os == "macos"));
        let top = expected.and_then(|fp| self.peers().into_iter().find(|p| p.id == fp)).map_or(BASE_FPS, |p| p.top_fps);
        VIEWED_TOP_FPS.store(top, std::sync::atomic::Ordering::Relaxed);
        crate::keys::set_windows_shortcuts(self.client_mac && self.settings.client.windows_shortcuts);
        self.client = Some(self.opts_viewer.start(self.rt.handle(), &self.settings, cfg, self.wake.clone()));
        self.client_state = ClientState::Connecting { to: label.clone() };
        self.client_target = Some((target, expected, label));
    }

    fn reconnect(&mut self) {
        if let Some((target, expected, label)) = self.client_target.clone() {
            self.connect(target, expected, label);
        }
    }

    /// This PC's user saw the same code on the new PC: the session goes on.
    pub fn confirm_new_host(&mut self) {
        if let Some((_, answer)) = self.host_check.lock().expect("lock").take() {
            let _ = answer.send(true);
        }
        if let ClientState::AwaitingApproval { confirm, .. } = &mut self.client_state {
            *confirm = false;
        }
    }

    pub fn disconnect(&mut self) {
        self.stop_client();
        self.client_target = None;
    }

    fn stop_client(&mut self) {
        self.host_check.lock().expect("lock").take(); // unanswered: not confirmed
        if let Some(mut c) = self.client.take() {
            c.stop();
        }
        self.client_state = ClientState::Idle;
    }

    pub fn answer(&mut self, request_id: u64, allow: bool) {
        if let Some(pos) = self.incoming.iter().position(|r| r.id == request_id) {
            let mut r = self.incoming.remove(pos);
            if let Some(tx) = r.respond.take() {
                let _ = tx.send(allow);
            }
            if allow {
                self.toast(Level::Success, format!("{} can now connect to this PC", r.name));
            }
        }
    }

    pub fn forget(&mut self, fp: &Fingerprint) {
        match self.trust.lock().expect("lock").forget(fp) {
            Ok(true) => logging::info("removed a trusted device"),
            Ok(false) => {}
            Err(e) => logging::error(format!("removing trusted device: {e:#}")),
        }
    }

    pub fn dismiss_toast(&mut self, index: usize) {
        if index < self.toasts.len() {
            self.toasts.remove(index);
        }
    }

    pub fn toast(&mut self, level: Level, text: impl Into<String>) {
        let text = text.into();
        match level {
            Level::Error => logging::error(&text),
            _ => logging::info(&text),
        }
        self.toasts.retain(|t| t.text != text); // the same message again: shown once, freshly
        self.toasts.push(Toast { level, text, at: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        (self.wake)();
    }

    // ----- background work -------------------------------------------------------------------

    /// Call often (every UI frame and on every wake). Cheap when nothing happened.
    /// Keeps what measuring found: the rates offered from now on and the encoder setup.
    pub fn apply_calibration(&mut self, c: &crate::frame_rate::Calibration) {
        for line in &c.lines {
            logging::info(line);
        }
        crate::frame_rate::use_tuning(c.tuning);
        self.update_settings(|s| {
            s.host.top_fps = c.top_fps;
            s.host.encoder_fps = c.encoder_fps;
            s.host.encoder_tuning = c.tuning;
        });
    }

    /// Measures the encoder once, a few seconds after start while no one is viewing (a viewer's
    /// lanes would share the encoder and make it look slower).
    fn measure_when_quiet(&mut self) {
        if let Some(rx) = &self.measuring {
            match rx.try_recv() {
                Ok(Ok(c)) => {
                    self.measuring = None;
                    self.apply_calibration(&c);
                }
                Ok(Err(e)) => {
                    self.measuring = None;
                    logging::info(format!("frame rate: not measured ({e:#})"));
                }
                Err(_) => {}
            }
            return;
        }
        if self.measured || self.started.elapsed() < Duration::from_secs(8) || !self.guests.is_empty() {
            return;
        }
        self.measured = true;
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("lanes-measure".into()).spawn(move || {
            let _ = tx.send(crate::frame_rate::calibrate());
        });
        if spawned.is_ok() {
            self.measuring = Some(rx);
        }
    }

    pub fn tick(&mut self) {
        self.measure_when_quiet();
        if self.store.changed_on_disk() {
            match self.store.reload() {
                Ok((s, _)) if s != self.settings => {
                    let old = std::mem::replace(&mut self.settings, s);
                    logging::info("settings reloaded from disk");
                    self.applied(&old);
                }
                Ok(_) => {}
                Err(e) => self.toast(Level::Error, format!("Settings file not applied: {e}")),
            }
        }

        while let Ok(r) = self.pairing_rx.try_recv() {
            let id = self.next_request;
            self.next_request += 1;
            self.incoming.push(IncomingRequest {
                id,
                name: r.client_name,
                code: r.code,
                respond: Some(r.respond),
                since: Instant::now(),
            });
        }
        while let Ok(e) = self.host_events_rx.try_recv() {
            match e {
                HostEvent::Connected { client, name, lanes } => {
                    self.guests.retain(|g| g.id != client);
                    self.toast(Level::Info, format!("{name} is now viewing this PC"));
                    self.guests.push(Guest { id: client, name, lanes });
                }
                HostEvent::Disconnected { client } => self.guests.retain(|g| g.id != client),
            }
        }
        self.incoming.retain(|r| {
            r.since.elapsed() < host::PAIRING_TIMEOUT && r.respond.as_ref().is_some_and(|t| !t.is_closed())
        });

        if let Some(h) = &self.host
            && h.task.is_finished()
        {
            let h = self.host.take().expect("checked");
            let why = match self.rt.block_on(h.task) {
                Ok(Ok(())) => "stopped".to_string(),
                Ok(Err(e)) => format!("{e:#}"),
                Err(e) => e.to_string(),
            };
            self.host_state = HostState::Failed(why.clone());
            self.toast(Level::Error, format!("Sharing stopped: {why}"));
        }

        // Keep a standby connection to every PC we see that's sharing: if it can't reach this one
        // (VPN), it can still start a session over the connection we opened.
        let targets: Vec<(SocketAddr, Fingerprint)> =
            discovery::snapshot(&self.peers).into_iter().filter(|p| p.sharing).map(|p| (p.address, p.id)).collect();
        self.standby_tx.send_if_modified(|t| std::mem::replace(t, targets.clone()) != targets);

        self.pump_client();
        self.check_updates();
        self.fetch_peer_logs();
        self.toasts.retain(|t| t.at.elapsed() < TOAST_TTL);
    }

    /// A paired PC runs a newer Lanes: fetch its copy for this OS over a connection the two
    /// have and install it (Macs; then `restart_wanted`).
    fn check_updates(&mut self) {
        if let Some(slot) = &self.updates.running {
            let Some(done) = slot.lock().expect("lock").take() else { return };
            self.updates.running = None;
            match done {
                Ok(version) => {
                    self.toast(Level::Success, format!("Updated to {version}, restarting"));
                    self.updates.restart = true;
                }
                Err(e) => {
                    logging::warn(format!("update: {e}"));
                    self.toast(Level::Error, format!("Update failed: {e}"));
                }
            }
            return;
        }
        let os = if cfg!(target_os = "macos") { "macos" } else { return };
        if self.updates.restart || self.updates.last_check.is_some_and(|t| t.elapsed() < UPDATE_CHECK_EVERY) {
            return;
        }
        self.updates.last_check = Some(Instant::now());
        self.updates.failed.retain(|_, at| at.elapsed() < UPDATE_RETRY_AFTER);
        let me = crate::cli::VERSION;
        let candidate = {
            let trust = self.trust.lock().expect("lock");
            discovery::snapshot(&self.peers)
                .into_iter()
                .filter(|p| lanes_engine::update::is_newer(&p.version, me))
                .filter(|p| !self.updates.failed.contains_key(&p.version))
                .filter(|p| trust.is_client_trusted(&p.id) || trust.host(&p.id).is_some())
                .filter_map(|p| {
                    let conn = host::standby_connection(&self.standby_out, &p.id)
                        .or_else(|| host::standby_connection(&self.standby, &p.id))?;
                    Some((p, conn))
                })
                .max_by_key(|(p, _)| lanes_engine::update::version_key(&p.version))
        };
        let Some((peer, conn)) = candidate else { return };
        logging::info(format!("update: {} runs {} (this is {me}); fetching its copy", peer.name, peer.version));
        self.toast(Level::Info, format!("Updating to {} from {}…", peer.version, peer.name));
        self.updates.failed.insert(peer.version.clone(), Instant::now()); // once per version, unless it worked
        let slot = Arc::new(Mutex::new(None));
        self.updates.running = Some(slot.clone());
        let wake = self.wake.clone();
        let dir = std::env::temp_dir().join("lanes-update");
        self.rt.spawn(async move {
            let result = async {
                std::fs::create_dir_all(&dir)?;
                let file = dir.join("Lanes-macOS.zip");
                lanes_engine::update::fetch(&conn, os, &file).await?;
                let installed = tokio::task::spawn_blocking(move || install_update(&file)).await??;
                Ok::<_, anyhow::Error>(installed)
            }
            .await;
            *slot.lock().expect("lock") = Some(result.map_err(|e| format!("{e:#}")));
            wake();
        });
    }

    /// Every 30 s, the end of each paired PC's log (over a connection the two have) into
    /// `logs/<its name>.log` here: what went wrong over there can be read on this PC.
    fn fetch_peer_logs(&mut self) {
        if self.updates.logs_at.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return;
        }
        self.updates.logs_at = Some(Instant::now());
        let dir = lanes_core::store::data_dir().join("logs");
        let trust = self.trust.lock().expect("lock");
        for p in discovery::snapshot(&self.peers) {
            if !(trust.is_client_trusted(&p.id) || trust.host(&p.id).is_some()) {
                continue;
            }
            let conn = host::standby_connection(&self.standby_out, &p.id)
                .or_else(|| host::standby_connection(&self.standby, &p.id));
            let Some(conn) = conn else { continue };
            let safe: String = p.name.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
            let file = dir.join(format!("peer-{safe}.log"));
            self.rt.spawn(async move {
                let _ = lanes_engine::update::fetch(&conn, lanes_engine::update::LOG, &file).await;
            });
        }
    }

    /// An update was installed: the app should start the new copy and quit.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn restart_wanted(&self) -> bool {
        self.updates.restart
    }

    fn pump_client(&mut self) {
        let Some(c) = self.client.as_mut() else { return };
        let stats = c.stats();
        let updates = c.pump();
        let label = self.client_target.as_ref().map(|t| t.2.clone()).unwrap_or_default();
        let check = self.host_check.lock().expect("lock").as_ref().map(|(code, _)| *code);
        if let Some(code) = check
            && !matches!(self.client_state, ClientState::AwaitingApproval { confirm: true, .. })
        {
            self.client_state = ClientState::AwaitingApproval { to: label.clone(), code, confirm: true };
        }
        for u in updates {
            match u {
                SessionUpdate::Pairing { code } => {
                    let confirm = self.host_check.lock().expect("lock").is_some();
                    self.client_state = ClientState::AwaitingApproval { to: label.clone(), code, confirm };
                }
                SessionUpdate::Connected { host, lanes: 0 } => {
                    // Nothing to show (the other PC said why in a notice): don't look connected.
                    self.disconnect();
                    self.toast(Level::Error, format!("{host} has no screen to show right now"));
                    return;
                }
                SessionUpdate::Connected { host, lanes } => {
                    self.client_state = ClientState::Connected { host: host.clone(), lanes, stats };
                    self.toast(Level::Success, format!("Connected to {host}"));
                }
                SessionUpdate::Notice(m) => self.toast(Level::Info, m),
                SessionUpdate::DisconnectRequested => {
                    self.disconnect();
                    return;
                }
                SessionUpdate::WindowPlaced { lane, rect, maximized } => {
                    // A lane moved to another monitor belongs there from now on (the Lanes page
                    // and the PCs page show it).
                    let monitors = local_monitors();
                    let (cx, cy) = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
                    let now = monitors
                        .iter()
                        .position(|m| m.rect.left <= cx && cx < m.rect.right && m.rect.top <= cy && cy < m.rect.bottom);
                    self.update_settings_quietly(|s| {
                        let i = (lane as usize).saturating_sub(1);
                        if let (Some(k), Some(d)) = (now, s.desktops.get_mut(i)) {
                            let before = geometry::target_monitor(&monitors, i, d.monitor);
                            if before.map(|m| m.rect) != Some(monitors[k].rect) {
                                d.monitor = Some(k as u32);
                            }
                        }
                        s.lane_windows.insert(lane, rect);
                        if maximized {
                            s.lane_maximized.insert(lane);
                        } else {
                            s.lane_maximized.remove(&lane);
                        }
                    });
                }
                SessionUpdate::Overlay(choice) => {
                    // Saved for that PC; the session reconnects with it (returns: a new session).
                    match (choice, self.viewing()) {
                        (OverlayChoice::ShowHostCursor(on), _) => self.set_show_host_cursor(on),
                        (OverlayChoice::Sound(on), _) => self.update_settings(|s| s.client.sound = on),
                        (OverlayChoice::Mic(on), _) => self.update_settings(|s| s.client.mic = on),
                        (OverlayChoice::Camera(on), _) => self.update_settings(|s| s.client.camera = on),
                        (OverlayChoice::VirtualScreens(v), Some(fp)) => {
                            self.set_host_prefs(&fp, |p| p.virtual_screens = v)
                        }
                        (OverlayChoice::Decoder(d), _) => self.update_settings(|s| s.client.decoder = d),
                        (OverlayChoice::Pacing(p), _) => self.update_settings(|s| s.client.pacing = p),
                        (OverlayChoice::Encoder(e), Some(fp)) => self.set_host_prefs(&fp, |p| p.encoder = e),
                        (OverlayChoice::Codec(c), Some(fp)) => self.set_host_prefs(&fp, |p| p.codec = c),
                        (OverlayChoice::Lanes(n), Some(fp)) => self.set_host_prefs(&fp, |p| p.lanes = Some(n)),
                        (OverlayChoice::MaxHeight(h), Some(fp)) => self.set_host_prefs(&fp, |p| p.max_height = h),
                        (OverlayChoice::Fps(f), Some(fp)) => self.set_host_prefs(&fp, |p| p.fps = f),
                        (_, None) => {} // typed address: nothing to save it for
                    }
                    return;
                }
                SessionUpdate::Ended(why) => {
                    // No direct answer and no connection from that PC either: say which half is missing.
                    let hint = self
                        .client_target
                        .as_ref()
                        .and_then(|(_, fp, name)| fp.map(|fp| (fp, name.clone())))
                        .filter(|(fp, _)| why.contains("doesn't answer") && !self.has_standby_from(fp))
                        .map(|(_, name)| {
                            format!(
                                " {name} also hasn't opened its own connection to this PC (it does within a few \
                                 seconds when its Lanes is up to date, sharing, and sees this PC)."
                            )
                        })
                        .unwrap_or_default();
                    self.client = None;
                    self.client_target = None;
                    self.client_state = ClientState::Idle;
                    if why != "disconnected" {
                        self.toast(Level::Error, format!("{why}{hint}"));
                    }
                    return;
                }
            }
        }
        if let ClientState::Connected { stats: s, .. } = &mut self.client_state {
            *s = stats;
        }
    }

    fn apply_host(&mut self) {
        let wanted = self.settings.host.enabled;
        let name = self.name();
        let port = self.settings.host.port;
        if self.host.as_ref().is_some_and(|h| !wanted || h.port != port || h.name != name) {
            let h = self.host.take().expect("checked");
            let _ = h.stop.send(true);
            let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), h.task).await });
            self.host_state = HostState::Off;
            self.guests.clear();
        }
        if wanted && self.host.is_none() {
            let cfg = HostConfig {
                bind: SocketAddr::from(([0, 0, 0, 0], port)),
                host_name: name.clone(),
                identity: self.identity.clone(),
                trust: self.trust.clone(),
                pairing: Some(self.pairing_tx.clone()),
                events: Some(self.host_events_tx.clone()),
                standby_to: Some(self.standby_tx.subscribe()),
                standby_from: Some(self.standby.clone()),
                standby_out: Some(self.standby_out.clone()),
                pin_to_lan: self.pin_to_lan,
                updates: Some(Arc::new(LocalUpdates)),
                top_fps: self.top_fps.clone(),
                encoder_fps: self.encoder_fps.clone(),
            };
            let (stop, stop_rx) = watch::channel(false);
            let (ready_tx, ready_rx) = oneshot::channel();
            let wake = self.wake.clone();
            let task = self.rt.spawn(host::serve(cfg, self.platform.clone(), stop_rx, Some(ready_tx)));
            // Wait briefly for the port to be bound so the UI can show "Sharing" right away.
            let ready = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), ready_rx).await });
            self.host_state = if matches!(ready, Ok(Ok(_))) { HostState::Sharing } else { HostState::Starting };
            self.host = Some(HostRunner { stop, task, port, name });
            wake();
        }
        if !wanted {
            self.host_state = HostState::Off;
        }
    }

    fn apply_page(&mut self) {
        let wanted = self.settings.download_page.enabled && self.page_program.is_some();
        let port = self.settings.host.port;
        let name = self.settings.display_name(&self.machine);
        self.page_info.send_if_modified(|i| std::mem::replace(&mut i.name, name.clone()) != name);
        if self.page.as_ref().is_some_and(|p| !wanted || p.wanted != port || p.task.is_finished()) {
            let p = self.page.take().expect("checked");
            let _ = p.stop.send(true);
            let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), p.task).await });
        }
        if !wanted {
            self.page_error = None;
            return;
        }
        if self.page.is_some() {
            return;
        }
        let Some(program) = self.page_program.clone() else { return };
        // Turning a std listener into a tokio one needs the runtime context.
        let _guard = self.rt.enter();
        match download::server::bind(self.page_ip, port) {
            Ok(listener) => {
                let got = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                let (stop, stop_rx) = watch::channel(false);
                let task =
                    self.rt.spawn(download::server::serve(listener, self.page_info.subscribe(), program, stop_rx));
                self.page = Some(PageRunner { stop, task, wanted: port, port: got });
                self.page_error = None;
            }
            Err(e) => {
                logging::error(format!("download page unavailable: {e}"));
                self.page_error = Some(format!("Can't open the download page (TCP {port}): {e}"));
            }
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(p) = self.page.take() {
            let _ = p.stop.send(true);
        }
        self.stop_client();
        let _ = self.discovery_stop.send(true);
        if let Some(h) = self.host.take() {
            let _ = h.stop.send(true);
            let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), h.task).await });
        }
        // Give discovery a moment to say goodbye.
        self.rt.block_on(async { tokio::time::sleep(Duration::from_millis(100)).await });
    }
}

/// Discovery addresses of the remembered PCs (names are looked up; unknown ones skipped).
fn direct_addresses(settings: &Settings) -> Vec<SocketAddr> {
    use std::net::ToSocketAddrs;
    settings
        .discovery
        .addresses
        .iter()
        .filter_map(|a| {
            let host = a
                .rsplit_once(':')
                .filter(|(h, p)| !h.contains(':') && p.parse::<u16>().is_ok())
                .map_or(a.as_str(), |(h, _)| h);
            (host, DISCOVERY_PORT).to_socket_addrs().ok()?.find(|s| s.is_ipv4())
        })
        .collect()
}

/// What to ask the host for: its lane count, resolution and frame rate (`host` = its
/// fingerprint in hex; `None` for an address typed in), the pointer choice.
pub fn desktop_requests(settings: &Settings, host: Option<&str>) -> Vec<DesktopRequest> {
    let prefs = host.map(|h| settings.host_prefs(h)).unwrap_or_default();
    let monitors = local_monitors();
    let first_monitor = settings.desktops.first().and_then(|d| d.monitor);
    settings
        .desktops_for(host)
        .iter()
        .enumerate()
        .map(|(i, d)| DesktopRequest {
            desktop: i as u8 + 1,
            source_display: if prefs.virtual_only {
                lanes_engine::VIRTUAL_SCREEN + i as u32
            } else {
                d.source_display_for(i)
            },
            fps: prefs.fps.unwrap_or(d.fps),
            bitrate_kbps: d.bitrate_kbps,
            max_height: prefs.max_height,
            show_cursor: settings.client.show_host_cursor,
            codec: match prefs.codec {
                CodecPref::H264 => Codec::H264,
                CodecPref::Hevc => Codec::Hevc,
            },
            encoder: match prefs.encoder {
                EncoderPref::Auto => EncoderChoice::Auto,
                EncoderPref::Hardware => EncoderChoice::Hardware,
                EncoderPref::Software => EncoderChoice::Software,
            },
            virtual_size: match prefs.virtual_screens {
                VirtualScreens::Off if !prefs.virtual_only => None,
                VirtualScreens::Size(w, h) => Some((w, h)),
                _ => Some(
                    geometry::target_monitor(&monitors, i, d.monitor)
                        .map(|m| (m.rect.width().max(640) as u32, m.rect.height().max(480) as u32))
                        .unwrap_or((1920, 1080)),
                ),
            },
            place: match (
                geometry::target_monitor(&monitors, 0, first_monitor),
                geometry::target_monitor(&monitors, i, d.monitor),
            ) {
                (Some(a), Some(b)) => Some((b.rect.left - a.rect.left, b.rect.top - a.rect.top)),
                _ => None,
            },
            mirror_own: prefs.virtual_only && i == 0,
        })
        .collect()
}

/// This PC's monitors, left to right (none where the viewer isn't built).
pub fn local_monitors() -> Vec<geometry::Monitor> {
    #[cfg(windows)]
    {
        let mut m = crate::win::monitors();
        geometry::sort_left_to_right(&mut m);
        m
    }
    #[cfg(target_os = "macos")]
    return crate::mac::viewer::monitors();
    #[cfg(not(any(windows, target_os = "macos")))]
    Vec::new()
}

/// Installs a downloaded update for this OS.
fn install_update(file: &std::path::Path) -> anyhow::Result<String> {
    #[cfg(target_os = "macos")]
    {
        crate::mac::update::install(file)
    }
    #[cfg(not(target_os = "macos"))]
    {
        anyhow::bail!("updating isn't built for this system yet ({})", file.display())
    }
}

/// Opens this PC's camera for a session.
fn camera_source(device: String, max_height: u32) -> Option<lanes_engine::client::CameraSource> {
    #[cfg(windows)]
    {
        Some(Arc::new(move || {
            Ok(Box::new(crate::win::camera::Camera::open(Some(&device), max_height)?)
                as Box<dyn lanes_engine::media::Capturer>)
        }))
    }
    #[cfg(not(windows))]
    {
        let _ = (device, max_height);
        None
    }
}

/// Opens this PC's microphone (`device`; empty: the default one) for a session.
fn mic_source(device: String) -> Option<lanes_engine::client::MicSource> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        Some(Arc::new(move || {
            Ok(Box::new(crate::sound::mic::MicIn::open(Some(device.clone()))?)
                as Box<dyn lanes_engine::media::AudioSource>)
        }))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = device;
        None
    }
}

// ----- stats-only client session (non-Windows, CLI --headless, tests) ---------------------------

#[derive(Default)]
struct HeadlessShared {
    updates: Mutex<Vec<SessionUpdate>>,
    stats: Mutex<SessionStats>,
    frames: Mutex<u64>,
}

struct HeadlessSink(Arc<HeadlessShared>, Wake);

impl FrameSink for HeadlessSink {
    fn on_welcome(&self, w: &Welcome) {
        self.0
            .updates
            .lock()
            .expect("lock")
            .push(SessionUpdate::Connected { host: w.host_name.clone(), lanes: w.desktops.len() });
        (self.1)();
    }
    fn on_frame(&self, _desktop: u8, _frame: BgraFrame) {
        *self.0.frames.lock().expect("lock") += 1;
    }
    fn on_notice(&self, m: &str) {
        self.0.updates.lock().expect("lock").push(SessionUpdate::Notice(m.to_string()));
        (self.1)();
    }
    fn on_pairing(&self, code: u32) {
        self.0.updates.lock().expect("lock").push(SessionUpdate::Pairing { code });
        (self.1)();
    }
    fn on_stats(&self, s: &SessionStats) {
        *self.0.stats.lock().expect("lock") = *s;
        (self.1)();
    }
}

pub struct HeadlessSession {
    shared: Arc<HeadlessShared>,
    stop: watch::Sender<bool>,
}

impl ClientSession for HeadlessSession {
    fn pump(&mut self) -> Vec<SessionUpdate> {
        std::mem::take(&mut *self.shared.updates.lock().expect("lock"))
    }
    fn stats(&self) -> SessionStats {
        *self.shared.stats.lock().expect("lock")
    }
    fn stop(&mut self) {
        let _ = self.stop.send(true);
    }
}

pub struct HeadlessViewer;

impl Viewer for HeadlessViewer {
    fn start(
        &self,
        rt: &tokio::runtime::Handle,
        _settings: &Settings,
        cfg: ClientConfig,
        wake: Wake,
    ) -> Box<dyn ClientSession> {
        let shared = Arc::new(HeadlessShared::default());
        let (stop, stop_rx) = watch::channel(false);
        let (_input_tx, input_rx) = mpsc::unbounded_channel();
        let sink = Arc::new(HeadlessSink(shared.clone(), wake.clone()));
        let done = shared.clone();
        rt.spawn(async move {
            let _keep_input_open = _input_tx;
            let r = client::run(cfg, sink, input_rx, stop_rx).await;
            done.updates.lock().expect("lock").push(SessionUpdate::Ended(match r {
                Ok(Ended::Local) => "disconnected".into(),
                Ok(Ended::Remote(why)) => format!("The other PC ended the session: {why}"),
                Err(e) => format!("{e:#}"),
            }));
            wake();
        });
        Box::new(HeadlessSession { shared, stop })
    }
}

/// Host platform used where real screen capture isn't available (non-Windows, tests).
pub fn test_pattern_platform() -> Arc<dyn HostPlatform> {
    Arc::new(lanes_engine::media::SyntheticPlatform {
        displays: vec![(1280, 720), (1280, 720), (1280, 720)],
        on_input: None,
        mic_heard: None,
        camera_seen: None,
        camera_used: None,
        clipboard: None,
        background_encoder: false,
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn requests_follow_the_choices_for_that_pc() {
        let mut s = Settings::default();
        s.set_desktop_count(1);
        s.client.show_host_cursor = true;
        s.hosts
            .insert("mac".into(), HostPrefs { lanes: Some(2), max_height: 720, fps: Some(30), ..Default::default() });
        let mac = desktop_requests(&s, Some("mac"));
        assert_eq!(mac.len(), 2);
        assert!(mac.iter().all(|d| d.max_height == 720 && d.fps == 30 && d.show_cursor));
        let other = desktop_requests(&s, Some("pc"));
        assert_eq!(other.len(), 1);
        assert_eq!((other[0].max_height, other[0].fps), (0, s.desktops[0].fps));
    }

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Pc {
        ctl: Controller,
        dir: PathBuf,
        wakes: Arc<AtomicUsize>,
    }

    fn free_udp_port() -> u16 {
        std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn pc(tag: &str, name: &str, quic: u16, disc: u16, other_disc: u16) -> Pc {
        pc_with(tag, name, quic, disc, vec![SocketAddr::from(([127, 0, 0, 1], other_disc))], |_| {})
    }

    fn pc_with(
        tag: &str,
        name: &str,
        quic: u16,
        disc: u16,
        targets: Vec<SocketAddr>,
        tweak: impl FnOnce(&mut Options),
    ) -> Pc {
        let dir = std::env::temp_dir().join(format!("lanes-ctl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Settings::default();
        s.host.port = quic;
        s.host.name = name.into();
        s.desktops.iter_mut().for_each(|d| d.fps = 30);
        SettingsStore::new(dir.join("settings.json")).save(&s).unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let opts = Options {
            data_dir: dir.clone(),
            discovery_bind: SocketAddr::from(([127, 0, 0, 1], disc)),
            discovery_targets: Targets::Fixed(targets),
            platform: test_pattern_platform(),
            viewer: Box::new(HeadlessViewer),
            machine_name: "test".into(),
            pin_to_lan: false,
            page_program: None,
            page_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        };
        let mut opts = opts;
        tweak(&mut opts);
        let ctl = Controller::new(
            opts,
            Arc::new(move || {
                w.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .unwrap();
        Pc { ctl, dir, wakes }
    }

    fn until(what: &str, pcs: &mut [&mut Pc], mut f: impl FnMut(&mut [&mut Pc]) -> bool) {
        for _ in 0..600 {
            for p in pcs.iter_mut() {
                p.ctl.tick();
            }
            if f(pcs) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn two_pcs_discover_pair_connect_and_switch_lanes_live() {
        let (qa, qb, da, db) = (free_udp_port(), free_udp_port(), free_udp_port(), free_udp_port());
        let mut a = pc("a", "Desk PC", qa, da, db);
        let mut b = pc("b", "Laptop", qb, db, da);
        assert_eq!(*a.ctl.host_state(), HostState::Sharing);

        until("laptop sees desk pc", &mut [&mut a, &mut b], |p| {
            p[1].ctl.peers().iter().any(|x| x.name == "Desk PC" && x.sharing)
        });
        let desk = b.ctl.peers().into_iter().find(|x| x.name == "Desk PC").unwrap();
        assert!(!desk.paired);
        assert_eq!(desk.address.port(), qa);

        // Both share, so each keeps a standby connection to the other; connecting uses it.
        until("standby connections both ways", &mut [&mut a, &mut b], |p| {
            p[0].ctl.has_standby_from(&p[1].ctl.fingerprint()) && p[1].ctl.has_standby_from(&p[0].ctl.fingerprint())
        });
        b.ctl.connect_peer(&desk);
        until("pairing prompt on desk pc", &mut [&mut a, &mut b], |p| !p[0].ctl.incoming().is_empty());
        let req = &a.ctl.incoming()[0];
        assert_eq!(req.name, "Laptop");
        let (req_id, host_code) = (req.id, req.code);
        until("code on laptop", &mut [&mut a, &mut b], |p| {
            matches!(p[1].ctl.client_state(), ClientState::AwaitingApproval { .. })
        });
        assert!(
            matches!(b.ctl.client_state(), ClientState::AwaitingApproval { code, .. } if *code == host_code),
            "same code on both PCs"
        );

        a.ctl.answer(req_id, true);
        until("the laptop asks its user too", &mut [&mut a, &mut b], |p| {
            matches!(p[1].ctl.client_state(), ClientState::AwaitingApproval { confirm: true, .. })
        });
        b.ctl.confirm_new_host();
        until("connected with 2 lanes", &mut [&mut a, &mut b], |p| {
            matches!(p[1].ctl.client_state(), ClientState::Connected { lanes: 2, .. })
        });
        assert!(b.ctl.peers().iter().any(|x| x.name == "Desk PC" && x.paired), "now shown as paired");
        until("desk pc lists the laptop as guest", &mut [&mut a, &mut b], |p| {
            p[0].ctl.guests().iter().any(|g| g.name == "Laptop")
        });
        assert_eq!(a.ctl.trusted_devices().len(), 1);

        b.ctl.set_lanes(3);
        until("reconnected with 3 lanes", &mut [&mut a, &mut b], |p| {
            matches!(p[1].ctl.client_state(), ClientState::Connected { lanes: 3, .. })
        });
        assert!(a.ctl.incoming().is_empty(), "paired: no second prompt");

        b.ctl.disconnect();
        assert_eq!(*b.ctl.client_state(), ClientState::Idle);
        until("guest list empty", &mut [&mut a, &mut b], |p| p[0].ctl.guests().is_empty());
        assert!(b.wakes.load(Ordering::Relaxed) > 0 && a.wakes.load(Ordering::Relaxed) > 0);

        a.ctl.set_sharing(false);
        until("laptop sees sharing off", &mut [&mut a, &mut b], |p| {
            p[1].ctl.peers().iter().any(|x| x.name == "Desk PC" && !x.sharing)
        });

        b.ctl.shutdown();
        until("laptop gone from desk pc", &mut [&mut a], |p| p[0].ctl.peers().is_empty());
        a.ctl.shutdown();
        let _ = std::fs::remove_dir_all(&a.dir);
        let _ = std::fs::remove_dir_all(&b.dir);
    }

    #[test]
    fn download_page_serves_this_program_and_can_be_turned_off() {
        let pdir = std::env::temp_dir().join(format!("lanes-ctl-program-{}", std::process::id()));
        std::fs::create_dir_all(&pdir).unwrap();
        let program = pdir.join("lanes");
        std::fs::write(&program, b"MZ the lanes program").unwrap();
        let p = program.clone();
        let mut a =
            pc_with("dl", "Desk PC", free_udp_port(), free_udp_port(), vec![], move |o| o.page_program = Some(p));
        let url = a.ctl.download_page_url().expect("on by default");
        let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
        let page = SocketAddr::from(([127, 0, 0, 1], port));
        let (status, _, body) =
            download::server::get(page, "GET", &format!("/download/{}", download::page::DOWNLOAD_NAME), "");
        assert_eq!((status.as_str(), &body[..]), ("HTTP/1.1 200 OK", &b"MZ the lanes program"[..]));
        assert!(!a.ctl.download_page_has_mac_app());

        a.ctl.update_settings(|s| s.download_page.enabled = false);
        assert_eq!(a.ctl.download_page_url(), None);
        assert!(std::net::TcpStream::connect(page).is_err(), "page closed");
        a.ctl.shutdown();
        let _ = std::fs::remove_dir_all(&a.dir);
        let _ = std::fs::remove_dir_all(pdir);
    }

    #[test]
    fn declined_request_shows_error_on_the_client() {
        let (qa, qb, da, db) = (free_udp_port(), free_udp_port(), free_udp_port(), free_udp_port());
        let mut a = pc("c", "Desk PC", qa, da, db);
        let mut b = pc("d", "Stranger", qb, db, da);
        b.ctl.connect_address(&format!("127.0.0.1:{qa}"));
        until("prompt", &mut [&mut a, &mut b], |p| !p[0].ctl.incoming().is_empty());
        let id = a.ctl.incoming()[0].id;
        a.ctl.answer(id, false);
        until("client idle", &mut [&mut a, &mut b], |p| *p[1].ctl.client_state() == ClientState::Idle);
        assert!(b.ctl.toasts().iter().any(|t| t.level == Level::Error && t.text.contains("declined")));
        assert_eq!(b.ctl.settings().client.last_address, format!("127.0.0.1:{qa}"));
        a.ctl.shutdown();
        b.ctl.shutdown();
    }
}

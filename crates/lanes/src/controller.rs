//! App state shared by the window, the tray and the CLI.
//!
//! Owns settings, this PC's identity and trusted devices, LAN discovery, the host (sharing) and
//! the client session. The UI calls verbs (`connect_peer`, `set_lanes`, …) and renders `view()`;
//! everything long-running happens on a tokio runtime and wakes the UI through `repaint`.

use crate::invite::{self, Origin, PageInfo};
use anyhow::{Context, Result};
use lanes_core::logging;
use lanes_core::settings::{DISCOVERY_PORT, Settings};
use lanes_core::store::{SettingsStore, data_dir, migrate_legacy_data_dir};
use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::discovery::{self, Announcement, Discovery, PeerTable, Targets};
use lanes_engine::host::{self, HostConfig, HostEvent, PairingRequest};
use lanes_engine::media::{BgraFrame, FrameSink, HostPlatform, SessionStats};
use lanes_engine::trust::{Fingerprint, Identity, TrustStore, TrustedDevice, from_hex};
use lanes_engine::{DesktopRequest, Welcome};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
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
}

pub struct Options {
    pub data_dir: PathBuf,
    pub discovery_bind: SocketAddr,
    pub discovery_targets: Targets,
    pub platform: Arc<dyn HostPlatform>,
    pub viewer: Box<dyn Viewer>,
    pub machine_name: String,
    /// The program the download page hands out (`None` = no page, e.g. short CLI commands).
    pub page_program: Option<PathBuf>,
    /// Where the download page listens (all interfaces normally).
    pub page_ip: IpAddr,
    /// The PC this copy was downloaded from (read from the exe's trailer).
    pub origin: Option<Origin>,
    /// Discovery port of the origin PC (always 47801 outside tests).
    pub origin_discovery_port: u16,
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
            page_program: std::env::current_exe().ok(),
            page_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            origin: invite::own_origin(),
            origin_discovery_port: DISCOVERY_PORT,
        }
    }
}

/// The origin's discovery address, so beacons reach it even without broadcast.
fn origin_discovery(origin: &Origin, port: u16) -> Option<SocketAddr> {
    let ip = origin.address.to_socket_addrs().ok()?.find(|a| a.is_ipv4())?.ip();
    lanes_engine::lan::on_lan(ip).then_some(SocketAddr::new(ip, port))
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
    /// The other PC asks its user; show the code.
    AwaitingApproval {
        to: String,
        code: u32,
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
    /// This copy of Lanes was downloaded from that PC.
    pub invited_by: bool,
}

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

    toasts: Vec<Toast>,

    origin: Option<Origin>,
    page: Option<PageRunner>,
    page_info: watch::Sender<PageInfo>,
    page_program: Option<PathBuf>,
    page_ip: IpAddr,
    page_error: Option<String>,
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
        let (announce, announce_rx) =
            watch::channel(Announcement { name, port: settings.host.port, sharing: settings.host.enabled });
        let (discovery_stop, stop_rx) = watch::channel(false);
        let peers: PeerTable = Arc::default();
        let discovery_error = match discovery::bind(opts.discovery_bind) {
            Ok(socket) => {
                let direct = opts
                    .origin
                    .as_ref()
                    .and_then(|o| origin_discovery(o, opts.origin_discovery_port))
                    .into_iter()
                    .collect::<Vec<_>>();
                if let Some(o) = &opts.origin {
                    logging::info(format!(
                        "this copy came from {} ({}); asking it directly: {direct:?}",
                        o.name, o.page
                    ));
                }
                let d = Discovery {
                    socket,
                    targets: opts.discovery_targets.clone(),
                    my_id: identity.fingerprint,
                    version: crate::cli::VERSION.to_string(),
                    direct,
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
            id: identity.fingerprint,
            version: crate::cli::VERSION.to_string(),
            quic_port: settings.host.port,
        })
        .0;
        let mut me = Self {
            origin: opts.origin,
            page: None,
            page_info,
            page_program: opts.page_program,
            page_ip: opts.page_ip,
            page_error: None,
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
        let origin = self.origin_id();
        discovery::snapshot(&self.peers)
            .into_iter()
            .map(|p| PeerView {
                invited_by: origin == Some(p.id),
                paired: trust.host(&p.id).is_some(),
                id: p.id,
                name: p.name,
                address: p.address,
                sharing: p.sharing,
                version: p.version,
            })
            .collect()
    }

    /// The PC this copy of Lanes came from, if any.
    pub fn origin(&self) -> Option<&Origin> {
        self.origin.as_ref()
    }

    /// This copy came from a PC that isn't on the list yet and was never paired: worth a hint.
    pub fn origin_waiting(&self) -> bool {
        let Some(id) = self.origin_id() else { return false };
        let seen = discovery::snapshot(&self.peers).iter().any(|p| p.id == id);
        !seen && self.trust.lock().expect("lock").host(&id).is_none()
    }

    fn origin_id(&self) -> Option<Fingerprint> {
        self.origin.as_ref().and_then(|o| from_hex(&o.id))
    }

    /// Address of this PC's download page for other PCs (`None` while it's off).
    pub fn invite_url(&self) -> Option<String> {
        let port = self.page.as_ref()?.port;
        invite::server::url(port).or_else(|| Some(format!("http://{}:{port}", self.page_ip)))
    }

    /// The PowerShell line that installs Lanes from this PC.
    pub fn invite_command(&self) -> Option<String> {
        let url = self.invite_url()?;
        Some(invite::page::one_liner(url.trim_start_matches("http://")))
    }

    /// The Terminal line that installs the Mac app from this PC, if `Lanes-macOS.zip` is next to
    /// the program.
    pub fn invite_mac_command(&self) -> Option<String> {
        let program = self.page_program.as_ref()?;
        if cfg!(target_os = "macos") || !invite::server::mac_zip_path(program).is_file() {
            return None;
        }
        let url = self.invite_url()?;
        Some(invite::page::mac_one_liner(url.trim_start_matches("http://")))
    }

    pub fn invite_error(&self) -> Option<&str> {
        self.page_error.as_deref()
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

    fn applied(&mut self, old: &Settings) {
        self.apply_host();
        self.apply_page();
        self.announce.send_if_modified(|a| {
            let next = Announcement {
                name: self.settings.display_name(&self.machine),
                port: self.settings.host.port,
                sharing: self.settings.host.enabled,
            };
            let changed = *a != next;
            *a = next;
            changed
        });
        let session_relevant =
            (&old.client, old.active_desktops()) != (&self.settings.client, self.settings.active_desktops());
        if session_relevant && self.client.is_some() {
            self.reconnect();
        }
    }

    pub fn connect_peer(&mut self, peer: &PeerView) {
        self.connect(peer.address.to_string(), Some(peer.id), peer.name.clone());
    }

    /// Connect to the PC this copy came from (pinned to its certificate) before it was discovered.
    pub fn connect_origin(&mut self) {
        let Some(o) = self.origin.clone() else { return };
        self.connect(o.address.clone(), from_hex(&o.id), o.name.clone());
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
        let cfg = ClientConfig {
            target: target.clone(),
            expected_host: expected,
            client_name: self.name(),
            desktops: desktop_requests(&self.settings),
            identity: self.identity.clone(),
            trust: self.trust.clone(),
        };
        logging::info(format!("connecting to {label} ({target}), {} lane(s)", cfg.desktops.len()));
        self.client = Some(self.opts_viewer.start(self.rt.handle(), &self.settings, cfg, self.wake.clone()));
        self.client_state = ClientState::Connecting { to: label.clone() };
        self.client_target = Some((target, expected, label));
    }

    fn reconnect(&mut self) {
        if let Some((target, expected, label)) = self.client_target.clone() {
            self.connect(target, expected, label);
        }
    }

    pub fn disconnect(&mut self) {
        self.stop_client();
        self.client_target = None;
    }

    fn stop_client(&mut self) {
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
        self.toasts.push(Toast { level, text, at: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        (self.wake)();
    }

    // ----- background work -------------------------------------------------------------------

    /// Call often (every UI frame and on every wake). Cheap when nothing happened.
    pub fn tick(&mut self) {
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

        self.pump_client();
        self.toasts.retain(|t| t.at.elapsed() < TOAST_TTL);
    }

    fn pump_client(&mut self) {
        let Some(c) = self.client.as_mut() else { return };
        let stats = c.stats();
        let updates = c.pump();
        let label = self.client_target.as_ref().map(|t| t.2.clone()).unwrap_or_default();
        for u in updates {
            match u {
                SessionUpdate::Pairing { code } => {
                    self.client_state = ClientState::AwaitingApproval { to: label.clone(), code };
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
                SessionUpdate::Ended(why) => {
                    self.client = None;
                    self.client_target = None;
                    self.client_state = ClientState::Idle;
                    if why != "disconnected" {
                        self.toast(Level::Error, why);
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
        let wanted = self.settings.invite.enabled && self.page_program.is_some();
        let port = self.settings.host.port;
        self.page_info.send_if_modified(|i| {
            let (name, quic_port) = (self.settings.display_name(&self.machine), port);
            let changed = (&i.name, i.quic_port) != (&name, quic_port);
            (i.name, i.quic_port) = (name, quic_port);
            changed
        });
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
        // Binding a std listener into tokio needs the runtime context.
        let _guard = self.rt.enter();
        match invite::server::bind(self.page_ip, port) {
            Ok(listener) => {
                let got = listener.local_addr().map(|a| a.port()).unwrap_or(port);
                let (stop, stop_rx) = watch::channel(false);
                let task = self.rt.spawn(invite::server::serve(listener, self.page_info.subscribe(), program, stop_rx));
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

pub fn desktop_requests(settings: &Settings) -> Vec<DesktopRequest> {
    settings
        .active_desktops()
        .iter()
        .enumerate()
        .map(|(i, d)| DesktopRequest {
            desktop: i as u8 + 1,
            source_display: d.source_display_for(i),
            fps: d.fps,
            bitrate_kbps: d.bitrate_kbps,
        })
        .collect()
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
    })
}

#[cfg(test)]
mod tests {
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
            page_program: None,
            page_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            origin: None,
            origin_discovery_port: DISCOVERY_PORT,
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
    fn invited_pc_downloads_from_the_page_and_finds_its_origin_without_broadcast() {
        let (qa, qb, da, db) = (free_udp_port(), free_udp_port(), free_udp_port(), free_udp_port());
        let program = std::env::temp_dir().join(format!("lanes-ctl-program-{}", std::process::id()));
        std::fs::write(&program, b"MZ the lanes program").unwrap();
        // Neither PC broadcasts anywhere: B only knows A from the download.
        let p = program.clone();
        let mut a = pc_with("ia", "Desk PC", qa, da, vec![], move |o| o.page_program = Some(p));
        let url = a.ctl.invite_url().expect("page is on by default");
        let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
        assert!(a.ctl.invite_command().unwrap().ends_with(&format!(":{port}/install.ps1 | iex")));

        let page = SocketAddr::from(([127, 0, 0, 1], port));
        let (status, _, body) =
            invite::server::get(page, "GET", &format!("/download/{}", invite::page::DOWNLOAD_NAME), "");
        assert_eq!(status, "HTTP/1.1 200 OK");
        let mut origin = invite::overlay::read(&body).expect("download is stamped");
        assert_eq!(invite::overlay::strip(&body), b"MZ the lanes program");
        assert_eq!(origin.name, "Desk PC");
        assert_eq!(from_hex(&origin.id), Some(a.ctl.fingerprint()));
        assert!(origin.address.ends_with(&format!(":{qa}")));
        origin.address = format!("127.0.0.1:{qa}"); // the test PCs live on loopback

        let o = origin.clone();
        let mut b = pc_with("ib", "New laptop", qb, db, vec![], move |opts| {
            opts.origin = Some(o);
            opts.origin_discovery_port = da;
        });
        assert_eq!(b.ctl.origin().map(|o| o.name.as_str()), Some("Desk PC"));
        until("new laptop sees desk pc", &mut [&mut a, &mut b], |p| {
            p[1].ctl.peers().iter().any(|x| x.name == "Desk PC" && x.invited_by)
        });
        until("desk pc sees the new laptop", &mut [&mut a, &mut b], |p| {
            p[0].ctl.peers().iter().any(|x| x.name == "New laptop" && !x.invited_by)
        });

        // Connecting to the origin directly pins its certificate and goes through pairing.
        b.ctl.connect_origin();
        until("pairing prompt on desk pc", &mut [&mut a, &mut b], |p| !p[0].ctl.incoming().is_empty());
        let id = a.ctl.incoming()[0].id;
        a.ctl.answer(id, true);
        until("connected", &mut [&mut a, &mut b], |p| matches!(p[1].ctl.client_state(), ClientState::Connected { .. }));

        // Turning the page off closes it.
        a.ctl.update_settings(|s| s.invite.enabled = false);
        assert_eq!(a.ctl.invite_url(), None);
        assert!(std::net::TcpStream::connect(page).is_err(), "page closed");

        b.ctl.shutdown();
        a.ctl.shutdown();
        let _ = std::fs::remove_dir_all(&a.dir);
        let _ = std::fs::remove_dir_all(&b.dir);
        let _ = std::fs::remove_file(program);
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

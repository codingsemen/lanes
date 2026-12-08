//! Host side: accept a client, stream its desktops, inject its input.
//!
//! One client session at a time; a new authenticated client replaces the previous one
//! (you switch from laptop to tablet without disconnecting by hand).

use crate::codec::VideoEncoder;
use crate::media::{
    AudioSink, AudioSource, CaptureOptions, Capturer, EncoderSpec, HostPlatform, InputInjector, VideoSink,
};
use crate::net::{self, read_msg, write_msg};
use crate::trust::{self, Fingerprint, Identity, TrustStore};
use crate::{DesktopInfo, DesktopRequest, InputEvent, Welcome};
use anyhow::{Context, Result};
use bytes::Bytes;
use lanes_core::logging;
use lanes_core::settings::MAX_FPS;
use lanes_proto::msg::{ClientMsg, HostMsg, PROTOCOL_VERSION, StreamStats};
use lanes_proto::video::{CAMERA, DEFAULT_FEC_GROUP, EncodedFrame, Packetizer, Reassembler, peek_desktop};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

pub struct HostConfig {
    pub bind: SocketAddr,
    pub host_name: String,
    pub identity: Identity,
    pub trust: Arc<Mutex<TrustStore>>,
    /// Where requests from unknown devices go (the UI asks the user). `None` = refuse new devices.
    pub pairing: Option<mpsc::UnboundedSender<PairingRequest>>,
    /// Who is connected right now (for the UI).
    pub events: Option<mpsc::UnboundedSender<HostEvent>>,
    /// PCs to keep a standby connection open to (address of their host, their ID): they can
    /// start a session over it even if they can't reach this PC themselves.
    pub standby_to: Option<watch::Receiver<Vec<(SocketAddr, Fingerprint)>>>,
    /// Where standby connections other PCs open to this one are kept, by their ID.
    pub standby_from: Option<StandbyRegistry>,
    /// Where this host's own standby connections (to `standby_to`) are listed, for the UI.
    pub standby_out: Option<StandbyRegistry>,
    /// Pin the socket to the LAN adapter (see `lan::pin_to_lan`). Off for same-machine tests:
    /// a pinned socket can't talk to 127.0.0.1.
    pub pin_to_lan: bool,
    /// What this PC hands out to paired PCs that run an older Lanes (`update`).
    pub updates: Option<Arc<dyn crate::update::UpdateFiles>>,
    /// The most frames per second sent (`HostSettings::top_fps`); may change while serving.
    pub top_fps: Arc<std::sync::atomic::AtomicU32>,
    /// How fast the encoder measured (0: not measured): lanes above 60 fps share it.
    pub encoder_fps: Arc<std::sync::atomic::AtomicU32>,
}

/// Standby connections from other PCs, by their ID (see `net::ALPN_STANDBY`).
pub type StandbyRegistry = Arc<Mutex<HashMap<Fingerprint, quinn::Connection>>>;

/// A live standby connection from `host`, if there is one.
pub fn standby_connection(registry: &StandbyRegistry, host: &Fingerprint) -> Option<quinn::Connection> {
    registry.lock().expect("lock").get(host).filter(|c| c.close_reason().is_none()).cloned()
}

const STANDBY_EVERY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    Connected { client: Fingerprint, name: String, lanes: usize },
    Disconnected { client: Fingerprint },
}

/// An unknown device wants to connect. Answer through `respond`.
pub struct PairingRequest {
    pub client_name: String,
    pub client: Fingerprint,
    pub code: u32,
    pub respond: oneshot::Sender<bool>,
}

/// How long the host waits for its user to allow a new device.
pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs until `shutdown` becomes true. `ready` receives the bound address once listening.
pub async fn serve(
    cfg: HostConfig,
    platform: Arc<dyn HostPlatform>,
    mut shutdown: watch::Receiver<bool>,
    ready: Option<tokio::sync::oneshot::Sender<SocketAddr>>,
) -> Result<()> {
    let socket = crate::lan::udp_socket(cfg.bind, cfg.pin_to_lan)
        .and_then(|s| s.bind(&cfg.bind.into()).map(|()| s))
        .with_context(|| format!("listening on UDP {}", cfg.bind))?;
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(net::server_config(&cfg.identity)?),
        socket.into(),
        Arc::new(quinn::TokioRuntime),
    )
    .with_context(|| format!("listening on UDP {}", cfg.bind))?;
    let local = endpoint.local_addr()?;
    logging::info(format!(
        "host listening on UDP {local}, fingerprint {}",
        trust::short_fingerprint(&cfg.identity.fingerprint)
    ));
    if let Some(r) = ready {
        let _ = r.send(local);
    }
    let cfg = Arc::new(cfg);
    let current: Arc<Mutex<Option<quinn::Connection>>> = Arc::default();
    if cfg.standby_to.is_some() {
        tokio::spawn(standby_dialer(cfg.clone(), platform.clone(), current.clone(), shutdown.clone()));
    }

    loop {
        tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                if !crate::lan::on_lan(incoming.remote_address().ip()) {
                    logging::warn(format!("refused {}: not on the local network", incoming.remote_address()));
                    incoming.refuse();
                    continue;
                }
                let (cfg, platform, current) = (cfg.clone(), platform.clone(), current.clone());
                tokio::spawn(async move {
                    let remote = incoming.remote_address();
                    match incoming.await {
                        Ok(conn) if net::alpn(&conn).as_deref() == Some(net::ALPN_STANDBY) => {
                            keep_standby(conn, cfg, platform, current).await
                        }
                        Ok(conn) => {
                            if let Err(e) = session(conn, cfg, platform, current).await {
                                logging::warn(format!("session with {remote} ended: {e:#}"));
                            }
                        }
                        Err(e) => logging::warn(format!("handshake with {remote} failed: {e}")),
                    }
                });
            }
            _ = shutdown.changed() => if *shutdown.borrow() { break },
        }
    }
    if let Some(c) = current.lock().expect("lock").take() {
        c.close(0u32.into(), b"host stopped");
    }
    endpoint.close(0u32.into(), b"host stopped");
    endpoint.wait_idle().await;
    logging::info("host stopped");
    Ok(())
}

/// Another PC opened a standby connection to this one: keep it for `client::run` until it closes,
/// and serve the sessions that PC starts over it. Either side can view the other over it: a VPN
/// that only lets in replies to what its Mac sent (Citrix does) lets nothing else through.
async fn keep_standby(
    conn: quinn::Connection,
    cfg: Arc<HostConfig>,
    platform: Arc<dyn HostPlatform>,
    current: Arc<Mutex<Option<quinn::Connection>>>,
) {
    let Some(registry) = cfg.standby_from.clone() else {
        conn.close(2u32.into(), b"no standby here");
        return;
    };
    let Ok(peer) = trust::peer_fingerprint(&conn) else { return };
    let remote = conn.remote_address();
    logging::info(format!("standby connection from {} ({remote})", trust::short_fingerprint(&peer)));
    registry.lock().expect("lock").insert(peer, conn.clone());
    // Each stream is served on its own: an update or log request isn't held up by a session.
    while let Ok((send, recv)) = conn.accept_bi().await {
        let (conn, cfg, platform, current) = (conn.clone(), cfg.clone(), platform.clone(), current.clone());
        tokio::spawn(async move {
            if let Err(e) = serve_stream(conn, send, recv, cfg, platform, current).await {
                logging::warn(format!("session over standby connection from {remote} ended: {e:#}"));
            }
        });
    }
    let mut r = registry.lock().expect("lock");
    if r.get(&peer).is_some_and(|c| c.stable_id() == conn.stable_id()) {
        r.remove(&peer);
    }
}

/// Keeps a standby connection open to every PC in `standby_to` and serves the sessions they
/// start over it, one after another.
async fn standby_dialer(
    cfg: Arc<HostConfig>,
    platform: Arc<dyn HostPlatform>,
    current: Arc<Mutex<Option<quinn::Connection>>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let Some(targets) = cfg.standby_to.clone() else { return };
    let links: StandbyRegistry = cfg.standby_out.clone().unwrap_or_default();
    let dialing: Arc<Mutex<std::collections::HashSet<Fingerprint>>> = Arc::default();
    // Dialed from a port of its own (not the host's): after Lanes restarts, the same addresses
    // and ports again would meet whatever a VPN's filter still remembers of the old process
    // (Citrix let nothing through for a minute). Failing dials move to a fresh port.
    let new_endpoint = || -> Result<quinn::Endpoint> {
        let bind: SocketAddr = "0.0.0.0:0".parse().expect("valid");
        let socket = crate::lan::udp_socket(bind, cfg.pin_to_lan)?;
        socket.bind(&bind.into())?;
        Ok(quinn::Endpoint::new(quinn::EndpointConfig::default(), None, socket.into(), Arc::new(quinn::TokioRuntime))?)
    };
    let mut endpoint = match new_endpoint() {
        Ok(e) => e,
        Err(e) => return logging::warn(format!("standby connections: {e:#}")),
    };
    let failures = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let mut tick = tokio::time::interval(STANDBY_EVERY);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = shutdown.changed() => if *shutdown.borrow() { break },
        }
        if failures.load(Ordering::Relaxed) >= 2 {
            failures.store(0, Ordering::Relaxed);
            match new_endpoint() {
                Ok(e) => endpoint = e,
                Err(e) => logging::warn(format!("standby connections: {e:#}")),
            }
        }
        let wanted = targets.borrow().clone();
        links.lock().expect("lock").retain(|fp, c| c.close_reason().is_none() && wanted.iter().any(|(_, w)| w == fp));
        for (addr, fp) in wanted {
            if links.lock().expect("lock").contains_key(&fp)
                || !dialing.lock().expect("lock").insert(fp)
                || !crate::lan::on_lan(addr.ip())
            {
                continue;
            }
            let (endpoint, cfg, platform, current) = (endpoint.clone(), cfg.clone(), platform.clone(), current.clone());
            let (links, dialing, failures) = (links.clone(), dialing.clone(), failures.clone());
            tokio::spawn(async move {
                let link = async {
                    let client = net::client_config_for(&cfg.identity, Some(fp), net::ALPN_STANDBY)?;
                    let conn = endpoint.connect_with(client, addr, net::SERVER_NAME)?;
                    Ok::<_, anyhow::Error>(tokio::time::timeout(Duration::from_secs(3), conn).await??)
                }
                .await;
                dialing.lock().expect("lock").remove(&fp);
                let conn = match link {
                    Ok(c) => {
                        failures.store(0, Ordering::Relaxed);
                        c
                    }
                    Err(e) => {
                        failures.fetch_add(1, Ordering::Relaxed);
                        // Not reachable or not listening: next round. Logged every 10 s at most.
                        static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
                        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
                        if last.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                            *last = Some(std::time::Instant::now());
                            logging::info(format!("standby connection to {addr} failed: {e:#}"));
                        }
                        return;
                    }
                };
                logging::info(format!("standby connection open to {} ({addr})", trust::short_fingerprint(&fp)));
                links.lock().expect("lock").insert(fp, conn.clone());
                // Each session the PC starts arrives as a new stream on this connection.
                // Served on their own, like `keep_standby`.
                while let Ok((send, recv)) = conn.accept_bi().await {
                    let (conn, cfg, platform, current) = (conn.clone(), cfg.clone(), platform.clone(), current.clone());
                    tokio::spawn(async move {
                        if let Err(e) = serve_stream(conn, send, recv, cfg, platform, current).await {
                            logging::warn(format!("session over standby connection to {addr} ended: {e:#}"));
                        }
                    });
                }
            });
        }
    }
    for c in links.lock().expect("lock").values() {
        c.close(0u32.into(), b"host stopped");
    }
}

async fn session(
    conn: quinn::Connection,
    cfg: Arc<HostConfig>,
    platform: Arc<dyn HostPlatform>,
    current: Arc<Mutex<Option<quinn::Connection>>>,
) -> Result<()> {
    let (send, recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi()).await.context("client sent no hello")??;
    serve_stream(conn, send, recv, cfg, platform, current).await
}

/// A stream the other PC opened: an update request (served on the side, so a session on the
/// same connection isn't held up) or a session.
async fn serve_stream(
    conn: quinn::Connection,
    send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    cfg: Arc<HostConfig>,
    platform: Arc<dyn HostPlatform>,
    current: Arc<Mutex<Option<quinn::Connection>>>,
) -> Result<()> {
    let mut prefix = [0u8; 4];
    recv.read_exact(&mut prefix).await.context("reading the first message")?;
    if prefix == crate::update::MAGIC {
        tokio::spawn(async move {
            if let Err(e) = crate::update::serve(&conn, send, recv, &cfg.trust, cfg.updates.as_ref()).await {
                logging::warn(format!("update request from {}: {e:#}", conn.remote_address()));
            }
        });
        return Ok(());
    }
    session_on(conn, send, recv, prefix, cfg, platform, current).await
}

/// One session, on the control stream the client opened (`prefix`: its first four bytes).
async fn session_on(
    conn: quinn::Connection,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    prefix: [u8; 4],
    cfg: Arc<HostConfig>,
    platform: Arc<dyn HostPlatform>,
    current: Arc<Mutex<Option<quinn::Connection>>>,
) -> Result<()> {
    let remote = conn.remote_address();
    let mut body = vec![0u8; lanes_proto::msg::body_len(prefix)?];
    recv.read_exact(&mut body).await.context("reading hello")?;
    let reject = |reason: &str| HostMsg::Rejected { reason: reason.to_string() };
    // Another version's hello may not decode; its protocol (the first field) still does.
    let decoded = lanes_proto::msg::decode::<ClientMsg>(&body);
    let protocol = match &decoded {
        Ok(ClientMsg::Hello(h)) => Some(h.protocol),
        _ => lanes_proto::msg::hello_protocol(&body),
    };
    if let Some(theirs) = protocol.filter(|&p| p != PROTOCOL_VERSION) {
        let reason = mismatch(&cfg.host_name, theirs);
        logging::warn(format!("{remote}: {reason}"));
        write_msg(&mut send, &reject(&reason)).await?;
        let _ = send.finish();
        // Give the message time to arrive before the stream goes.
        tokio::time::sleep(Duration::from_millis(500)).await;
        anyhow::bail!("protocol mismatch");
    }
    let ClientMsg::Hello(hello) = decoded? else {
        anyhow::bail!("expected hello");
    };
    let client_fp = trust::peer_fingerprint(&conn)?;
    let known = cfg.trust.lock().expect("lock").is_client_trusted(&client_fp);
    if known {
        cfg.trust.lock().expect("lock").trust_client(&client_fp, &hello.client_name)?; // keeps the name fresh
    } else if let Some(reason) = pair(&cfg, &conn, &mut send, &hello.client_name, client_fp).await? {
        write_msg(&mut send, &reject(&reason)).await?;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        anyhow::bail!("{} ({remote}): {reason}", hello.client_name);
    }
    logging::info(format!("{} ({remote}) connected, {} desktop(s)", hello.client_name, hello.desktops.len()));
    if let Some(old) = current.lock().expect("lock").replace(conn.clone())
        && old.stable_id() != conn.stable_id()
    {
        old.close(1u32.into(), b"replaced by a new session");
    }

    // Open every requested display, at no more frames per second than this PC sends.
    let top = cfg.top_fps.load(Ordering::Relaxed).clamp(1, MAX_FPS);
    let mut desktops = Vec::new();
    let mut infos = Vec::new();
    let encoder_fps = cfg.encoder_fps.load(Ordering::Relaxed);
    let lanes = hello.desktops.len();
    let requests: Vec<DesktopRequest> = hello
        .desktops
        .iter()
        .map(|r| DesktopRequest { fps: lanes_core::settings::lane_fps(r.fps, top, encoder_fps, lanes), ..r.clone() })
        .collect();
    for req in &requests {
        let p = platform.clone();
        let (display, options) = (
            req.source_display,
            CaptureOptions {
                max_height: req.max_height,
                fps: req.fps,
                show_cursor: req.show_cursor,
                virtual_size: req.virtual_size,
                place: req.place,
                mirror_own: req.mirror_own,
            },
        );
        let r = req.clone();
        let opened = tokio::task::spawn_blocking(move || -> Result<(Box<dyn Capturer>, Box<dyn VideoEncoder>)> {
            let mut cap = p.open_display(display, options)?;
            let (width, height) = cap.size();
            let spec = EncoderSpec {
                width,
                height,
                fps: r.fps,
                bitrate_kbps: r.bitrate_kbps,
                codec: r.codec,
                choice: r.encoder,
            };
            let encoder = p.encoder(spec)?;
            cap.set_cpu_pixels(encoder.needs_cpu_pixels());
            Ok((cap, encoder))
        })
        .await?;
        match opened {
            Ok((cap, encoder)) => {
                let (w, h) = encoder.size();
                let codec = encoder.codec();
                infos.push(DesktopInfo { desktop: req.desktop, width: w, height: h, fps: req.fps, codec });
                desktops.push((req.clone(), cap, encoder));
            }
            Err(e) => {
                logging::warn(format!("desktop {}: {e:#}", req.desktop));
                write_msg(&mut send, &HostMsg::DesktopError { desktop: req.desktop, reason: format!("{e:#}") }).await?;
            }
        }
    }
    let lanes = infos.len();
    write_msg(&mut send, &HostMsg::Welcome(Welcome { host_name: cfg.host_name.clone(), desktops: infos })).await?;
    let notify = |e: HostEvent| {
        if let Some(tx) = &cfg.events {
            let _ = tx.send(e);
        }
    };
    notify(HostEvent::Connected { client: client_fp, name: hello.client_name.clone(), lanes });

    // One streaming thread per desktop.
    let stop = Arc::new(AtomicBool::new(false));
    let mut key_flags: HashMap<u8, Arc<AtomicBool>> = HashMap::new();
    let mut displays: HashMap<u8, u32> = HashMap::new();
    let mut threads = Vec::new();
    let (stats_tx, mut stats_rx) = mpsc::unbounded_channel::<StreamStats>();
    for (req, cap, encoder) in desktops {
        let flag = Arc::new(AtomicBool::new(false));
        key_flags.insert(req.desktop, flag.clone());
        displays.insert(req.desktop, req.source_display);
        let (conn, stop, stats) = (conn.clone(), stop.clone(), stats_tx.clone());
        let tag = hello.stream_tag;
        threads.push(std::thread::Builder::new().name(format!("stream-{}", req.desktop)).spawn(move || {
            let lane = Lane { req, stream_tag: tag, keyframe_wanted: flag, stop, stats };
            stream_desktop(conn, cap, encoder, lane)
        })?);
    }
    drop(stats_tx);
    if hello.audio {
        let (conn, stop, platform, tag) = (conn.clone(), stop.clone(), platform.clone(), hello.stream_tag);
        threads.push(
            std::thread::Builder::new().name("audio".into()).spawn(move || stream_audio(conn, platform, tag, stop))?,
        );
    }
    // What arrives is reported to the viewer (as notices): where it goes and whether anything
    // comes at all, so a silent microphone or a missing camera picture can be told apart.
    let (notice_tx, mut notice_rx) = mpsc::unbounded_channel::<String>();
    // The viewer's microphone and camera arrive as datagrams: the microphone goes to the
    // platform's virtual microphone, the camera (decoded on its own thread) to its camera.
    let mut mic_out: Option<Box<dyn AudioSink>> = None;
    if hello.mic {
        let p = platform.clone();
        match tokio::task::spawn_blocking(move || p.mic()).await? {
            Ok(out) => {
                logging::info(format!("microphone: playing {}'s microphone", hello.client_name));
                mic_out = Some(out);
            }
            Err(e) => {
                logging::info(format!("microphone: {e:#}"));
                write_msg(&mut send, &HostMsg::Notice { text: format!("Microphone: {e:#}") }).await?;
            }
        }
    }
    let mut camera_tx: Option<std::sync::mpsc::SyncSender<EncodedFrame>> = None;
    // Whether an app uses the camera, told to a viewer that sends it only then.
    let (want_tx, mut want_rx) = mpsc::unbounded_channel::<bool>();
    if hello.camera {
        let (p, from) = (platform.clone(), hello.client_name.clone());
        match tokio::task::spawn_blocking(move || p.camera(&from)).await? {
            Ok(out) => {
                logging::info(format!("camera: showing {}'s camera", hello.client_name));
                let (tx, rx) = std::sync::mpsc::sync_channel(3);
                let notices = notice_tx.clone();
                let want = hello.camera_on_demand.then(|| want_tx.clone());
                threads.push(
                    std::thread::Builder::new()
                        .name("camera".into())
                        .spawn(move || show_camera(rx, out, notices, want))?,
                );
                camera_tx = Some(tx);
            }
            Err(e) => {
                logging::info(format!("camera: {e:#}"));
                write_msg(&mut send, &HostMsg::Notice { text: format!("Camera: {e:#}") }).await?;
                if hello.camera_on_demand {
                    write_msg(&mut send, &HostMsg::CameraWanted { on: false }).await?;
                }
            }
        }
    }
    drop(want_tx);
    // The clipboard's text, both ways: copies here go out as messages, the viewer's copies come
    // in through `clip_in`.
    let (clip_out, mut clip_out_rx) = mpsc::unbounded_channel::<String>();
    let mut clip_in: Option<std::sync::mpsc::Sender<String>> = None;
    if hello.clipboard
        && let Some(open) = platform.clipboard()
    {
        let (tx, rx) = std::sync::mpsc::channel();
        threads.push(
            std::thread::Builder::new()
                .name("clipboard".into())
                .spawn(move || crate::clipboard::run(open, clip_out, rx))?,
        );
        clip_in = Some(tx);
    } else {
        drop(clip_out);
    }
    let mut datagram_task = None;
    if mic_out.is_some() || camera_tx.is_some() {
        let (conn, tag) = (conn.clone(), hello.stream_tag);
        let mic_name = mic_out.as_ref().map(|m| m.name());
        let notices = notice_tx.clone();
        datagram_task = Some(tokio::spawn(async move {
            let mut camera = Reassembler::new().with_stream(tag);
            let mut report = MicReport::new(mic_name);
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            tick.tick().await;
            loop {
                tokio::select! {
                    dg = conn.read_datagram() => {
                        let Ok(dg) = dg else { break };
                        if lanes_proto::audio::is_audio(&dg) {
                            if let Some(out) = mic_out.as_mut()
                                && let Some((t, _, samples)) = lanes_proto::audio::parse(&dg)
                                && t == tag
                            {
                                report.heard(&samples);
                                out.play(&samples);
                            }
                        } else if peek_desktop(&dg) == Some(CAMERA)
                            && let Some(tx) = &camera_tx
                        {
                            if let Ok(Some(frame)) = camera.push(&dg)
                                && tx.try_send(frame).is_err()
                            {
                                camera.resync(); // the decoder is behind: wait for the next keyframe
                            }
                            let _ = camera.take_keyframe_request(); // one comes every second anyway
                        }
                    }
                    _ = tick.tick() => {
                        if let Some(line) = report.every_5s() {
                            logging::info(&line.text);
                            if line.tell_viewer {
                                let _ = notices.send(line.text);
                            }
                        }
                    }
                }
            }
        }));
    }

    // Client messages arrive through a channel: reading a message isn't safe to interrupt, and
    // the loop also sends the streams' stats.
    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        loop {
            let m = read_msg::<ClientMsg>(&mut recv).await;
            let last = !matches!(m, Ok(Some(_)));
            if msg_tx.send(m).is_err() || last {
                break;
            }
        }
    });

    // Control loop: input, keyframe requests, pings, stats.
    let injector: Arc<Mutex<Box<dyn InputInjector>>> = Arc::new(Mutex::new(platform.input()));
    let mut last_desktop = 1u8;
    let result = loop {
        let msg = tokio::select! {
            m = msg_rx.recv() => match m {
                Some(m) => m,
                None => break Ok(()),
            },
            Some(s) = stats_rx.recv() => {
                write_msg(&mut send, &HostMsg::Stats(s)).await?;
                continue;
            }
            Some(text) = notice_rx.recv() => {
                write_msg(&mut send, &HostMsg::Notice { text }).await?;
                continue;
            }
            Some(text) = clip_out_rx.recv() => {
                logging::info(format!("clipboard: {} characters to {}", text.chars().count(), hello.client_name));
                write_msg(&mut send, &HostMsg::Clipboard { text }).await?;
                continue;
            }
            Some(on) = want_rx.recv() => {
                write_msg(&mut send, &HostMsg::CameraWanted { on }).await?;
                continue;
            }
            _ = conn.closed() => break Ok(()),
        };
        match msg {
            Ok(Some(ClientMsg::Input(ev))) => {
                if let InputEvent::MouseMove { desktop, .. } = ev {
                    last_desktop = desktop;
                }
                let display = displays.get(&last_desktop).copied();
                injector.lock().expect("lock").inject(&ev, display);
            }
            Ok(Some(ClientMsg::RequestKeyframe { desktop })) => {
                if let Some(f) = key_flags.get(&desktop) {
                    f.store(true, Ordering::Relaxed);
                }
            }
            Ok(Some(ClientMsg::Ping { client_time_us })) => {
                write_msg(&mut send, &HostMsg::Pong { client_time_us }).await?
            }
            Ok(Some(ClientMsg::Clipboard { text })) => {
                if let Some(tx) = &clip_in {
                    logging::info(format!("clipboard: {} characters from {}", text.chars().count(), hello.client_name));
                    let _ = tx.send(text);
                }
            }
            Ok(Some(ClientMsg::Hello(_))) => break Err(anyhow::anyhow!("unexpected second hello")),
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };

    stop.store(true, Ordering::Relaxed);
    drop(clip_in); // ends the clipboard thread
    reader.abort();
    if let Some(t) = datagram_task {
        t.abort();
    }
    injector.lock().expect("lock").inject(&InputEvent::ReleaseAll, None);
    for t in threads {
        let _ = tokio::task::spawn_blocking(move || t.join()).await;
    }
    {
        let mut cur = current.lock().expect("lock");
        if cur.as_ref().is_some_and(|c| c.stable_id() == conn.stable_id()) {
            *cur = None;
        }
    }
    notify(HostEvent::Disconnected { client: client_fp });
    logging::info(format!("{} ({remote}) disconnected", hello.client_name));
    result
}

/// Asks the local user to allow a new device. `Ok(None)` = allowed (and remembered),
/// `Ok(Some(reason))` = refused.
async fn pair(
    cfg: &HostConfig,
    conn: &quinn::Connection,
    send: &mut quinn::SendStream,
    client_name: &str,
    client: Fingerprint,
) -> Result<Option<String>> {
    let Some(pairing) = &cfg.pairing else {
        return Ok(Some("this PC does not accept new devices".into()));
    };
    let code = trust::pairing_code(&cfg.identity.fingerprint, &client);
    write_msg(send, &HostMsg::PairingRequired { code }).await?;
    logging::info(format!("pairing request from {client_name}, code {}", trust::format_code(code)));
    let (respond, answer) = oneshot::channel();
    if pairing.send(PairingRequest { client_name: client_name.to_string(), client, code, respond }).is_err() {
        return Ok(Some("this PC does not accept new devices".into()));
    }
    let allowed = tokio::select! {
        a = tokio::time::timeout(PAIRING_TIMEOUT, answer) => matches!(a, Ok(Ok(true))),
        _ = conn.closed() => false,
    };
    if !allowed {
        return Ok(Some("pairing was declined".into()));
    }
    cfg.trust.lock().expect("lock").trust_client(&client, client_name)?;
    logging::info(format!("paired with {client_name}"));
    Ok(None)
}

/// Sends the host's sound in 5 ms packets until the session stops.
fn stream_audio(conn: quinn::Connection, platform: Arc<dyn HostPlatform>, tag: u16, stop: Arc<AtomicBool>) {
    match platform.audio() {
        Ok(source) => {
            logging::info("sound: streaming");
            send_audio(&conn, source, tag, &stop);
        }
        Err(e) => logging::info(format!("sound: {e:#}")),
    }
}

/// Sends sound as `audio` datagrams until `stop`, the connection ends or the source fails (the
/// host's sound; the viewer's microphone).
pub(crate) fn send_audio(conn: &quinn::Connection, mut source: Box<dyn AudioSource>, tag: u16, stop: &AtomicBool) {
    use lanes_proto::audio::{SAMPLES_PER_PACKET, packet};
    let (mut pending, mut seq) = (Vec::<i16>::new(), 0u32);
    while !stop.load(Ordering::Relaxed) && conn.close_reason().is_none() {
        match source.read(Duration::from_millis(100)) {
            Ok(Some(samples)) => pending.extend(samples),
            Ok(None) => continue,
            Err(e) => return logging::warn(format!("sound stopped: {e:#}")),
        }
        let mut sent = 0;
        while pending.len() - sent >= SAMPLES_PER_PACKET {
            let p = packet(tag, seq, &pending[sent..sent + SAMPLES_PER_PACKET]);
            if conn.send_datagram(Bytes::from(p)).is_err() {
                return;
            }
            (seq, sent) = (seq.wrapping_add(1), sent + SAMPLES_PER_PACKET);
        }
        pending.drain(..sent);
    }
}

/// What the viewer is told when its Lanes speaks another protocol than this one.
fn mismatch(host: &str, theirs: u16) -> String {
    if theirs < PROTOCOL_VERSION {
        format!("{host} runs a newer Lanes (protocol {PROTOCOL_VERSION}, this PC {theirs}): update Lanes on this PC")
    } else {
        format!("{host} runs an older Lanes (protocol {PROTOCOL_VERSION}, this PC {theirs}): update Lanes on {host}")
    }
}

/// Decodes the viewer's camera and hands the pictures to the platform's camera.
/// With `want` (the viewer sends its camera only while an app uses it), whether one does is
/// asked every second and changes are sent there.
fn show_camera(
    units: std::sync::mpsc::Receiver<EncodedFrame>,
    mut out: Box<dyn VideoSink>,
    notices: mpsc::UnboundedSender<String>,
    want: Option<mpsc::UnboundedSender<bool>>,
) {
    let mut decoder = match crate::codec::software_decoder(crate::Codec::H264) {
        Ok(d) => d,
        Err(e) => return logging::warn(format!("camera: {e:#}")),
    };
    let (mut shown, mut size, mut since, mut told) = (0u32, (0, 0), Instant::now(), false);
    let mut warned = false;
    let (mut wanted, mut asked) = (None::<bool>, None::<Instant>);
    loop {
        if let Some(tx) = &want
            && asked.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            asked = Some(Instant::now());
            let now = out.wanted().unwrap_or(true);
            if wanted != Some(now) {
                logging::info(if now {
                    format!("camera: an app uses {}: the viewer's camera goes on", out.name())
                } else {
                    format!("camera: no app uses {}: the viewer's camera goes off", out.name())
                });
                wanted = Some(now);
                let _ = tx.send(now);
                // Pictures are reported a few seconds after they're wanted (none come before).
                (shown, since, told) = (0, Instant::now(), !now);
            }
        }
        match units.recv_timeout(Duration::from_millis(250)) {
            Ok(unit) => match decoder.decode(&unit.data) {
                Ok(Some(frame)) => {
                    size = (frame.width, frame.height);
                    out.show(&frame);
                    shown += 1;
                }
                Ok(None) => {}
                Err(e) if !std::mem::replace(&mut warned, true) => logging::warn(format!("camera: {e:#}")),
                Err(_) => {}
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        // Once after a few seconds: where the pictures go, or that none arrive.
        if !told && since.elapsed() >= Duration::from_secs(4) {
            told = true;
            let fps = shown as f32 / since.elapsed().as_secs_f32();
            let text = if shown == 0 {
                format!("Camera: no pictures arrive (for {})", out.name())
            } else {
                format!("Camera: {}x{} at {fps:.0} fps into {}", size.0, size.1, out.name())
            };
            logging::info(&text);
            let _ = notices.send(text);
            (shown, since) = (0, Instant::now());
        }
    }
}

/// How the viewer's microphone sounds here, checked every few seconds. Every change between
/// silence and sound goes to the log. The viewer only hears about problems: no sound arriving at
/// all, or nothing but silence since it started (muted).
struct MicReport {
    name: Option<String>,
    samples: usize,
    peak: i16,
    /// What was logged last: Some(true) sound, Some(false) silence or nothing.
    said: Option<bool>,
    /// Whether any sound has arrived yet.
    ever_heard: bool,
}

/// A line for the log, and whether the viewer should see it too.
struct MicLine {
    text: String,
    tell_viewer: bool,
}

impl MicReport {
    fn new(name: Option<String>) -> Self {
        Self { name, samples: 0, peak: 0, said: None, ever_heard: false }
    }

    fn heard(&mut self, samples: &[i16]) {
        self.samples += samples.len();
        self.peak = samples.iter().fold(self.peak, |p, &s| p.max(s.saturating_abs()));
    }

    fn every_5s(&mut self) -> Option<MicLine> {
        let name = self.name.clone()?;
        let (samples, peak) = (std::mem::take(&mut self.samples), std::mem::take(&mut self.peak));
        let sound = peak > 64; // about −54 dBFS
        let line = if samples == 0 {
            (self.said != Some(false))
                .then(|| MicLine { text: format!("Microphone: nothing arrives (for {name})"), tell_viewer: true })
        } else if sound {
            let db = 20.0 * (peak as f32 / i16::MAX as f32).log10();
            (self.said != Some(true)).then(|| MicLine {
                text: format!("Microphone: you're heard in {name} (peak {db:.0} dB)"),
                tell_viewer: false,
            })
        } else {
            (self.said != Some(false)).then(|| MicLine {
                text: format!("Microphone: only silence arrives in {name} (muted?)"),
                tell_viewer: !self.ever_heard,
            })
        };
        self.ever_heard |= samples > 0 && sound;
        if line.is_some() {
            self.said = Some(samples > 0 && sound);
        }
        line
    }
}

/// What one streaming thread works with.
struct Lane {
    req: DesktopRequest,
    stream_tag: u16,
    keyframe_wanted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    stats: mpsc::UnboundedSender<StreamStats>,
}

/// Capture → encode → packetize → send, as frames arrive (at most the requested fps).
fn stream_desktop(
    conn: quinn::Connection,
    mut capturer: Box<dyn Capturer>,
    mut encoder: Box<dyn VideoEncoder>,
    lane: Lane,
) {
    if let Err(e) = stream_loop(&conn, capturer.as_mut(), encoder.as_mut(), &lane) {
        logging::error(format!("desktop {}: {e:#}", lane.req.desktop));
    }
}

fn stream_loop(
    conn: &quinn::Connection,
    capturer: &mut dyn Capturer,
    encoder: &mut dyn VideoEncoder,
    lane: &Lane,
) -> Result<()> {
    let Lane { req, stream_tag, keyframe_wanted, stop, .. } = lane;
    let stream_tag = *stream_tag;
    let (w, h) = capturer.size();
    let fps = req.fps.clamp(1, MAX_FPS);
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    logging::info(format!(
        "desktop {}: {w}x{h} at up to {fps} fps, {} with {}",
        req.desktop,
        encoder.codec().name(),
        encoder.name()
    ));
    let mut packetizer = Packetizer::new(req.desktop, DEFAULT_FEC_GROUP).with_stream(stream_tag);
    let sent = Arc::new(Mutex::new(Sent::default()));
    // An encoder that works on several frames at once: its frames go out from their own thread
    // the moment each is done, while this loop already hands over the next one.
    let failed = Arc::new(Mutex::new(None::<String>));
    if let Some(finished) = encoder.finished() {
        let (conn, sent, failed) = (conn.clone(), sent.clone(), failed.clone());
        let mut packetizer = Packetizer::new(req.desktop, DEFAULT_FEC_GROUP).with_stream(stream_tag);
        std::thread::Builder::new().name(format!("lanes-send-{}", req.desktop)).spawn(move || {
            // Ends when the encoder goes (its sender with it) or the connection does.
            for f in finished {
                let problem = match f.unit {
                    Ok(None) => continue,
                    Ok(Some(unit)) => match send_unit(&conn, &mut packetizer, &unit) {
                        Ok(true) => {
                            sent.lock().unwrap_or_else(|e| e.into_inner()).add(unit.data.len(), f.took);
                            continue;
                        }
                        Ok(false) => return,
                        Err(e) => format!("{e:#}"),
                    },
                    Err(e) => e,
                };
                *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(problem);
                return;
            }
        })?;
    }
    let mut last = None;
    // Frames are encoded the moment they arrive; only a frame that comes sooner than the
    // requested rate allows waits (the capture is capped to that rate, so that's rare), and then
    // the newest one is taken after the wait.
    let min_gap = interval.mul_f32(0.85);
    let mut last_sent: Option<Instant> = None;
    let mut window = Instant::now();

    while !stop.load(Ordering::Relaxed) && conn.close_reason().is_none() {
        if let Some(e) = failed.lock().unwrap_or_else(|e| e.into_inner()).take() {
            anyhow::bail!(e);
        }
        let captured = capturer.capture(interval)?;
        let force_key = keyframe_wanted.swap(false, Ordering::Relaxed);
        if let Some(f) = captured {
            last = Some(f);
        } else if !force_key {
            encoder.idle(); // screen unchanged: send nothing (but what the encoder holds)
            continue;
        }
        if let Some(early) = last_sent.map(|t| t + min_gap).filter(|t| *t > Instant::now()) {
            std::thread::sleep(early - Instant::now());
            if let Some(newer) = capturer.capture(Duration::ZERO)? {
                last = Some(newer);
            }
        }
        let Some(frame) = last.as_ref() else { continue };
        last_sent = Some(Instant::now());

        let started = Instant::now();
        let unit = encoder.encode(frame, force_key)?;
        let took = started.elapsed();
        if let Some(unit) = unit {
            if !send_unit(conn, &mut packetizer, &unit)? {
                return Ok(()); // connection gone
            }
            sent.lock().unwrap_or_else(|e| e.into_inner()).add(unit.data.len(), took);
        }
        report(capturer, encoder, lane, &sent, &mut window, (w, h));
    }
    Ok(())
}

/// Frames sent since the last report.
#[derive(Default)]
struct Sent {
    frames: u32,
    bytes: usize,
    encode_time: Duration,
}

impl Sent {
    fn add(&mut self, bytes: usize, took: Duration) {
        self.frames += 1;
        self.bytes += bytes;
        self.encode_time += took;
    }
}

/// One frame as datagrams. False if the connection is gone.
fn send_unit(conn: &quinn::Connection, packetizer: &mut Packetizer, unit: &crate::codec::EncodedUnit) -> Result<bool> {
    let max = conn.max_datagram_size().context("peer does not accept datagrams")?;
    for dg in packetizer.packetize(&unit.data, unit.keyframe, max)? {
        if conn.send_datagram(Bytes::from(dg)).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Every 3 seconds: the lane's frame rate, bandwidth and encode time, to the log and the viewer.
fn report(
    capturer: &mut dyn Capturer,
    encoder: &dyn VideoEncoder,
    lane: &Lane,
    sent: &Mutex<Sent>,
    window: &mut Instant,
    (w, h): (u32, u32),
) {
    if window.elapsed() < Duration::from_secs(3) {
        return;
    }
    let secs = window.elapsed().as_secs_f32();
    let Sent { frames, bytes, encode_time } = std::mem::take(&mut *sent.lock().unwrap_or_else(|e| e.into_inner()));
    *window = Instant::now();
    let delivered = capturer.delivered();
    let encode_us = encode_time.as_micros() as u32 / frames.max(1);
    let desktop = lane.req.desktop;
    logging::info(format!(
        "desktop {desktop}: {:.0} fps ({} captured), {:.1} Mbit/s, encode {:.1} ms ({w}x{h})",
        frames as f32 / secs,
        delivered.map_or("?".into(), |d| format!("{:.0}", d as f32 / secs)),
        bytes as f32 * 8.0 / secs / 1e6,
        encode_us as f32 / 1000.0
    ));
    let _ = lane.stats.send(StreamStats {
        desktop,
        fps_x10: (frames as f32 * 10.0 / secs) as u32,
        captured_fps_x10: delivered.map_or(0, |d| (d as f32 * 10.0 / secs) as u32),
        encode_us,
        width: w,
        height: h,
        encoder: encoder.name().to_string(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tells(r: &mut MicReport, samples: &[i16]) -> Option<bool> {
        r.heard(samples);
        r.every_5s().map(|l| l.tell_viewer)
    }

    #[test]
    fn mic_report_only_tells_the_viewer_about_problems() {
        let (loud, quiet) = ([4000i16; 480], [0i16; 480]);
        let mut r = MicReport::new(Some("BlackHole 2ch".into()));
        assert_eq!(tells(&mut r, &quiet), Some(true), "silence from the start: muted?");
        assert_eq!(tells(&mut r, &loud), Some(false), "talking is logged, not shown");
        assert_eq!(tells(&mut r, &loud), None);
        assert_eq!(tells(&mut r, &quiet), Some(false), "a pause after talking is not a problem");
        assert_eq!(tells(&mut r, &loud), Some(false));
        assert_eq!(tells(&mut r, &[]), Some(true), "nothing arriving is");
    }
}

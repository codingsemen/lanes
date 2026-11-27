//! Host side: accept a client, stream its desktops, inject its input.
//!
//! One client session at a time; a new authenticated client replaces the previous one
//! (you switch from laptop to tablet without disconnecting by hand).

use crate::codec::H264Encoder;
use crate::media::{Capturer, HostPlatform, InputInjector};
use crate::net::{self, read_msg, write_msg};
use crate::trust::{self, Fingerprint, Identity, TrustStore};
use crate::{DesktopInfo, DesktopRequest, InputEvent, Welcome};
use anyhow::{Context, Result};
use bytes::Bytes;
use lanes_core::logging;
use lanes_proto::msg::{ClientMsg, HostMsg, PROTOCOL_VERSION};
use lanes_proto::video::{DEFAULT_FEC_GROUP, Packetizer};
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
    /// Pin the socket to the LAN adapter (see `lan::pin_to_lan`). Off for same-machine tests:
    /// a pinned socket can't talk to 127.0.0.1.
    pub pin_to_lan: bool,
}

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

async fn session(
    conn: quinn::Connection,
    cfg: Arc<HostConfig>,
    platform: Arc<dyn HostPlatform>,
    current: Arc<Mutex<Option<quinn::Connection>>>,
) -> Result<()> {
    let remote = conn.remote_address();
    let (mut send, mut recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi()).await.context("client sent no hello")??;
    let Some(ClientMsg::Hello(hello)) = read_msg::<ClientMsg>(&mut recv).await? else {
        anyhow::bail!("expected hello");
    };

    let reject = |reason: &str| HostMsg::Rejected { reason: reason.to_string() };
    if hello.protocol != PROTOCOL_VERSION {
        write_msg(
            &mut send,
            &reject(&format!("protocol {} not supported (host speaks {PROTOCOL_VERSION})", hello.protocol)),
        )
        .await?;
        let _ = send.finish();
        anyhow::bail!("protocol mismatch");
    }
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
    if let Some(old) = current.lock().expect("lock").replace(conn.clone()) {
        old.close(1u32.into(), b"replaced by a new session");
    }

    // Open every requested display.
    let mut desktops = Vec::new();
    let mut infos = Vec::new();
    for req in &hello.desktops {
        let p = platform.clone();
        let display = req.source_display;
        match tokio::task::spawn_blocking(move || p.open_display(display)).await? {
            Ok(cap) => {
                let (w, h) = cap.size();
                infos.push(DesktopInfo { desktop: req.desktop, width: w & !1, height: h & !1, fps: req.fps });
                desktops.push((req.clone(), cap));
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
    for (req, cap) in desktops {
        let flag = Arc::new(AtomicBool::new(false));
        key_flags.insert(req.desktop, flag.clone());
        displays.insert(req.desktop, req.source_display);
        let (conn, stop) = (conn.clone(), stop.clone());
        threads.push(
            std::thread::Builder::new()
                .name(format!("stream-{}", req.desktop))
                .spawn(move || stream_desktop(conn, cap, req, flag, stop))?,
        );
    }

    // Control loop: input, keyframe requests, pings.
    let injector: Arc<Mutex<Box<dyn InputInjector>>> = Arc::new(Mutex::new(platform.input()));
    let mut last_desktop = 1u8;
    let result = loop {
        let msg = tokio::select! {
            m = read_msg::<ClientMsg>(&mut recv) => m,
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
            Ok(Some(ClientMsg::Hello(_))) => break Err(anyhow::anyhow!("unexpected second hello")),
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };

    stop.store(true, Ordering::Relaxed);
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

/// Capture → encode → packetize → send, paced to the requested fps.
fn stream_desktop(
    conn: quinn::Connection,
    mut capturer: Box<dyn Capturer>,
    req: DesktopRequest,
    keyframe_wanted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    if let Err(e) = stream_loop(&conn, capturer.as_mut(), &req, &keyframe_wanted, &stop) {
        logging::error(format!("desktop {}: {e:#}", req.desktop));
    }
}

fn stream_loop(
    conn: &quinn::Connection,
    capturer: &mut dyn Capturer,
    req: &DesktopRequest,
    keyframe_wanted: &AtomicBool,
    stop: &AtomicBool,
) -> Result<()> {
    let (w, h) = capturer.size();
    let fps = req.fps.clamp(1, 240);
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut encoder = H264Encoder::new(w, h, fps, req.bitrate_kbps)?;
    let mut packetizer = Packetizer::new(req.desktop, DEFAULT_FEC_GROUP);
    let mut last = None;
    let mut next_tick = Instant::now();
    let (mut frames, mut bytes, mut window) = (0u32, 0usize, Instant::now());

    while !stop.load(Ordering::Relaxed) && conn.close_reason().is_none() {
        let captured = capturer.capture(interval)?;
        let force_key = keyframe_wanted.swap(false, Ordering::Relaxed);
        if let Some(f) = captured {
            last = Some(f);
        } else if !force_key {
            continue; // screen unchanged: send nothing
        }
        let Some(frame) = last.as_ref() else { continue };

        let now = Instant::now();
        if now < next_tick {
            std::thread::sleep(next_tick - now);
        }
        next_tick = next_tick.max(now) + interval;

        let Some(unit) = encoder.encode(frame, force_key)? else { continue };
        let max = conn.max_datagram_size().context("peer does not accept datagrams")?;
        for dg in packetizer.packetize(&unit.data, unit.keyframe, max)? {
            if conn.send_datagram(Bytes::from(dg)).is_err() {
                return Ok(()); // connection gone
            }
        }
        frames += 1;
        bytes += unit.data.len();
        if window.elapsed() >= Duration::from_secs(5) {
            let secs = window.elapsed().as_secs_f32();
            logging::info(format!(
                "desktop {}: {:.0} fps, {:.1} Mbit/s",
                req.desktop,
                frames as f32 / secs,
                bytes as f32 * 8.0 / secs / 1e6
            ));
            (frames, bytes, window) = (0, 0, Instant::now());
        }
    }
    Ok(())
}

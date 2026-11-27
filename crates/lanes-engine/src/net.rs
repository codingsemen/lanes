//! QUIC endpoint configuration and control-stream framing.

use crate::trust::{AnyClientCert, Fingerprint, Identity, PinVerifier};
use anyhow::{Context, Result};
use lanes_proto::msg;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{IdleTimeout, RecvStream, SendStream, TransportConfig};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const ALPN: &[u8] = b"lanes/2";
/// A connection a host opens to a PC that wants to view it but can't reach it (the host is
/// behind a VPN or firewall that only lets its own outgoing connections through). The PC starts
/// sessions over it as if it had connected itself.
pub const ALPN_STANDBY: &[u8] = b"lanes/2-standby";
pub const SERVER_NAME: &str = "lanes";

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn transport() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.max_idle_timeout(Some(IdleTimeout::try_from(Duration::from_secs(6)).expect("valid timeout")))
        .keep_alive_interval(Some(Duration::from_secs(1)))
        // LAN: start with near-Ethernet packets instead of the internet-safe 1200 bytes.
        .initial_mtu(1400)
        .datagram_receive_buffer_size(Some(16 * 1024 * 1024))
        .datagram_send_buffer_size(16 * 1024 * 1024)
        .congestion_controller_factory(Arc::new(LanWindow));
    Arc::new(t)
}

/// Congestion control for a local network: a fixed, generous window.
///
/// Internet-style controllers start small and grow (slow start), shrink again after an idle
/// pause or a burst loss, and start over after "persistent congestion". For a video stream on a
/// LAN that shows up as a laggy picture after connecting that slowly gets better. The encoder's
/// bitrate already bounds what is sent, and Lanes only talks to the local network.
#[derive(Clone, Copy)]
struct LanWindow;

const LAN_WINDOW: u64 = 32 * 1024 * 1024;

impl quinn::congestion::Controller for LanWindow {
    fn on_congestion_event(&mut self, _now: Instant, _sent: Instant, _persistent: bool, _lost_bytes: u64) {}
    fn on_mtu_update(&mut self, _new_mtu: u16) {}
    fn window(&self) -> u64 {
        LAN_WINDOW
    }
    fn clone_box(&self) -> Box<dyn quinn::congestion::Controller> {
        Box::new(*self)
    }
    fn initial_window(&self) -> u64 {
        LAN_WINDOW
    }
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
}

impl quinn::congestion::ControllerFactory for LanWindow {
    fn build(self: Arc<Self>, _now: Instant, _mtu: u16) -> Box<dyn quinn::congestion::Controller> {
        Box::new(LanWindow)
    }
}

pub fn server_config(identity: &Identity) -> Result<quinn::ServerConfig> {
    let provider = provider();
    let verifier = AnyClientCert::new(&provider);
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert.clone()], identity.private_key())?;
    tls.alpn_protocols = vec![ALPN.to_vec(), ALPN_STANDBY.to_vec()];
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport());
    Ok(cfg)
}

pub fn client_config(identity: &Identity, pinned: Option<Fingerprint>) -> Result<quinn::ClientConfig> {
    client_config_for(identity, pinned, ALPN)
}

pub fn client_config_for(identity: &Identity, pinned: Option<Fingerprint>, alpn: &[u8]) -> Result<quinn::ClientConfig> {
    let provider = provider();
    let verifier = PinVerifier::new(pinned, &provider);
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.cert.clone()], identity.private_key())?;
    tls.alpn_protocols = vec![alpn.to_vec()];
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport());
    Ok(cfg)
}

/// The protocol the peer chose (`ALPN` or `ALPN_STANDBY`).
pub fn alpn(conn: &quinn::Connection) -> Option<Vec<u8>> {
    conn.handshake_data()?.downcast::<quinn::crypto::rustls::HandshakeData>().ok()?.protocol
}

pub async fn write_msg<T: Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    send.write_all(&msg::encode(msg)).await.context("sending control message")
}

/// `Ok(None)` when the peer closed the stream cleanly.
pub async fn read_msg<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<Option<T>> {
    let mut prefix = [0u8; 4];
    match recv.read_exact(&mut prefix).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e).context("reading control message"),
    }
    let mut body = vec![0u8; msg::body_len(prefix)?];
    recv.read_exact(&mut body).await.context("reading control message")?;
    Ok(Some(msg::decode(&body)?))
}

pub fn now_us() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0)
}

//! Who is who on the LAN.
//!
//! - Every PC has a self-signed certificate (its identity), created on first use. Both ends of a
//!   connection present theirs (mutual TLS), so each side knows the other's fingerprint.
//! - The first connection between two PCs needs **pairing**: the host asks its user to allow the
//!   new device and both sides show the same 6-digit code derived from both certificates, so a
//!   man in the middle would show a different code.
//! - The viewing PC confirms a PC it never connected to with the same code, so a device that
//!   calls itself like a paired PC (and skips asking its own user) gets nothing.
//! - Paired devices are remembered in `trusted.json` and connect without asking again.

use anyhow::{Context, Result, bail};
use ring::digest;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Fingerprint = [u8; 32];

pub fn fingerprint(cert_der: &[u8]) -> Fingerprint {
    digest::digest(&digest::SHA256, cert_der).as_ref().try_into().expect("sha256 is 32 bytes")
}

/// `AB12:CD34:EF56:7890` (first 8 bytes) for humans and logs.
pub fn short_fingerprint(fp: &Fingerprint) -> String {
    fp[..8].chunks(2).map(|c| format!("{:02X}{:02X}", c[0], c[1])).collect::<Vec<_>>().join(":")
}

pub fn hex(fp: &Fingerprint) -> String {
    fp.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Fingerprint> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// 6-digit confirmation code both sides display during pairing.
pub fn pairing_code(host: &Fingerprint, client: &Fingerprint) -> u32 {
    let mut ctx = digest::Context::new(&digest::SHA256);
    ctx.update(b"lanes-pairing-v1");
    ctx.update(host);
    ctx.update(client);
    let d = ctx.finish();
    u32::from_be_bytes(d.as_ref()[..4].try_into().expect("4 bytes")) % 1_000_000
}

/// `482 913`
pub fn format_code(code: u32) -> String {
    format!("{:03} {:03}", code / 1000, code % 1000)
}

pub struct Identity {
    pub cert: CertificateDer<'static>,
    pub key: PrivatePkcs8KeyDer<'static>,
    pub fingerprint: Fingerprint,
}

impl Clone for Identity {
    fn clone(&self) -> Self {
        Self { cert: self.cert.clone(), key: self.key.clone_key(), fingerprint: self.fingerprint }
    }
}

impl Identity {
    /// Loads `identity.cert.der` / `identity.key.der` from `dir`, creating them if missing.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        let (cert_path, key_path) = (dir.join("identity.cert.der"), dir.join("identity.key.der"));
        if let (Ok(cert), Ok(key)) = (fs::read(&cert_path), fs::read(&key_path)) {
            return Ok(Self::from_der(cert, key));
        }
        fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        let generated = rcgen::generate_simple_self_signed(vec!["lanes".to_string()])?;
        let cert = generated.cert.der().to_vec();
        let key = generated.signing_key.serialize_der();
        fs::write(&key_path, &key).with_context(|| key_path.display().to_string())?;
        fs::write(&cert_path, &cert).with_context(|| cert_path.display().to_string())?;
        Ok(Self::from_der(cert, key))
    }

    fn from_der(cert: Vec<u8>, key: Vec<u8>) -> Self {
        let fingerprint = fingerprint(&cert);
        Self { cert: CertificateDer::from(cert), key: PrivatePkcs8KeyDer::from(key), fingerprint }
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    pub name: String,
    /// Last address it was reached at (`ip:port`).
    pub address: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientEntry {
    pub name: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct TrustData {
    /// PCs this PC may connect to.
    hosts: BTreeMap<String, HostEntry>,
    /// PCs allowed to connect to this PC.
    clients: BTreeMap<String, ClientEntry>,
}

/// A paired device as shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    pub fingerprint: Fingerprint,
    pub name: String,
    /// This PC can connect to it.
    pub can_connect_to: bool,
    /// It can connect to this PC.
    pub can_connect_here: bool,
}

pub struct TrustStore {
    path: PathBuf,
    data: TrustData,
}

impl TrustStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let data = match fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).with_context(|| path.display().to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => TrustData::default(),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        Ok(Self { path, data })
    }

    pub fn shared(path: PathBuf) -> Result<Arc<std::sync::Mutex<Self>>> {
        Ok(Arc::new(std::sync::Mutex::new(Self::load(path)?)))
    }

    fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&self.data)?)?;
        fs::rename(&tmp, &self.path).with_context(|| self.path.display().to_string())
    }

    pub fn host(&self, fp: &Fingerprint) -> Option<&HostEntry> {
        self.data.hosts.get(&hex(fp))
    }

    pub fn host_by_address(&self, address: &str) -> Option<Fingerprint> {
        self.data.hosts.iter().find(|(_, h)| h.address == address).and_then(|(k, _)| from_hex(k))
    }

    pub fn trust_host(&mut self, fp: &Fingerprint, name: &str, address: &str) -> Result<()> {
        let entry = HostEntry { name: name.to_string(), address: address.to_string() };
        if self.data.hosts.get(&hex(fp)) != Some(&entry) {
            self.data.hosts.insert(hex(fp), entry);
            self.save()?;
        }
        Ok(())
    }

    pub fn is_client_trusted(&self, fp: &Fingerprint) -> bool {
        self.data.clients.contains_key(&hex(fp))
    }

    pub fn trust_client(&mut self, fp: &Fingerprint, name: &str) -> Result<()> {
        let entry = ClientEntry { name: name.to_string() };
        if self.data.clients.get(&hex(fp)) != Some(&entry) {
            self.data.clients.insert(hex(fp), entry);
            self.save()?;
        }
        Ok(())
    }

    /// Removes the device in both directions. Returns whether anything was removed.
    pub fn forget(&mut self, fp: &Fingerprint) -> Result<bool> {
        let k = hex(fp);
        let removed = self.data.hosts.remove(&k).is_some() | self.data.clients.remove(&k).is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn devices(&self) -> Vec<TrustedDevice> {
        let mut out: BTreeMap<String, TrustedDevice> = BTreeMap::new();
        for (k, h) in &self.data.hosts {
            if let Some(fp) = from_hex(k) {
                out.insert(
                    k.clone(),
                    TrustedDevice {
                        fingerprint: fp,
                        name: h.name.clone(),
                        can_connect_to: true,
                        can_connect_here: false,
                    },
                );
            }
        }
        for (k, c) in &self.data.clients {
            if let Some(fp) = from_hex(k) {
                out.entry(k.clone())
                    .or_insert(TrustedDevice {
                        fingerprint: fp,
                        name: c.name.clone(),
                        can_connect_to: false,
                        can_connect_here: false,
                    })
                    .can_connect_here = true;
            }
        }
        let mut v: Vec<_> = out.into_values().collect();
        v.sort_by_key(|d| d.name.to_lowercase());
        v
    }
}

/// Client side: accepts exactly the expected host certificate, or any when none is known yet
/// (pairing then happens on the host). TLS signatures are always verified.
#[derive(Debug)]
pub struct PinVerifier {
    pinned: Option<Fingerprint>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PinVerifier {
    pub fn new(pinned: Option<Fingerprint>, provider: &CryptoProvider) -> Arc<Self> {
        Arc::new(Self { pinned, algorithms: provider.signature_verification_algorithms })
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.pinned {
            Some(p) if p != fingerprint(end_entity) => Err(rustls::Error::General(
                "this PC's certificate changed since you paired (remove it from trusted devices to pair again)".into(),
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Host side: every client must present a certificate (and prove its key); whether it is
/// trusted is decided after the handshake by fingerprint.
#[derive(Debug)]
pub struct AnyClientCert {
    algorithms: WebPkiSupportedAlgorithms,
}

impl AnyClientCert {
    pub fn new(provider: &CryptoProvider) -> Arc<Self> {
        Arc::new(Self { algorithms: provider.signature_verification_algorithms })
    }
}

impl ClientCertVerifier for AnyClientCert {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Fingerprint of the certificate the other side presented.
pub fn peer_fingerprint(conn: &quinn::Connection) -> Result<Fingerprint> {
    let certs = conn
        .peer_identity()
        .and_then(|any| any.downcast::<Vec<CertificateDer<'static>>>().ok())
        .context("peer presented no certificate")?;
    match certs.first() {
        Some(c) => Ok(fingerprint(c)),
        None => bail!("peer presented an empty certificate chain"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lanes-trust-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn pairing_code_depends_on_both_sides_and_order() {
        let (a, b, c) = ([1u8; 32], [2u8; 32], [3u8; 32]);
        let code = pairing_code(&a, &b);
        assert!(code < 1_000_000);
        assert_eq!(code, pairing_code(&a, &b), "deterministic");
        assert_ne!(code, pairing_code(&a, &c));
        assert_ne!(code, pairing_code(&b, &a));
        assert_eq!(format_code(4_913), "004 913");
    }

    #[test]
    fn identity_is_created_once_and_reloaded() {
        let dir = temp("identity");
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(short_fingerprint(&a.fingerprint).len(), 19);
        assert_eq!(from_hex(&hex(&a.fingerprint)), Some(a.fingerprint));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trust_store_round_trip_and_forget() {
        let dir = temp("store");
        let path = dir.join("trusted.json");
        let mut t = TrustStore::load(path.clone()).unwrap();
        t.trust_host(&[1; 32], "PC", "10.0.0.2:47800").unwrap();
        t.trust_client(&[1; 32], "PC").unwrap();
        t.trust_client(&[2; 32], "Laptop").unwrap();

        let t = TrustStore::load(path.clone()).unwrap();
        assert_eq!(t.host_by_address("10.0.0.2:47800"), Some([1; 32]));
        assert!(t.is_client_trusted(&[2; 32]));
        let devices = t.devices();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "Laptop");
        assert!(devices[1].can_connect_to && devices[1].can_connect_here);

        let mut t = t;
        assert!(t.forget(&[1; 32]).unwrap());
        assert!(!t.forget(&[1; 32]).unwrap());
        let t = TrustStore::load(path).unwrap();
        assert!(t.host(&[1; 32]).is_none() && !t.is_client_trusted(&[1; 32]));
        let _ = fs::remove_dir_all(&dir);
    }
}

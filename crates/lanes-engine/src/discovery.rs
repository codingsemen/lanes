//! Finding other PCs running Lanes on the LAN.
//!
//! Every running app sends a small JSON beacon to UDP port 47801 on every local network
//! (directed broadcast per interface, plus 255.255.255.255) every 1.5 s and whenever its state
//! changes. A starting app asks everyone to answer right away (`query`), and a quitting app says
//! goodbye (`bye`) so it disappears immediately. Peers not heard from for 5 s are dropped.
//!
//! Some networks drop broadcasts in one direction (Wi-Fi access points often don't pass them on
//! to wireless clients). So every PC we've heard from also gets our beacons directly: if either
//! side's broadcasts get through, both see each other. Addresses in `direct` (remembered PCs,
//! PCs on another subnet) are asked directly all the time, with `query` set so they answer. That
//! also works for a Mac behind a VPN that drops what it didn't ask for: the answers are replies.
//!
//! The beacon carries the PC's certificate fingerprint; connecting pins it, so a spoofed beacon
//! can't impersonate a paired PC.

use crate::trust::{Fingerprint, from_hex, hex};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::watch;

const APP: &str = "lanes/1";
pub const ANNOUNCE_EVERY: Duration = Duration::from_millis(1500);
pub const PEER_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Beacon {
    app: String,
    id: String,
    name: String,
    port: u16,
    sharing: bool,
    version: String,
    /// "windows", "macos", … (empty from older versions).
    #[serde(default)]
    os: String,
    #[serde(default)]
    query: bool,
    #[serde(default)]
    bye: bool,
    /// The most frames per second it sends (older versions: `BASE_FPS`).
    #[serde(default = "base_fps")]
    top_fps: u32,
}

fn base_fps() -> u32 {
    lanes_core::settings::BASE_FPS
}

/// What this PC tells the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub name: String,
    /// QUIC port for connections.
    pub port: u16,
    pub sharing: bool,
    /// The most frames per second this PC sends (`HostSettings::top_fps`).
    pub top_fps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: Fingerprint,
    pub name: String,
    /// Where to connect (sender IP + its QUIC port).
    pub address: SocketAddr,
    pub sharing: bool,
    pub version: String,
    /// "windows", "macos", … (empty if its Lanes is older).
    pub os: String,
    /// The most frames per second it sends.
    pub top_fps: u32,
    pub last_seen: Instant,
    /// Where its beacons come from (its discovery socket), for answering directly.
    pub discovery: SocketAddr,
}

pub type PeerTable = Arc<Mutex<BTreeMap<Fingerprint, Peer>>>;

/// Peers sorted by name.
pub fn snapshot(table: &PeerTable) -> Vec<Peer> {
    let mut v: Vec<Peer> = table.lock().expect("lock").values().cloned().collect();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
    v
}

/// Where beacons go.
#[derive(Debug, Clone)]
pub enum Targets {
    /// All local IPv4 networks on this port (normal operation).
    Broadcast { port: u16 },
    /// Fixed addresses (tests, or a peer on another subnet).
    Fixed(Vec<SocketAddr>),
}

/// UDP socket for discovery: shared port, broadcast allowed, pinned to the LAN adapter.
pub fn bind(addr: SocketAddr) -> std::io::Result<StdUdpSocket> {
    bind_with(addr, true)
}

/// Like `bind`; `pin = false` leaves the choice of adapter to the routing table (for comparing
/// the two in the network check).
pub fn bind_with(addr: SocketAddr, pin: bool) -> std::io::Result<StdUdpSocket> {
    let s = crate::lan::udp_socket(addr, pin)?;
    s.set_reuse_address(true)?;
    // macOS (BSD) needs SO_REUSEPORT too, or a second Lanes process (`lanes discover`,
    // `lanes diagnose`) can't listen while the window runs.
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    Ok(s.into())
}

pub struct Discovery {
    pub socket: StdUdpSocket,
    pub targets: Targets,
    pub my_id: Fingerprint,
    pub version: String,
    /// Always asked directly, in addition to `targets` (can change while running).
    pub direct: watch::Receiver<Vec<SocketAddr>>,
}

impl Discovery {
    /// Runs until `shutdown` turns true. `on_change` is called whenever the peer list changes.
    pub async fn run(
        self,
        mut me: watch::Receiver<Announcement>,
        peers: PeerTable,
        on_change: Arc<dyn Fn() + Send + Sync>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        let socket = UdpSocket::from_std(self.socket)?;
        let beacon = |a: &Announcement, query: bool, bye: bool| Beacon {
            app: APP.into(),
            id: hex(&self.my_id),
            name: a.name.clone(),
            port: a.port,
            sharing: a.sharing,
            version: self.version.clone(),
            os: std::env::consts::OS.into(),
            query,
            bye,
            top_fps: a.top_fps,
        };
        let send_all = |b: &Beacon| {
            let bytes = serde_json::to_vec(b).expect("beacon serializes");
            let targets = targets(&self.targets);
            let socket = &socket;
            async move {
                for t in targets {
                    let _ = socket.send_to(&bytes, t).await; // unreachable networks are fine
                }
            }
        };

        let send_direct = |b: &Beacon| {
            let bytes = serde_json::to_vec(&Beacon { query: !b.bye, ..b.clone() }).expect("beacon serializes");
            let (direct, socket) = (self.direct.borrow().clone(), &socket);
            async move {
                for t in direct {
                    let _ = socket.send_to(&bytes, t).await;
                }
            }
        };

        // PCs we've heard from get our beacon directly too (see the module docs).
        let send_known = |b: &Beacon| {
            let bytes = serde_json::to_vec(b).expect("beacon serializes");
            let known: Vec<SocketAddr> = peers.lock().expect("lock").values().map(|p| p.discovery).collect();
            let socket = &socket;
            async move {
                for t in known {
                    let _ = socket.send_to(&bytes, t).await;
                }
            }
        };

        let hello = beacon(&me.borrow(), true, false);
        send_all(&hello).await;
        send_direct(&hello).await;
        let mut tick = tokio::time::interval(ANNOUNCE_EVERY);
        let mut buf = vec![0u8; 2048];
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let b = beacon(&me.borrow(), false, false);
                    send_all(&b).await;
                    send_direct(&b).await;
                    send_known(&b).await;
                    let now = Instant::now();
                    let mut t = peers.lock().expect("lock");
                    let before = t.len();
                    t.retain(|_, p| now.duration_since(p.last_seen) < PEER_TTL);
                    if t.len() != before {
                        drop(t);
                        on_change();
                    }
                }
                changed = me.changed() => {
                    if changed.is_err() { break }
                    let b = beacon(&me.borrow(), false, false);
                    send_all(&b).await;
                    send_known(&b).await;
                }
                r = socket.recv_from(&mut buf) => {
                    let Ok((n, from)) = r else { continue };
                    if !crate::lan::on_lan(from.ip()) {
                        continue;
                    }
                    let Ok(b) = serde_json::from_slice::<Beacon>(&buf[..n]) else { continue };
                    let Some(id) = from_hex(&b.id) else { continue };
                    if b.app != APP || id == self.my_id {
                        continue;
                    }
                    if b.query {
                        let reply = serde_json::to_vec(&beacon(&me.borrow(), false, false)).expect("beacon serializes");
                        let _ = socket.send_to(&reply, from).await;
                    }
                    let new = !peers.lock().expect("lock").contains_key(&id) && !b.bye;
                    if update(&peers, id, &b, from) {
                        on_change();
                    }
                    if new {
                        // Answer a newcomer right away, so it doesn't depend on our broadcasts.
                        let reply = serde_json::to_vec(&beacon(&me.borrow(), false, false)).expect("beacon serializes");
                        let _ = socket.send_to(&reply, from).await;
                    }
                }
                _ = shutdown.changed() => if *shutdown.borrow() { break },
            }
        }
        let bye = beacon(&me.borrow(), false, true);
        send_all(&bye).await;
        send_direct(&bye).await;
        send_known(&bye).await;
        Ok(())
    }
}

/// Asks every Lanes on the network to answer right away and collects who does within `wait`.
/// A network check: if other PCs list this one but nobody answers here, something on this PC
/// blocks incoming traffic.
/// Answers come back as (address, name, id).
pub async fn probe(
    socket: StdUdpSocket,
    targets: &Targets,
    name: &str,
    wait: Duration,
) -> Result<Vec<(SocketAddr, String, Option<Fingerprint>)>> {
    let socket = UdpSocket::from_std(socket)?;
    let mut id = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut id)
        .map_err(|_| anyhow::anyhow!("no randomness"))?;
    let mut b = Beacon {
        app: APP.into(),
        id: hex(&id),
        name: name.into(),
        port: 0,
        sharing: false,
        version: "probe".into(),
        os: std::env::consts::OS.into(),
        query: true,
        bye: false,
        top_fps: base_fps(),
    };
    let send = |b: &Beacon| serde_json::to_vec(b).expect("beacon serializes");
    for t in self::targets(targets) {
        let _ = socket.send_to(&send(&b), t).await;
    }
    let mut heard: Vec<(SocketAddr, String, Option<Fingerprint>)> = Vec::new();
    let mut buf = vec![0u8; 2048];
    let deadline = tokio::time::Instant::now() + wait;
    while let Ok(r) = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await {
        let Ok((n, from)) = r else { continue };
        let Ok(got) = serde_json::from_slice::<Beacon>(&buf[..n]) else { continue };
        let id = from_hex(&got.id);
        if got.app == APP && got.id != b.id && !got.bye && !heard.iter().any(|(_, _, i)| *i == id) {
            heard.push((from, got.name, id));
        }
    }
    // Leave right away, so the probe doesn't linger in other PCs' lists.
    b.query = false;
    b.bye = true;
    for t in self::targets(targets).into_iter().chain(heard.iter().map(|(a, ..)| *a)) {
        let _ = socket.send_to(&send(&b), t).await;
    }
    Ok(heard)
}

/// Applies a beacon. Returns true if the visible peer list changed.
fn update(peers: &PeerTable, id: Fingerprint, b: &Beacon, from: SocketAddr) -> bool {
    let mut t = peers.lock().expect("lock");
    if b.bye {
        return t.remove(&id).is_some();
    }
    let address = SocketAddr::new(from.ip(), b.port);
    let peer = Peer {
        id,
        name: b.name.clone(),
        address,
        sharing: b.sharing,
        version: b.version.clone(),
        os: b.os.clone(),
        top_fps: b.top_fps.clamp(lanes_core::settings::BASE_FPS, lanes_core::settings::MAX_FPS),
        last_seen: Instant::now(),
        discovery: from,
    };
    if !t.contains_key(&id) {
        lanes_core::logging::info(format!("discovery: found {} at {}", b.name, from.ip()));
    }
    let changed =
        t.get(&id).is_none_or(|old| (&old.name, old.address, old.sharing) != (&peer.name, peer.address, peer.sharing));
    t.insert(id, peer);
    changed
}

fn targets(t: &Targets) -> Vec<SocketAddr> {
    match t {
        Targets::Fixed(v) => v.clone(),
        Targets::Broadcast { port } => {
            let mut out = vec![SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, *port))];
            for iface in if_addrs::get_if_addrs().unwrap_or_default() {
                if let if_addrs::IfAddr::V4(v4) = &iface.addr
                    && !v4.ip.is_loopback()
                    && let Some(b) = v4.broadcast
                {
                    let a = SocketAddr::V4(SocketAddrV4::new(b, *port));
                    if !out.contains(&a) {
                        out.push(a);
                    }
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Node {
        peers: PeerTable,
        me: watch::Sender<Announcement>,
        stop: watch::Sender<bool>,
        task: tokio::task::JoinHandle<Result<()>>,
        changes: Arc<AtomicUsize>,
    }

    fn start(socket: StdUdpSocket, id: u8, name: &str, others: Vec<SocketAddr>) -> Node {
        start_with(socket, id, name, others, vec![])
    }

    fn start_with(socket: StdUdpSocket, id: u8, name: &str, others: Vec<SocketAddr>, direct: Vec<SocketAddr>) -> Node {
        let peers: PeerTable = Arc::default();
        let changes = Arc::new(AtomicUsize::new(0));
        let c = changes.clone();
        let (me, me_rx) =
            watch::channel(Announcement { name: name.into(), port: 47800 + id as u16, sharing: true, top_fps: 60 });
        let (stop, stop_rx) = watch::channel(false);
        let direct = watch::channel(direct).1;
        let d = Discovery { socket, targets: Targets::Fixed(others), my_id: [id; 32], version: "test".into(), direct };
        let task = tokio::spawn(d.run(
            me_rx,
            peers.clone(),
            Arc::new(move || {
                c.fetch_add(1, Ordering::Relaxed);
            }),
            stop_rx,
        ));
        Node { peers, me, stop, task, changes }
    }

    async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
        for _ in 0..200 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("timed out: {what}");
    }

    #[tokio::test]
    async fn two_pcs_find_each_other_follow_changes_and_say_goodbye() {
        let (sa, sb) = (bind("127.0.0.1:0".parse().unwrap()).unwrap(), bind("127.0.0.1:0".parse().unwrap()).unwrap());
        let (pa, pb) = (sa.local_addr().unwrap(), sb.local_addr().unwrap());
        let a = start(sa, 1, "Desk PC", vec![pb]);
        let b = start(sb, 2, "Laptop", vec![pa]);

        eventually("A sees B", || snapshot(&a.peers).iter().any(|p| p.name == "Laptop")).await;
        eventually("B sees A", || snapshot(&b.peers).iter().any(|p| p.name == "Desk PC")).await;
        let seen = snapshot(&a.peers)[0].clone();
        assert_eq!(seen.id, [2; 32]);
        assert_eq!(seen.address, "127.0.0.1:47802".parse().unwrap(), "connect address uses the announced QUIC port");
        assert!(a.changes.load(Ordering::Relaxed) >= 1);

        b.me.send_modify(|m| m.sharing = false);
        eventually("A sees B stop sharing", || snapshot(&a.peers).first().is_some_and(|p| !p.sharing)).await;

        b.stop.send(true).unwrap();
        b.task.await.unwrap().unwrap();
        eventually("B gone from A", || snapshot(&a.peers).is_empty()).await;

        a.stop.send(true).unwrap();
        a.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn probe_lists_who_answers_and_says_goodbye() {
        let sa = bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let pa = sa.local_addr().unwrap();
        let a = start(sa, 1, "Windows PC", vec![]);
        let probe_socket = bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let heard = probe(probe_socket, &Targets::Fixed(vec![pa]), "check", Duration::from_millis(500)).await.unwrap();
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].1, "Windows PC");
        assert_eq!(heard[0].2, Some([1; 32]));
        eventually("probe gone from A", || snapshot(&a.peers).is_empty()).await;
        a.stop.send(true).unwrap();
        a.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn ignores_own_and_foreign_packets() {
        let s = bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = s.local_addr().unwrap();
        let a = start(s, 1, "Self", vec![addr]); // hears itself
        let junk = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        junk.send_to(b"not json", addr).unwrap();
        junk.send_to(br#"{"app":"other","id":"00","name":"x","port":1,"sharing":true,"version":"1"}"#, addr).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(snapshot(&a.peers).is_empty());
        a.stop.send(true).unwrap();
        a.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn one_way_broadcast_is_enough_for_both() {
        // Only A's beacons reach B (B's "broadcasts" go nowhere), like a Wi-Fi network that
        // doesn't pass broadcasts on to the Mac. Both must still see each other, and keep doing so.
        let (sa, sb) = (bind("127.0.0.1:0".parse().unwrap()).unwrap(), bind("127.0.0.1:0".parse().unwrap()).unwrap());
        let pb = sb.local_addr().unwrap();
        let a = start(sa, 1, "Windows PC", vec![pb]);
        let b = start(sb, 2, "MacBook", vec![]);
        eventually("B sees A", || snapshot(&b.peers).iter().any(|p| p.name == "Windows PC")).await;
        eventually("A sees B", || snapshot(&a.peers).iter().any(|p| p.name == "MacBook")).await;
        tokio::time::sleep(PEER_TTL + Duration::from_millis(500)).await;
        assert_eq!(snapshot(&a.peers).len(), 1, "B keeps answering A directly");
        for n in [a, b] {
            n.stop.send(true).unwrap();
            n.task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn direct_target_is_found_without_broadcast_and_stays() {
        // A (the inviting PC) beacons nowhere; B only knows A's address. Both must see each other
        // for longer than PEER_TTL, which only works if every direct beacon gets an answer.
        let (sa, sb) = (bind("127.0.0.1:0".parse().unwrap()).unwrap(), bind("127.0.0.1:0".parse().unwrap()).unwrap());
        let pa = sa.local_addr().unwrap();
        let a = start(sa, 1, "Desk PC", vec![]);
        let b = start_with(sb, 2, "New laptop", vec![], vec![pa]);
        eventually("B sees A", || snapshot(&b.peers).iter().any(|p| p.name == "Desk PC")).await;
        eventually("A sees B", || snapshot(&a.peers).iter().any(|p| p.name == "New laptop")).await;
        tokio::time::sleep(PEER_TTL + Duration::from_millis(500)).await;
        assert_eq!(snapshot(&b.peers).len(), 1, "A still answers");
        assert_eq!(snapshot(&a.peers).len(), 1, "B still asks");
        b.stop.send(true).unwrap();
        b.task.await.unwrap().unwrap();
        eventually("goodbye reaches A directly", || snapshot(&a.peers).is_empty()).await;
        a.stop.send(true).unwrap();
        a.task.await.unwrap().unwrap();
    }

    #[test]
    fn broadcast_targets_include_limited_broadcast() {
        let t = targets(&Targets::Broadcast { port: 47801 });
        assert_eq!(t[0], "255.255.255.255:47801".parse().unwrap());
    }
}

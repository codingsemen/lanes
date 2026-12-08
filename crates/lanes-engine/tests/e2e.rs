//! Real host and client over UDP on localhost: QUIC, pairing, pinning, H.264, FEC, input.

use lanes_engine::client::{self, ClientConfig, Ended};
use lanes_engine::host::{self, HostConfig, PairingRequest, StandbyRegistry};
use lanes_engine::media::{BgraFrame, FrameSink, SyntheticPlatform};
use lanes_engine::trust::{Identity, TrustStore};
use lanes_engine::{DesktopRequest, InputEvent, Welcome};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use lanes_engine::clipboard::MemoryClipboard;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Default)]
struct Collect {
    welcome: Mutex<Option<Welcome>>,
    frames: Mutex<HashMap<u8, Vec<(u32, u32)>>>,
    notices: Mutex<Vec<String>>,
    pairing_codes: Mutex<Vec<u32>>,
    audio_samples: Mutex<usize>,
}

impl FrameSink for Collect {
    fn on_welcome(&self, w: &Welcome) {
        *self.welcome.lock().unwrap() = Some(w.clone());
    }
    fn on_frame(&self, desktop: u8, f: BgraFrame) {
        self.frames.lock().unwrap().entry(desktop).or_default().push((f.width, f.height));
    }
    fn on_notice(&self, m: &str) {
        self.notices.lock().unwrap().push(m.to_string());
    }
    fn on_pairing(&self, code: u32) {
        self.pairing_codes.lock().unwrap().push(code);
    }
    fn on_audio(&self, samples: &[i16]) {
        *self.audio_samples.lock().unwrap() += samples.len();
    }
}

struct Host {
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    inputs: Arc<Mutex<Vec<InputEvent>>>,
    dir: PathBuf,
    fingerprint: [u8; 32],
    /// Pairing requests seen, with the code the host showed.
    requests: Arc<Mutex<Vec<u32>>>,
    /// Microphone samples the host played.
    mic_heard: Arc<AtomicUsize>,
    /// Camera pictures the host showed.
    camera_seen: Arc<AtomicUsize>,
    /// Whether an "app" on the host uses its camera.
    camera_used: Arc<AtomicBool>,
    clipboard: MemoryClipboard,
}

/// Hands out one file as "testos" version 0.0.0-ci.99.
struct TestUpdates(PathBuf);

impl lanes_engine::update::UpdateFiles for TestUpdates {
    fn offer(&self, os: &str) -> Option<(String, PathBuf)> {
        (os == "testos" && self.0.is_file()).then(|| ("0.0.0-ci.99+test".to_string(), self.0.clone()))
    }
}

/// A bare connection to the host as `identity` (for update requests).
async fn raw_connection(host: &Host, identity: &Identity) -> (quinn::Endpoint, quinn::Connection) {
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(lanes_engine::net::client_config(identity, Some(host.fingerprint)).unwrap());
    let conn = endpoint.connect(host.addr, lanes_engine::net::SERVER_NAME).unwrap().await.unwrap();
    (endpoint, conn)
}

#[derive(Clone, Copy)]
enum Answer {
    Allow,
    Deny,
}

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ld-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn start_host(tag: &str, displays: Vec<(u32, u32)>) -> Host {
    start_host_answering(tag, displays, Answer::Allow).await
}

async fn start_host_answering(tag: &str, displays: Vec<(u32, u32)>, answer: Answer) -> Host {
    start_host_with(tag, displays, answer, |_| {}).await
}

async fn start_host_with(
    tag: &str,
    displays: Vec<(u32, u32)>,
    answer: Answer,
    tweak: impl FnOnce(&mut HostConfig),
) -> Host {
    let dir = temp(tag);
    let inputs: Arc<Mutex<Vec<InputEvent>>> = Arc::default();
    let sink = inputs.clone();
    let mic_heard = Arc::new(AtomicUsize::new(0));
    let camera_seen = Arc::new(AtomicUsize::new(0));
    let camera_used = Arc::new(AtomicBool::new(false));
    let clipboard = MemoryClipboard::default();
    let platform = SyntheticPlatform {
        displays,
        on_input: Some(Arc::new(move |e| sink.lock().unwrap().push(e))),
        mic_heard: Some(mic_heard.clone()),
        camera_seen: Some(camera_seen.clone()),
        camera_used: Some(camera_used.clone()),
        clipboard: Some(clipboard.clone()),
        background_encoder: tag.starts_with("background"),
    };
    let identity = Identity::load_or_create(&dir.join("host")).unwrap();
    let fingerprint = identity.fingerprint;
    let (pair_tx, mut pair_rx) = mpsc::unbounded_channel::<PairingRequest>();
    let requests: Arc<Mutex<Vec<u32>>> = Arc::default();
    let seen = requests.clone();
    tokio::spawn(async move {
        while let Some(r) = pair_rx.recv().await {
            seen.lock().unwrap().push(r.code);
            let _ = r.respond.send(matches!(answer, Answer::Allow));
        }
    });
    let cfg = HostConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        host_name: "test-host".into(),
        identity,
        trust: TrustStore::shared(dir.join("host/trusted.json")).unwrap(),
        pairing: Some(pair_tx),
        events: None,
        standby_to: None,
        standby_from: None,
        standby_out: None,
        pin_to_lan: false,
        updates: Some(Arc::new(TestUpdates(dir.join("update.bin")))),
        top_fps: Arc::new(std::sync::atomic::AtomicU32::new(60)),
        encoder_fps: Arc::new(std::sync::atomic::AtomicU32::new(0)),
    };
    let mut cfg = cfg;
    tweak(&mut cfg);
    let (stop, stop_rx) = watch::channel(false);
    let (ready_tx, ready_rx) = oneshot::channel();
    let task = tokio::spawn(host::serve(cfg, Arc::new(platform), stop_rx, Some(ready_tx)));
    Host {
        addr: ready_rx.await.unwrap(),
        stop,
        task,
        inputs,
        dir,
        fingerprint,
        requests,
        mic_heard,
        camera_seen,
        camera_used,
        clipboard,
    }
}

fn client_cfg(host: &Host, name: &str, desktops: &[(u8, u32)]) -> ClientConfig {
    let dir = host.dir.join(name);
    ClientConfig {
        target: format!("127.0.0.1:{}", host.addr.port()),
        expected_host: None,
        client_name: name.into(),
        desktops: desktops
            .iter()
            .map(|&(desktop, source_display)| DesktopRequest {
                desktop,
                source_display,
                fps: 30,
                bitrate_kbps: 4000,
                max_height: 0,
                show_cursor: true,
                codec: Default::default(),
                encoder: Default::default(),
                virtual_size: None,
                place: None,
                mirror_own: false,
            })
            .collect(),
        identity: Identity::load_or_create(&dir).unwrap(),
        trust: TrustStore::shared(dir.join("trusted.json")).unwrap(),
        via: None,
        audio: false,
        decoders: None,
        mic: None,
        camera: None,
        camera_on_demand: false,
        clipboard: None,
        confirm_new_host: None,
    }
}

async fn wait_for(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_two_desktops_and_forwards_input() {
    let host = start_host("main", vec![(320, 180), (256, 144)]).await;
    let sink = Arc::new(Collect::default());
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let cfg = client_cfg(&host, "laptop", &[(1, 0), (2, 1)]);
    let client_trust = cfg.trust.clone();
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));

    wait_for("frames on both desktops", Duration::from_secs(30), || {
        let f = sink.frames.lock().unwrap();
        f.get(&1).is_some_and(|v| v.len() >= 3) && f.get(&2).is_some_and(|v| v.len() >= 3)
    })
    .await;
    let welcome = sink.welcome.lock().unwrap().clone().unwrap();
    assert_eq!(welcome.host_name, "test-host");
    assert_eq!(welcome.desktops.len(), 2);
    assert!(sink.frames.lock().unwrap()[&1].iter().all(|&s| s == (320, 180)));
    assert!(sink.frames.lock().unwrap()[&2].iter().all(|&s| s == (256, 144)));

    input_tx.send(InputEvent::MouseMove { desktop: 2, x: 100, y: 200 }).unwrap();
    input_tx.send(InputEvent::Key { scancode: 0x1E, extended: false, down: true }).unwrap();
    wait_for("input on host", Duration::from_secs(5), || host.inputs.lock().unwrap().len() >= 2).await;
    assert_eq!(host.inputs.lock().unwrap()[0], InputEvent::MouseMove { desktop: 2, x: 100, y: 200 });

    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    wait_for("host releases keys", Duration::from_secs(5), || {
        host.inputs.lock().unwrap().contains(&InputEvent::ReleaseAll)
    })
    .await;
    // First connection needed pairing; both sides saw the same code; both now trust each other.
    let host_codes = host.requests.lock().unwrap().clone();
    assert_eq!(host_codes.len(), 1);
    assert_eq!(*sink.pairing_codes.lock().unwrap(), host_codes);
    assert!(client_trust.lock().unwrap().host(&host.fingerprint).is_some(), "host remembered");

    // Second connection: no pairing prompt.
    let sink2 = Arc::new(Collect::default());
    let (_tx, rx) = mpsc::unbounded_channel();
    let (stop2, stop_rx2) = watch::channel(false);
    let again = tokio::spawn(client::run(client_cfg(&host, "laptop", &[(1, 0)]), sink2.clone(), rx, stop_rx2));
    wait_for("frames after reconnect", Duration::from_secs(30), || !sink2.frames.lock().unwrap().is_empty()).await;
    assert_eq!(host.requests.lock().unwrap().len(), 1, "paired devices are not asked again");
    assert!(sink2.pairing_codes.lock().unwrap().is_empty());
    stop2.send(true).unwrap();
    again.await.unwrap().unwrap();

    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

/// An encoder that finishes frames in the background (VideoToolbox) streams like one that
/// returns each frame at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_with_an_encoder_that_works_in_the_background() {
    let host = start_host("background", vec![(320, 180)]).await;
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let client = tokio::spawn(client::run(client_cfg(&host, "laptop", &[(1, 0)]), sink.clone(), input_rx, stop_rx));
    wait_for("frames from the background encoder", Duration::from_secs(30), || {
        sink.frames.lock().unwrap().get(&1).is_some_and(|v| v.len() >= 10)
    })
    .await;
    assert!(sink.frames.lock().unwrap()[&1].iter().all(|&s| s == (320, 180)));
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

/// A host sends no more frames per second than it measured it can, whatever is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_sends_at_most_its_top_frame_rate() {
    for (top, want) in [(60, 60), (120, 120)] {
        let host = start_host_with(&format!("top{top}"), vec![(320, 180)], Answer::Allow, |c| {
            c.top_fps.store(top, std::sync::atomic::Ordering::Relaxed)
        })
        .await;
        let sink = Arc::new(Collect::default());
        let (_input_tx, input_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = watch::channel(false);
        let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
        cfg.desktops.iter_mut().for_each(|d| d.fps = 120);
        let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
        wait_for("the welcome", Duration::from_secs(30), || sink.welcome.lock().unwrap().is_some()).await;
        let welcome = sink.welcome.lock().unwrap().clone().unwrap();
        assert_eq!(welcome.desktops[0].fps, want, "asked for 120 from a host that sends {top}");
        stop.send(true).unwrap();
        client.await.unwrap().unwrap();
        host.stop.send(true).unwrap();
        host.task.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sound_arrives_only_when_asked_for() {
    let host = start_host("sound", vec![(320, 180)]).await;
    for wanted in [true, false] {
        let sink = Arc::new(Collect::default());
        let (_input_tx, input_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = watch::channel(false);
        let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
        cfg.audio = wanted;
        let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
        wait_for("frames", Duration::from_secs(30), || {
            sink.frames.lock().unwrap().get(&1).is_some_and(|v| v.len() >= 3)
        })
        .await;
        if wanted {
            // A quarter second of 48 kHz stereo.
            wait_for("sound", Duration::from_secs(10), || *sink.audio_samples.lock().unwrap() >= 24_000).await;
        } else {
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(*sink.audio_samples.lock().unwrap(), 0);
        }
        stop.send(true).unwrap();
        assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    }
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_viewers_microphone_reaches_the_host() {
    let host = start_host("mic", vec![(320, 180)]).await;
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
    cfg.mic = Some(Arc::new(|| Ok(lanes_engine::media::tone())));
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    // A quarter second of 48 kHz stereo.
    wait_for("microphone", Duration::from_secs(10), || host.mic_heard.load(Ordering::Relaxed) >= 24_000).await;
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_viewers_camera_reaches_the_host() {
    let host = start_host("camera", vec![(320, 180)]).await;
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
    cfg.camera = Some(Arc::new(|| {
        Ok(Box::new(lanes_engine::media::SyntheticCapturer::new(640, 360)) as Box<dyn lanes_engine::media::Capturer>)
    }));
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    wait_for("camera pictures", Duration::from_secs(15), || host.camera_seen.load(Ordering::Relaxed) >= 10).await;
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

fn synthetic_camera() -> client::CameraSource {
    Arc::new(|| {
        Ok(Box::new(lanes_engine::media::SyntheticCapturer::new(640, 360)) as Box<dyn lanes_engine::media::Capturer>)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_camera_goes_on_only_while_an_app_on_the_host_uses_it() {
    let host = start_host("camera-on-demand", vec![(320, 180)]).await;
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let opened = Arc::new(AtomicUsize::new(0));
    let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
    let (camera, count) = (synthetic_camera(), opened.clone());
    cfg.camera = Some(Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
        camera()
    }));
    cfg.camera_on_demand = true;
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(opened.load(Ordering::Relaxed), 0, "no app uses the camera: it stays off");
    assert_eq!(host.camera_seen.load(Ordering::Relaxed), 0);

    host.camera_used.store(true, Ordering::Relaxed);
    let first = std::time::Instant::now();
    wait_for("camera pictures", Duration::from_secs(15), || host.camera_seen.load(Ordering::Relaxed) >= 10).await;
    let first = first.elapsed();
    assert_eq!(opened.load(Ordering::Relaxed), 1);
    // Long enough on that the picture numbers are well past where a restarted count would begin.
    tokio::time::sleep(Duration::from_secs(4)).await;

    host.camera_used.store(false, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(3)).await; // it's let go of
    let seen = host.camera_seen.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(host.camera_seen.load(Ordering::Relaxed), seen, "no pictures once no app uses it");

    host.camera_used.store(true, Ordering::Relaxed);
    let again = std::time::Instant::now();
    wait_for("camera again", Duration::from_secs(15), || host.camera_seen.load(Ordering::Relaxed) >= seen + 10).await;
    assert!(
        again.elapsed() <= first + Duration::from_secs(2),
        "pictures again as quickly as the first time ({:?}, first {first:?})",
        again.elapsed()
    );
    assert_eq!(opened.load(Ordering::Relaxed), 2);
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copied_text_reaches_the_other_pc_both_ways() {
    let host = start_host("clipboard", vec![(320, 180)]).await;
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let viewer = MemoryClipboard::default();
    viewer.copy("copied before the session");
    host.clipboard.copy("the host's, before the session");
    let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
    let v = viewer.clone();
    cfg.clipboard = Some(Arc::new(move || Ok(Box::new(v.clone()) as Box<dyn lanes_engine::clipboard::Clipboard>)));
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    wait_for("session", Duration::from_secs(10), || sink.welcome.lock().unwrap().is_some()).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(host.clipboard.get().as_deref(), Some("the host's, before the session"), "nothing sent at the start");

    viewer.copy("from the PC\nline 2 ü");
    wait_for("viewer → host", Duration::from_secs(5), || {
        host.clipboard.get().as_deref() == Some("from the PC\nline 2 ü")
    })
    .await;
    host.clipboard.copy("from the Mac");
    wait_for("host → viewer", Duration::from_secs(5), || viewer.get().as_deref() == Some("from the Mac")).await;
    let big = "x".repeat(300_000);
    viewer.copy(&big);
    wait_for("long text", Duration::from_secs(5), || host.clipboard.get().as_deref() == Some(big.as_str())).await;
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_pc_gets_the_update_and_a_stranger_does_not() {
    let host = start_host("update", vec![(320, 180)]).await;
    let file: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(host.dir.join("update.bin"), &file).unwrap();
    // Pair once with a session, then ask for the update with the same identity.
    let sink = Arc::new(Collect::default());
    let (_tx, rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let cfg = client_cfg(&host, "laptop", &[(1, 0)]);
    let identity = cfg.identity.clone();
    let client = tokio::spawn(client::run(cfg, sink.clone(), rx, stop_rx));
    wait_for("welcome", Duration::from_secs(15), || sink.welcome.lock().unwrap().is_some()).await;
    stop.send(true).unwrap();
    client.await.unwrap().unwrap();

    let (_e, conn) = raw_connection(&host, &identity).await;
    let dest = host.dir.join("got.bin");
    let version = lanes_engine::update::fetch(&conn, "testos", &dest).await.unwrap();
    assert_eq!(version, "0.0.0-ci.99+test");
    assert_eq!(std::fs::read(&dest).unwrap(), file);
    // A direct connection carries one request (standby connections take any number).
    let (_e1, conn1) = raw_connection(&host, &identity).await;
    let none = lanes_engine::update::fetch(&conn1, "plan9", &dest).await.unwrap_err();
    assert!(format!("{none:#}").contains("no Lanes for plan9"), "{none:#}");

    let stranger = Identity::load_or_create(&host.dir.join("stranger")).unwrap();
    let (_e2, conn2) = raw_connection(&host, &stranger).await;
    let refused = lanes_engine::update::fetch(&conn2, "testos", &dest).await.unwrap_err();
    assert!(format!("{refused:#}").contains("not paired"), "{refused:#}");
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declined_pairing_is_refused_and_not_remembered() {
    let host = start_host_answering("declined", vec![(320, 180)], Answer::Deny).await;
    let (_tx, rx) = mpsc::unbounded_channel();
    let (_stop, stop_rx) = watch::channel(false);
    let cfg = client_cfg(&host, "stranger", &[(1, 0)]);
    let trust = cfg.trust.clone();
    let err = client::run(cfg, Arc::new(Collect::default()), rx, stop_rx).await.unwrap_err();
    assert!(format!("{err:#}").contains("declined"), "{err:#}");
    assert!(trust.lock().unwrap().host(&host.fingerprint).is_none());
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

/// A PC this one never connected to is confirmed here too (with the same code the host shows);
/// unconfirmed, nothing goes on and it isn't remembered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_pc_must_be_confirmed_on_this_pc_too() {
    for confirm in [false, true] {
        let host = start_host(if confirm { "confirm-yes" } else { "confirm-no" }, vec![(320, 180)]).await;
        let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
        let shown = Arc::new(Mutex::new(None));
        let seen = shown.clone();
        cfg.confirm_new_host = Some(Arc::new(move |code| {
            *seen.lock().unwrap() = Some(code);
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(confirm);
            rx
        }));
        let expected = lanes_engine::trust::pairing_code(&host.fingerprint, &cfg.identity.fingerprint);
        let trust = cfg.trust.clone();
        let (_tx, rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = watch::channel(false);
        let sink = Arc::new(Collect::default());
        let run = tokio::spawn(client::run(cfg, sink.clone(), rx, stop_rx));
        if confirm {
            wait_for("frames", Duration::from_secs(10), || !sink.frames.lock().unwrap().is_empty()).await;
            stop.send(true).unwrap();
            run.await.unwrap().unwrap();
            assert!(trust.lock().unwrap().host(&host.fingerprint).is_some());
        } else {
            let err = run.await.unwrap().unwrap_err();
            assert!(format!("{err:#}").contains("wasn't confirmed"), "{err:#}");
            assert!(trust.lock().unwrap().host(&host.fingerprint).is_none());
        }
        assert_eq!(*shown.lock().unwrap(), Some(expected), "the host's code is shown");
        host.stop.send(true).unwrap();
        host.task.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_host_certificate_is_refused() {
    let host = start_host("pin", vec![(320, 180)]).await;
    let mut cfg = client_cfg(&host, "laptop", &[(1, 0)]);
    cfg.expected_host = Some([7; 32]); // e.g. a spoofed discovery beacon
    let (_tx, rx) = mpsc::unbounded_channel();
    let (_stop, stop_rx) = watch::channel(false);
    let err = client::run(cfg, Arc::new(Collect::default()), rx, stop_rx).await.unwrap_err();
    assert!(format!("{err:#}").contains("certificate changed"), "{err:#}");
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_display_is_reported_and_others_still_stream() {
    let host = start_host("missing", vec![(320, 180)]).await;
    let sink = Arc::new(Collect::default());
    let (_tx, rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let client = tokio::spawn(client::run(client_cfg(&host, "laptop", &[(1, 0), (2, 5)]), sink.clone(), rx, stop_rx));
    wait_for("desktop 1 frames", Duration::from_secs(30), || {
        sink.frames.lock().unwrap().get(&1).is_some_and(|v| !v.is_empty())
    })
    .await;
    assert!(sink.notices.lock().unwrap().iter().any(|n| n.contains("desktop 2") && n.contains("does not exist")));
    assert_eq!(sink.welcome.lock().unwrap().as_ref().unwrap().desktops.len(), 1);
    stop.send(true).unwrap();
    client.await.unwrap().unwrap();
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_client_replaces_the_first() {
    let host = start_host("replace", vec![(320, 180)]).await;
    let (_tx1, rx1) = mpsc::unbounded_channel();
    let (_s1, stop1) = watch::channel(false);
    let sink1 = Arc::new(Collect::default());
    let first = tokio::spawn(client::run(client_cfg(&host, "laptop", &[(1, 0)]), sink1.clone(), rx1, stop1));
    wait_for("first client frames", Duration::from_secs(30), || !sink1.frames.lock().unwrap().is_empty()).await;

    let (_tx2, rx2) = mpsc::unbounded_channel();
    let (s2, stop2) = watch::channel(false);
    let sink2 = Arc::new(Collect::default());
    let second = tokio::spawn(client::run(client_cfg(&host, "tablet", &[(1, 0)]), sink2.clone(), rx2, stop2));
    match tokio::time::timeout(Duration::from_secs(10), first).await.unwrap().unwrap().unwrap() {
        Ended::Remote(reason) => assert!(reason.contains("replaced"), "{reason}"),
        other => panic!("{other:?}"),
    }
    wait_for("second client frames", Duration::from_secs(30), || !sink2.frames.lock().unwrap().is_empty()).await;
    s2.send(true).unwrap();
    second.await.unwrap().unwrap();
    host.stop.send(true).unwrap();
    host.task.await.unwrap().unwrap();
}

/// The Mac-behind-a-VPN case: the PC can't reach the Mac's host, but the Mac dials the PC's host
/// (a standby connection) and the PC streams the Mac's desktop over that, pairing included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_that_cannot_be_reached_dials_out_and_streams_over_standby() {
    let registry: StandbyRegistry = Arc::default();
    let r = registry.clone();
    let pc = start_host_with("standby-pc", vec![], Answer::Allow, move |c| c.standby_from = Some(r)).await;
    let (targets_tx, targets_rx) = watch::channel(vec![(pc.addr, pc.fingerprint)]);
    let mac =
        start_host_with("standby-mac", vec![(320, 180)], Answer::Allow, move |c| c.standby_to = Some(targets_rx)).await;
    let mac_fp = mac.fingerprint;

    wait_for("the Mac's standby connection on the PC", Duration::from_secs(15), || {
        host::standby_connection(&registry, &mac.fingerprint).is_some()
    })
    .await;
    let reg = registry.clone();
    let via: client::StandbyLookup = Arc::new(move || host::standby_connection(&reg, &mac_fp));

    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let mut cfg = client_cfg(&mac, "pc", &[(1, 0)]);
    cfg.target = "127.0.0.1:9".into(); // nothing listens there: only the standby connection works
    cfg.expected_host = Some(mac.fingerprint);
    cfg.via = Some(via.clone());
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    wait_for("frames over the standby connection", Duration::from_secs(30), || {
        sink.frames.lock().unwrap().get(&1).is_some_and(|v| v.len() >= 3)
    })
    .await;
    assert_eq!(mac.requests.lock().unwrap().len(), 1, "the Mac asked its user once");
    assert_eq!(sink.pairing_codes.lock().unwrap()[0], mac.requests.lock().unwrap()[0], "same code on both");

    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);

    // The connection stays for the next session (e.g. after changing the number of lanes).
    assert!(host::standby_connection(&registry, &mac.fingerprint).is_some(), "still open");
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let mut cfg = client_cfg(&mac, "pc", &[(1, 0)]);
    cfg.target = "127.0.0.1:9".into();
    cfg.expected_host = Some(mac.fingerprint);
    cfg.via = Some(via);
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    wait_for("frames in the second session", Duration::from_secs(30), || {
        sink.frames.lock().unwrap().get(&1).is_some_and(|v| v.len() >= 3)
    })
    .await;
    assert_eq!(mac.requests.lock().unwrap().len(), 1, "paired already: no second prompt");
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    drop(targets_tx);
    for h in [mac, pc] {
        h.stop.send(true).unwrap();
        h.task.await.unwrap().unwrap();
    }
}

/// The other way round (Citrix on the Mac lets in only replies to what the Mac sent): the PC's
/// own standby connection to the Mac carries the PC's session, and connecting waits for it to
/// come up instead of failing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewer_streams_over_the_connection_it_opened_and_waits_for_it() {
    let mac_reg: StandbyRegistry = Arc::default();
    let r = mac_reg.clone();
    let mac = start_host_with("reverse-mac", vec![(320, 180)], Answer::Allow, move |c| c.standby_from = Some(r)).await;
    let out: StandbyRegistry = Arc::default();
    let o = out.clone();
    let (targets_tx, targets_rx) = watch::channel(vec![(mac.addr, mac.fingerprint)]);
    let mac_fp = mac.fingerprint;

    // Started before the standby connection exists: the client waits for it.
    let pc = start_host_with("reverse-pc", vec![], Answer::Allow, move |c| {
        c.standby_to = Some(targets_rx);
        c.standby_out = Some(o);
    })
    .await;
    let reg = out.clone();
    let sink = Arc::new(Collect::default());
    let (_input_tx, input_rx) = mpsc::unbounded_channel();
    let (stop, stop_rx) = watch::channel(false);
    let mut cfg = client_cfg(&mac, "pc", &[(1, 0)]);
    cfg.identity = Identity::load_or_create(&pc.dir.join("host")).unwrap(); // as in the app: one identity
    cfg.target = "127.0.0.1:9".into(); // nothing listens there
    cfg.expected_host = Some(mac_fp);
    cfg.via = Some(Arc::new(move || host::standby_connection(&reg, &mac_fp)));
    let client = tokio::spawn(client::run(cfg, sink.clone(), input_rx, stop_rx));
    wait_for("frames over the PC's own standby connection", Duration::from_secs(30), || {
        sink.frames.lock().unwrap().get(&1).is_some_and(|v| v.len() >= 3)
    })
    .await;
    assert_eq!(mac.requests.lock().unwrap().len(), 1, "the Mac asked its user once");
    stop.send(true).unwrap();
    assert_eq!(client.await.unwrap().unwrap(), Ended::Local);
    assert!(host::standby_connection(&out, &mac_fp).is_some(), "still open for the next session");
    drop(targets_tx);
    for h in [mac, pc] {
        h.stop.send(true).unwrap();
        h.task.await.unwrap().unwrap();
    }
}

//! A tiny HTTP server for the download page. GET/HEAD only, one request per connection,
//! local network only. It serves this very program, so whoever opens the page gets the same
//! build, and the Mac app when `Lanes-macOS.zip` sits next to it.

use super::page::{self, DOWNLOAD_NAME, Landing, Os};
use anyhow::Result;
use lanes_core::logging;
use lanes_engine::lan;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// What the page says about this PC (changes when it's renamed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageInfo {
    pub name: String,
    pub version: String,
}

const MAX_HEAD: usize = 8 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Listens on TCP `preferred` (normally the same number as the QUIC port), else one of the next
/// nine, else any free port.
pub fn bind(ip: IpAddr, preferred: u16) -> std::io::Result<StdTcpListener> {
    let mut last = None;
    for port in (0..10).filter_map(|i| preferred.checked_add(i)).chain([0]) {
        match lan::tcp_listener(SocketAddr::new(ip, port)) {
            Ok(l) => {
                l.set_nonblocking(true)?;
                return Ok(l);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.expect("tried at least once"))
}

/// The address to give other PCs.
pub fn url(port: u16) -> Option<String> {
    lan::preferred_lan_ip().map(|ip| format!("http://{ip}:{port}"))
}

pub async fn serve(
    listener: StdTcpListener,
    info: watch::Receiver<PageInfo>,
    exe: PathBuf,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let listener = TcpListener::from_std(listener)?;
    let local_port = listener.local_addr()?.port();
    logging::info(format!("download page on TCP {}", listener.local_addr()?));
    loop {
        tokio::select! {
            r = listener.accept() => {
                let Ok((stream, peer)) = r else { continue };
                if !lan::on_lan(peer.ip()) {
                    continue; // dropped without a word
                }
                let (info, exe) = (info.borrow().clone(), exe.clone());
                tokio::spawn(async move {
                    if let Err(e) = handle(stream, peer, local_port, info, exe).await {
                        logging::warn(format!("download page: {peer}: {e:#}"));
                    }
                });
            }
            _ = shutdown.changed() => if *shutdown.borrow() { break },
        }
    }
    Ok(())
}

struct Request {
    head_only: bool,
    path: String,
    host: Option<String>,
    user_agent: String,
}

async fn read_request(stream: &mut TcpStream) -> Result<Option<Request>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let end = loop {
        let n = tokio::time::timeout(READ_TIMEOUT, stream.read(&mut chunk)).await??;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            anyhow::bail!("request head too large");
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]);
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let mut req = Request {
        head_only: method == "HEAD",
        path: target.split(['?', '#']).next().unwrap_or("/").to_string(),
        host: None,
        user_agent: String::new(),
    };
    if method != "GET" && method != "HEAD" {
        req.path = String::new(); // → 405
    }
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "host" => req.host = Some(v.trim().to_string()),
            "user-agent" => req.user_agent = v.trim().to_string(),
            _ => {}
        }
    }
    Ok(Some(req))
}

async fn handle(mut stream: TcpStream, peer: SocketAddr, local_port: u16, info: PageInfo, exe: PathBuf) -> Result<()> {
    let Some(req) = read_request(&mut stream).await? else { return Ok(()) };
    let from_this_pc = peer.ip().is_loopback() || is_own_address(peer.ip());
    let authority = authority(req.host.as_deref(), from_this_pc, local_port);
    let html = "text/html; charset=utf-8";
    let r = &mut stream;
    let h = req.head_only;
    match req.path.as_str() {
        "" => send(r, h, "405 Method Not Allowed", "text/plain", &[], b"GET only\n").await,
        "/" | "/index.html" => {
            let size = std::fs::metadata(&exe).ok().map(|m| m.len());
            let mac_zip = std::fs::metadata(mac_zip_path(&exe)).ok().map(|m| m.len());
            let body = page::landing(&Landing {
                name: &info.name,
                authority: &authority,
                version: &info.version,
                size,
                from_this_pc,
                visitor: Os::from_user_agent(&req.user_agent),
                mac_zip,
            });
            send(r, h, "200 OK", html, &[("Content-Security-Policy", page::csp())], body.as_bytes()).await
        }
        "/install-mac.sh" if mac_zip_path(&exe).is_file() => {
            let body = page::mac_install_script(&info.name, &authority);
            send(r, h, "200 OK", "text/plain; charset=utf-8", &[], body.as_bytes()).await
        }
        p if p == format!("/download/{}", page::MAC_ZIP_NAME) && mac_zip_path(&exe).is_file() => {
            let body = tokio::fs::read(mac_zip_path(&exe)).await?;
            logging::info(format!("download page: {peer} downloads Lanes for Mac ({} bytes)", body.len()));
            let extra = [("Content-Disposition", format!("attachment; filename=\"{}\"", page::MAC_ZIP_NAME))];
            send(r, h, "200 OK", "application/zip", &extra, &body).await
        }
        "/install.ps1" if page::HOST_OS == Os::Windows => {
            let with_mac = mac_zip_path(&exe).is_file();
            let body = page::install_script(&info.name, &authority, with_mac);
            send(r, h, "200 OK", "text/plain; charset=utf-8", &[], body.as_bytes()).await
        }
        p if p == format!("/download/{DOWNLOAD_NAME}") => {
            let body = tokio::fs::read(&exe).await?;
            logging::info(format!("download page: {peer} downloads Lanes ({} bytes)", body.len()));
            let disposition = format!("attachment; filename=\"{DOWNLOAD_NAME}\"");
            let extra = [("Content-Disposition", disposition)];
            send(r, h, "200 OK", "application/octet-stream", &extra, &body).await
        }
        "/logo.svg" | "/favicon.ico" => send(r, h, "200 OK", "image/svg+xml", &[], page::LOGO_SVG.as_bytes()).await,
        "/fonts/plex.ttf" => send(r, h, "200 OK", "font/ttf", &[], page::FONT_REGULAR).await,
        "/fonts/plex-semibold.ttf" => send(r, h, "200 OK", "font/ttf", &[], page::FONT_SEMIBOLD).await,
        "/fonts/plex-mono.ttf" => send(r, h, "200 OK", "font/ttf", &[], page::FONT_MONO).await,
        _ => send(r, h, "404 Not Found", "text/plain", &[], b"Not found\n").await,
    }
}

/// `Lanes-macOS.zip` next to the program (Windows PCs can hand out the Mac app this way).
pub fn mac_zip_path(exe: &std::path::Path) -> PathBuf {
    exe.with_file_name(page::MAC_ZIP_NAME)
}

async fn send(
    s: &mut TcpStream,
    head_only: bool,
    status: &str,
    content_type: &str,
    extra: &[(&str, String)],
    body: &[u8],
) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).await?;
    if !head_only {
        s.write_all(body).await?;
    }
    s.shutdown().await?;
    Ok(())
}

/// `host:port` other PCs should use. The visitor's `Host` header is right for them (it's how they
/// reached us), unless the visitor is this PC (then it says localhost) or the header looks odd.
fn authority(host: Option<&str>, from_this_pc: bool, local_port: u16) -> String {
    let sane = |h: &&str| {
        !h.is_empty() && h.len() <= 255 && h.chars().all(|c| c.is_ascii_alphanumeric() || ".-_:[]".contains(c))
    };
    let lan_ip = || lan::preferred_lan_ip().map(|ip| format!("{ip}:{local_port}"));
    let given = host.filter(sane).map(|h| if has_port(h) { h.to_string() } else { format!("{h}:{local_port}") });
    let local_name = given.as_deref().is_some_and(|h| {
        let host = host_part(h).trim_matches(['[', ']']);
        host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    });
    match given {
        Some(h) if !from_this_pc && !local_name => h,
        g => lan_ip().or(g).unwrap_or_else(|| format!("{}:{local_port}", Ipv4Addr::LOCALHOST)),
    }
}

fn has_port(h: &str) -> bool {
    match h.rfind(']') {
        Some(i) => h[i..].contains(':'),
        None => h.matches(':').count() == 1,
    }
}

fn host_part(authority: &str) -> &str {
    if let Some(i) = authority.rfind(']') {
        return &authority[..=i];
    }
    match authority.rsplit_once(':') {
        Some((h, _)) if !h.contains(':') => h,
        _ => authority,
    }
}

fn is_own_address(ip: IpAddr) -> bool {
    lan::local_addresses().contains(&ip)
}

/// Minimal blocking HTTP client for tests: (status line, headers, body).
#[cfg(test)]
pub fn get(addr: SocketAddr, method: &str, path: &str, extra: &str) -> (String, String, Vec<u8>) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\n{extra}Connection: close\r\n\r\n").unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).unwrap();
    let split = all.windows(4).position(|w| w == b"\r\n\r\n").expect("response head");
    let head = String::from_utf8_lossy(&all[..split]).to_string();
    let (status, headers) = head.split_once("\r\n").unwrap_or((&head, ""));
    (status.to_string(), headers.to_string(), all[split + 4..].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authority_prefers_how_the_visitor_reached_us() {
        assert_eq!(authority(Some("192.168.1.20:47800"), false, 47800), "192.168.1.20:47800");
        assert_eq!(authority(Some("desk-pc:47801"), false, 47800), "desk-pc:47801");
        assert_eq!(authority(Some("desk-pc"), false, 47800), "desk-pc:47800");
        assert_eq!(authority(Some("[fe80::1]:47800"), false, 47800), "[fe80::1]:47800");
        // Odd or local Host headers are replaced by this PC's LAN address (or localhost if none).
        for bad in [Some("evil.com/\"><script>"), Some(""), None, Some("localhost:47800"), Some("127.0.0.1:47800")] {
            let a = authority(bad, false, 47800);
            assert!(a.ends_with(":47800") && !a.contains('"') && !a.contains("localhost"), "{bad:?} → {a}");
        }
        assert_ne!(authority(Some("192.168.1.20:47800"), true, 47800), "", "this PC gets its LAN address");
    }

    #[test]
    fn host_parts() {
        assert_eq!(host_part("192.168.1.20:47800"), "192.168.1.20");
        assert_eq!(host_part("desk-pc"), "desk-pc");
        assert_eq!(host_part("[fe80::1]:47800"), "[fe80::1]");
        assert!(has_port("[fe80::1]:1") && !has_port("[fe80::1]") && has_port("a:1") && !has_port("a"));
    }

    #[test]
    fn serves_page_program_and_mac_app_and_nothing_else() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = std::env::temp_dir().join(format!("lanes-page-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("lanes-program");
        std::fs::write(&exe, b"MZ pretend program").unwrap();

        let listener = bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).unwrap();
        let addr = listener.local_addr().unwrap();
        let info = PageInfo { name: "Desk <PC>".into(), version: "9.9.9".into() };
        let (info_tx, info_rx) = watch::channel(info);
        let (stop, stop_rx) = watch::channel(false);
        let task = {
            let _g = rt.enter();
            rt.spawn(serve(listener, info_rx, exe.clone(), stop_rx))
        };

        let (status, headers, body) = get(addr, "GET", "/", "Host: 192.168.1.20:47800\r\nUser-Agent: Windows\r\n");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(headers.contains("Content-Security-Policy: default-src 'none'"), "{headers}");
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains("Desk &lt;PC&gt;") && !html.contains("Desk <PC>"));
        assert!(html.contains("version 9.9.9"));
        assert!(html.contains("class=\"hostbar\""), "this PC sees the address to hand out");

        let (status, headers, body) = get(addr, "GET", &format!("/download/{DOWNLOAD_NAME}"), "");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(headers.contains(&format!("filename=\"{DOWNLOAD_NAME}\"")));
        assert_eq!(body, b"MZ pretend program", "this exact program, unchanged");
        // Requests from this PC name its LAN address (other visitors: see `authority_prefers_…`).
        let me = lan::preferred_lan_ip().map_or("127.0.0.1".to_string(), |ip| ip.to_string());

        // Renaming the PC shows up on the next request.
        info_tx.send_modify(|i| i.name = "Studio".into());
        let html = String::from_utf8(get(addr, "GET", "/", "").2).unwrap();
        assert!(html.contains("Get Lanes from <span class=\"grad\">Studio</span>"));

        let (status, headers, body) = get(addr, "HEAD", "/", "");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(headers.contains("Content-Length: ") && body.is_empty());
        assert_eq!(get(addr, "GET", "/logo.svg", "").2, page::LOGO_SVG.as_bytes());
        assert_eq!(get(addr, "GET", "/fonts/plex.ttf", "").2.len(), page::FONT_REGULAR.len());
        assert_eq!(get(addr, "GET", "/../../etc/passwd", "").0, "HTTP/1.1 404 Not Found");
        // The Mac app is only offered while Lanes-macOS.zip sits next to the program.
        assert_eq!(get(addr, "GET", "/install-mac.sh", "").0, "HTTP/1.1 404 Not Found");
        std::fs::write(mac_zip_path(&exe), b"PK fake zip").unwrap();
        let (status, headers, body) = get(addr, "GET", "/download/Lanes-macOS.zip", "");
        assert_eq!((status.as_str(), &body[..]), ("HTTP/1.1 200 OK", &b"PK fake zip"[..]));
        assert!(headers.contains("application/zip"));
        let sh = String::from_utf8(get(addr, "GET", "/install-mac.sh", "").2).unwrap();
        assert!(sh.contains("/download/Lanes-macOS.zip") && sh.starts_with("#!/bin/sh"));
        let mac = String::from_utf8(get(addr, "GET", "/", "User-Agent: Macintosh; Mac OS X\r\n").2).unwrap();
        if page::HOST_OS != Os::Mac {
            assert!(mac.contains("install-mac.sh | sh"));
        }
        if page::HOST_OS == Os::Windows {
            let ps = String::from_utf8(get(addr, "GET", "/install.ps1", "Host: 192.168.1.20:47800\r\n").2).unwrap();
            // Asked from this PC too, so it names this PC's LAN address, not the Host header.
            assert!(ps.contains(&format!("http://{me}:{}/download/Lanes.exe", addr.port())), "{ps}");
            assert!(ps.contains("Lanes-macOS.zip"), "the PC being installed can hand out the Mac app too");
        }
        let _ = std::fs::remove_file(mac_zip_path(&exe));
        assert_eq!(get(addr, "POST", "/", "").0, "HTTP/1.1 405 Method Not Allowed");
        if page::HOST_OS == Os::Windows {
            let ps = String::from_utf8(get(addr, "GET", "/install.ps1", "").2).unwrap();
            assert!(!ps.contains("Lanes-macOS.zip"));
        } else {
            assert_eq!(get(addr, "GET", "/install.ps1", "").0, "HTTP/1.1 404 Not Found");
        }

        stop.send(true).unwrap();
        rt.block_on(task).unwrap().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn falls_back_to_another_port() {
        let taken = bind(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).unwrap();
        let port = taken.local_addr().unwrap().port();
        let next = bind(IpAddr::V4(Ipv4Addr::LOCALHOST), port).unwrap();
        assert_ne!(next.local_addr().unwrap().port(), port);
    }
}

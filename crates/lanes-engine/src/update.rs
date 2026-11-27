//! Updates between paired PCs: a PC whose Lanes is older asks one that runs a newer build for
//! its copy of Lanes (its own program, or the Mac app a Windows PC keeps next to it) over a
//! connection the two already have, and installs it.
//!
//! The request is a stream of its own that starts with [`MAGIC`] (never a valid control message
//! length), then a small JSON request; the answer is a JSON header and the file. This stays the
//! same across protocol versions: updating is exactly what PCs with different versions need.
//! Only paired devices get an answer. A Mac also checks the code signature of what it got (see
//! the Lanes app); what's sent here is just bytes.

use anyhow::{Context, Result, anyhow, bail};
use lanes_core::logging;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;

use crate::trust::{self, TrustStore};

/// First bytes of an update request stream (as a length it would exceed `MAX_MESSAGE`).
pub const MAGIC: [u8; 4] = [0xFF, b'L', b'U', b'P'];
/// Largest file accepted.
const MAX_SIZE: u64 = 512 * 1024 * 1024;
/// What's asked for instead of an OS: the end of the other PC's log (for diagnosing it from here).
pub const LOG: &str = "log";
/// How much of the log is sent.
const LOG_TAIL: u64 = 512 * 1024;
const MAX_HEADER: usize = 4096;

/// What a PC can hand out, by the OS it's for ("windows", "macos").
pub trait UpdateFiles: Send + Sync {
    /// The file and the version it is.
    fn offer(&self, os: &str) -> Option<(String, PathBuf)>;
}

#[derive(Debug, Serialize, Deserialize)]
struct Request {
    os: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Answer {
    version: String,
    size: u64,
    error: String,
}

/// Orders CI versions ("0.0.0-ci.41+abc1234", "0.1.0"): the release, then the CI run. Builds
/// without a CI number of their own (local builds) are never treated as newer or older.
pub fn version_key(v: &str) -> Option<(u64, u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let (base, rest) = v.split_once('-').unwrap_or((v.split('+').next().unwrap_or(v), ""));
    let mut parts = base.split('.').map(|p| p.parse::<u64>().ok());
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    let ci = if rest.is_empty() {
        0
    } else {
        let n = rest.strip_prefix("ci.")?;
        n.split(['+', '.']).next()?.parse().ok()?
    };
    Some((major, minor, patch, ci))
}

/// Whether `candidate` is a newer build than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((version_key(candidate), version_key(current)), (Some(a), Some(b)) if a > b)
}

/// Answers one update request (the stream's `MAGIC` was already read).
pub async fn serve(
    conn: &quinn::Connection,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    trust: &Arc<Mutex<TrustStore>>,
    files: Option<&Arc<dyn UpdateFiles>>,
) -> Result<()> {
    let req: Request = read_json(&mut recv).await?;
    let peer = trust::peer_fingerprint(conn)?;
    let paired = {
        let t = trust.lock().expect("lock");
        t.is_client_trusted(&peer) || t.host(&peer).is_some()
    };
    let offer = files.and_then(|f| f.offer(&req.os));
    let (answer, path) = match (paired, offer) {
        (false, _) => (Answer { error: "not paired".into(), ..Default::default() }, None),
        (true, None) => (Answer { error: format!("no Lanes for {} here", req.os), ..Default::default() }, None),
        (true, Some((version, path))) => {
            let size = std::fs::metadata(&path).with_context(|| path.display().to_string())?.len();
            let size = if req.os == LOG { size.min(LOG_TAIL) } else { size };
            (Answer { version, size, error: String::new() }, Some(path))
        }
    };
    write_json(&mut send, &answer).await?;
    if let Some(path) = path {
        if req.os != LOG {
            logging::info(format!(
                "update: sending {} ({}, {} bytes) to {}",
                path.display(),
                answer.version,
                answer.size,
                conn.remote_address()
            ));
        }
        let mut file = tokio::fs::File::open(&path).await?;
        if req.os == LOG {
            use tokio::io::{AsyncReadExt, AsyncSeekExt};
            let len = file.metadata().await?.len();
            file.seek(std::io::SeekFrom::Start(len.saturating_sub(answer.size))).await?;
            tokio::io::copy(&mut file.take(answer.size), &mut send).await?;
        } else {
            tokio::io::copy(&mut file, &mut send).await?;
        }
    }
    let _ = send.finish();
    let _ = send.stopped().await;
    Ok(())
}

/// Asks the other end of `conn` for its Lanes for `os` and saves it as `dest`. Returns the
/// version it said the file is.
pub async fn fetch(conn: &quinn::Connection, os: &str, dest: &Path) -> Result<String> {
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&MAGIC).await?;
    write_json(&mut send, &Request { os: os.to_string() }).await?;
    let _ = send.finish();
    let answer: Answer = read_json(&mut recv).await?;
    if !answer.error.is_empty() {
        bail!("{}", answer.error);
    }
    if answer.size == 0 || answer.size > MAX_SIZE {
        bail!("refused a {} byte update", answer.size);
    }
    let mut file = tokio::fs::File::create(dest).await?;
    let mut got = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    while let Some(n) = recv.read(&mut buf).await? {
        got += n as u64;
        if got > answer.size {
            bail!("more data than announced");
        }
        file.write_all(&buf[..n]).await?;
    }
    file.flush().await?;
    if got != answer.size {
        bail!("got {got} of {} bytes", answer.size);
    }
    Ok(answer.version)
}

async fn write_json<T: Serialize>(send: &mut quinn::SendStream, value: &T) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    send.write_all(&(body.len() as u32).to_le_bytes()).await?;
    send.write_all(&body).await?;
    Ok(())
}

async fn read_json<T: for<'de> Deserialize<'de>>(recv: &mut quinn::RecvStream) -> Result<T> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.context("reading update header")?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_HEADER {
        return Err(anyhow!("update header too large"));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await.context("reading update header")?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ci_builds_are_ordered_by_release_then_run() {
        assert!(is_newer("0.0.0-ci.41+abc1234", "0.0.0-ci.40+fd43963"));
        assert!(!is_newer("0.0.0-ci.40+fd43963", "0.0.0-ci.40+fd43963"));
        assert!(!is_newer("0.0.0-ci.9+aaa", "0.0.0-ci.10+bbb"));
        assert!(is_newer("0.1.0", "0.0.0-ci.99+abc"));
        assert!(is_newer("0.1.0-ci.3+abc", "0.1.0"));
        assert!(is_newer("v1.0.0", "0.9.9"));
    }

    #[test]
    fn local_builds_are_never_compared() {
        assert_eq!(version_key("0.0.0-local+abc.20261127"), None);
        assert!(!is_newer("0.0.0-local+abc", "0.0.0-ci.1+x"));
        assert!(!is_newer("0.0.0-ci.50+x", "0.0.0-local+abc"));
        assert!(!is_newer("probe", "test"));
    }

    #[test]
    fn the_magic_is_no_control_message_length() {
        assert!(u32::from_le_bytes(MAGIC) as usize > lanes_proto::msg::MAX_MESSAGE);
    }
}

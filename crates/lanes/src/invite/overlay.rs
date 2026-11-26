//! Where a copy of Lanes came from, stored at the end of the exe itself.
//!
//! Same idea as LANPARTY: the download page streams the running program and appends a small
//! trailer, so the new copy knows the PC it was downloaded from without any setup:
//!
//! ```text
//! <program> "LANESCF1" <JSON> <u32 little-endian JSON length> "LANESEN1"
//! ```
//!
//! Windows ignores data after the last PE section, so the exe runs unchanged. A copy that serves
//! the page itself replaces the trailer with its own.

use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const BEGIN: &[u8; 8] = b"LANESCF1";
const END: &[u8; 8] = b"LANESEN1";
const MAX_JSON: usize = 4096;
const TAIL: usize = 4 + END.len();

/// The PC that handed out this copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// Its download page, e.g. `http://192.168.1.20:47800`.
    pub page: String,
    /// Where to connect (`host:port`, QUIC).
    pub address: String,
    /// Its name at download time.
    pub name: String,
    /// Its certificate fingerprint (hex). Connecting pins it.
    pub id: String,
    pub version: String,
}

/// Bytes of trailer at the end of `bytes` (0 = none).
pub fn size(bytes: &[u8]) -> usize {
    parse_tail(bytes, bytes.len()).map_or(0, |(_, n)| n)
}

/// The program without any trailer.
pub fn strip(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.len() - size(bytes)]
}

pub fn read(bytes: &[u8]) -> Option<Origin> {
    parse_tail(bytes, bytes.len()).map(|(o, _)| o)
}

pub fn build(origin: &Origin) -> Vec<u8> {
    let json = serde_json::to_vec(origin).expect("origin serializes");
    assert!(json.len() <= MAX_JSON, "origin too large");
    let mut out = Vec::with_capacity(BEGIN.len() + json.len() + TAIL);
    out.extend_from_slice(BEGIN);
    out.extend_from_slice(&json);
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(END);
    out
}

/// Reads only the end of the file (the exe is several MB).
pub fn read_file(path: &Path) -> Option<Origin> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.seek(SeekFrom::End(0)).ok()? as usize;
    let take = len.min(BEGIN.len() + MAX_JSON + TAIL);
    f.seek(SeekFrom::Start((len - take) as u64)).ok()?;
    let mut tail = vec![0; take];
    f.read_exact(&mut tail).ok()?;
    read(&tail)
}

/// The trailer ending at `end`: (origin, trailer size).
fn parse_tail(bytes: &[u8], end: usize) -> Option<(Origin, usize)> {
    let b = &bytes[..end];
    if b.len() < BEGIN.len() + TAIL || &b[b.len() - END.len()..] != END {
        return None;
    }
    let len_at = b.len() - TAIL;
    let n = u32::from_le_bytes(b[len_at..len_at + 4].try_into().ok()?) as usize;
    if n > MAX_JSON || n + BEGIN.len() > len_at {
        return None;
    }
    let json_at = len_at - n;
    if &b[json_at - BEGIN.len()..json_at] != BEGIN {
        return None;
    }
    let origin = serde_json::from_slice(&b[json_at..len_at]).ok()?;
    Some((origin, BEGIN.len() + n + TAIL))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(name: &str) -> Origin {
        Origin {
            page: "http://192.168.1.20:47800".into(),
            address: "192.168.1.20:47800".into(),
            name: name.into(),
            id: "ab".repeat(32),
            version: "1.2.3".into(),
        }
    }

    #[test]
    fn round_trip_and_replace() {
        let program = b"MZ fake program bytes".to_vec();
        assert_eq!(read(&program), None);
        assert_eq!(size(&program), 0);

        let mut first = program.clone();
        first.extend(build(&origin("Desk PC")));
        assert_eq!(read(&first), Some(origin("Desk PC")));
        assert_eq!(strip(&first), &program[..]);

        // A copy that hands itself on replaces the trailer instead of stacking them.
        let mut second = strip(&first).to_vec();
        second.extend(build(&origin("Laptop \"2\" ü")));
        assert_eq!(read(&second).unwrap().name, "Laptop \"2\" ü");
        assert_eq!(strip(&second), &program[..]);
    }

    #[test]
    fn rejects_damaged_trailers() {
        let mut b = b"program".to_vec();
        b.extend(build(&origin("x")));
        let n = b.len();
        let mut wrong_len = b.clone();
        wrong_len[n - TAIL] ^= 1;
        assert_eq!(read(&wrong_len), None);
        let mut bad_json = b.clone();
        bad_json[BEGIN.len() + 7 + 2] = b'!';
        assert_eq!(read(&bad_json), None);
        assert_eq!(read(END), None);
        let mut huge = b"LANESCF1".to_vec();
        huge.extend(u32::MAX.to_le_bytes());
        huge.extend(END);
        assert_eq!(read(&huge), None);
    }

    #[test]
    fn reads_only_the_tail_of_a_big_file() {
        let path = std::env::temp_dir().join(format!("lanes-overlay-{}", std::process::id()));
        let mut b = vec![0x90u8; 3 * 1024 * 1024];
        b.extend(build(&origin("Desk PC")));
        std::fs::write(&path, &b).unwrap();
        assert_eq!(read_file(&path), Some(origin("Desk PC")));
        std::fs::write(&path, b"short").unwrap();
        assert_eq!(read_file(&path), None);
        let _ = std::fs::remove_file(path);
    }
}

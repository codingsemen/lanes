//! Encoded video frames over unreliable datagrams.
//!
//! A frame is split into `N` data chunks of `P` bytes (the last one shorter). Every group of `K`
//! data chunks is followed by one XOR parity chunk, which repairs a single lost chunk per group.
//! The receiver delivers a frame as soon as it is complete; anything older that is still missing
//! is declared lost, and decoding pauses until the next keyframe (which it requests).
//!
//! Datagram header (20 bytes, little endian):
//! `magic u8 | desktop u8 | frame_id u32 | flags u8 | k u8 | index u16 | n u16 | p u16 | len u32 | stream u16`
//!
//! `stream` tags one session's video: several sessions can run one after another over the same
//! connection, and late datagrams of an earlier one (with higher frame ids) must not be taken
//! for this one's.

use std::collections::BTreeMap;

pub const HEADER_LEN: usize = 20;
const MAGIC: u8 = 0xD1;
const FLAG_KEY: u8 = 1;
const FLAG_PARITY: u8 = 2;
/// A frame still incomplete after this many newer frames started is lost.
const STALE_AFTER: u32 = 4;
const MAX_PENDING: usize = 32;
pub const DEFAULT_FEC_GROUP: u8 = 8;
/// The "desktop" number of the viewer's camera (sent from the viewer to the host).
pub const CAMERA: u8 = 0xCA;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoError {
    TooShort,
    BadMagic,
    Inconsistent(&'static str),
    FrameTooLarge(usize),
    DatagramTooSmall(usize),
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for VideoError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    desktop: u8,
    frame_id: u32,
    keyframe: bool,
    parity: bool,
    k: u8,
    index: u16,
    n: u16,
    p: u16,
    len: u32,
    stream: u16,
}

impl Header {
    fn write(&self, out: &mut Vec<u8>) {
        out.push(MAGIC);
        out.push(self.desktop);
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.push(if self.keyframe { FLAG_KEY } else { 0 } | if self.parity { FLAG_PARITY } else { 0 });
        out.push(self.k);
        out.extend_from_slice(&self.index.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        out.extend_from_slice(&self.p.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.stream.to_le_bytes());
    }

    fn read(d: &[u8]) -> Result<Self, VideoError> {
        if d.len() < HEADER_LEN {
            return Err(VideoError::TooShort);
        }
        if d[0] != MAGIC {
            return Err(VideoError::BadMagic);
        }
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        let h = Header {
            desktop: d[1],
            frame_id: u32_at(2),
            keyframe: d[6] & FLAG_KEY != 0,
            parity: d[6] & FLAG_PARITY != 0,
            k: d[7],
            index: u16_at(8),
            n: u16_at(10),
            p: u16_at(12),
            len: u32_at(14),
            stream: u16_at(18),
        };
        let payload = d.len() - HEADER_LEN;
        if h.n == 0 || h.p == 0 {
            return Err(VideoError::Inconsistent("empty frame geometry"));
        }
        if h.len as u64 > h.n as u64 * h.p as u64 || (h.len as u64) <= (h.n as u64 - 1) * h.p as u64 {
            return Err(VideoError::Inconsistent("length does not match chunk count"));
        }
        if h.parity {
            let groups = (h.n as usize).div_ceil(h.k.max(1) as usize);
            if h.k == 0 || h.index as usize >= groups || payload != h.p as usize {
                return Err(VideoError::Inconsistent("bad parity chunk"));
            }
        } else if h.index >= h.n || payload != h.chunk_len(h.index) {
            return Err(VideoError::Inconsistent("bad data chunk"));
        }
        Ok(h)
    }

    fn chunk_len(&self, index: u16) -> usize {
        if index + 1 == self.n { self.len as usize - (self.n as usize - 1) * self.p as usize } else { self.p as usize }
    }
}

/// Desktop a datagram belongs to (for routing to the right [`Reassembler`]).
pub fn peek_desktop(datagram: &[u8]) -> Option<u8> {
    (datagram.len() >= HEADER_LEN && datagram[0] == MAGIC).then(|| datagram[1])
}

pub struct Packetizer {
    desktop: u8,
    next_frame_id: u32,
    fec_group: u8,
    stream: u16,
}

impl Packetizer {
    /// `fec_group` = data chunks per parity chunk; 0 disables FEC.
    pub fn new(desktop: u8, fec_group: u8) -> Self {
        Self { desktop, next_frame_id: 1, fec_group, stream: 0 }
    }

    /// Tags the datagrams with the session's stream id (see the module docs).
    pub fn with_stream(mut self, stream: u16) -> Self {
        self.stream = stream;
        self
    }

    /// Splits one encoded frame into datagrams no larger than `max_datagram` bytes.
    pub fn packetize(&mut self, data: &[u8], keyframe: bool, max_datagram: usize) -> Result<Vec<Vec<u8>>, VideoError> {
        if max_datagram <= HEADER_LEN + 16 {
            return Err(VideoError::DatagramTooSmall(max_datagram));
        }
        if data.is_empty() {
            return Err(VideoError::Inconsistent("empty frame"));
        }
        let p = (max_datagram - HEADER_LEN).min(u16::MAX as usize);
        let n = data.len().div_ceil(p).max(1);
        if n > u16::MAX as usize || data.len() > u32::MAX as usize {
            return Err(VideoError::FrameTooLarge(data.len()));
        }
        let p = data.len().div_ceil(n); // spread evenly over the chunks
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        let base = Header {
            desktop: self.desktop,
            frame_id,
            keyframe,
            parity: false,
            k: self.fec_group,
            index: 0,
            n: n as u16,
            p: p as u16,
            len: data.len() as u32,
            stream: self.stream,
        };

        let k = self.fec_group as usize;
        let mut out = Vec::with_capacity(n + if k > 0 { n.div_ceil(k) } else { 0 });
        let mut parity = vec![0u8; p];
        for i in 0..n {
            let chunk = &data[i * p..((i + 1) * p).min(data.len())];
            let mut dg = Vec::with_capacity(HEADER_LEN + chunk.len());
            Header { index: i as u16, ..base }.write(&mut dg);
            dg.extend_from_slice(chunk);
            out.push(dg);
            if k > 0 {
                xor_into(&mut parity, chunk);
                if (i + 1) % k == 0 || i + 1 == n {
                    let mut dg = Vec::with_capacity(HEADER_LEN + p);
                    Header { parity: true, index: (i / k) as u16, ..base }.write(&mut dg);
                    dg.extend_from_slice(&parity);
                    out.push(dg);
                    parity.iter_mut().for_each(|b| *b = 0);
                }
            }
        }
        Ok(out)
    }
}

fn xor_into(acc: &mut [u8], chunk: &[u8]) {
    acc.iter_mut().zip(chunk).for_each(|(a, b)| *a ^= b);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblyStats {
    pub frames_delivered: u64,
    pub frames_lost: u64,
    pub frames_skipped: u64,
    pub chunks_recovered: u64,
}

struct Partial {
    header: Header,
    chunks: Vec<Option<Vec<u8>>>,
    parity: BTreeMap<u16, Vec<u8>>,
    have: usize,
}

impl Partial {
    fn new(h: Header) -> Self {
        Self {
            header: Header { parity: false, index: 0, ..h },
            chunks: vec![None; h.n as usize],
            parity: BTreeMap::new(),
            have: 0,
        }
    }

    fn try_recover(&mut self, group: u16) -> bool {
        let k = self.header.k as usize;
        let Some(parity) = self.parity.get(&group) else { return false };
        let range = group as usize * k..((group as usize + 1) * k).min(self.chunks.len());
        let missing: Vec<usize> = range.clone().filter(|&i| self.chunks[i].is_none()).collect();
        let [lost] = missing[..] else { return false };
        let mut buf = parity.clone();
        for i in range {
            if let Some(c) = &self.chunks[i] {
                xor_into(&mut buf, c);
            }
        }
        buf.truncate(self.header.chunk_len(lost as u16));
        self.chunks[lost] = Some(buf);
        self.have += 1;
        true
    }
}

/// Reassembles frames of one desktop.
pub struct Reassembler {
    pending: BTreeMap<u32, Partial>,
    last_out: u32,
    newest_seen: u32,
    waiting_for_key: bool,
    key_request: bool,
    stats: ReassemblyStats,
    stream: u16,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            pending: BTreeMap::new(),
            last_out: 0,
            newest_seen: 0,
            waiting_for_key: true,
            key_request: false,
            stats: ReassemblyStats::default(),
            stream: 0,
        }
    }

    /// Takes only datagrams with this stream id (others belong to an earlier session).
    pub fn with_stream(mut self, stream: u16) -> Self {
        self.stream = stream;
        self
    }

    pub fn stats(&self) -> ReassemblyStats {
        self.stats
    }

    /// True once after data was lost: the caller should ask the host for a keyframe.
    pub fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.key_request)
    }

    /// Forces a pause until the next keyframe (e.g. the decoder had to drop a frame).
    pub fn resync(&mut self) {
        self.waiting_for_key = true;
        self.key_request = true;
    }

    pub fn push(&mut self, datagram: &[u8]) -> Result<Option<EncodedFrame>, VideoError> {
        let h = Header::read(datagram)?;
        if h.stream != self.stream {
            return Ok(None); // an earlier session's late datagram
        }
        if h.frame_id <= self.last_out {
            return Ok(None); // late or duplicate
        }
        self.newest_seen = self.newest_seen.max(h.frame_id);

        let part = self.pending.entry(h.frame_id).or_insert_with(|| Partial::new(h));
        let g = part.header;
        if (g.n, g.p, g.len, g.k, g.keyframe) != (h.n, h.p, h.len, h.k, h.keyframe) {
            return Err(VideoError::Inconsistent("chunk disagrees with frame"));
        }
        let payload = &datagram[HEADER_LEN..];
        let group = if h.parity {
            if part.parity.contains_key(&h.index) {
                return Ok(None);
            }
            part.parity.insert(h.index, payload.to_vec());
            Some(h.index)
        } else {
            let slot = &mut part.chunks[h.index as usize];
            if slot.is_some() {
                return Ok(None);
            }
            *slot = Some(payload.to_vec());
            part.have += 1;
            (h.k > 0).then(|| h.index / h.k as u16)
        };
        if let Some(group) = group
            && part.try_recover(group)
        {
            self.stats.chunks_recovered += 1;
        }

        let complete = part.have == part.chunks.len();
        let result = if complete { self.finish(h.frame_id) } else { None };
        self.expire_stale();
        Ok(result)
    }

    fn finish(&mut self, id: u32) -> Option<EncodedFrame> {
        let part = self.pending.remove(&id).expect("pending frame");
        let older: Vec<u32> = self.pending.range(..id).map(|(k, _)| *k).collect();
        for k in older {
            self.pending.remove(&k);
            self.lose();
        }
        self.last_out = id;
        let keyframe = part.header.keyframe;
        if keyframe {
            self.waiting_for_key = false;
        } else if self.waiting_for_key {
            self.stats.frames_skipped += 1;
            self.key_request = true;
            return None;
        }
        self.stats.frames_delivered += 1;
        let mut data = Vec::with_capacity(part.header.len as usize);
        part.chunks.into_iter().flatten().for_each(|c| data.extend_from_slice(&c));
        Some(EncodedFrame { frame_id: id, keyframe, data })
    }

    fn expire_stale(&mut self) {
        let stale: Vec<u32> =
            self.pending.keys().copied().filter(|&k| k.saturating_add(STALE_AFTER) <= self.newest_seen).collect();
        for k in stale {
            self.pending.remove(&k);
            self.last_out = self.last_out.max(k);
            self.lose();
        }
        while self.pending.len() > MAX_PENDING {
            let (&k, _) = self.pending.iter().next().expect("non-empty");
            self.pending.remove(&k);
            self.last_out = self.last_out.max(k);
            self.lose();
        }
    }

    fn lose(&mut self) {
        self.stats.frames_lost += 1;
        self.waiting_for_key = true;
        self.key_request = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    fn deliver(r: &mut Reassembler, dgs: &[Vec<u8>]) -> Vec<EncodedFrame> {
        dgs.iter().filter_map(|d| r.push(d).unwrap()).collect()
    }

    #[test]
    fn round_trip_without_loss() {
        let mut p = Packetizer::new(2, DEFAULT_FEC_GROUP);
        let mut r = Reassembler::new();
        let key = frame(10_000, 1);
        let dgs = p.packetize(&key, true, 1200).unwrap();
        assert!(dgs.iter().all(|d| d.len() <= 1200));
        assert_eq!(peek_desktop(&dgs[0]), Some(2));
        let out = deliver(&mut r, &dgs);
        assert_eq!(out, vec![EncodedFrame { frame_id: 1, keyframe: true, data: key }]);
        let small = frame(300, 2);
        let out = deliver(&mut r, &p.packetize(&small, false, 1200).unwrap());
        assert_eq!(out[0].data, small);
        assert!(!r.take_keyframe_request());
    }

    #[test]
    fn parity_repairs_one_loss_per_group_in_any_position() {
        for lost in 0..10 {
            let mut p = Packetizer::new(1, 4);
            let mut r = Reassembler::new();
            let data = frame(7 * 500 + 123, lost as u8);
            let mut dgs = p.packetize(&data, true, HEADER_LEN + 500).unwrap();
            assert_eq!(dgs.len(), 8 + 2, "8 data chunks + 2 parity");
            dgs.remove(lost);
            let out = deliver(&mut r, &dgs);
            assert_eq!(out.len(), 1, "lost datagram {lost}");
            assert_eq!(out[0].data, data);
        }
    }

    #[test]
    fn reordered_datagrams_still_assemble() {
        let mut p = Packetizer::new(1, 4);
        let mut r = Reassembler::new();
        let data = frame(5000, 9);
        let mut dgs = p.packetize(&data, true, 600).unwrap();
        dgs.reverse();
        assert_eq!(deliver(&mut r, &dgs)[0].data, data);
    }

    #[test]
    fn unrecoverable_loss_pauses_until_keyframe() {
        let mut p = Packetizer::new(1, 4);
        let mut r = Reassembler::new();
        deliver(&mut r, &p.packetize(&frame(2000, 0), true, 600).unwrap());
        let mut broken = p.packetize(&frame(2000, 1), false, 600).unwrap();
        broken.drain(0..2); // two chunks of the same group: parity can't help
        assert!(deliver(&mut r, &broken).is_empty());
        let next = deliver(&mut r, &p.packetize(&frame(500, 2), false, 600).unwrap());
        assert!(next.is_empty(), "P-frame after a loss must not reach the decoder");
        assert!(r.take_keyframe_request());
        assert!(!r.take_keyframe_request(), "request is reported once");
        let key = deliver(&mut r, &p.packetize(&frame(800, 3), true, 600).unwrap());
        assert_eq!(key.len(), 1);
        assert!(key[0].keyframe);
        let s = r.stats();
        assert_eq!((s.frames_delivered, s.frames_lost, s.frames_skipped), (2, 1, 1));
    }

    #[test]
    fn stale_partial_frames_expire() {
        let mut p = Packetizer::new(1, 0);
        let mut r = Reassembler::new();
        deliver(&mut r, &p.packetize(&frame(100, 0), true, 600).unwrap());
        let partial = p.packetize(&frame(2000, 1), false, 600).unwrap();
        r.push(&partial[0]).unwrap(); // never completes
        for i in 0..STALE_AFTER {
            // only first chunk of each newer frame, so nothing completes
            r.push(&p.packetize(&frame(2000, i as u8), false, 600).unwrap()[0]).unwrap();
        }
        assert_eq!(r.stats().frames_lost, 1);
        assert!(r.take_keyframe_request());
    }

    #[test]
    fn late_and_duplicate_datagrams_are_ignored() {
        let mut p = Packetizer::new(1, 4);
        let mut r = Reassembler::new();
        let a = p.packetize(&frame(900, 0), true, 600).unwrap();
        let b = p.packetize(&frame(900, 1), false, 600).unwrap();
        assert_eq!(deliver(&mut r, &a).len(), 1);
        assert_eq!(deliver(&mut r, &a).len(), 0, "duplicates");
        assert_eq!(deliver(&mut r, &b).len(), 1);
        assert_eq!(deliver(&mut r, &a).len(), 0, "late");
    }

    #[test]
    fn rejects_malformed_datagrams() {
        let mut r = Reassembler::new();
        assert_eq!(r.push(&[0; 5]), Err(VideoError::TooShort));
        assert_eq!(r.push(&[0; 40]), Err(VideoError::BadMagic));
        let mut p = Packetizer::new(1, 4);
        let mut dg = p.packetize(&frame(900, 0), true, 600).unwrap().remove(0);
        dg.truncate(dg.len() - 1);
        assert!(matches!(r.push(&dg), Err(VideoError::Inconsistent(_))));
        assert!(p.packetize(&[], true, 600).is_err());
        assert_eq!(p.packetize(&[1], true, 20), Err(VideoError::DatagramTooSmall(20)));
    }

    #[test]
    fn single_byte_and_exact_multiple_frames() {
        let mut p = Packetizer::new(1, 2);
        let mut r = Reassembler::new();
        for len in [1usize, 580, 580 * 3, 580 * 3 + 1] {
            let data = frame(len, 4);
            let mut dgs = p.packetize(&data, true, 600).unwrap();
            dgs.remove(0);
            assert_eq!(deliver(&mut r, &dgs)[0].data, data, "len {len}");
        }
    }

    #[test]
    fn late_datagrams_of_an_earlier_session_are_ignored() {
        // The earlier session got far (high frame ids); its late datagrams arrive first.
        let mut old = Packetizer::new(1, 4).with_stream(7);
        for _ in 0..500 {
            old.packetize(&frame(100, 0), false, 300).unwrap();
        }
        let late = old.packetize(&frame(900, 1), true, 300).unwrap();
        let mut r = Reassembler::new().with_stream(8);
        assert!(deliver(&mut r, &late).is_empty(), "not this session's");
        let mut new = Packetizer::new(1, 4).with_stream(8);
        let got = deliver(&mut r, &new.packetize(&frame(900, 2), true, 300).unwrap());
        assert_eq!(got.len(), 1, "the new session's first frame still comes through");
        assert_eq!(got[0].data, frame(900, 2));
    }
}

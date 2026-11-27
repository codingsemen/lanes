//! Sound over datagrams: 48 kHz stereo 16-bit PCM, 5 ms per packet.
//!
//! Uncompressed on purpose: about 1.5 Mbit/s is nothing on a LAN, and there is no codec delay.
//! A lost packet is 5 ms of silence. Datagram: `magic u8 | stream u16 | seq u32 | samples…`
//! (little endian; samples interleaved left, right). `stream` is the session's tag (as for video).

pub const MAGIC: u8 = 0xA1;
pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Frames (left + right) per packet: 5 ms.
pub const FRAMES_PER_PACKET: usize = 240;
pub const SAMPLES_PER_PACKET: usize = FRAMES_PER_PACKET * CHANNELS;
pub const HEADER_LEN: usize = 7;

pub fn is_audio(datagram: &[u8]) -> bool {
    datagram.first() == Some(&MAGIC)
}

/// One packet of interleaved samples.
pub fn packet(stream: u16, seq: u32, samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + samples.len() * 2);
    out.push(MAGIC);
    out.extend_from_slice(&stream.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// `(stream, seq, samples)`, or `None` if it isn't a well-formed audio packet.
pub fn parse(d: &[u8]) -> Option<(u16, u32, Vec<i16>)> {
    if !is_audio(d) || d.len() < HEADER_LEN || !(d.len() - HEADER_LEN).is_multiple_of(2 * CHANNELS) {
        return None;
    }
    let stream = u16::from_le_bytes([d[1], d[2]]);
    let seq = u32::from_le_bytes([d[3], d[4], d[5], d[6]]);
    let samples = d[HEADER_LEN..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Some((stream, seq, samples))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_round_trip_and_fit_a_datagram() {
        let samples: Vec<i16> = (0..SAMPLES_PER_PACKET as i16).map(|i| i * 37 - 4000).collect();
        let p = packet(9, 42, &samples);
        assert!(p.len() <= 1200, "{} bytes fits the smallest QUIC datagram", p.len());
        assert_eq!(parse(&p), Some((9, 42, samples)));
        assert_eq!(parse(&p[..p.len() - 1]), None, "odd length");
        assert!(!is_audio(&[0xD1, 1, 2]), "video magic");
    }
}

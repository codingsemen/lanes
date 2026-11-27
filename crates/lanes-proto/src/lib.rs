//! Lanes wire protocol.
//!
//! One QUIC connection per session:
//! - a bidirectional stream for control messages ([`msg`]), length-prefixed postcard;
//! - unreliable datagrams for video ([`video`]), chunked with XOR parity per group.

pub mod audio;
pub mod msg;
pub mod video;

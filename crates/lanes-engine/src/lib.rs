//! Lanes streaming engine.
//!
//! - [`trust`]: machine identity, mutual TLS, pairing codes, trusted devices
//! - [`discovery`]: finding other PCs running Lanes on the LAN (UDP beacons)
//! - [`codec`]: H.264 via openh264 (software; platforms add hardware encoders behind the same API)
//! - [`audio`]: the host's sound as PCM datagrams
//! - [`media`]: platform seams (screen capture, input injection, frame presentation)
//! - [`clipboard`]: the clipboard's text, shared both ways during a session
//! - [`lan`]: what counts as the local network (Lanes refuses everything else)
//! - [`host`] / [`client`]: the two ends of a session over QUIC

pub mod client;
pub mod clipboard;
pub mod codec;
pub mod discovery;
pub mod host;
pub mod lan;
pub mod media;
pub mod net;
pub mod trust;
pub mod update;

pub use lanes_proto::audio;
pub use lanes_proto::msg::{
    Codec, DesktopInfo, DesktopRequest, EncoderChoice, InputEvent, MouseButton, VIRTUAL_SCREEN, Welcome,
};

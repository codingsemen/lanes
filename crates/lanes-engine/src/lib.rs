//! Lanes streaming engine.
//!
//! - [`trust`]: machine identity, mutual TLS, pairing codes, trusted devices
//! - [`discovery`]: finding other PCs running Lanes on the LAN (UDP beacons)
//! - [`codec`]: H.264 via openh264 (software; GPU encoders come later behind the same API)
//! - [`media`]: platform seams (screen capture, input injection, frame presentation)
//! - [`lan`]: what counts as the local network (Lanes refuses everything else)
//! - [`host`] / [`client`]: the two ends of a session over QUIC

pub mod client;
pub mod codec;
pub mod discovery;
pub mod host;
pub mod lan;
pub mod media;
mod net;
pub mod trust;

pub use lanes_proto::msg::{DesktopInfo, DesktopRequest, InputEvent, MouseButton, Welcome};

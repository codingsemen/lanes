//! Sound through cpal (WASAPI on Windows, Core Audio on the Mac): playing what arrives over the
//! network, and the microphone for sending to the PC being viewed.

pub mod mic;
pub mod out;

//! Control messages on the reliable stream. Each message is `u32 LE length` + postcard body.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 8;
/// `DesktopRequest::source_display` from here on: the host's virtual screen number
/// (`VIRTUAL_SCREEN` = the first), made if needed, never one of its own screens.
pub const VIRTUAL_SCREEN: u32 = 1000;
/// Upper bound for one control message; protects against garbage lengths.
pub const MAX_MESSAGE: usize = 2 * 1024 * 1024;

/// The longest clipboard text shared (UTF-8 bytes); longer text stays where it was copied.
pub const MAX_CLIPBOARD: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello(Hello),
    Input(InputEvent),
    /// The client lost data and needs an IDR frame to resume decoding.
    RequestKeyframe {
        desktop: u8,
    },
    Ping {
        client_time_us: u64,
    },
    /// Text copied on the viewer (`Hello::clipboard`): the host puts it on its clipboard.
    Clipboard {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u16,
    pub client_name: String,
    pub desktops: Vec<DesktopRequest>,
    /// Tags this session's video and audio datagrams (`video::Packetizer::with_stream`).
    pub stream_tag: u16,
    /// Send the host's sound (`audio` datagrams).
    pub audio: bool,
    /// The viewer sends its microphone (`audio` datagrams, same stream tag); the host plays it
    /// into a virtual microphone.
    pub mic: bool,
    /// The viewer sends its camera (video datagrams for `video::CAMERA`, same stream tag); the
    /// host shows it as a camera other apps can pick.
    pub camera: bool,
    /// Send the camera only while an app on the host uses it: the host says when
    /// (`HostMsg::CameraWanted`) and the viewer waits for that before turning its camera on.
    pub camera_on_demand: bool,
    /// Share the clipboard's text both ways (`ClientMsg::Clipboard`, `HostMsg::Clipboard`).
    pub clipboard: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopRequest {
    /// 1-based desktop number chosen by the client.
    pub desktop: u8,
    /// Host display to stream (0 = left-most).
    pub source_display: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Largest picture height the client wants (the host scales down, keeping the aspect);
    /// 0 = the display's own size.
    pub max_height: u32,
    /// Draw the host's mouse pointer into the picture. Off: the viewer's own pointer is the
    /// only one (it moves instantly; the host's arrives one round trip late).
    pub show_cursor: bool,
    /// The codec the viewer wants (it can decode it); the host may fall back to H.264.
    pub codec: Codec,
    pub encoder: EncoderChoice,
    /// If the host has no display `source_display`, make a virtual screen of this size (pixels),
    /// where it can.
    pub virtual_size: Option<(u32, u32)>,
    /// Where this lane's monitor is, relative to lane 1's (top-left corners, viewer's pixels):
    /// the host arranges its virtual screens the same way, so the pointer crosses where expected.
    pub place: Option<(i32, i32)>,
    /// Lane 1 is a virtual screen and the host's own screens mirror it (they hold no windows).
    pub mirror_own: bool,
}

/// Video codec of a desktop's stream (Annex B in either case).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
        }
    }
}

/// Which encoder the host uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderChoice {
    /// The hardware encoder if the host has one, else software.
    #[default]
    Auto,
    Hardware,
    Software,
}

/// How a desktop's stream is doing on the host, sent every few seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStats {
    pub desktop: u8,
    /// Frames sent per second × 10.
    pub fps_x10: u32,
    /// Frames the screen capture delivered per second × 10 (0 if the platform can't tell).
    pub captured_fps_x10: u32,
    /// Average encode time in microseconds.
    pub encode_us: u32,
    pub width: u32,
    pub height: u32,
    /// "VideoToolbox", "openh264", …
    pub encoder: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostMsg {
    /// The client is new to this host; its user must allow it. Both sides show `code`.
    PairingRequired {
        code: u32,
    },
    Welcome(Welcome),
    Rejected {
        reason: String,
    },
    Pong {
        client_time_us: u64,
    },
    /// A requested desktop could not be started (e.g. display does not exist).
    DesktopError {
        desktop: u8,
        reason: String,
    },
    Stats(StreamStats),
    /// Something the viewer's user should know (shown as a message).
    Notice {
        text: String,
    },
    /// Text copied on the host (`Hello::clipboard`): the viewer puts it on its clipboard.
    Clipboard {
        text: String,
    },
    /// Whether an app on the host uses the camera (`Hello::camera_on_demand`): the viewer turns
    /// its camera on or off. Sent at the start and on every change.
    CameraWanted {
        on: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub host_name: String,
    pub desktops: Vec<DesktopInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopInfo {
    pub desktop: u8,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// What the host actually sends (it falls back to H.264 if it can't encode the wish).
    pub codec: Codec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Absolute position on a desktop, normalized to 0..=65535 per axis.
    MouseMove {
        desktop: u8,
        x: u16,
        y: u16,
    },
    MouseButton {
        button: MouseButton,
        down: bool,
    },
    /// Wheel delta in Windows units (120 = one notch).
    Wheel {
        delta: i16,
        horizontal: bool,
    },
    /// Keyboard scan code (set 1) as reported by the client OS.
    Key {
        scancode: u16,
        extended: bool,
        down: bool,
    },
    /// Release every pressed key/button (client lost focus).
    ReleaseAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MsgError {
    TooLarge(usize),
    Decode(String),
}

impl std::fmt::Display for MsgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(n) => write!(f, "control message of {n} bytes exceeds {MAX_MESSAGE}"),
            Self::Decode(e) => write!(f, "invalid control message: {e}"),
        }
    }
}

impl std::error::Error for MsgError {}

/// Length-prefixed encoding of one message.
pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    let body = postcard::to_stdvec(msg).expect("protocol types always serialize");
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Validates a length prefix before reading the body.
pub fn body_len(prefix: [u8; 4]) -> Result<usize, MsgError> {
    let n = u32::from_le_bytes(prefix) as usize;
    if n > MAX_MESSAGE { Err(MsgError::TooLarge(n)) } else { Ok(n) }
}

pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, MsgError> {
    postcard::from_bytes(body).map_err(|e| MsgError::Decode(e.to_string()))
}

/// The protocol of a hello that doesn't decode (another version's): it's the first field, so
/// every version can read it and say what to update.
pub fn hello_protocol(body: &[u8]) -> Option<u16> {
    let (&variant, rest) = body.split_first()?;
    if variant != 0 {
        return None; // not `ClientMsg::Hello`
    }
    postcard::take_from_bytes::<u16>(rest).ok().map(|(p, _)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(m: T) {
        let bytes = encode(&m);
        let n = body_len(bytes[..4].try_into().unwrap()).unwrap();
        assert_eq!(n, bytes.len() - 4);
        assert_eq!(decode::<T>(&bytes[4..]).unwrap(), m);
    }

    #[test]
    fn messages_round_trip() {
        round_trip(ClientMsg::Hello(Hello {
            protocol: PROTOCOL_VERSION,
            client_name: "laptop".into(),
            desktops: vec![DesktopRequest {
                desktop: 1,
                source_display: 0,
                fps: 60,
                bitrate_kbps: 20_000,
                max_height: 1080,
                show_cursor: false,
                codec: Codec::Hevc,
                encoder: EncoderChoice::Software,
                virtual_size: Some((2560, 1440)),
                place: Some((-1920, 0)),
                mirror_own: true,
            }],
            stream_tag: 7,
            audio: true,
            mic: true,
            camera: true,
            camera_on_demand: true,
            clipboard: true,
        }));
        round_trip(HostMsg::Notice { text: "Microphone: install BlackHole".into() });
        round_trip(HostMsg::Clipboard { text: "copied on the Mac\nsecond line".into() });
        round_trip(ClientMsg::Clipboard { text: "ü € 🙂".into() });
        round_trip(HostMsg::CameraWanted { on: false });
        round_trip(ClientMsg::Input(InputEvent::MouseMove { desktop: 2, x: 65535, y: 0 }));
        round_trip(ClientMsg::Input(InputEvent::Key { scancode: 0x1D, extended: true, down: false }));
        round_trip(HostMsg::Welcome(Welcome {
            host_name: "pc".into(),
            desktops: vec![DesktopInfo { desktop: 1, width: 2560, height: 1440, fps: 60, codec: Codec::Hevc }],
        }));
        round_trip(HostMsg::Rejected { reason: "pairing was declined".into() });
        round_trip(HostMsg::PairingRequired { code: 482_913 });
    }

    #[test]
    fn any_versions_hello_tells_its_protocol() {
        // Version 7's hello: protocol, name, no desktops, tag, three flags.
        #[derive(Serialize)]
        enum OldMsg {
            Hello { protocol: u16, client_name: String, desktops: Vec<u8>, stream_tag: u16, a: bool, m: bool, c: bool },
        }
        let old = encode(&OldMsg::Hello {
            protocol: 7,
            client_name: "pc".into(),
            desktops: vec![],
            stream_tag: 9,
            a: true,
            m: true,
            c: false,
        });
        assert!(decode::<ClientMsg>(&old[4..]).is_err());
        assert_eq!(hello_protocol(&old[4..]), Some(7));
        assert_eq!(hello_protocol(&encode(&ClientMsg::Ping { client_time_us: 1 })[4..]), None);
    }

    #[test]
    fn input_events_are_tiny() {
        let n = encode(&ClientMsg::Input(InputEvent::MouseMove { desktop: 1, x: 40000, y: 40000 })).len();
        assert!(n <= 16, "{n} bytes");
    }

    #[test]
    fn the_longest_clipboard_text_fits_a_message() {
        let n = encode(&HostMsg::Clipboard { text: "x".repeat(MAX_CLIPBOARD) }).len() - 4;
        assert!(body_len((n as u32).to_le_bytes()).is_ok());
    }

    #[test]
    fn rejects_oversized_and_garbage() {
        assert_eq!(body_len((MAX_MESSAGE as u32 + 1).to_le_bytes()), Err(MsgError::TooLarge(MAX_MESSAGE + 1)));
        assert!(decode::<ClientMsg>(&[0xFF, 0xFF, 0xFF]).is_err());
    }
}

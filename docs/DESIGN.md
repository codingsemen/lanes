# Design notes

Goal: one app on every machine that shows another machine's screens with high resolution and low
latency, with sound, microphone, camera and clipboard, and several remote screens at once.

## References

| | Latency on LAN | Virtual screens | Mic / camera | Open |
|---|---|---|---|---|
| Sunshine/Apollo + Moonlight | ★★★ | per client (Apollo) | mic in forks, no camera | GPLv3 |
| Parsec | ★★★ | paid, max 3 | mic, no camera | ✗ |
| RDP | ★ | session only | both | ✗ |
| RustDesk | ★★ | yes | mic | AGPL |

None covers everything, so Lanes is its own engine (Parsec-style) with these as benchmarks.

## Decisions

- **Rust**, one native program per platform; the `windows` crate for Win32/COM/Media Foundation.
- **QUIC** (TLS 1.3): video as datagrams with parity, everything else on streams; one connection
  per session, encrypted and mutually authenticated.
- **Lanes = screens:** each remote screen is its own stream and window. A Mac adds virtual
  screens (CGVirtualDisplay) when it has too few. Separate Windows sessions (several logins) need
  server licences: out of scope.
- **Forward data, not USB devices:** microphone and camera go as audio and video into virtual
  devices on the other machine (BlackHole, OBS Virtual Camera on a Mac). USB/IP stays an idea for
  dongles and the like.
- **No drivers of our own:** only signed third-party ones (writing Mac audio/camera drivers would
  need an Apple Developer ID).
- **Keys by position**, translated to the Mac's modifiers; Windows shortcuts are turned into the
  Mac's on the PC.

## Sources

Apollo · github.com/ClassicOldSong/Apollo — Parsec virtual displays · support.parsec.app/hc/en-us/articles/360054478211
— usbipd-win · github.com/dorssel/usbipd-win — MFCreateVirtualCamera ·
learn.microsoft.com/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera

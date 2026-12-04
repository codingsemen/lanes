# Roadmap

Rule: fix and harden what exists before starting something new. New ideas go to **Ideas**.

## Done

- Own engine in Rust: QUIC/TLS 1.3, video datagrams with error correction, end-to-end tests
- Discovery, pairing confirmed on both sides, pinned certificates, local network only
- 1–3 lanes at up to 60 fps, overlay menu, full screen, live switching, virtual screens on a Mac
- Mac: ScreenCaptureKit capture, VideoToolbox H.264/HEVC, permissions and firewall checks,
  stable signing, VPN support (remembered PCs, standby connections, LAN-pinned sockets)
- Windows on the Mac's virtual screens go back there when Lanes makes them again
- Viewing PC: Media Foundation hardware decoding, Direct3D 11 lane windows
- Sound from a Mac, microphone (BlackHole) and camera (OBS Virtual Camera) to a Mac, camera only
  while an app uses it, clipboard text both ways
- Keyboard: Windows key and its shortcuts, Alt+Tab, Ctrl+Esc, Ctrl → ⌘, Windows → ⌃, Alt → ⌥,
  Windows shortcuts on a Mac
- Mac views a PC: VideoToolbox decoding into IOSurfaces, lane windows, keys through an event
  tap (⌘ → Ctrl, ⌃ → Windows, ⌥ → Alt), mouse and scrolling, sound from a PC (WASAPI loopback)
- Download page with one-line installers, updates between paired PCs, start at login
- "Signal" design

## Next

**Reliability**
- Switching windows and screens on the Mac needs one click, and the keyboard follows (logging
  is in, waiting for logs from daily use)
- Copy and paste between Mac windows and between the machines, every time
- The PC's own standby connection to the Mac times out every few seconds (the Mac's works)
- Try camera on demand on a real call

**Performance**
- Reach 60 fps first: lanes measure 51 and 30 fps at 1440p. The host waits for each frame's
  encode (11 to 15 ms in VideoToolbox) before taking the next. Encode without waiting
- Draw the other machine's pointer locally (its shape, no delay)
- Adaptive bitrate from loss and round trip
- Above 60 fps, in this order, each only offered once measured:
  1. Mac virtual screens at 120 Hz (the mode takes a refresh rate, untested whether macOS keeps it)
  2. A probe in Check this Mac that reports the rate a 120 Hz virtual screen really delivers
  3. A PC as host: hardware encoding (Media Foundation: NVENC, AMF, Quick Sync) instead of
     openh264, then capture its real monitor at up to its refresh rate (180 Hz here)
  4. Optional virtual screens on a PC (an IddCx driver such as Virtual Display Driver)

**Release**
- Apple Developer account: own camera and microphone drivers (no OBS or BlackHole), notarized
  Mac builds without the Gatekeeper warning
- Windows code signing (SignPath Foundation, free for open source)
- A tagged release instead of only the latest main build

**Mac viewing a PC**
- Try it: picture, keys (⌘Tab), mouse, scrolling speed, sound
- Lane windows: overlay menu, remembered placement, lane switching while connected

**Smaller**
- Colour: BT.709 for VideoToolbox output
- Microphone: echo cancellation, clock drift handled by rate, not trimming

## Ideas

- Over the internet: paired machines only. Tailscale addresses first, then built in with iroh
  (hole punching, relay fallback). Needs real congestion control and adaptive bitrate
- Windows PC as host: GPU encoding (NVENC/AMF/QSV), virtual displays (IddCx)
- Mac viewing a PC: Mac shortcuts turned into Windows' (⌘← → Home, …), microphone and camera to the PC
- Windows shortcuts: plain keys in the Mac's Terminal (needs the front app), AltGr characters,
  Win+E, Win+D, Alt+←/→
- Pairing: code bound to the connection (TLS exporter), or typed instead of compared,
  standby connections only from paired devices
- Clipboard pictures and files, send the camera without viewing
- Run as a service (UAC prompts, lock screen)
- AV1 where the host has a hardware encoder
- Kick a single viewer, light theme, the other machine's real screen count in lane settings
- Wake-on-LAN, paired PCs on other subnets, Linux client
- Firewall rule on first start

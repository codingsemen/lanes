# Lanes — Roadmap

Own engine (Parsec-style), Rust. Rule: finish and harden the current milestone before starting the next.
New ideas go to **Backlog**.

## Milestone 1 — First picture (built)
- [x] Wire protocol: control messages, datagram packetizer, XOR FEC, loss → keyframe request
- [x] QUIC transport (TLS 1.3), H.264 (openh264), host and client loops, end-to-end tests
- [x] Windows: DXGI capture, SendInput, borderless lane windows per monitor

## Milestone 1.5 — Find, pair, window (built)
- [x] Brand: **Lanes**, logo, app icon, dark UI theme with Inter
- [x] LAN discovery (UDP beacons, instant leave), PCs listed automatically
- [x] Mutual TLS + pairing with a 6-digit code on both PCs, trusted devices (unpair in Settings)
- [x] Every PC shares and connects at the same time; "who is viewing this PC" card
- [x] App window: Devices, live lane switch (1–3), session card, pairing dialog, Settings, toasts
- [x] Tray only as background helper (open/quit); closing the window keeps the PC reachable
- [x] Invite: every PC serves a LAN download page (TCP 47800) with itself, a PowerShell one-liner
      that installs without SmartScreen, and an origin trailer in the exe (LANPARTY's mechanism);
      the new copy asks its origin directly, so it's found even without broadcast
- [x] Local network only: connections, beacons and the page refuse non-LAN addresses
- [ ] **Validate on real hardware** (PC + laptop, wired): discovery through the Windows firewall,
      pairing, picture, input, 1→3→2 lanes live, monitor placement, numbers in the session card,
      invite a third PC via the page and via PowerShell (firewall prompt covers TCP + UDP?)
- [ ] Fix whatever the first real run shows

## Milestone 2 — Parsec-level latency
- [ ] GPU H.264/HEVC encode via Media Foundation (NVENC/AMF/QSV), zero-copy from the capture texture
- [ ] GPU decode (D3D11VA) + D3D11 presenter in lane windows (replaces GDI)
- [ ] Draw the remote mouse pointer shape locally (Desktop Duplication pointer API)
- [ ] Keyboard hook in focused lane (Win key, Alt+Tab go to the other PC)
- [ ] Adaptive bitrate from loss/RTT; stats overlay in lane windows
- [ ] Audio (WASAPI loopback → Opus)

## Milestone 2.5 — macOS
Everything above the platform layer already builds on macOS (engine, discovery, pairing, invite
page, window); CI compiles and tests it on `macos-latest`. What's missing is the platform layer and
packaging:
- [ ] Capture: ScreenCaptureKit (macOS 12.3+) incl. the Screen Recording permission flow
- [ ] Input: CGEvent injection incl. the Accessibility permission flow; Cmd↔Ctrl mapping to/from Windows
- [ ] Lane windows: one NSWindow per monitor with a Metal (or wgpu) presenter
- [ ] VideoToolbox H.264 encode/decode
- [ ] Packaging: `Lanes.app` (universal binary), ad-hoc signed; built by a macOS CI job
- [ ] Invite for Mac visitors: `curl … | sh` one-liner (no quarantine flag, like PowerShell on Windows),
      Gatekeeper note for the manual download
- [ ] Cross-platform invite: a PC keeps the other platform's build it got (from a peer or a release),
      so a Windows PC can hand out the Mac app and the other way round

## Milestone 3 — Lanes from the app
- [ ] Virtual displays on the shared PC per lane (IddCx driver), sized to your monitor
- [ ] Run as a service (UAC prompts / lock screen, start with Windows)
- [ ] Clipboard sync

## Milestone 4 — Devices
- [ ] Microphone (Opus → virtual audio input), echo cancellation
- [ ] Camera (MF capture → H.264 → `MFCreateVirtualCamera` on the other PC)
- [ ] Generic USB via USB/IP automation

## Backlog
- Kick a single viewer (today: "Stop sharing" ends all)
- Light theme / follow system theme
- Show the other PC's real screen count in lane settings (instead of Screen 1–3)
- Wake-on-LAN for sleeping paired PCs
- Linux client
- Signed updates between PCs (ed25519 release proof like LANPARTY): a PC offers its newer build to the others
- Code signing (removes the SmartScreen warning for the manual download)
- Firewall rule on first start via an admin prompt (LANPARTY does this), if the Windows prompt proves unreliable
- Paired PCs on other subnets: remember their address and ask them directly, like the invite origin
- Public download page (GitHub Releases) for PCs outside the LAN

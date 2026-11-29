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
- [x] Local network only: connections, beacons and the page refuse non-LAN addresses
- [ ] **Validate on real hardware** (PC + laptop, wired): discovery through the Windows firewall,
      pairing, picture, input, 1→3→2 lanes live, monitor placement, numbers in the session card
- [ ] Fix whatever the first real run shows

## Milestone 1.6 — Share a Mac (current: Windows PC views the Mac)
- [x] Screen capture with ScreenCaptureKit (macOS 12.3+), Retina screens up to 2560×1600
- [x] Mouse and keyboard with CGEvent: PC keys by position, Ctrl→⌘, Windows key→⌃, Alt→⌥,
      double-clicks, scrolling, modifier flags on every event
- [x] Windows shortcuts on a Mac (Keys page, on by default): Home/End, Ctrl+arrows,
      Ctrl+Backspace/Del, Ctrl+Y, Ctrl+Tab, Alt+Tab, Alt+F4, Win alone (Spotlight), Win+Tab,
      Win+Shift+S, Print, Win+. turned into the Mac's shortcuts on the PC
- [x] Screen Recording / Accessibility: checked, macOS prompts, permission card with
      "Open System Settings" and "Restart Lanes"
- [x] App Nap off; closing the window minimizes to the Dock while the Mac is shared
- [x] `Lanes.app` built, ad-hoc signed and uploaded by CI on Apple Silicon; settings in
      `~/Library/Application Support/Lanes`
- [x] Stable signature (self-signed certificate from CI secrets) so permissions survive updates;
      "Reset and ask again" for entries from older builds
- [x] Firewall check with "Allow Lanes…"; discovery answers PCs directly when broadcasts only
      get through one way; `lanes diagnose` shows firewall and network
- [x] Download page (back, without the invite dialog): PowerShell and Terminal one-liners that
      install without SmartScreen/Gatekeeper blocks; Windows PCs hand out the Mac app
- [x] Several installed copies ("Lanes 2.app") detected, others moved to the Bin
- [x] Sockets pinned to the LAN adapter on macOS (VPN routes can't take Lanes' replies);
      Check this Mac shows the route and compares pinned vs. unpinned
- [x] Behind a company VPN: remembered PCs asked directly (installer remembers the PC it came
      from), standby connections from the Mac so the PC can start sessions over them; pinning
      only when a VPN took the route; Copy works (clipboard), buttons react to hover/press
- [ ] PC → Mac over standby connections: sessions run over either side's standby connection and
      connecting waits for one (Citrix lets into the Mac only replies to what the Mac sent, so
      only connections the Mac opened, or from the port it talked to, get through) — confirm
- [ ] Updates that spread by themselves (like LANPARTY): every Lanes hands out its own copy
      (Windows PCs also the Mac app); when a paired PC runs a newer CI build, fetch its copy over
      the paired QUIC connection, check it (newer CI version; on the Mac also the code signature's
      designated requirement), offer "Update" (swap the exe / the app bundle, start again).
      Replaces the Terminal line for updates (it stays for the first install)
- [ ] Pairing by typing the code: the host shows it, the connecting PC enters it (proves the
      connection end to end; replaces comparing + Allow)
- [x] Hardware H.264 on the Mac (VideoToolbox), fresh frames encoded at once, 60 fps default,
      3 lines per wheel notch; both sides' numbers in the viewing PC's log (fps per lane, what
      the host captured and sent, encode/decode time, round trip, drawing time)
- [x] Overlay button in lane windows (drag anywhere, lights up on hover): lanes, resolution and
      frame rate per PC, the other PC's pointer on/off, stats, disconnect
- [x] Devices page: Connections (who views whom, both ways); each PC's card keeps its own
      lanes and quality; OS shown
- [ ] Find why the Mac sends ~30 fps instead of 60 (data now arrives in the PC's log)
- [ ] The other PC's pointer drawn on the viewing PC (shape from the host, position local),
      like Parsec: the pointer looks like the Mac's and still moves without delay
- [ ] Decode on the GPU (Media Foundation / D3D11) and draw with Direct3D; overlay menu in the
      Lanes style instead of the Windows menu
- [x] Sound from the Mac: ScreenCaptureKit audio, 48 kHz stereo PCM in 5 ms datagrams, WASAPI
      playback on the PC with a 30–100 ms jitter buffer; Sound on/off in the overlay and Settings
- [x] Fixed: a lane stayed black after reconnecting over the same connection (stream tags);
      laggy start (QUIC slow start → fixed LAN window, 8 MB socket buffers); overlay panel in
      the Lanes style; VideoToolbox reads the capture's GPU buffer (no CPU copies)
- [ ] Sound from a Windows PC (WASAPI loopback) for when a Mac or another PC views it
- [x] Settings for the video path: encoder Auto/Hardware/Software and codec H.264/HEVC per PC;
      decoder Auto/Hardware/Software and pacing Lowest latency/Smooth for this PC
- [x] Direct3D 11 lane windows: flip-model swap chain (tearing allowed for lowest latency), GPU
      video processor for scaling and colour conversion, overlay drawn on the back buffer; GDI
      fallback
- [x] Hardware decoding with Media Foundation on the same device (H.264, HEVC with Microsoft's
      HEVC Video Extensions), NV12 textures drawn without a CPU copy; openh264 fallback
- [ ] Validate on the PC: Check this PC shows Direct3D/tearing/decoders; numbers before/after
- [ ] Colour: tag VideoToolbox output (BT.709) and convert accordingly; today both paths use
      BT.601 limited range like openh264
- [ ] AV1: needs an AV1 hardware encoder on the host (not on M1/M2 Macs; RTX 40, Arc, RX 7000)
- [ ] Mac as viewer: lane windows for other PCs' screens on the Mac (today the session connects
      but there's nothing to draw into); PC keys from the Mac keyboard (⌘→Ctrl)
- [ ] **Validate on the M2 Pro**: discovery both ways (Local Network prompt, firewall), pairing,
      picture, mouse, keyboard (German layout: ^ and < keys may be swapped on ISO Macs), 1 lane
- [ ] Fix whatever that run shows

## Milestone 2 — Parsec-level latency
- [ ] GPU H.264/HEVC encode via Media Foundation (NVENC/AMF/QSV), zero-copy from the capture texture
- [ ] GPU decode (D3D11VA) + D3D11 presenter in lane windows (replaces GDI)
- [ ] Draw the remote mouse pointer shape locally (Desktop Duplication pointer API)
- [ ] Keyboard hook in focused lane (Win key, Alt+Tab go to the other PC)
- [ ] Adaptive bitrate from loss/RTT; stats overlay in lane windows
- [ ] Audio (WASAPI loopback → Opus)
- [ ] Mac: VideoToolbox H.264 encode (software openh264 today)

## Milestone 3 — Lanes from the app
- [x] Virtual screens on a shared Mac (CGVirtualDisplay) for lanes it has no screen for, sized
      to the viewer's monitor or a fixed size; they stay until Lanes quits or they're removed
- [ ] Virtual displays on a shared Windows PC (IddCx driver)
- [x] Start at sign-in, in the background (Settings, on by default): Windows' Run key, a
      LaunchAgent on the Mac
- [ ] Run as a service (UAC prompts / lock screen); control apps running as administrator
- [x] Clipboard sync, text both ways while viewing (Settings → Share the clipboard); up to 1 MB
- [ ] Clipboard: pictures and files

## Milestone 4 — Devices
- [x] Microphone from the viewing PC to a Mac: captured with cpal, sent like the host's sound,
      played into BlackHole 2ch (free, signed by its makers; GPLv3, so Lanes installs their
      package through Homebrew with one password prompt, or links their page). An own Audio
      Server plug-in would need an Apple Developer ID (current macOS rejects ad-hoc HAL plug-ins)
- [ ] Echo cancellation for the microphone (today: use a headset)
- [x] Camera from the viewing PC to a Mac: Media Foundation capture (720p/1080p/4K), H.264 over
      the session (keyframe every second), decoded on the Mac and fed into "OBS Virtual Camera"
      (OBS's camera extension takes pictures from any app, as OBS feeds it; OBS needn't run).
      Lanes installs OBS with Homebrew and starts its virtual camera once. Not an official OBS
      interface. NDI was tried and dropped (big install, restart, more than needed)
- [x] Camera only while a Mac app uses it (built, to be tried): while Lanes doesn't feed OBS
      Virtual Camera, only apps make it run; while it feeds, the feed pauses for a moment every
      2 minutes to look (the app sees OBS's placeholder that long) unless AVFoundation's "in use
      by another app" proves to tell. The Mac says when (`CameraWanted`), the PC turns it on/off
- [x] Camera and microphone choice, camera size, microphone level and camera preview in Settings
- [ ] Send the camera without viewing
- [ ] Microphone clock drift: adjust the playback rate slowly instead of trimming the buffer
- [x] Tried and dropped: a microphone without BlackHole through a Core Audio process tap on
      Lanes' own (muted) playback, as a public aggregate device "Lanes Microphone". It carried
      the voice, but macOS doesn't let a tap-backed device be the default microphone, and call
      apps following "System default" dropped it between calls. BlackHole stays
- [ ] Option: an Apple Developer account ($99/yr) would let Lanes ship its own signed mic and
      camera drivers in one install

## Backlog
- The PC's own standby connection to the Mac times out every few seconds (the Mac's to the PC
  works and carries the sessions): quieter retries, or find out what blocks it
- Builds without GitHub's runners: `scripts/mac-build-local.sh` on the Mac; the Windows exe
  cross-built from Linux. Local (`-local`) builds aren't offered as updates
- Mac as viewer (lane windows on the Mac's displays); Mac menu bar item instead of the Dock
- Mac: stable code-signing identity so macOS keeps the permissions across updates (ad-hoc
  signatures change with every build); Developer ID + notarization if it gets shared wider
- Windows: CLI commands started from PowerShell return at once (windowed exe); bash/cmd wait
- Windows shortcuts in the Mac's Terminal: it has no keyboard selection (zsh prints Shift+→ as
  `;2C`; the zsh-shift-select plugin adds it), and the text-field shortcuts (⌘⇧←, ⌥⇧→) mean
  other things there; send Terminal the plain PC keys (needs the Mac to say which app is in front)
- Windows shortcuts: AltGr characters as typed on the PC (@ € { } come from other keys on a
  Mac layout), Win+E (Finder), Win+D (show desktop), Alt+←/→ (back/forward in browsers)
- Pairing code bound to the connection (TLS exporter) instead of the two fingerprints, which
  are broadcast: a prepared man in the middle at the very first pairing could make both codes match
- Standby connections only from paired devices
- Kick a single viewer (today: "Stop sharing" ends all)
- Light theme / follow system theme
- Show the other PC's real screen count in lane settings (instead of Screen 1–3)
- Wake-on-LAN for sleeping paired PCs
- Linux client
- Signed updates between PCs (ed25519 release proof like LANPARTY): a PC offers its newer build to the others
- Code signing (removes the SmartScreen warning for the manual download)
- Firewall rule on first start via an admin prompt (LANPARTY does this), if the Windows prompt proves unreliable
- Paired PCs on other subnets: remember their address and ask them directly

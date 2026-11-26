<p align="center"><img src="crates/lanes/assets/logo-512.png" width="96" alt="Lanes logo"></p>
<h1 align="center">Lanes</h1>
<p align="center"><b>Your PCs, side by side.</b><br>Low-latency remote desktop between your own PCs on the LAN.</p>

Open Lanes on two PCs and they find each other. Click **Pair & connect**, confirm the code on the
other PC once, and its screens open in windows on your monitors. Each remote screen is a **lane**;
open 1, 2 or 3 lanes, and switch any time. Every PC can share and connect, at the same time.

![Devices](docs/screenshots/devices.png)

| First connection | Settings |
|---|---|
| ![Pairing](docs/screenshots/pairing.png) | ![Settings](docs/screenshots/settings.png) |

## How it works

```
other PC                                                              this PC
screen capture ─► H.264 ─► QUIC datagrams (+ error correction) ─► decode ─► lane window on your monitor
input injection ◄──────────── encrypted control stream ◄──────────────── your mouse and keyboard
```

- **Discovery:** every running Lanes announces itself on the local network (UDP 47801) and lists
  the others. PCs it has heard from also get its announcements directly, so one direction of
  broadcast getting through (Wi-Fi often drops them towards laptops) is enough for both.
- **Pairing:** both PCs have their own certificate. The first connection asks the other PC's user to
  allow it; both show the same 6-digit code (derived from both certificates, so a man in the middle
  can't fake it). After that the two PCs trust each other; unpair any time in Settings.
- **Local network only:** connections and beacons are refused unless they come
  from this PC, a private range (10/8, 172.16/12, 192.168/16, fc00::/7), a link-local address, or a
  network this PC is attached to.
- **Transport:** QUIC/TLS 1.3 over UDP 47800. Video in unreliable datagrams with parity (one lost
  packet per 8 is repaired), input on a reliable stream.
- **Codec:** H.264, software for now (~30 fps at 1440p, ~60 fps at 1080p depending on the CPU).
  GPU encoding (NVENC/AMF/QSV) is next on the roadmap.

## Use

1. Run `lanes.exe` on each PC. Allow it through the Windows firewall when asked (private networks).
2. Pick how many **lanes** you want (1–3), click **Pair & connect** on the PC you want to see.
3. On that PC, check the code and press **Allow** (first time only).
4. In a lane window, everything goes to the other PC. **Ctrl+Alt+Shift+Q** disconnects.

Closing the window keeps Lanes in the tray so your PC stays reachable (Settings → *Keep running in
the tray*). Tray → *Quit* to stop it.

## Sharing a Mac

Lanes runs on Apple Silicon Macs too, so a Windows PC can view and control a Mac. Every green
push to `main` puts `lanes.exe` and `Lanes-macOS.zip` on the pre-release
[Latest main build](https://github.com/codingsemen/lanes/releases/tag/latest).

1. Unzip `Lanes-macOS.zip`, move **Lanes.app** to *Applications*. It isn't notarized by Apple, so
   remove the download flag once in Terminal: `xattr -dr com.apple.quarantine /Applications/Lanes.app`
2. Open Lanes. Allow **Local Network** when macOS asks.
3. The window lists what's still missing, each with a button:
   - **Screen & System Audio Recording**, to show the screens (restart Lanes after allowing it)
   - **Accessibility**, for mouse and keyboard
   - **Firewall**, if it's on: Lanes has to be allowed to accept connections, otherwise your PCs
     see the Mac but can't connect (**Allow Lanes…** asks for an administrator password)
4. On the Windows PC, the Mac appears under Nearby PCs. Set lanes to 1 for a single-screen Mac.

Keys go by position (your Mac's layout decides the character). Shortcuts work the PC way:
**Ctrl → ⌘**, **Alt → ⌥**, **Windows key → ⌃**. Closing the window minimizes Lanes to the Dock
while the Mac is shared. `lanes diagnose` (in `Lanes.app/Contents/MacOS`) checks permissions,
firewall, network and screen capture.

macOS remembers permissions per signing certificate. CI signs with one fixed certificate (repo
secrets `MACOS_CERT_P12` / `MACOS_CERT_PASSWORD`, see docs/BUILD.md), so new builds keep them.
If System Settings shows Lanes as allowed but Lanes still asks, that entry belongs to a build with
another signature: **Reset and ask again** in Lanes removes it.

## Command line

```
lanes host [--synthetic] [--accept-new]   share this PC from a console (test pattern without capture)
lanes discover                            list PCs running Lanes on the network
lanes connect NAME|ADDRESS                connect without windows and print stream stats
lanes devices | forget NAME               paired devices
lanes set-lanes <1-3> | settings-path | --version
lanes diagnose [--input]                  check permissions, firewall, network, capture and encoder
```

## Files

`%APPDATA%\Lanes\`: `settings.json`, `trusted.json` (paired devices), `identity.*.der` (this PC's
certificate), `logs\`. Settings from the earlier `local-desktop` folder are moved over on first start.

## Current limitations

- Built and tested end-to-end on Linux (real QUIC/UDP, discovery, pairing, the UI itself); the
  Windows capture, input and lane-window code is compiled and linted but **not yet run on Windows**.
- A Mac can be shared (viewed from a PC) but can't view other PCs yet; software H.264 on the Mac.
- Software H.264; Win key / Alt+Tab stay local; no audio, clipboard, mic, camera or USB yet;
  the other PC streams its existing monitors (virtual displays come later). See the roadmap.

Docs: [design & references](docs/EVALUATION.md) · [roadmap](docs/ROADMAP.md) · [building](docs/BUILD.md)

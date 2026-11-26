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

## Invite another PC

Lanes not on the other PC yet? Every running Lanes hands itself out. Click **Invite a PC**, then on
the new PC either open the address in a browser or paste the PowerShell line:

```
irm http://192.168.1.20:47800/install.ps1 | iex
```

That installs Lanes for the current user (no admin rights) into `%LOCALAPPDATA%\Programs\Lanes`,
adds Start menu and desktop shortcuts and starts it. Fetched this way the exe carries no
Mark-of-the-Web, so Windows doesn't show the SmartScreen warning for the unsigned build. The page
also offers a normal download.

| In the app | The page the new PC sees |
|---|---|
| ![Invite](docs/screenshots/invite.png) | ![Download page](docs/screenshots/invite-page.png) |

The download is this exact build plus a small trailer naming the PC it came from (same mechanism
as LANPARTY). On first start the new copy asks that PC directly, so the two find each other even on
networks that drop broadcasts, and connecting to it is pinned to its certificate. Turn the page off
in Settings → *Download page*. Mac and phone visitors are told there's no build for them yet.

## How it works

```
other PC                                                              this PC
screen capture ─► H.264 ─► QUIC datagrams (+ error correction) ─► decode ─► lane window on your monitor
input injection ◄──────────── encrypted control stream ◄──────────────── your mouse and keyboard
```

- **Discovery:** every running Lanes announces itself on the local network (UDP 47801) and lists the others.
- **Pairing:** both PCs have their own certificate. The first connection asks the other PC's user to
  allow it; both show the same 6-digit code (derived from both certificates, so a man in the middle
  can't fake it). After that the two PCs trust each other; unpair any time in Settings.
- **Local network only:** connections, beacons and the download page are refused unless they come
  from this PC, a private range (10/8, 172.16/12, 192.168/16, fc00::/7), a link-local address, or a
  network this PC is attached to.
- **Download page:** TCP 47800 (the next free port if taken), serves the running program itself.
- **Transport:** QUIC/TLS 1.3 over UDP 47800. Video in unreliable datagrams with parity (one lost
  packet per 8 is repaired), input on a reliable stream.
- **Codec:** H.264, software for now (~30 fps at 1440p, ~60 fps at 1080p depending on the CPU).
  GPU encoding (NVENC/AMF/QSV) is next on the roadmap.

## Use

1. Run `lanes.exe` on one PC and invite the others (above), or run it on each. Allow it through
   the Windows firewall when asked (private networks).
2. Pick how many **lanes** you want (1–3), click **Pair & connect** on the PC you want to see.
3. On that PC, check the code and press **Allow** (first time only).
4. In a lane window, everything goes to the other PC. **Ctrl+Alt+Shift+Q** disconnects.

Closing the window keeps Lanes in the tray so your PC stays reachable (Settings → *Keep running in
the tray*). Tray → *Quit* to stop it.

## Sharing a Mac

Lanes runs on Apple Silicon Macs too, so a Windows PC can view and control a Mac. CI builds
`Lanes.app` on every push (Actions → latest run → *Lanes-macOS-…*).

Easiest: put `Lanes-macOS.zip` next to `lanes.exe` on the Windows PC. Its download page then
offers Macs the app and a Terminal line (`curl -fsSL http://<pc>:47800/install-mac.sh | sh`)
that installs it into Applications without the Gatekeeper flag, and **Invite a PC** shows it too.
By hand instead:

1. Unzip it, move **Lanes.app** to *Applications*. It isn't signed by an Apple developer
   account yet, so remove the download flag once in Terminal:
   `xattr -dr com.apple.quarantine /Applications/Lanes.app`
2. Open Lanes. Allow **Local Network** when macOS asks.
3. The window shows what's still missing: **Screen & System Audio Recording** (restart Lanes
   after allowing it) and **Accessibility** (for mouse and keyboard).
4. On the Windows PC, the Mac appears under Nearby PCs. Set lanes to 1 for a single-screen Mac.

Keys go by position (your Mac's layout decides the character). Shortcuts work the PC way:
**Ctrl → ⌘**, **Alt → ⌥**, **Windows key → ⌃**. Each new build asks for the two permissions again
(ad-hoc signature); closing the window minimizes Lanes to the Dock while the Mac is shared.

## Command line

```
lanes host [--synthetic] [--accept-new]   share this PC from a console (test pattern on non-Windows);
                                          also serves the download page and prints its address
lanes discover                            list PCs running Lanes on the network
lanes connect NAME|ADDRESS                connect without windows and print stream stats
lanes devices | forget NAME               paired devices
lanes set-lanes <1-3> | settings-path | --version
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

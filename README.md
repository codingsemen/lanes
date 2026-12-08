<p align="center"><img src="crates/lanes/assets/logo-512.png" width="96" alt="Lanes logo"></p>
<h1 align="center">Lanes</h1>
<p align="center"><b>Your PCs, side by side.</b><br>A software KVM for your home network: your other PCs and Macs open as windows on the monitors you already have.<br>No extra hardware, no account, no cloud.</p>
<p align="center">
  <a href="https://github.com/codingsemen/lanes/actions/workflows/ci.yml"><img src="https://github.com/codingsemen/lanes/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/codingsemen/lanes/releases/latest"><img src="https://img.shields.io/github/v/release/codingsemen/lanes" alt="Latest release"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-blue" alt="License: MIT or Apache-2.0"></a>
  <img src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS-lightgrey" alt="Windows and macOS">
</p>
<p align="center">
  <a href="https://github.com/codingsemen/lanes/releases/latest/download/lanes.exe"><b>Download for Windows</b></a> ·
  <a href="https://github.com/codingsemen/lanes/releases/latest/download/Lanes-macOS.zip"><b>Download for Mac</b></a>
</p>

> [!WARNING]
> **Built entirely by AI. I have not reviewed a single line of this code, and I don't know any Rust.**
> Every line in this repository was written by AI coding agents. My part was the idea, the product
> decisions, testing on my own machines and directing the work. The code has not been reviewed
> or audited by a human, so read it before you rely on it.

Open Lanes on two machines and they find each other. Pair once, and the other machine's screens
open as windows on your monitors. Each remote screen is a **lane** (1–3, switch any time).

![Lanes: connecting from a Windows PC and working on the Mac](docs/media/demo.gif)

## Why Lanes

### No KVM switch, no second set of cables

Two computers on one desk usually means a KVM switch, a tangle of cables and pressing a button to
flip between them. Lanes needs none of that. The other machine's screens open as windows next to
your own, so you see both at once and move between them with a click. A laptop even gets
virtual screens, so it can fill a three-monitor desk it was never plugged into.

### Your work machine, from anywhere at home

Leave the work laptop in its corner and use it from the PC you actually sit at, or the other way
around. Sound, clipboard, your microphone and your camera come along, so calls work from there
too. Your Windows shortcuts keep working on a Mac.

### Fully local, nothing leaves your network

No account, no sign-up, no subscription, no telemetry. There is no Lanes server: machines find
each other on your network and talk directly, encrypted, and nothing is uploaded or stored
anywhere but on your own machines. Lanes even updates itself from a paired machine instead of the
internet.

## Features

- **Feels local:** 1–3 lanes at 60 fps, 120 where "Check this PC" measured the machine keeps up,
  over QUIC, with hardware video where the machine has it, windowed or full screen
- **Everything goes along:** sound both ways, clipboard text both ways, microphone and camera from
  the PC to a Mac (BlackHole, OBS Virtual Camera)
- **Full keyboard:** Windows key, Alt+Tab and Ctrl+Esc go to the other machine
- **One app, every machine:** every machine shares and connects at the same time, starts at login
  and updates itself from a paired machine
- A PC views a Mac, and a Mac views a PC (new, being tried)

| First connection | Lanes |
|---|---|
| ![Pairing](docs/screenshots/pairing.png) | ![Lanes](docs/screenshots/lanes.png) |
| **Keys** | **About** |
| ![Keys](docs/screenshots/keys.png) | ![About](docs/screenshots/about.png) |

## Install

Download Lanes for [Windows](https://github.com/codingsemen/lanes/releases/latest/download/lanes.exe)
or [Mac](https://github.com/codingsemen/lanes/releases/latest/download/Lanes-macOS.zip), the
newest release. What changed is in the [changelog](CHANGELOG.md), and the newest build of `main`
is under [Releases](https://github.com/codingsemen/lanes/releases) as "Newest main build". Windows builds aren't code-signed yet, so SmartScreen asks once.
Mac builds aren't notarized: after the first try to open it, allow it under **System Settings →
Privacy & Security → Open Anyway**.

Once one machine has it, the others can get it from there: every Lanes on Windows serves a
download page (**Settings → Download page**, e.g. `http://192.168.1.20:47800`). Open it on the
other machine and paste the line it shows:

- **Windows:** `irm http://…/install.ps1 | iex` (no admin rights needed)
- **Mac:** `curl -fsSL http://…/install-mac.sh | sh`

Or build it yourself, no accounts or certificates needed: [docs/BUILD.md](docs/BUILD.md).

## Use

1. Run Lanes on both machines (allow the firewall on private networks).
2. On the **PCs** page, pick a machine, set its lanes and click **Pair and connect**.
3. First time only: check that both show the same code, press **Allow** there and **Same code,
   connect** here.
4. In a lane, keyboard and mouse go to the other machine. **Ctrl+Alt+Shift+F**: full screen,
   **Ctrl+Alt+Shift+Q**: disconnect. Ctrl+Shift+Esc, Windows+L and Ctrl+Alt+Del stay on this PC.

**On a Mac**, Lanes lists the permissions it still needs (Screen Recording, Accessibility,
firewall, microphone and camera drivers), each with a button. **Settings → Check this Mac**
diagnoses the rest.

## Keys on a Mac

Keys go by position (the Mac's layout decides the character). **Ctrl → ⌘**, **Windows → ⌃**,
**Alt → ⌥** (and back when a Mac views a PC: ⌘C copies there). With **Windows shortcuts** on (Keys page, default), Windows habits work on the Mac:

| PC | Mac | PC | Mac |
|---|---|---|---|
| Home / End | Line start / end | Alt+Tab | Switch apps |
| Ctrl+← / → | Word by word | Alt+F4 | Quit the app |
| Ctrl+Backspace | Delete a word | Windows key | Spotlight |
| Ctrl+Y | Redo | Windows+Tab | Mission Control |
| Ctrl+Tab | Next tab | Windows+Shift+S | Screenshot |

Shift still selects. Windows+C stops a command in Terminal.

## Security

- QUIC with TLS 1.3: picture, sound, input, clipboard, mic and camera are encrypted, with new keys
  every session.
- Every machine has its own certificate. Paired machines are pinned, so a spoofed IP or name gets
  nowhere. A new machine needs the same code confirmed on both sides.
- No internet: Lanes itself never contacts anything outside your network. The only exception is
  Homebrew, when you ask a Mac to install the microphone or camera driver.
- Local network only. Visible on the network: each machine's name, version and fingerprint, and
  the plain-HTTP download page (turn it off once you don't need it).

Details and how to report a vulnerability: [SECURITY.md](SECURITY.md).

## How it works

```mermaid
flowchart LR
  subgraph Shared["Machine being viewed"]
    C["Screen capture<br>ScreenCaptureKit · DXGI"] --> E["H.264 / HEVC<br>VideoToolbox · Media Foundation · openh264"]
  end
  subgraph Viewer["Viewing machine"]
    D["Hardware decode<br>Media Foundation · VideoToolbox"] --> W["Lane windows<br>Direct3D 11 · Core Animation"]
  end
  E -- "QUIC datagrams<br>with parity" --> D
  W -. "input, clipboard, sound,<br>mic, camera (QUIC streams)" .-> Shared
```

One QUIC connection (TLS 1.3, both sides pinned) per session: the picture as datagrams with
parity per group, so a lost packet doesn't wait for a resend, and everything else on reliable
streams. Ports: UDP 47800 (connections), UDP 47801 (discovery), TCP 47800 (download page).

| Crate | What's in it |
|---|---|
| [`lanes-proto`](crates/lanes-proto) | Wire protocol: control messages, video packetization with parity |
| [`lanes-engine`](crates/lanes-engine) | QUIC sessions, discovery, pairing and trust, host and client loops, end-to-end tests |
| [`lanes-core`](crates/lanes-core) | Settings, logging, display geometry |
| [`lanes`](crates/lanes) | The app: egui interface, Windows and macOS capture, codecs, input, sound, camera |

`lanes --help` lists the command-line tools (host, discover, connect, devices, diagnose, …).
Data: `%APPDATA%\Lanes\` or `~/Library/Application Support/Lanes/`.

## Limitations

- A Windows PC being viewed: software H.264, no virtual screens.
- A Mac viewing a PC: no overlay menu yet, and ⌘Tab and ⌘Space need the Accessibility permission.
- Clipboard: text only. AltGr characters may differ on a Mac layout.

## Status

Early, and used every day by its author between a Windows PC and a Mac. Written entirely by AI
and not reviewed by a human (see the warning at the top). Bug reports with logs
are very welcome ([CONTRIBUTING.md](CONTRIBUTING.md)).

## License

MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
The IBM Plex fonts are under the SIL Open Font License ([crates/lanes/assets/fonts](crates/lanes/assets/fonts)).
Lanes builds openh264 (Cisco, BSD-2-Clause) from source. Cisco's H.264 patent license covers
only the binaries Cisco ships itself, so as with most open-source H.264 code, patent terms may
apply where you live.

Made by [Semen](https://github.com/codingsemen) · [Roadmap](docs/ROADMAP.md) ·
[Building](docs/BUILD.md) · [Design notes](docs/DESIGN.md)

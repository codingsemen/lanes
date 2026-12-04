<p align="center"><img src="crates/lanes/assets/logo-512.png" width="96" alt="Lanes logo"></p>
<h1 align="center">Lanes</h1>
<p align="center"><b>Your PCs, side by side.</b><br>Low-latency remote desktop between your own PCs and Macs on the LAN.</p>

Open Lanes on two machines and they find each other. Pair once, and the other machine's screens
open as windows on your monitors. Each remote screen is a **lane** (1–3, switch any time).

![PCs on the network](docs/screenshots/pcs.png)

| First connection | Lanes |
|---|---|
| ![Pairing](docs/screenshots/pairing.png) | ![Lanes](docs/screenshots/lanes.png) |
| **Keys** | **Settings** |
| ![Keys](docs/screenshots/keys.png) | ![Settings](docs/screenshots/settings.png) |

## Features

- 1–3 lanes at 30–120 fps, windowed or full screen; a Mac adds virtual screens when it has too few
- A PC views a Mac, and a Mac views a PC (new, being tried)
- Sound both ways; microphone and camera from the PC to a Mac (BlackHole, OBS Virtual Camera)
- Clipboard text both ways
- Full keyboard: Windows key, Alt+Tab and Ctrl+Esc go to the other machine
- Every machine shares and connects at the same time
- Starts at login in the background; updates itself from a paired PC

## Install

Every Lanes on Windows serves a download page (**Settings → Download page**, e.g.
`http://192.168.1.20:47800`). Open it on the other machine and paste the line it shows:

- **Windows:** `irm http://…/install.ps1 | iex` (no admin rights needed)
- **Mac:** `curl -fsSL http://…/install-mac.sh | sh`

Builds of `main` are also on the [Latest main build](https://github.com/codingsemen/lanes/releases/tag/latest)
pre-release. Building: [docs/BUILD.md](docs/BUILD.md).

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
- Every machine has its own certificate; paired machines are pinned, so a spoofed IP or name gets
  nowhere. A new machine needs the same code confirmed on both sides.
- Local network only. Visible on the network: each machine's name, version and fingerprint, and
  the plain-HTTP download page (turn it off once you don't need it).

Details and how to report a vulnerability: [SECURITY.md](SECURITY.md).

## How it works

Screen capture → H.264/HEVC (hardware on a Mac) → QUIC datagrams with error correction → hardware
decode and Direct3D on the viewing PC. Input, control and clipboard on a reliable stream. Ports:
UDP 47800 (connections), UDP 47801 (discovery), TCP 47800 (download page).

`lanes --help` lists the command-line tools (host, discover, connect, devices, diagnose, …).
Data: `%APPDATA%\Lanes\` or `~/Library/Application Support/Lanes/`.

## Limitations

- A Windows PC being viewed: software H.264, no virtual screens.
- A Mac viewing a PC: no overlay menu yet; ⌘Tab and ⌘Space need the Accessibility permission.
- Clipboard: text only. AltGr characters may differ on a Mac layout.

## License

MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
The IBM Plex fonts are under the SIL Open Font License ([crates/lanes/assets/fonts](crates/lanes/assets/fonts)).

[Roadmap](docs/ROADMAP.md) · [Building](docs/BUILD.md) · [Design notes](docs/DESIGN.md)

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

## Getting Lanes onto another PC or Mac

Every Lanes on Windows serves a download page on your network: **Settings → Download page**
shows its address (e.g. `http://192.168.1.20:47800`) with Copy and Open, and the Devices page
mentions it while no PCs are found. Open it on the other machine:

- **Windows:** paste the PowerShell line it shows (`irm http://…/install.ps1 | iex`). It installs
  Lanes for the current user (no admin rights) into `%LOCALAPPDATA%\Programs\Lanes`, adds Start
  menu and desktop shortcuts and starts it.
- **Mac:** paste the Terminal line it shows (`curl -fsSL http://…/install-mac.sh | sh`). It puts
  Lanes.app into Applications (moving older copies like "Lanes 2.app" to the Bin) and opens it.
  Offered when `Lanes-macOS.zip` sits next to `lanes.exe`; the PowerShell installer copies it
  along, so every PC installed that way can hand out the Mac app too.

Downloaded by a script, the app carries no "from the internet" flag, so SmartScreen and Gatekeeper
don't block it although it isn't signed by Microsoft or Apple. The page also offers normal
downloads and explains the manual way. It only answers devices on your local network; turn it
off in Settings.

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
- **Local network only:** connections, beacons and the download page are refused unless they come
  from this PC, a private range (10/8, 172.16/12, 192.168/16, fc00::/7), a link-local address, or a
  network this PC is attached to.
- **Download page:** TCP 47800 (the next free port if taken), serves the running program itself.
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

1. Easiest: open your PC's download page on the Mac and paste its Terminal line (see above). By
   hand: unzip `Lanes-macOS.zip`, move **Lanes.app** to *Applications* (replace, don't keep both),
   and remove the download flag once: `xattr -dr com.apple.quarantine /Applications/Lanes.app`
2. Open Lanes. Allow **Local Network** when macOS asks.
3. The window lists what's still missing, each with a button:
   - **Screen & System Audio Recording**, to show the screens (restart Lanes after allowing it)
   - **Accessibility**, for mouse and keyboard
   - **Copies of Lanes**, if there are several (e.g. "Lanes 2.app"): each has its own permissions,
     so keep one (**Move the others to the Bin**)
   - **Firewall**, if it's on: Lanes has to be allowed to accept connections, otherwise your PCs
     see the Mac but can't connect (**Allow Lanes…** asks for an administrator password)
4. On the Windows PC, the Mac appears under Nearby PCs. Set lanes to 1 for a single-screen Mac.

**Behind a company VPN** (e.g. Citrix Secure Access), a Mac often receives nothing it didn't ask
for, while its own outgoing connections work. Lanes handles that from the Mac's side:
- The Mac remembers the PC it was installed from (the Terminal installer runs
  `lanes remember <PC address>`; also by hand) and asks it directly, so the PC's answers come back
  as replies and the PC shows up on the Mac.
- A Mac that's shared keeps a connection open to every PC it sees (a *standby connection*). When
  you click Connect on the PC, the session runs over that connection instead of the PC dialing
  the Mac. Pairing, encryption and the "allow this PC" prompt are the same.
- If the VPN takes the route to your home network, Lanes pins its traffic to the Wi-Fi/Ethernet
  adapter. **Check this Mac** shows the route, what's asked directly, and who answers.

Keys go by position (your Mac's layout decides the character). **Ctrl is ⌘** (Ctrl+C/V copy
and paste, Ctrl+Tab switches apps, Ctrl+Space opens Spotlight), **the Windows key is ⌃**
(Windows+C stops a command in Terminal), **Alt is ⌥**. **Windows shortcuts** (Keys page, on by
default) make Windows habits work on a Mac: Home/End go to the line's ends, Ctrl+←/→ jumps words,
Ctrl+Backspace deletes a word, Alt+Tab switches apps, the Windows key alone opens Spotlight,
Windows+Shift+S takes a screenshot (Shift selects as on Windows);
the Windows key's shortcuts go to the Mac while a lane window is in front. Closing the window minimizes Lanes to the Dock
while the Mac is shared. **Settings → Check this Mac** checks permissions, firewall, network
(asks who's there and lists every Lanes that answers) and screen capture, with a Copy button.
The same check runs as `lanes diagnose` from Terminal (`Lanes.app/Contents/MacOS/lanes`; the
app may be in `~/Applications` on a Mac without admin rights), but there it uses Terminal's
Local Network permission instead of Lanes'.

macOS remembers permissions per signing certificate. CI signs with one fixed certificate (repo
secrets `MACOS_CERT_P12` / `MACOS_CERT_PASSWORD`, see docs/BUILD.md), so new builds keep them.
If System Settings shows Lanes as allowed but Lanes still asks, that entry belongs to a build with
another signature: **Reset and ask again** in Lanes removes it.

## Command line

```
lanes host [--synthetic] [--accept-new]   share this PC from a console (test pattern without capture);
                                          also serves the download page and prints its address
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

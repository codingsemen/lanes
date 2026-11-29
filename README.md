<p align="center"><img src="crates/lanes/assets/logo-512.png" width="96" alt="Lanes logo"></p>
<h1 align="center">Lanes</h1>
<p align="center"><b>Your PCs, side by side.</b><br>Low-latency remote desktop between your own PCs and Macs on the LAN.</p>

Open Lanes on two machines and they find each other. Click **Pair and connect**, confirm the
same code on both once, and the other machine's screens open in windows on your monitors. Each
remote screen is a **lane**: open 1, 2 or 3, and switch any time. Sound, microphone, camera and
clipboard travel with the picture, and your Windows shortcuts work on a Mac.

![PCs on the network](docs/screenshots/pcs.png)

| First connection | Lanes |
|---|---|
| ![Pairing](docs/screenshots/pairing.png) | ![Lanes](docs/screenshots/lanes.png) |
| **Keys** | **Settings** |
| ![Keys](docs/screenshots/keys.png) | ![Settings](docs/screenshots/settings.png) |

## What it does

- **Lanes:** 1–3 of the other machine's screens, each in its own window or full screen on the
  monitor you pick, at 30 to 120 fps (60 by default). A Mac without enough screens gets virtual ones, sized like
  your monitor.
- **Every machine shares and connects**, at the same time. The PCs page shows who is viewing this one.
- **Sound** from a Mac plays on the viewing PC.
- **Microphone and camera** from the viewing PC reach a Mac as a normal microphone (BlackHole 2ch)
  and camera (OBS Virtual Camera), for calls on the Mac. The camera can run only while an app on
  the Mac uses it. Lanes installs both with Homebrew when asked.
- **Clipboard:** copied text goes both ways while you're connected (Settings → Share the clipboard).
- **Keyboard:** everything you press in a lane goes to the other machine, including the Windows
  key and its shortcuts (Start and Copilot stay closed), Alt+Tab and Ctrl+Esc. See
  [Keys on a Mac](#keys-on-a-mac).
- **Starts with Windows / at login**, in the background (Settings, on by default), and stays in the
  tray (Windows) or the Dock (Mac) when the window is closed.
- **Updates itself:** a machine with an older Lanes gets the newer one from a paired PC; a Mac
  checks the signature before installing.

## Getting Lanes onto another PC or Mac

Every Lanes on Windows serves a download page on your network: **Settings → Download page**
shows its address (e.g. `http://192.168.1.20:47800`) with Copy and Open, and the PCs page shows
it while no other PC is found. Open it on the other machine:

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
off in Settings once your machines have Lanes.

## Use

1. Run Lanes on each machine. On Windows, allow it through the firewall when asked (private
   networks); on a Mac, see [Sharing a Mac](#sharing-a-mac).
2. On the **PCs** page, pick the machine you want to see, set its lanes (screens, size, fps,
   codec) and click **Pair and connect**.
3. First time only: both machines show the same 6-digit code. Press **Allow** on the other
   machine and **Same code, connect** on this one. After that they connect without asking.
4. In a lane window, keyboard and mouse go to the other machine. The overlay button (drag it
   anywhere) switches lanes, quality, sound, the other machine's pointer and stats.
   **Ctrl+Alt+Shift+F** toggles full screen, **Ctrl+Alt+Shift+Q** disconnects.

Staying on this PC: Ctrl+Shift+Esc (Task Manager), Windows+L (lock) and Ctrl+Alt+Del.

## Keys on a Mac

Keys go by position, so your Mac's keyboard layout decides the character.

| PC key | Mac key | For example |
|---|---|---|
| Ctrl | ⌘ Command | Ctrl+C / V / Z copy, paste and undo as always |
| Windows key | ⌃ Control | Windows+C stops a command in Terminal |
| Alt | ⌥ Option | |

**Windows shortcuts** (Keys page, on by default) make your Windows habits do the same on the Mac.
Shift still selects, e.g. Shift+End or Shift+Ctrl+←:

| On the PC | On the Mac |
|---|---|
| Home / End | Start / end of the line |
| Ctrl+Home / End | Start / end of the text |
| Ctrl+← / → | Word by word |
| Ctrl+Backspace / Del | Delete a word |
| Ctrl+Y | Redo |
| Ctrl+Tab | Next tab |
| Alt+Tab | Switch apps |
| Alt+F4 | Quit the app |
| Windows key alone | Spotlight |
| Windows+Tab | Mission Control |
| Windows+Shift+S / Print | Screenshot of an area / of the screen |
| Windows+. | Emoji |

Turned off, the Mac's own shortcuts apply (Ctrl+Space Spotlight, Ctrl+Tab switch apps, …).
The Mac's Terminal can't select text with the keyboard; the
[zsh-shift-select](https://github.com/jirutka/zsh-shift-select) plugin adds Shift+arrows there.

## Sharing a Mac

Lanes runs on Apple Silicon Macs, so a Windows PC can view and control a Mac. Builds of `main`
are published as `lanes.exe` and `Lanes-macOS.zip` on the pre-release
[Latest main build](https://github.com/codingsemen/lanes/releases/tag/latest); a Mac can also be
built locally with `scripts/mac-build-local.sh` (see [docs/BUILD.md](docs/BUILD.md)).

1. Easiest: open your PC's download page on the Mac and paste its Terminal line (see above). By
   hand: unzip `Lanes-macOS.zip`, move **Lanes.app** to *Applications* (replace, don't keep both),
   and remove the download flag once: `xattr -dr com.apple.quarantine /Applications/Lanes.app`
2. Open Lanes. Allow **Local Network** when macOS asks.
3. The window lists what's still missing, each with a button:
   - **Screen & System Audio Recording**, for the screens and sound (restart Lanes after allowing it)
   - **Accessibility**, for mouse and keyboard
   - **Copies of Lanes**, if there are several (e.g. "Lanes 2.app"): each has its own permissions,
     so keep one (**Move the others to the Bin**)
   - **Firewall**, if it's on: Lanes has to be allowed to accept connections, otherwise your PCs
     see the Mac but can't connect (**Allow Lanes…** asks for an administrator password)
   - **Microphone and camera** (Devices page): BlackHole 2ch and OBS Virtual Camera, installed
     with Homebrew when you click their button
4. On the Windows PC, the Mac appears on the PCs page. Set lanes to 1 for a single-screen Mac, or
   let the Mac add virtual screens for the others.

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

**Settings → Check this Mac** checks permissions, firewall, network (asks who's there and lists
every Lanes that answers) and screen capture, with a Copy button. The same check runs as
`lanes diagnose` from Terminal (`Lanes.app/Contents/MacOS/lanes`), but there it uses Terminal's
Local Network permission instead of Lanes'.

macOS remembers permissions per signing certificate. Lanes is always signed with the same
certificate (repo secrets `MACOS_CERT_P12` / `MACOS_CERT_PASSWORD`, see docs/BUILD.md), so new
builds keep them. If System Settings shows Lanes as allowed but Lanes still asks, that entry
belongs to a build with another signature: **Reset and ask again** in Lanes removes it.

## Security

- **Encrypted:** everything (picture, sound, keys, mouse, clipboard, microphone, camera) goes
  over QUIC with TLS 1.3. Session keys are new every time, so a recording of the traffic can't be
  read later, not even with a device's key.
- **Devices, not addresses:** every machine has its own certificate and key, made on first start
  and never sent anywhere. Both sides prove theirs on every connection; a paired machine's
  certificate is remembered, and a different one is refused ("certificate changed"). Taking over
  another machine's IP address gets nowhere.
- **Pairing on both sides:** the first connection between two machines is allowed on the shared
  one and confirmed on the viewing one, with the same code on both. A device that calls itself
  like one of yours shows up as a new PC with a code your machine doesn't show.
- **Local network only:** connections, beacons and the download page are refused unless they come
  from this machine, a private range (10/8, 172.16/12, 192.168/16, fc00::/7), a link-local address,
  or a network this machine is attached to.
- **Visible on the network:** each Lanes announces its name, version, system and certificate
  fingerprint (that's how the others find it), and the download page is plain HTTP. Unpair devices
  in Settings; the download page can be turned off.

## How it works

```
other machine                                                               this PC
screen capture ─► H.264/HEVC ─► QUIC datagrams (+ error correction) ─► decode ─► lane window
sound ──────────► PCM, 5 ms datagrams ───────────────────────────────────────────► speakers
input injection ◄──────────────── encrypted control stream ◄─────────── your keyboard and mouse
microphone, camera, clipboard ◄─────────────────────────────────────────── from this PC
```

- **Discovery:** every running Lanes announces itself on the local network (UDP 47801) and lists
  the others. PCs it has heard from also get its announcements directly, so one direction of
  broadcast getting through (Wi-Fi often drops them towards laptops) is enough for both.
- **Transport:** QUIC/TLS 1.3 over UDP 47800 with a fixed LAN congestion window. Video in
  unreliable datagrams with parity (one lost packet per 8 is repaired), input and control on a
  reliable stream. The download page is TCP 47800 (the next free port if taken).
- **Video:** a Mac encodes in hardware (VideoToolbox, H.264 or HEVC, straight from the capture's
  GPU buffer); a Windows PC encodes H.264 in software (openh264). The viewing PC decodes on the
  graphics card (Media Foundation) and draws with Direct3D 11 (flip model, tearing allowed for
  the lowest latency); openh264 and GDI are the fallbacks. Encoder, codec, decoder and frame
  pacing are in the settings.
- **Keyboard:** a lane reads its keys as raw input with Windows' shortcut keys turned off while
  it's in front, plus a low-level keyboard hook for Alt+Tab and Ctrl+Esc.

## Command line

```
lanes host [--synthetic] [--accept-new]   share this PC from a console (test pattern without capture);
                                          also serves the download page and prints its address
lanes discover [--seconds N]              list PCs running Lanes on the network
lanes connect NAME|ADDRESS [--seconds N]  connect without windows and print stream stats
lanes devices | forget NAME               paired devices
lanes set-lanes <1-3>                     number of lanes (a running window applies it live)
lanes remember ADDRESS                    ask that PC directly from now on (e.g. through a VPN)
lanes diagnose [--input]                  check permissions, firewall, network, capture and encoder
lanes settings-path | --version | --help
```

## Files

`%APPDATA%\Lanes\` on Windows, `~/Library/Application Support/Lanes/` on a Mac: `settings.json`,
`trusted.json` (paired devices), `identity.*.der` (this machine's certificate and key), `logs\`.

## Current limitations

- A Mac can be viewed from a PC but can't view other machines yet.
- A Windows PC being viewed: software H.264, no sound yet, and no virtual screens (it streams the
  monitors it has).
- Clipboard: text only. Microphone and camera go from the viewing PC to a Mac only.
- AltGr characters (@ € { }) can come out differently on a Mac layout.

Docs: [design & references](docs/EVALUATION.md) · [roadmap](docs/ROADMAP.md) · [building](docs/BUILD.md)

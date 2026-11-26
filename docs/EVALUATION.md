# local-desktop — Evaluation

> Goal: a symmetric LAN app (same program on every PC/laptop) that connects to another machine with
> **high resolution, low latency, forwarded devices (camera, mic, sound, USB)** and **multiple desktops**,
> ideally provided by the program itself instead of Windows' own virtual desktops.

Status: evaluation, Nov 2026. Implementation started (Rust), see README and ROADMAP. Assumes Windows 10/11 on both ends, wired LAN, a host with a dedicated GPU.

---

> **Update (19 Nov 2026, later): the product is called Lanes.** PCs find each other on the LAN and pair
> with a 6-digit code instead of access keys; the app has its own window. See README.md.

> **Decision update (19 Nov 2026): build our own engine.** Sunshine/Moonlight, Parsec and RDP are the
> *benchmarks*, not building blocks. local-desktop is one app (host + client) with its own QUIC protocol,
> capture, codec and viewer, Parsec-style. Sections 1, 6 and 8 below describe the earlier
> "orchestrate Apollo + Moonlight" idea and are superseded; the analysis of references, device
> forwarding (section 4) and desktops (section 5) still applies. Current design: README.md, plan: ROADMAP.md.

## 1. TL;DR

| Question | Answer |
|---|---|
| Build a streaming engine from scratch? | **No.** Capture → hardware encode → UDP+FEC → decode is a solved, hard problem. Reuse the Sunshine/Moonlight protocol stack. |
| Best base | **Apollo** (Sunshine fork, GPLv3) as host + **Moonlight-qt** as client. Apollo already creates a per-client virtual monitor (SudoVDA, IddCx) matching resolution/refresh/HDR. |
| Sound host → client | Solved by every candidate. |
| Mic client → host | **Not upstream in Moonlight**, but solved in forks (Sunshine-Foundation, Vibepollo, open Apollo PR). Stream it as audio (Opus) into a virtual mic — never as USB. |
| Camera client → host | Nobody in the game-streaming world does this. Build it: capture on client → H.264 → host exposes it via **`MFCreateVirtualCamera`** (Windows 11, user-mode, no driver). |
| Other USB (YubiKey, dongles, controllers, printers) | **USB/IP**: `usbipd-win` on the machine with the device, `usbip-win2` (now WHLK-signed) on the remote one. Wrap both behind our UI. |
| "Multiple desktops" | Implement as **multiple virtual monitors**, each a separate stream/window. On the client, pin each window fullscreen to its own **local** Windows virtual desktop → Win+Ctrl+←/→ switches between remote desktops instantly. |
| Truly independent sessions (two users / two logins at once) | Not feasible on Windows 11 Pro without license violations (RDP Wrapper). Out of scope; use VMs if ever needed. |
| What we actually write | An **orchestrator** ("local-desktop", Rust) + **camera bridge** + **mic bridge glue** + **multi-display manager**. The value is the integration, not the codec. |

---

## 2. Requirements → difficulty

| # | Requirement | Difficulty | Notes |
|---|---|---|---|
| R1 | Same app on every machine (host + client in one) | Low | Tray app, mDNS discovery, pairing. |
| R2 | High definition (1440p/4K, 60–144 Hz, HDR, sharp text) | Solved | NVENC/AMF/QSV, HEVC/AV1 10-bit, YUV 4:4:4 for text. |
| R3 | Low latency on LAN | Solved | Moonlight-class streams run in the single-digit-ms network budget on wired LAN; encode/decode dominate. |
| R4 | Sound host → client | Solved | WASAPI loopback → Opus. |
| R5 | Mic client → host | Medium | Exists in forks, needs a virtual audio input on host. |
| R6 | Camera client → host | Medium–High | Must be built. USB/IP of a webcam is fragile (isochronous transfers). |
| R7 | Generic USB forwarding | Medium | USB/IP, signed drivers now available. |
| R8 | Multiple desktops, ideally from the program | Medium | Virtual monitors: yes. Separate Windows sessions: no. |

---

## 3. Reference tools

### 3.1 Sunshine + Moonlight (open source)
- Host: hardware encoding on AMD/Intel/NVIDIA, web UI, clients on every platform. Actively developed (2026 releases added Vulkan Video encode and PipeWire/KWin capture on Linux).
- **Gaps for us:** no virtual display in upstream; **no microphone upstream** — Moonlight's protocol is downstream-only for A/V; a mic protocol PR from the Sunshine-Foundation/Moonlight-VPlus developer is still open upstream (`moonlight-common-c#123`). One stream = one display.

### 3.2 Apollo (Sunshine fork) — recommended host base
- Built-in virtual display via **SudoVDA**: created when the stream starts, removed when it ends, auto-matching client resolution/refresh/HDR.
- Fixed display identity per client → Windows remembers layout per device.
- Multi-display = **multiple Apollo instances** (separate config/ports), documented in its wiki; native multi-display from one instance is a requested but open feature (Apollo issue #874).
- Windows-only virtual display (SudoVDA).
- Mic: Windows mic passthrough via Steam Streaming Microphone exists as an open PR (#1428) and is merged in the **Vibepollo** fork.

### 3.3 Other Sunshine forks worth tracking
- **Sunshine-Foundation**: integrated virtual display management, **remote microphone**, HDR pipeline. Client: Moonlight-VPlus / VoidLink. Implementation is VB-Cable-based; echo cancellation still immature (per its developer).
- **Vibepollo / Vibeshine**: Apollo + mic redirection, capture-method auto-switching (login screen/UAC still captured), WebRTC browser streaming, bundled virtual display driver.

### 3.4 Parsec (closed source)
- Up to 3 extra virtual displays — but only for **Warp/Teams (paid)**; free tier only gets "fallback to virtual display" when no monitor exists. Displays exist only while connected.
- **Mic passthrough** (Windows host) and **USB passthrough** (experimental, USB-over-IP via Parsec vUSB driver) exist.
- Verdict: closest feature match out of the box, but closed, account-bound, paid for multi-display, not extendable. Good **benchmark**, not a base.

### 3.5 RDP (Windows built-in)
- Best native **device redirection**: mic, camera ("Video capture devices"), RemoteFX USB, drives, clipboard, multi-monitor.
- Weak at motion: default ~30 fps, codec tuned for office content, higher latency than game-stream stacks. Webcam redirection broke for some users after 24H2.
- **One session on Windows 11 Pro**; multi-session needs Enterprise multi-session / Server + CALs. RDP Wrapper / termsrv patching violates the license.
- Verdict: the device-redirection *model* is right (redirect at the API level, not raw USB), the transport is too slow for "very high definition, low latency".

### 3.6 RustDesk (open source, AGPL)
- Virtual display, privacy mode, multi-monitor windows, hardware codecs, 4:4:4. Built for remote support across the internet (rendezvous/relay server).
- Verdict: decent general tool, but latency/quality ceiling lower than Sunshine-class streaming and AGPL. Not the base.

### 3.7 Comparison

| | Apollo + Moonlight | Parsec | RDP | RustDesk |
|---|---|---|---|---|
| Latency / fps on LAN | ★★★ | ★★★ | ★ | ★★ |
| HDR / 4:4:4 text | ★★★ | ★★ | ★★ | ★★ |
| Virtual displays | ★★★ (per client, multi via instances) | ★★ (paid, max 3) | n/a (session) | ★★ |
| Sound | ✓ | ✓ | ✓ | ✓ |
| Mic | fork only | ✓ | ✓ | ✓ (voice call) |
| Camera | ✗ | ✗ | ✓ (flaky on 24H2) | ✗ |
| Generic USB | ✗ | experimental | ✓ (RemoteFX) | ✗ |
| Open / extendable | ✓ GPLv3 | ✗ | ✗ | ✓ AGPL |

Nobody covers everything. The gap (camera, generic USB, managed multi-desktop) is exactly what this project fills.

---

## 4. Device forwarding — design

Rule: **forward the data, not the USB device**, whenever Windows has a virtual-device API for it. USB/IP only for the long tail.

| Device | Direction | Approach | Host-side endpoint |
|---|---|---|---|
| Speakers | host → client | Moonlight audio (Opus) | — |
| Microphone | client → host | Capture WASAPI on client → Opus (10 ms frames) → host | Virtual audio input: VirtualDrivers *Virtual Audio Driver*, VB-Cable or Steam Streaming Microphone. Adopt the Sunshine-Foundation / Vibepollo protocol rather than inventing one. |
| Webcam | client → host | Media Foundation capture on client → HW H.264 (or MJPEG passthrough if camera delivers it) → own UDP/QUIC channel | `MFCreateVirtualCamera` custom media source (Windows 11; shows up as a normal camera in Teams/Zoom/browser). Reference: `smourier/VCamSample`. |
| YubiKey, license dongles, printers, controllers, tablets | client → host | USB/IP | `usbipd-win` runs on the machine the device is plugged into (server), `usbip-win2` on the remote machine (client). Our app automates bind/attach and shows a device list. |
| Clipboard / files | both | Apollo already has clipboard sync; file drop later | — |

Why not USB/IP for camera/mic: webcams and USB audio use isochronous transfers, which tolerate network jitter badly; you also lose the device locally while it is attached. Frame/audio-level forwarding is lower latency, survives packet loss, and keeps the device usable on the client.

---

## 5. Multiple desktops — design

"Virtual desktop" can mean three different things. Only the first two are realistic on Windows.

### Option A — Virtual monitors per desktop ✅ (recommended)
- Host creates N virtual monitors (IddCx driver: SudoVDA, or VirtualDrivers *Virtual-Display-Driver* which supports HDR via IddCx 1.10, any resolution up to 8K).
- Each monitor = one stream = one client window. All are rendered **concurrently** → switching is instant, nothing has to redraw.
- In the app UI these are "Desktop 1…N" (name, resolution, refresh, which apps open there).
- **Client side trick:** put each remote desktop window fullscreen on its own *local* Windows virtual desktop (`IVirtualDesktopManager::MoveWindowToDesktop`, documented). Your existing Win+Ctrl+←/→ habit now switches between remote desktops with zero network round-trip.
- Cost: N encode sessions. Mitigation: throttle hidden streams to ~1–5 fps / pause encode, full rate only for the visible one. Check your GPU's concurrent encoder session limit.
- Short-term implementation: one Apollo instance per desktop (proven). Long-term: patch Apollo for N displays in one process.

### Option B — Drive the host's Windows virtual desktops ⚠️ (add-on)
- One stream; the client gets "desktop tabs" that switch the **host's** Windows virtual desktop.
- Needs the **undocumented** `IVirtualDesktopManagerInternal` COM interface; GUIDs change between Windows builds (libraries like VirtualDesktopAccessor/winvd currently require 24H2 26100.2605+). Breaks on Windows updates.
- Only one host desktop visible at a time; switching shows Windows' animation. Fine as a secondary feature, not the core.

### Option C — Independent sessions (separate logins) ❌
- Requires multiple Windows sessions → RDP session host. Windows 11 Pro allows one; Enterprise multi-session/Server licensing is the only legitimate path. Alternative: Hyper-V VMs with GPU partitioning, each running the host — heavy, out of scope.

---

## 6. Proposed architecture

```
 CLIENT (laptop)                                   HOST (PC)
┌───────────────────────────────┐                ┌──────────────────────────────────┐
│ local-desktop (tray + UI)      │◄── control ──►│ local-desktop (tray + service)    │
│  • discovery (mDNS), pairing   │   (TLS, gRPC/ │  • desktop manager (N virtual     │
│  • desktop list / profiles     │    WebSocket) │    monitors via IddCx driver)     │
│  • places windows on local     │               │  • spawns/controls Apollo inst.   │
│    Windows virtual desktops    │               │  • USB/IP attach automation       │
│                                │               │  • virtual camera source          │
│ Moonlight-qt  ×N  ◄────────────┼── video/audio ┼── Apollo ×N (or patched ×1)      │
│ mic bridge  ───────────────────┼── Opus ──────►┼── virtual mic                     │
│ camera bridge ─────────────────┼── H.264 ─────►┼── MFCreateVirtualCamera           │
│ usbipd-win (server) ───────────┼── USB/IP ────►┼── usbip-win2 (client)             │
└───────────────────────────────┘                └──────────────────────────────────┘
```

Same installer on every machine; role is per connection.

**Tech stack (decided: Rust)**
- Streaming: Apollo/Vibepollo (C++) + Moonlight-qt (C++/Qt), used as-is, forked only when a patch is unavoidable.
- local-desktop itself (tray/orchestrator, later camera + mic bridges): **Rust**.
  - `windows` crate (Microsoft): complete, typed Win32/COM: Media Foundation virtual camera, window/monitor control, later capture APIs.
  - No GC: no pauses in real-time audio/video bridges.
  - Single small native `.exe`, no runtime; core logic is unit-tested on any OS.
  - Rejected: .NET (runtime and GC), Go (COM/Media Foundation interop through cgo/go-ole is awkward).
- Drivers: never write our own; use signed SudoVDA / Virtual-Display-Driver, usbip-win2, a virtual audio driver.

**Licensing:** Apollo, Sunshine, Moonlight are GPLv3. Fine for personal use; if distributed, our forks (and anything linked into them) must be GPLv3. Keep the orchestrator a separate process talking over IPC.

---

## 7. Risks

| Risk | Impact | Mitigation |
|---|---|---|
| Fork drift vs. Sunshine/Apollo upstream | Merge pain | Keep patches small; prefer wrapping (CLI/config/API) over patching. |
| Driver installs (IDD, USB/IP, audio) | Setup friction, BSOD risk with USB/IP | Only signed drivers; installer checks; restore point. |
| Encoder session limits with N desktops | Can't open many streams | Throttle hidden streams; measure on real GPU. |
| Virtual camera = Windows 11 only | No camera on Win10 hosts | Accept; or fall back to USB/IP. |
| Echo with mic + host speakers | Bad call quality | Client-side AEC (WebRTC APM) before encode. |
| Undocumented virtual-desktop COM (Option B) | Breaks on Windows updates | Keep Option B optional, version-gated. |

---

## 8. Recommendation

1. **Validate before coding (1 evening):** Apollo (or Vibepollo for mic) on the PC, Moonlight on the laptop, wired. Measure latency (Moonlight stats overlay), text sharpness at 4:4:4, and try a second Apollo instance for a second desktop. Try `usbipd-win` + `usbip-win2` with a non-camera device.
2. **Build the orchestrator** (the actual "local-desktop" app): discovery, pairing, desktop manager, one-click connect that opens N Moonlight windows onto N local virtual desktops.
3. **Add the device bridges**: mic (adopt fork protocol) → camera (`MFCreateVirtualCamera`) → USB/IP automation.
4. Only then consider patching Apollo for native multi-display.

See `ROADMAP.md` for the task list.

---

## Sources
- Apollo: https://github.com/ClassicOldSong/Apollo · multi-display request: https://github.com/ClassicOldSong/Apollo/issues/874 · mic PR: https://github.com/ClassicOldSong/Apollo/pull/1428
- Sunshine releases (2026): https://www.phoronix.com/news/Sunshine-v2026.413.143228
- Moonlight mic protocol PR: https://github.com/moonlight-stream/moonlight-common-c/pull/123
- Sunshine-Foundation: https://signpath.org/projects/sunshinefoundation · Vibepollo: https://github.com/logabell/Vibepollo
- Parsec virtual displays: https://support.parsec.app/hc/en-us/articles/360054478211 · mic: https://parsec.app/blog/now-available-microphone-passthrough · USB: https://support.parsec.app/hc/en-us/articles/33164294687380-Yubikey-Passthrough
- usbipd-win: https://github.com/dorssel/usbipd-win · usbip-win2: https://github.com/vadimgrn/usbip-win2
- Virtual Display Driver: https://github.com/VirtualDrivers/Virtual-Display-Driver
- MFCreateVirtualCamera: https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera · sample: https://github.com/smourier/VCamSample
- IVirtualDesktopManager: https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-ivirtualdesktopmanager · VirtualDesktopAccessor: https://github.com/Ciantic/VirtualDesktopAccessor
- RDP camera redirection: https://learn.microsoft.com/azure/virtual-desktop/redirection-configure-camera-webcam-video-capture · multi-session licensing: https://learn.microsoft.com/en-us/answers/questions/1318910/
- RustDesk 1.4.8: https://www.neowin.net/software/rustdesk-148/

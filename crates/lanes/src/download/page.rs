//! The download page, the installer script and the page's assets.
//!
//! Layout and the PowerShell route are adapted from LANPARTY's LAN page: fetching the exe from a
//! script means it carries no Mark-of-the-Web, so SmartScreen doesn't block an unsigned build.

use lanes_core::brand;

/// File name the program is offered as.
pub const DOWNLOAD_NAME: &str = if cfg!(windows) { "Lanes.exe" } else { "lanes" };

/// The Mac app a Windows PC can hand out too: put this file next to `lanes.exe`.
pub const MAC_ZIP_NAME: &str = "Lanes-macOS.zip";

/// What this build runs on (the page can only hand out itself).
pub const HOST_OS: Os = if cfg!(windows) {
    Os::Windows
} else if cfg!(target_os = "macos") {
    Os::Mac
} else {
    Os::Linux
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Mac,
    Linux,
    Phone,
    Unknown,
}

impl Os {
    pub fn from_user_agent(ua: &str) -> Os {
        let has = |s: &str| ua.contains(s);
        if has("iPhone") || has("iPad") || has("Android") {
            Os::Phone
        } else if has("Windows") {
            Os::Windows
        } else if has("Macintosh") || has("Mac OS X") {
            Os::Mac
        } else if has("Linux") || has("X11") || has("CrOS") {
            Os::Linux
        } else {
            Os::Unknown
        }
    }

    fn label(self) -> &'static str {
        match self {
            Os::Windows => "Windows",
            Os::Mac => "macOS",
            Os::Linux => "Linux",
            Os::Phone => "phones",
            Os::Unknown => "this system",
        }
    }
}

pub struct Landing<'a> {
    /// This PC's name.
    pub name: &'a str,
    /// `host:port` other PCs reach the page at.
    pub authority: &'a str,
    pub version: &'a str,
    /// Size of the program in bytes, if known.
    pub size: Option<u64>,
    /// The visitor is this PC (shows the "send them this address" bar).
    pub from_this_pc: bool,
    pub visitor: Os,
    /// Size of `Lanes-macOS.zip` next to this program, if it's there (then Macs get it too).
    pub mac_zip: Option<u64>,
}

pub fn one_liner(authority: &str) -> String {
    format!("irm http://{authority}/install.ps1 | iex")
}

/// The Terminal line that installs the Mac app from this PC.
pub fn mac_one_liner(authority: &str) -> String {
    format!("curl -fsSL http://{authority}/install-mac.sh | sh")
}

pub fn landing(p: &Landing) -> String {
    let name = esc(p.name);
    let base = format!("http://{}", p.authority);
    let hostbar = if p.from_this_pc {
        format!(
            r#"<div class="hostbar"><span>This is the page your other PCs see. Open this address on them:</span><b>{}</b></div>"#,
            esc(&base)
        )
    } else {
        String::new()
    };
    // A Mac visitor gets the Mac app when this PC has it next to itself.
    let mac_offer = p.visitor == Os::Mac && HOST_OS != Os::Mac && p.mac_zip.is_some();
    let target = if mac_offer { Os::Mac } else { HOST_OS };
    let notice = match (p.visitor, HOST_OS) {
        _ if mac_offer => String::new(),
        (v, h) if v == h || v == Os::Unknown => String::new(),
        (Os::Phone, _) => notice("Lanes runs on PCs", "Open this page on the PC you want to add."),
        (Os::Mac, _) => notice(
            "Lanes for Mac isn't ready yet",
            "It's on the way. Until then, open this page on a Windows PC to add that one.",
        ),
        (v, h) => notice(
            &format!("This PC hands out Lanes for {}", h.label()),
            &format!("There's no {} build yet. Open this page on a {} PC.", v.label(), h.label()),
        ),
    };
    let size = if mac_offer { p.mac_zip } else { p.size };
    let size = size.map(|b| format!(" · {:.1} MB", b as f64 / 1_048_576.0)).unwrap_or_default();
    // The PowerShell route only helps a visitor who can run what this PC hands out.
    let can_run = p.visitor == HOST_OS || p.visitor == Os::Unknown;
    let install = if HOST_OS == Os::Windows && can_run {
        let line = one_liner(p.authority);
        let cmd = format!(r#"powershell -NoProfile -Command "{line}""#);
        format!(
            r#"<div class="recommend">
<div class="rtag">Recommended · no Windows warning</div>
<p class="rlead">Open <b>PowerShell</b> on the new PC, paste this, press Enter:</p>
{}
<ol class="mini"><li>Right-click <b>Start</b>, open <b>Terminal</b> or <b>Windows PowerShell</b></li><li>Paste the line and press <b>Enter</b></li><li>Lanes installs for this user only (no admin rights) into <b>AppData\Local\Programs\Lanes</b>, adds Start menu and desktop shortcuts, and starts</li></ol>
<details class="alt"><summary>Command Prompt or Git Bash</summary><p>Same installer, started from cmd or bash:</p>{}</details>
</div>"#,
            cmd_block(&line),
            cmd_block(&cmd)
        )
    } else if mac_offer {
        format!(
            r#"<div class="recommend">
<div class="rtag">Recommended · no macOS warning</div>
<p class="rlead">Open <b>Terminal</b> on the Mac, paste this, press Return:</p>
{}
<ol class="mini"><li>Press <b>⌘ Space</b>, type <b>Terminal</b>, press Return</li><li>Paste the line and press <b>Return</b></li><li>Lanes goes into <b>Applications</b> and opens. Allow <b>Local Network</b>, then follow its window for <b>Screen Recording</b> and <b>Accessibility</b></li></ol>
</div>"#,
            cmd_block(&mac_one_liner(p.authority))
        )
    } else {
        String::new()
    };
    let download_label = format!("Download {} for {}", brand::NAME, target.label());
    let smartscreen = if mac_offer {
        r#"<p class="small">Downloaded in a browser, macOS says Lanes <b>“can't be opened”</b> because it isn't signed by an Apple developer account yet. Unzip it into Applications and run <code>xattr -dr com.apple.quarantine /Applications/Lanes.app</code> once, or use the Terminal line above.</p>"#
    } else if HOST_OS == Os::Windows {
        r#"<p class="small">Windows says <b>“Windows protected your PC”</b>? Click <b>More info</b>, then <b>Run anyway</b>. Lanes isn't code-signed yet; the PowerShell line above avoids the warning.</p>"#
    } else {
        r#"<p class="small">Make it executable (<code>chmod +x lanes</code>) and start it.</p>"#
    };
    fill(
        TEMPLATE,
        &[
            ("HOSTBAR", hostbar),
            ("NAME", name.clone()),
            ("NOTICE", notice),
            ("INSTALL", install),
            ("OS", target.label().into()),
            ("SIZE", size),
            ("VERSION", esc(p.version)),
            ("DOWNLOAD", format!("/download/{}", if mac_offer { MAC_ZIP_NAME } else { DOWNLOAD_NAME })),
            ("STEP1", if target == Os::Mac {
                "Allow <b>Local Network</b>, then <b>Screen Recording</b> and <b>Accessibility</b> as its window shows."
            } else {
                "If Windows asks about network access, allow it on <b>private networks</b>."
            }.into()),
            ("DOWNLOAD_LABEL", esc(&download_label)),
            ("SMARTSCREEN", smartscreen.into()),
            ("HERO", HERO.into()),
            ("SCRIPT", SCRIPT.into()),
        ],
    )
}

/// `irm …/install.ps1 | iex`: installs per user, adds shortcuts, starts Lanes.
/// `with_mac`: also fetch the Mac app, so the new PC can hand it out too.
pub fn install_script(name: &str, authority: &str, with_mac: bool) -> String {
    let q = |s: &str| ps_quote(s);
    let url = format!("http://{authority}/download/{DOWNLOAD_NAME}");
    let mac = if with_mac {
        format!(
            "try {{ Invoke-WebRequest -UseBasicParsing -Uri {} -OutFile (Join-Path $dir '{MAC_ZIP_NAME}') }} catch {{ }}\n",
            q(&format!("http://{authority}/download/{MAC_ZIP_NAME}"))
        )
    } else {
        String::new()
    };
    let from = format!("{} ({})", clean(name), authority);
    format!(
        r#"# Lanes installer, served by {from_comment}. Installs for the current user only (no admin rights).
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\Lanes'
$exe = Join-Path $dir 'Lanes.exe'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$running = Get-Process -Name Lanes -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -eq $exe }}
if ($running) {{ Write-Host 'Closing the running Lanes...'; $running | Stop-Process -Force; Start-Sleep -Milliseconds 800 }}
Write-Host ('Downloading Lanes from ' + {from})
Invoke-WebRequest -UseBasicParsing -Uri {url} -OutFile "$exe.part"
Move-Item -Force "$exe.part" $exe
{mac}$shell = New-Object -ComObject WScript.Shell
foreach ($folder in @([Environment]::GetFolderPath('Desktop'), [Environment]::GetFolderPath('Programs'))) {{
  $lnk = $shell.CreateShortcut((Join-Path $folder 'Lanes.lnk'))
  $lnk.TargetPath = $exe
  $lnk.WorkingDirectory = $dir
  $lnk.Description = {tagline}
  $lnk.Save()
}}
Start-Process -FilePath $exe
Write-Host ('Lanes is starting. ' + {name} + ' shows up under Nearby PCs.')
"#,
        from_comment = from,
        from = q(&from),
        url = q(&url),
        mac = mac,
        tagline = q(brand::TAGLINE),
        name = q(&clean(name)),
    )
}

/// `curl …/install-mac.sh | sh`: puts Lanes.app into Applications (no quarantine flag, since curl
/// doesn't set one) and opens it.
pub fn mac_install_script(name: &str, authority: &str) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    let url = format!("http://{authority}/download/{MAC_ZIP_NAME}");
    let from = format!("{} ({})", clean(name), authority);
    format!(
        r#"#!/bin/sh
# Lanes installer for macOS, served by {from_comment}.
set -e
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
printf 'Downloading Lanes from %s\n' {from}
curl -fL --progress-bar -o "$tmp/Lanes.zip" {url}
ditto -x -k "$tmp/Lanes.zip" "$tmp"
if [ -w /Applications ]; then dest=/Applications; else dest="$HOME/Applications"; mkdir -p "$dest"; fi
pkill -x lanes 2>/dev/null && sleep 1 || true
rm -rf "$dest/Lanes.app"
# Copies like "Lanes 2.app" count as separate apps for macOS's permissions: into the Bin with them.
for old in "$dest"/Lanes\ *.app; do
  [ -e "$old" ] && mv "$old" "$HOME/.Trash/$(basename "$old" .app) $(date +%s).app"
done
mv "$tmp/Lanes.app" "$dest/"
xattr -dr com.apple.quarantine "$dest/Lanes.app" 2>/dev/null || true
# Remember this PC: the Mac asks it directly (gets through VPNs that drop what it didn't ask for).
"$dest/Lanes.app/Contents/MacOS/lanes" remember {pc} >/dev/null 2>&1 || true
open "$dest/Lanes.app"
printf 'Lanes is starting from %s. %s shows up under Nearby PCs.\n' "$dest" {name}
"#,
        from_comment = from.replace('\n', " "),
        pc = q(authority.rsplit_once(':').map_or(authority, |(h, _)| h)),
        from = q(&from),
        url = q(&url),
        name = q(&clean(name)),
    )
}

/// The Lanes mark (same geometry as `paint_logo` and tools/make_icons.py).
pub const LOGO_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="58.88" x2="0" y2="5.12"><stop offset="0" stop-color="#7C5CFF"/><stop offset="1" stop-color="#22D3EE"/></linearGradient></defs><g fill="url(#g)"><path d="M2.56 58.88H19.2L26.24 5.12H21.12Z"/><path d="M23.68 58.88H40.32L34.88 5.12H29.12Z"/><path d="M44.8 58.88H61.44L42.88 5.12H37.76Z"/></g></svg>"##;

pub const FONT_REGULAR: &[u8] = include_bytes!("../../assets/fonts/Inter-Regular.otf");
pub const FONT_SEMIBOLD: &[u8] = include_bytes!("../../assets/fonts/Inter-SemiBold.otf");

/// The copy buttons. Plain http on the LAN has no `navigator.clipboard`, so this falls back to
/// `execCommand`, then to selecting the text for Ctrl+C (from LANPARTY). The page's CSP allows
/// exactly this script, by hash.
pub const SCRIPT: &str = r#"(function(){
function fallback(t){var a=document.createElement('textarea');a.value=t;a.setAttribute('readonly','');a.style.position='fixed';a.style.top='0';a.style.opacity='0';document.body.appendChild(a);a.select();var ok=false;try{ok=document.execCommand('copy')}catch(e){}document.body.removeChild(a);return ok}
function copy(b){var c=b.parentNode.firstElementChild,t=c.textContent+'\n';
function show(m){b.textContent=m;setTimeout(function(){b.textContent='Copy'},1800)}
function fail(){if(fallback(t)){show('Copied');return}var r=document.createRange();r.selectNodeContents(c);var g=getSelection();g.removeAllRanges();g.addRange(r);show('Press Ctrl+C')}
if(navigator.clipboard&&window.isSecureContext){navigator.clipboard.writeText(t).then(function(){show('Copied')},fail)}else fail()}
var bs=document.querySelectorAll('.copy');for(var i=0;i<bs.length;i++)bs[i].addEventListener('click',function(){copy(this)})
})();"#;

pub fn csp() -> String {
    use base64_lite as b64;
    let hash = ring::digest::digest(&ring::digest::SHA256, SCRIPT.as_bytes());
    format!(
        "default-src 'none'; style-src 'unsafe-inline'; img-src 'self'; font-src 'self'; script-src 'sha256-{}'; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        b64::encode(hash.as_ref())
    )
}

mod base64_lite {
    pub fn encode(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }
}

fn notice(title: &str, text: &str) -> String {
    format!(r#"<div class="notice"><b>{}</b><span>{}</span></div>"#, esc(title), esc(text))
}

fn cmd_block(line: &str) -> String {
    format!(r#"<div class="cmd"><code>{}</code><button class="copy" type="button">Copy</button></div>"#, esc(line))
}

/// Replaces `%KEY%` in one pass, so a value (e.g. a PC named "%SCRIPT%") is never expanded again.
fn fill(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len() + 8192);
    let mut rest = template;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match vars.iter().find(|(k, _)| after.starts_with(k) && after[k.len()..].starts_with('%')) {
            Some((k, v)) => {
                out.push_str(v);
                rest = &after[k.len() + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Single-quoted PowerShell string.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''").replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "''"))
}

/// One line, printable, short.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(64).collect()
}

const HERO: &str = r##"<svg viewBox="0 0 520 420" xmlns="http://www.w3.org/2000/svg" role="img" aria-label="Three screens of another PC on your monitors">
<defs>
<linearGradient id="road" x1="0" y1="1" x2="0" y2="0"><stop offset="0" stop-color="#7C5CFF"/><stop offset="1" stop-color="#22D3EE"/></linearGradient>
<linearGradient id="edge" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#7C5CFF"/><stop offset="1" stop-color="#22D3EE"/></linearGradient>
<radialGradient id="glow" cx=".5" cy=".42" r=".6"><stop offset="0" stop-color="#7C5CFF" stop-opacity=".30"/><stop offset="1" stop-color="#7C5CFF" stop-opacity="0"/></radialGradient>
</defs>
<rect width="520" height="420" fill="url(#glow)"/>
<g class="road" fill="url(#road)" opacity=".9">
<path d="M150 410H218L251 226H240Z"/><path d="M228 410H292L265 226H255Z"/><path d="M302 410H370L280 226H269Z"/>
</g>
<g class="screens">
<g class="s s1"><rect x="18" y="92" width="150" height="104" rx="10" fill="#121722" stroke="#273043"/><rect x="30" y="104" width="126" height="10" rx="3" fill="#1A2130"/><rect x="30" y="122" width="78" height="56" rx="5" fill="#1A2130"/><rect x="114" y="122" width="42" height="26" rx="5" fill="#22D3EE" fill-opacity=".22"/><rect x="114" y="154" width="42" height="24" rx="5" fill="#1A2130"/><rect x="83" y="196" width="20" height="16" fill="#1A2130"/><rect x="64" y="212" width="58" height="6" rx="3" fill="#232B3B"/></g>
<g class="s s2"><rect x="178" y="62" width="164" height="118" rx="11" fill="#121722" stroke="url(#edge)" stroke-width="2"/><rect x="192" y="76" width="136" height="11" rx="3" fill="#1A2130"/><rect x="192" y="96" width="136" height="66" rx="6" fill="#7C5CFF" fill-opacity=".20"/><path d="M212 146l22-24 16 16 12-10 22 18z" fill="#7C5CFF" fill-opacity=".55"/><circle cx="300" cy="114" r="8" fill="#22D3EE" fill-opacity=".7"/><rect x="250" y="180" width="20" height="18" fill="#1A2130"/><rect x="229" y="198" width="62" height="6" rx="3" fill="#232B3B"/></g>
<g class="s s3"><rect x="352" y="92" width="150" height="104" rx="10" fill="#121722" stroke="#273043"/><rect x="364" y="104" width="126" height="10" rx="3" fill="#1A2130"/><rect x="364" y="122" width="126" height="8" rx="3" fill="#232B3B"/><rect x="364" y="136" width="96" height="8" rx="3" fill="#232B3B"/><rect x="364" y="150" width="110" height="8" rx="3" fill="#232B3B"/><rect x="364" y="164" width="60" height="8" rx="3" fill="#7C5CFF" fill-opacity=".5"/><rect x="417" y="196" width="20" height="16" fill="#1A2130"/><rect x="398" y="212" width="58" height="6" rx="3" fill="#232B3B"/></g>
</g>
</svg>"##;

const TEMPLATE: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="theme-color" content="#0B0E14"><title>Lanes · %NAME%</title><link rel="icon" type="image/svg+xml" href="/logo.svg">
<style>
@font-face{font-family:'Inter';font-weight:400;font-display:swap;src:url('/fonts/inter.otf') format('opentype')}
@font-face{font-family:'Inter';font-weight:600;font-display:swap;src:url('/fonts/inter-semibold.otf') format('opentype')}
:root{--bg:#0B0E14;--surface:#121722;--surface2:#1A2130;--border:#273043;--text:#E8ECF3;--muted:#8A94A7;--faint:#5B6578;--violet:#7C5CFF;--cyan:#22D3EE;--ok:#34D399;--warn:#FBBF24;color-scheme:dark}
*{box-sizing:border-box}html,body{margin:0;background:var(--bg);color:var(--text);font:15px/1.55 'Inter',system-ui,sans-serif}
body{background:radial-gradient(1200px 600px at 85% -10%,#7C5CFF1f,transparent 60%),radial-gradient(900px 500px at -10% 110%,#22D3EE14,transparent 60%),var(--bg);min-height:100vh}
b,strong,h1,h2{font-weight:600}a{color:inherit}code{font-family:ui-monospace,Menlo,Consolas,monospace}
.page{max-width:1120px;margin:0 auto;padding:26px 24px 36px}
header{display:flex;align-items:center;justify-content:space-between;gap:16px}
.brand{display:flex;align-items:center;gap:10px;text-decoration:none;font-size:22px;font-weight:600;letter-spacing:-.3px}.brand img{width:32px;height:32px}
.host{display:flex;align-items:center;gap:9px;color:var(--muted);font-size:13px;background:var(--surface);border:1px solid var(--border);padding:7px 13px;border-radius:999px}.host b{color:var(--text)}
.dot{width:8px;height:8px;border-radius:50%;background:var(--ok);box-shadow:0 0 10px #34D39988}
main{display:grid;grid-template-columns:minmax(0,1.08fr) minmax(0,.92fr);gap:44px;align-items:center;padding:46px 0 34px}
@keyframes up{from{opacity:0;transform:translateY(14px)}to{opacity:1;transform:none}}
@keyframes rise{from{opacity:0;transform:translateY(22px) scale(.96)}to{opacity:1;transform:none}}
section.lead>*{animation:up .6s cubic-bezier(.22,.8,.26,1) both}section.lead>:nth-child(2){animation-delay:.06s}section.lead>:nth-child(3){animation-delay:.12s}section.lead>:nth-child(4){animation-delay:.18s}section.lead>:nth-child(5){animation-delay:.24s}
.eyebrow{display:inline-flex;align-items:center;gap:8px;font-size:12px;font-weight:600;letter-spacing:.4px;text-transform:uppercase;color:var(--cyan);margin:0 0 14px}
.eyebrow:before{content:'';width:18px;height:2px;border-radius:2px;background:linear-gradient(90deg,var(--violet),var(--cyan))}
h1{font-size:clamp(34px,4.6vw,54px);line-height:1.06;letter-spacing:-1.6px;margin:0 0 16px}
h1 .grad{background:linear-gradient(90deg,var(--violet),var(--cyan));-webkit-background-clip:text;background-clip:text;color:transparent}
.sub{color:var(--muted);font-size:16.5px;max-width:520px;margin:0 0 26px}
.notice{display:flex;flex-direction:column;gap:2px;margin:0 0 18px;padding:13px 16px;border-radius:12px;background:#FBBF2410;border:1px solid #FBBF2440}.notice b{color:var(--warn)}.notice span{color:var(--muted);font-size:14px}
.recommend{background:var(--surface);border:1px solid var(--border);border-radius:16px;padding:20px 20px 16px;box-shadow:0 20px 60px #0006}
.rtag{display:inline-block;font-size:11px;font-weight:600;letter-spacing:.35px;text-transform:uppercase;color:var(--ok);background:#34D39914;border:1px solid #34D39940;padding:5px 11px;border-radius:999px;margin-bottom:12px}
.rlead{margin:0 0 10px;font-size:14.5px}
.cmd{display:flex;align-items:center;gap:10px;background:#080A0F;border:1px solid var(--border);border-radius:10px;padding:7px 7px 7px 14px}
.cmd code{flex:1;min-width:0;font-size:13.5px;line-height:1.6;color:#C9D6FF;white-space:pre-wrap;overflow-wrap:anywhere}
.copy{flex:none;background:linear-gradient(135deg,var(--violet),#6A4BF0);color:#fff;border:0;border-radius:8px;font:600 12.5px 'Inter',sans-serif;padding:9px 14px;cursor:pointer;transition:filter .15s,transform .15s}.copy:hover{filter:brightness(1.12)}.copy:active{transform:scale(.97)}
.mini{margin:13px 0 0;padding-left:20px;color:var(--muted);font-size:13.5px;display:grid;gap:4px}.mini b{color:var(--text)}
.alt{margin-top:12px;border-top:1px solid var(--border);padding-top:11px}
.alt summary{cursor:pointer;color:var(--muted);font-size:13px;list-style:none;user-select:none}.alt summary::-webkit-details-marker{display:none}
.alt summary:before{content:'+ ';color:var(--cyan);font-weight:600}.alt[open] summary:before{content:'\2013 '}
.alt p{margin:11px 0 6px;font-size:12.5px;color:var(--muted)}
.meta{color:var(--faint);font-size:13px;margin:14px 0 0}
.hero{position:relative;animation:rise .8s cubic-bezier(.22,.8,.26,1) .1s both}.hero svg{display:block;width:100%;height:auto}
.hero .s{animation:up .7s cubic-bezier(.22,.8,.26,1) both}.hero .s1{animation-delay:.25s}.hero .s2{animation-delay:.15s}.hero .s3{animation-delay:.35s}
.steps{display:grid;grid-template-columns:repeat(3,1fr);gap:14px}
.step{background:var(--surface);border:1px solid var(--border);border-radius:14px;padding:18px;animation:up .6s cubic-bezier(.22,.8,.26,1) both}.step:nth-child(2){animation-delay:.08s}.step:nth-child(3){animation-delay:.16s}
.step i{display:inline-flex;width:28px;height:28px;border-radius:9px;font-style:normal;font-weight:600;font-size:13px;align-items:center;justify-content:center;margin-bottom:10px;color:#fff;background:linear-gradient(135deg,var(--violet),var(--cyan))}
.step h2{font-size:15px;margin:0 0 4px}.step p{margin:0;color:var(--muted);font-size:13.5px}.step b{color:var(--text)}
.hostbar{display:flex;align-items:center;gap:8px 16px;flex-wrap:wrap;margin:0 0 22px;padding:12px 16px;border-radius:12px;background:#22D3EE10;border:1px solid #22D3EE3a;color:#BDEFF7;font-size:14px}.hostbar b{color:var(--cyan);user-select:all}
.manual{display:flex;align-items:center;justify-content:space-between;gap:20px 28px;flex-wrap:wrap;margin-top:26px;padding-top:26px;border-top:1px solid var(--border)}
.manual h2{font-size:18px;margin:0 0 4px}.manual .small{margin:0;max-width:560px}
.small{color:var(--muted);font-size:13px}.small b{color:var(--text)}
.download{display:inline-flex;align-items:center;gap:10px;flex:none;background:var(--surface2);color:var(--text);border:1px solid var(--border);font-weight:600;font-size:15px;padding:13px 20px;border-radius:11px;text-decoration:none;transition:border-color .15s,transform .15s}
.download:hover{border-color:var(--violet);transform:translateY(-1px)}.download svg{width:19px;height:19px;color:var(--cyan)}
footer{margin-top:28px;color:var(--faint);font-size:12.5px;display:flex;gap:8px;flex-wrap:wrap}
@media (prefers-reduced-motion:reduce){*{animation:none!important}}
@media (max-width:880px){main{grid-template-columns:1fr;padding-top:30px}.hero{display:none}.steps{grid-template-columns:1fr}}
</style></head><body><div class="page">
%HOSTBAR%
<header><a class="brand" href="/"><img src="/logo.svg" alt="">Lanes</a><div class="host"><span class="dot"></span>Served by <b>%NAME%</b></div></header>
<main><section class="lead">
<p class="eyebrow">Download</p>
<h1>Get Lanes from <span class="grad">%NAME%</span></h1>
<p class="sub">Lanes puts your other PCs' screens on your monitors, up to three at once, straight over your network. Install it here and %NAME% shows up by itself.</p>
%NOTICE%
%INSTALL%
<p class="meta">%OS%%SIZE% · version %VERSION%</p>
</section>
<div class="hero" aria-hidden="true">%HERO%</div></main>
<div class="steps">
<div class="step"><i>1</i><h2>Start Lanes</h2><p>%STEP1%</p></div>
<div class="step"><i>2</i><h2>Connect</h2><p><b>%NAME%</b> appears under <b>Nearby PCs</b>. Click <b>Connect</b>.</p></div>
<div class="step"><i>3</i><h2>Compare the code</h2><p>Both screens show the same six digits. Allow it on %NAME%. Once per PC, then it just connects.</p></div>
</div>
<section class="manual"><div><h2>Or download it yourself</h2>%SMARTSCREEN%</div>
<a class="download" href="%DOWNLOAD%" download><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3v12m0 0-5-5m5 5 5-5M4 19h16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/></svg>%DOWNLOAD_LABEL%</a></section>
<footer><span>Served by Lanes on %NAME%</span><span>·</span><span>Only reachable from your local network</span></footer>
<script>%SCRIPT%</script>
</div></body></html>"##;

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str, visitor: Os, from_this_pc: bool) -> String {
        landing(&Landing {
            name,
            authority: "192.168.1.20:47800",
            version: "1.0.0",
            size: Some(12 * 1_048_576),
            from_this_pc,
            visitor,
            mac_zip: None,
        })
    }

    #[test]
    fn page_shows_the_pc_and_how_to_get_lanes() {
        let html = page("Desk PC", HOST_OS, false);
        assert!(html.contains("Get Lanes from <span class=\"grad\">Desk PC</span>"));
        assert!(html.contains(&format!("/download/{DOWNLOAD_NAME}")));
        assert!(html.contains("12.0 MB"));
        for key in ["%NAME%", "%HOSTBAR%", "%INSTALL%", "%SCRIPT%", "%HERO%", "%DOWNLOAD%"] {
            assert!(!html.contains(key), "{key} filled");
        }
        assert!(!html.contains("hostbar\""), "no address bar for other PCs");
        assert!(!html.contains("class=\"notice\""));
        if HOST_OS == Os::Windows {
            assert!(html.contains("irm http://192.168.1.20:47800/install.ps1 | iex"));
        }
        assert!(page("Desk PC", HOST_OS, true).contains("<b>http://192.168.1.20:47800</b>"));
    }

    #[test]
    fn names_are_escaped_everywhere() {
        let html = page("<script>alert(1)</script>", HOST_OS, false);
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("&lt;script&gt;"));
        let ps = install_script("Bob's PC'; Remove-Item C:\\ -Recurse #\n", "192.168.1.20:47800", true);
        assert!(ps.contains("'Bob''s PC''; Remove-Item C:\\ -Recurse #"), "{ps}");
        assert_eq!(ps.lines().filter(|l| l.starts_with("Remove-Item")).count(), 0);
    }

    #[test]
    fn placeholders_in_values_are_not_expanded() {
        let html = page("%SCRIPT%", HOST_OS, false);
        assert_eq!(html.matches("function copy").count(), 1);
        assert!(html.contains("Get Lanes from <span class=\"grad\">%SCRIPT%</span>"));
        assert_eq!(fill("a %X% b %Y c 50%", &[("X", "1".into())]), "a 1 b %Y c 50%");
    }

    #[test]
    fn mac_and_phone_visitors_get_told_honestly() {
        let mac = page("Desk PC", Os::Mac, false);
        if HOST_OS != Os::Mac {
            assert!(mac.contains("Lanes for Mac isn&#39;t ready yet"));
        }
        let phone = page("Desk PC", Os::Phone, false);
        assert!(phone.contains("Lanes runs on PCs"));
        assert!(!phone.contains("install.ps1"), "no PowerShell for phones");
        assert_eq!(
            Os::from_user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_5) AppleWebKit/605.1.15 Safari/605.1.15"),
            Os::Mac
        );
        assert_eq!(Os::from_user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131"), Os::Windows);
        assert_eq!(Os::from_user_agent("Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/131"), Os::Phone);
        assert_eq!(Os::from_user_agent("Mozilla/5.0 (X11; Linux x86_64) Firefox/133"), Os::Linux);
    }

    #[test]
    fn macs_get_the_mac_app_when_this_pc_has_it() {
        if HOST_OS == Os::Mac {
            return;
        }
        let html = landing(&Landing {
            name: "Desk PC",
            authority: "192.168.1.20:47800",
            version: "1",
            size: Some(1),
            from_this_pc: false,
            visitor: Os::Mac,
            mac_zip: Some(5 * 1_048_576),
        });
        assert!(html.contains("curl -fsSL http://192.168.1.20:47800/install-mac.sh | sh"));
        assert!(html.contains("/download/Lanes-macOS.zip") && html.contains("Download Lanes for macOS"));
        assert!(html.contains("5.0 MB") && !html.contains("isn&#39;t ready yet") && !html.contains("install.ps1"));
        let sh = mac_install_script("Bob's PC'; rm -rf ~ #", "192.168.1.20:47800");
        assert!(sh.contains(
            "curl -fL --progress-bar -o \"$tmp/Lanes.zip\" 'http://192.168.1.20:47800/download/Lanes-macOS.zip'"
        ));
        assert!(sh.contains(r"'Bob'\''s PC'\''; rm -rf ~ #'"), "{sh}");
        assert!(sh.contains("xattr -dr com.apple.quarantine"));
        assert!(sh.contains("/Contents/MacOS/lanes\" remember '192.168.1.20'"), "the Mac remembers this PC: {sh}");
    }

    #[test]
    fn installer_downloads_to_local_app_data_and_starts() {
        let ps = install_script("Desk PC", "192.168.1.20:47800", false);
        assert!(ps.contains(&format!("-Uri 'http://192.168.1.20:47800/download/{DOWNLOAD_NAME}'")));
        assert!(ps.contains("Programs\\Lanes"));
        assert!(ps.contains("Start-Process -FilePath $exe"));
    }

    #[test]
    fn csp_pins_the_script() {
        let c = csp();
        assert!(c.contains("script-src 'sha256-"));
        assert_eq!(base64_lite::encode(b"Ma"), "TWE=");
        assert_eq!(base64_lite::encode(b"Man"), "TWFu");
        assert_eq!(base64_lite::encode(b"M"), "TQ==");
    }
}

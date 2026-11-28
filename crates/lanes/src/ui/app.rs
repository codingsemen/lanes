//! Pages and overlays of the Lanes window.

use super::theme::*;
use super::widgets::*;
use crate::controller::{ClientState, Controller, HostState, Level, PeerView};
use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Id, Layout, Margin, RichText, Stroke, Ui, vec2};
use lanes_core::brand;
use lanes_core::settings::{
    CodecPref, DecoderPref, EncoderPref, FRAME_RATES, HostPrefs, MAX_DESKTOPS, Pacing, RESOLUTIONS, VIRTUAL_SIZES,
    VirtualScreens,
};
use lanes_engine::trust::short_fingerprint;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Devices,
    Settings,
}

/// Lines of a running "Check this PC" and whether it has finished.
type CheckState = std::sync::Arc<std::sync::Mutex<(Vec<String>, bool)>>;

pub struct LanesApp {
    ctl: Controller,
    page: Page,
    name_edit: String,
    hidden: bool,
    quitting: bool,
    /// "Check this PC": report lines so far and whether it's finished.
    check: Option<CheckState>,
    /// Newest pairing request the window was brought forward for.
    surfaced_request: Option<u64>,
    #[cfg(target_os = "macos")]
    mac_status: Option<(
        std::time::Instant,
        crate::mac::permissions::Status,
        crate::mac::firewall::Status,
        Vec<std::path::PathBuf>,
    )>,
    #[cfg(target_os = "macos")]
    mac_note: Option<String>,
    /// This PC's microphones and cameras, listed in the background (for the Settings choices).
    #[cfg(windows)]
    devices: DeviceLists,
    #[cfg(windows)]
    mic_test: super::preview::MicTest,
    #[cfg(windows)]
    camera_test: super::preview::CameraTest,
    /// Installing BlackHole: None while running, then the outcome.
    #[cfg(target_os = "macos")]
    blackhole: Option<InstallState>,
    /// Installing OBS: None while running, then the outcome.
    #[cfg(target_os = "macos")]
    obs_install: Option<InstallState>,
    /// Whether OBS Virtual Camera was there when last looked for.
    #[cfg(target_os = "macos")]
    obs_seen: Option<(std::time::Instant, bool)>,
    #[cfg(windows)]
    tray: Option<crate::win::tray::Tray>,
}

/// Microphones (default first) and cameras, refreshed in the background every few seconds
/// while Settings is shown (listing devices can take a moment).
#[cfg(windows)]
#[derive(Default)]
struct DeviceLists {
    found: std::sync::Arc<std::sync::Mutex<(Vec<String>, Vec<String>)>>,
    asked: Option<std::time::Instant>,
}

#[cfg(windows)]
impl DeviceLists {
    fn get(&mut self, ctx: &egui::Context) -> (Vec<String>, Vec<String>) {
        if self.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.asked = Some(std::time::Instant::now());
            let (found, ctx) = (self.found.clone(), ctx.clone());
            std::thread::spawn(move || {
                let lists = (crate::sound::mic::devices(), crate::win::camera::devices());
                *found.lock().expect("lock") = lists;
                ctx.request_repaint();
            });
        }
        self.found.lock().expect("lock").clone()
    }
}

/// A device choice: the saved name, or "Default (…)" for none.
#[cfg(windows)]
fn device_combo(ui: &mut Ui, id: &str, current: &str, default: &str, names: &[String]) -> Option<String> {
    let label = |n: &str| if n.is_empty() { format!("Default ({default})") } else { n.to_string() };
    let mut picked = None;
    combo(ui, id, 230.0, &label(current), |ui| {
        if ui.selectable_label(current.is_empty(), label("")).clicked() {
            picked = Some(String::new());
        }
        for n in names {
            if ui.selectable_label(current == n, n).clicked() {
                picked = Some(n.clone());
            }
        }
    });
    picked
}

/// A background install's outcome: None while it runs.
#[cfg(target_os = "macos")]
type InstallState = std::sync::Arc<std::sync::Mutex<Option<Result<(), String>>>>;

impl LanesApp {
    /// `background`: started at sign-in (the window starts hidden on Windows, minimized on a Mac).
    pub fn new(ctl: Controller, ctx: &egui::Context, background: bool) -> Self {
        let name_edit = ctl.settings().host.name.clone();
        // Sign-in start follows the setting, pointed at this copy (it may have moved).
        crate::autostart::apply(ctl.settings().ui.start_at_login);
        if background && cfg!(target_os = "macos") {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        Self {
            #[cfg(windows)]
            tray: crate::win::tray::Tray::new(ctx).ok(),
            ctl,
            page: Page::Devices,
            name_edit,
            hidden: background && cfg!(windows),
            quitting: false,
            check: None,
            surfaced_request: None,
            #[cfg(target_os = "macos")]
            mac_status: None,
            #[cfg(target_os = "macos")]
            mac_note: None,
            #[cfg(target_os = "macos")]
            blackhole: None,
            #[cfg(target_os = "macos")]
            obs_install: None,
            #[cfg(target_os = "macos")]
            obs_seen: None,
            #[cfg(windows)]
            devices: DeviceLists::default(),
            #[cfg(windows)]
            mic_test: Default::default(),
            #[cfg(windows)]
            camera_test: Default::default(),
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        if self.hidden {
            self.hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }
}

impl eframe::App for LanesApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ctl.tick();
        #[cfg(windows)]
        {
            let action = self.tray.as_mut().and_then(|t| t.poll());
            match action {
                Some(crate::win::tray::TrayAction::Open) => self.show_window(ctx),
                Some(crate::win::tray::TrayAction::Quit) => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                None => {}
            }
            let (name, sharing) = (self.ctl.name(), matches!(self.ctl.host_state(), HostState::Sharing));
            if let Some(tray) = self.tray.as_mut() {
                tray.set_status(&name, sharing);
            }
        }
        // Someone wants to connect: come forward (from the tray, the Dock or behind other
        // windows), once per request, so the Allow prompt is seen.
        let newest = self.ctl.incoming().iter().map(|r| r.id).max();
        if newest.is_some_and(|id| self.surfaced_request.is_none_or(|seen| id > seen)) {
            self.surfaced_request = newest;
            self.show_window(ctx);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical));
        }
        // An update from a paired PC was installed: start it and quit this copy.
        #[cfg(target_os = "macos")]
        if self.ctl.restart_wanted() && !self.quitting && crate::mac::relaunch() {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            let keep = self.ctl.settings().ui.close_to_tray && self.ctl.settings().host.enabled;
            if keep && cfg!(windows) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden = true;
            } else if keep && cfg!(target_os = "macos") {
                // No tray on the Mac (yet): stay in the Dock so the Mac stays reachable.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }

        egui::Panel::top("top")
            .exact_size(64.0)
            .frame(
                egui::Frame::new()
                    .fill(SURFACE)
                    .inner_margin(Margin::symmetric(22, 0))
                    .stroke(Stroke::new(1.0, BORDER)),
            )
            .show(ui, |ui| self.top_bar(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin { left: 28, right: 28, top: 24, bottom: 16 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.page {
                    Page::Devices => self.devices_page(ui),
                    Page::Settings => self.settings_page(ui),
                });
            });

        self.check_modal(&ctx);
        self.pairing_modal(&ctx);
        self.toasts(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.ctl.shutdown();
    }
}

impl LanesApp {
    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            brand(ui);
            ui.add_space(28.0);
            for (page, label) in [(Page::Devices, "Devices"), (Page::Settings, "Settings")] {
                let selected = self.page == page;
                let text = RichText::new(label).font(semibold(14.5)).color(if selected { TEXT } else { MUTED });
                let r = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
                if selected {
                    let y = ui.max_rect().bottom() - 1.5;
                    ui.painter().line_segment(
                        [egui::pos2(r.rect.left(), y), egui::pos2(r.rect.right(), y)],
                        Stroke::new(3.0, ACCENT),
                    );
                }
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.page = page;
                }
                ui.add_space(18.0);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut sharing = self.ctl.settings().host.enabled;
                if toggle(ui, &mut sharing).changed() {
                    self.ctl.set_sharing(sharing);
                }
                ui.add_space(6.0);
                let (status, color) = match self.ctl.host_state() {
                    HostState::Sharing => ("Visible to your PCs", SUCCESS),
                    HostState::Starting => ("Starting…", WARNING),
                    HostState::Failed(_) => ("Sharing failed", DANGER),
                    HostState::Off => ("Hidden", FAINT),
                };
                ui.label(RichText::new(status).size(12.5).color(color));
                dot(ui, color);
                ui.add_space(6.0);
                ui.label(strong(self.ctl.name(), 14.0));
                ui.label(RichText::new("This PC").size(12.5).color(FAINT));
            });
        });
    }

    // ----- Devices --------------------------------------------------------------------------

    fn devices_page(&mut self, ui: &mut Ui) {
        #[cfg(target_os = "macos")]
        self.mac_setup_card(ui);
        self.connections_card(ui);

        section_title(ui, "Nearby PCs");
        ui.add_space(14.0);

        if let Some(e) = self.ctl.discovery_error().map(str::to_string) {
            notice_card(ui, WARNING, "Can't search the network", &e);
            ui.add_space(12.0);
        }

        let peers = self.ctl.peers();
        if peers.is_empty() {
            card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(10.0);
                    radar(ui, 120.0);
                    ui.add_space(8.0);
                    ui.label(strong("Looking for other PCs…", 16.0));
                    ui.label(muted(format!(
                        "Open {} on another PC in the same network. It shows up here on its own.",
                        brand::NAME
                    )));
                    if let Some(url) = self.ctl.download_page_url() {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!("Lanes not on it yet? Open {url} there to get it."))
                                .size(12.5)
                                .color(FAINT),
                        );
                    }
                    ui.add_space(10.0);
                });
            });
        } else {
            let viewing = self.ctl.viewing();
            // As many columns as fit at 320 px or more; the cards share the width.
            let avail = ui.available_width() - 4.0;
            let cols = ((avail + 14.0) / (320.0 + 14.0)).floor().max(1.0) as usize;
            let width = ((avail - 14.0 * (cols - 1) as f32) / cols as f32).min(440.0);
            for row in peers.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    for p in row {
                        ui.allocate_ui_with_layout(vec2(width, 272.0), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(width);
                            if self.peer_card(ui, p, viewing == Some(p.id)) {
                                self.ctl.connect_peer(p);
                            }
                        });
                    }
                });
                ui.add_space(10.0);
            }
        }
    }

    /// One PC: what it is, whether it can be viewed, and how this PC views it (lanes, quality,
    /// kept per PC). Returns true if Connect was clicked.
    fn peer_card(&mut self, ui: &mut Ui, p: &PeerView, active: bool) -> bool {
        let mut clicked = false;
        let stroke = if active { Stroke::new(2.0, ACCENT) } else { Stroke::new(1.0, BORDER) };
        let prefs = self.ctl.host_prefs(&p.id);
        let lanes = prefs.lanes.unwrap_or(self.ctl.settings().desktop_count);
        let mut change: Option<HostPrefs> = None;
        egui::Frame::new()
            .fill(SURFACE)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(RADIUS))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (tile, _) = ui.allocate_exact_size(vec2(44.0, 44.0), egui::Sense::hover());
                    ui.painter().rect_filled(tile, CornerRadius::same(10), SURFACE_2);
                    paint_monitor(ui.painter(), tile.shrink(8.0), if p.sharing { ACCENT_2 } else { FAINT });
                    ui.vertical(|ui| {
                        ui.add_space(2.0);
                        ui.label(strong(&p.name, 15.5));
                        let os = match p.os.as_str() {
                            "macos" => "macOS · ",
                            "windows" => "Windows · ",
                            "linux" => "Linux · ",
                            _ => "",
                        };
                        ui.label(RichText::new(format!("{os}{}", p.address.ip())).size(12.5).color(MUTED));
                    });
                });
                ui.add_space(8.0);
                let (status, color) = if active {
                    ("You're viewing it", ACCENT_2)
                } else if !p.sharing {
                    ("Not sharing right now", FAINT)
                } else if p.paired {
                    ("Ready · paired", SUCCESS)
                } else {
                    ("Ready · not paired yet", WARNING)
                };
                ui.label(RichText::new(status).font(semibold(13.0)).color(color));
                ui.add_space(8.0);

                // A label column, then the choices filling the rest of the card (left to right).
                let row = |ui: &mut Ui, label: &str, add: &mut dyn FnMut(&mut Ui, f32)| {
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(vec2(98.0, 30.0), Layout::left_to_right(Align::Center), |ui| {
                            ui.set_min_width(98.0);
                            ui.add(egui::Label::new(RichText::new(label).size(12.5).color(MUTED)).truncate());
                        });
                        let w = ui.available_width();
                        add(ui, w);
                    });
                };
                // Combo widths: one fills the row, two share it.
                let gap = ui.spacing().item_spacing.x;
                let one = |w: f32| w;
                let half = |w: f32| ((w - gap) / 2.0).floor();
                row(ui, "Lanes", &mut |ui, _| {
                    if let Some(i) = pills(ui, &["1", "2", "3"], lanes.saturating_sub(1) as usize) {
                        change = Some(HostPrefs { lanes: Some(i as u8 + 1), ..prefs.clone() });
                    }
                });
                ui.add_space(4.0);
                row(ui, "Its own screen", &mut |ui, w| {
                    let label = |v: bool| if v { "Mirrors lane 1 (all virtual)" } else { "Used as a lane" };
                    combo(ui, ("own", p.id), one(w), label(prefs.virtual_only), |ui| {
                        for v in [false, true] {
                            if ui.selectable_label(prefs.virtual_only == v, label(v)).clicked() {
                                change = Some(HostPrefs { virtual_only: v, ..prefs.clone() });
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                row(ui, "Missing screens", &mut |ui, w| {
                    let current = prefs.virtual_screens;
                    combo(ui, ("virtual", p.id), one(w), &virtual_label(current), |ui| {
                        let options = std::iter::once(VirtualScreens::MatchMonitor)
                            .chain(VIRTUAL_SIZES.iter().map(|&(w, h)| VirtualScreens::Size(w, h)))
                            .chain(std::iter::once(VirtualScreens::Off));
                        for v in options {
                            if ui.selectable_label(current == v, virtual_label(v)).clicked() {
                                change = Some(HostPrefs { virtual_screens: v, ..prefs.clone() });
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                row(ui, "Quality", &mut |ui, w| {
                    combo(ui, ("res", p.id), half(w), &resolution_label(prefs.max_height), |ui| {
                        for h in RESOLUTIONS {
                            if ui.selectable_label(prefs.max_height == h, resolution_label(h)).clicked() {
                                change = Some(HostPrefs { max_height: h, ..prefs.clone() });
                            }
                        }
                    });
                    let fps = prefs.fps.unwrap_or(0);
                    combo(ui, ("fps", p.id), half(w), &fps_label(fps), |ui| {
                        for f in std::iter::once(0).chain(FRAME_RATES) {
                            if ui.selectable_label(fps == f, fps_label(f)).clicked() {
                                change = Some(HostPrefs { fps: (f > 0).then_some(f), ..prefs.clone() });
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                row(ui, "Encoding", &mut |ui, w| {
                    combo(ui, ("codec", p.id), half(w), codec_label(prefs.codec), |ui| {
                        for c in [CodecPref::H264, CodecPref::Hevc] {
                            if ui.selectable_label(prefs.codec == c, codec_label(c)).clicked() {
                                change = Some(HostPrefs { codec: c, ..prefs.clone() });
                            }
                        }
                    });
                    combo(ui, ("enc", p.id), half(w), encoder_label(prefs.encoder), |ui| {
                        for e in [EncoderPref::Auto, EncoderPref::Hardware, EncoderPref::Software] {
                            if ui.selectable_label(prefs.encoder == e, encoder_label(e)).clicked() {
                                change = Some(HostPrefs { encoder: e, ..prefs.clone() });
                            }
                        }
                    });
                });
                ui.add_space(10.0);
                ui.scope(|ui| {
                    let label = if active {
                        "Viewing"
                    } else if p.paired {
                        "Connect"
                    } else {
                        "Pair and connect"
                    };
                    let style = if p.sharing && !active { PRIMARY } else { MUTED_STYLE };
                    let r = styled_button(ui, label, style, vec2(ui.available_width(), 36.0), 14.0);
                    if p.sharing && !active {
                        clicked = r.clicked();
                    }
                });
            });
        if let Some(next) = change {
            self.ctl.set_host_prefs(&p.id, |p| *p = next);
        }
        clicked
    }

    /// Who views whom right now, both directions, with the way to end each.
    fn connections_card(&mut self, ui: &mut Ui) {
        let state = self.ctl.client_state().clone();
        let guests = self.ctl.guests().to_vec();
        if state == ClientState::Idle && guests.is_empty() {
            return;
        }
        let me = if cfg!(target_os = "macos") { "This Mac" } else { "This PC" };
        let (mut disconnect, mut stop) = (false, false);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Connections").size(12.5).color(MUTED));
            ui.add_space(8.0);
            let mut first = true;
            let mut separate = |ui: &mut Ui| {
                if !std::mem::take(&mut first) {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                }
            };
            match &state {
                ClientState::Idle => {}
                ClientState::Connecting { to } => {
                    separate(ui);
                    disconnect = connection_row(ui, me, to, ACCENT, "Connecting…", "Cancel");
                }
                ClientState::AwaitingApproval { to, code } => {
                    separate(ui);
                    disconnect =
                        connection_row(ui, me, to, ACCENT, &format!("Waiting for {to} to allow this PC"), "Cancel");
                    ui.add_space(6.0);
                    ui.label(muted(format!(
                        "First time only: check that {to} shows this code, then press Allow there."
                    )));
                    ui.add_space(4.0);
                    super::widgets::code(ui, *code);
                }
                ClientState::Connected { host, lanes, stats } => {
                    separate(ui);
                    let mut detail = format!("You're viewing · {lanes} lane{}", if *lanes == 1 { "" } else { "s" });
                    if stats.fps > 0.0 {
                        detail += &format!(" · {:.0} fps · {:.0} ms", stats.fps, stats.rtt_ms);
                    }
                    disconnect = connection_row(ui, me, host, ACCENT, &detail, "Disconnect");
                }
            }
            for g in &guests {
                separate(ui);
                let detail =
                    format!("Viewing {} · {} lane{}", me.to_lowercase(), g.lanes, if g.lanes == 1 { "" } else { "s" });
                stop |= connection_row(ui, &g.name, me, SUCCESS, &detail, "Stop sharing");
            }
        });
        if disconnect {
            self.ctl.disconnect();
        }
        if stop {
            self.ctl.set_sharing(false);
        }
        ui.add_space(18.0);
    }

    // ----- Settings -------------------------------------------------------------------------

    fn settings_page(&mut self, ui: &mut Ui) {
        let full = ui.available_width() - 4.0;
        let two_cols = full >= 760.0;
        // Two columns 20 px apart (plus the layout's own spacing).
        let sp = ui.spacing().item_spacing.x;
        let col = if two_cols { ((full - 20.0 - sp) / 2.0).floor() } else { full };
        let full = if two_cols { col * 2.0 + 20.0 + sp } else { full };
        let row = if two_cols { Layout::left_to_right(Align::Min) } else { Layout::top_down(Align::Min) };
        ui.with_layout(row, |ui| {
            ui.vertical(|ui| {
                ui.set_width(col);
                self.this_pc_card(ui);
                #[cfg(target_os = "macos")]
                {
                    ui.add_space(20.0);
                    self.mac_extras_card(ui);
                }
            });
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.set_width(col);
                self.devices_card(ui);
            });
        });
        ui.add_space(20.0);
        ui.vertical(|ui| {
            ui.set_width(full);
            self.lanes_card(ui);
            ui.add_space(20.0);
            self.about_card(ui);
        });
    }

    fn this_pc_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "This PC");
            ui.add_space(12.0);
            ui.label(strong("Name", 13.0));
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.name_edit)
                    .hint_text(self.ctl.machine_name().to_string())
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 8)),
            );
            if r.lost_focus() {
                let n = self.name_edit.trim().to_string();
                self.ctl.update_settings(|s| s.host.name = n);
            }
            ui.add_space(12.0);
            setting_row(ui, "Share this PC", "Other PCs can see it and connect after you allow them once", |ui| {
                let mut on = self.ctl.settings().host.enabled;
                if toggle(ui, &mut on).changed() {
                    self.ctl.set_sharing(on);
                }
            });
            if cfg!(any(windows, target_os = "macos")) {
                let (title, help) = if cfg!(windows) {
                    ("Keep running in the tray", "Closing the window keeps this PC reachable")
                } else {
                    ("Keep running when closed", "Closing the window minimizes it; quit with ⌘Q")
                };
                setting_row(ui, title, help, |ui| {
                    let mut on = self.ctl.settings().ui.close_to_tray;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.update_settings(|s| s.ui.close_to_tray = on);
                    }
                });
                let (title, help) = if cfg!(windows) {
                    ("Start with Windows", "In the tray, so your other PCs can reach this one")
                } else {
                    ("Open at login", "In the Dock, so your other PCs can reach this Mac")
                };
                setting_row(ui, title, help, |ui| {
                    let mut on = self.ctl.settings().ui.start_at_login;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.update_settings(|s| s.ui.start_at_login = on);
                        crate::autostart::apply(on);
                    }
                });
            }
            if !cfg!(target_os = "macos") {
                let url = self.ctl.download_page_url();
                let help = if self.ctl.download_page_has_mac_app() {
                    "Your other PCs and Macs open it in a browser to get Lanes"
                } else {
                    "Your other PCs open it in a browser to get Lanes"
                };
                setting_row(ui, "Download page", help, |ui| {
                    let mut on = self.ctl.settings().download_page.enabled;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.update_settings(|s| s.download_page.enabled = on);
                    }
                });
                if let Some(u) = &url {
                    let width = ui.available_width();
                    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Center), |ui| {
                        if secondary_button(ui, "Open").clicked() {
                            open_path(std::path::Path::new(u));
                        }
                        if secondary_button(ui, "Copy").clicked() {
                            ui.ctx().copy_text(u.clone());
                        }
                        ui.add_space(8.0);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(u).font(egui::FontId::monospace(13.0)).color(ACCENT_2))
                                    .truncate(),
                            )
                            .on_hover_text(u);
                        });
                    });
                    ui.add_space(10.0);
                }
                if let Some(e) = self.ctl.download_page_error() {
                    ui.label(RichText::new(e).size(12.5).color(DANGER));
                    ui.add_space(6.0);
                }
            }
            setting_row(ui, "Port", "UDP for connections, TCP for the download page", |ui| {
                let mut port = self.ctl.settings().host.port;
                if ui.add(egui::DragValue::new(&mut port).range(1024..=65535)).changed() {
                    self.ctl.update_settings(|s| s.host.port = port);
                }
            });
            if let HostState::Failed(e) = self.ctl.host_state() {
                ui.add_space(6.0);
                ui.label(RichText::new(e.clone()).size(12.5).color(DANGER));
            }
        });
    }

    /// Virtual screens and the microphone from the viewing PC.
    #[cfg(target_os = "macos")]
    fn mac_extras_card(&mut self, ui: &mut Ui) {
        use crate::mac::{blackhole, screens};
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Screens, microphone and camera");
            ui.add_space(12.0);
            let sizes = screens::sizes();
            let help = if sizes.is_empty() {
                "None. Made when a PC opens more lanes than this Mac has screens (size: that PC's choice)".to_string()
            } else {
                let list: Vec<String> = sizes.iter().map(|(w, h)| format!("{w}×{h}")).collect();
                format!("{}: {} (stay until Lanes quits or you remove them)", list.len(), list.join(", "))
            };
            setting_row(ui, "Virtual screens", &help, |ui| {
                if !sizes.is_empty() && secondary_button(ui, "Remove").clicked() {
                    screens::remove_all();
                }
            });
            let state = self.blackhole.as_ref().map(|s| s.lock().expect("lock").clone());
            let (help, color) = match &state {
                _ if blackhole::installed() => {
                    (format!("Ready: choose \"{}\" as the microphone in Teams, Zoom, …", blackhole::DEVICE), SUCCESS)
                }
                Some(None) => ("Installing… enter your password when macOS asks".to_string(), MUTED),
                Some(Some(Err(e))) => (format!("BlackHole: {e}"), DANGER),
                _ => (
                    "Needs BlackHole, a free virtual microphone (by Existential Audio), installed once".to_string(),
                    MUTED,
                ),
            };
            status_row(ui, "Microphone from your PC", &help, color, |ui| {
                if blackhole::installed() {
                    if secondary_button(ui, "Test tone")
                        .on_hover_text("3 seconds of a tone into BlackHole, for an app's level meter")
                        .clicked()
                    {
                        match blackhole::test_tone() {
                            Ok(()) => self.ctl.toast(Level::Info, "Playing a tone for 3 seconds"),
                            Err(e) => self.ctl.toast(Level::Error, format!("Test tone: {e:#}")),
                        }
                    }
                    return;
                }
                if matches!(state, Some(None)) {
                    return;
                }
                match blackhole::brew() {
                    Some(brew) => {
                        if secondary_button(ui, "Install").on_hover_text("With Homebrew").clicked() {
                            let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                            let (s, ctx) = (slot.clone(), ui.ctx().clone());
                            std::thread::spawn(move || {
                                let r = blackhole::install_with_brew(&brew);
                                *s.lock().expect("lock") = Some(r);
                                ctx.request_repaint();
                            });
                            self.blackhole = Some(slot);
                        }
                    }
                    None => {
                        if secondary_button(ui, "Get BlackHole").on_hover_text(blackhole::HOMEPAGE).clicked() {
                            open_path(std::path::Path::new(blackhole::HOMEPAGE));
                        }
                    }
                }
            });
            // OBS Virtual Camera (looked for every few seconds: it touches the camera system).
            if self.obs_seen.is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(3)) {
                self.obs_seen = Some((std::time::Instant::now(), crate::mac::obs_camera::find().is_some()));
            }
            let camera_there = self.obs_seen.is_some_and(|(_, seen)| seen);
            let obs = crate::mac::obs_camera::obs_installed();
            let installing = self.obs_install.as_ref().map(|s| s.lock().expect("lock").clone());
            let (help, color) = match &installing {
                _ if camera_there => {
                    ("Ready: choose \"OBS Virtual Camera\" in your apps (OBS needn't run)".to_string(), SUCCESS)
                }
                Some(None) => ("Installing OBS…".to_string(), MUTED),
                Some(Some(Err(e))) => (format!("OBS: {e}"), DANGER),
                _ if obs => (
                    "Start OBS's virtual camera once: macOS then asks to allow its camera extension (System \
                     Settings → General → Login Items & Extensions)"
                        .to_string(),
                    WARNING,
                ),
                _ => ("Needs OBS (free, open source) for its virtual camera, installed once".to_string(), MUTED),
            };
            status_row(ui, "Camera from your PC", &help, color, |ui| {
                if camera_there || matches!(installing, Some(None)) {
                    return;
                }
                if obs {
                    if secondary_button(ui, "Start virtual camera").clicked()
                        && let Err(e) = crate::mac::obs_install::start_virtual_camera()
                    {
                        self.ctl.toast(Level::Error, e);
                    }
                    return;
                }
                match crate::mac::blackhole::brew() {
                    Some(brew) => {
                        if secondary_button(ui, "Install OBS").on_hover_text("With Homebrew, no password").clicked() {
                            let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                            let (s, ctx) = (slot.clone(), ui.ctx().clone());
                            std::thread::spawn(move || {
                                let r = crate::mac::obs_install::install_with_brew(&brew);
                                *s.lock().expect("lock") = Some(r);
                                ctx.request_repaint();
                            });
                            self.obs_install = Some(slot);
                        }
                    }
                    None => {
                        let url = crate::mac::obs_install::HOMEPAGE;
                        if secondary_button(ui, "Get OBS").on_hover_text(url).clicked() {
                            open_path(std::path::Path::new(url));
                        }
                    }
                }
            });
        });
    }

    /// What macOS has to allow before this Mac can be shared. Shown while something is missing.
    #[cfg(target_os = "macos")]
    fn mac_setup_card(&mut self, ui: &mut Ui) {
        use crate::mac::firewall;
        use crate::mac::permissions::{self, ACCESSIBILITY_PANE, SCREEN_RECORDING_PANE};
        if !self.ctl.settings().host.enabled {
            return;
        }
        let now = std::time::Instant::now();
        if self.mac_status.as_ref().is_none_or(|(at, ..)| now.duration_since(*at) > Duration::from_secs(2)) {
            self.mac_status = Some((now, permissions::status(), firewall::status(), crate::mac::installed_copies()));
        }
        let (_, perms, fw, copies) = self.mac_status.clone().expect("just set");
        if perms.screen_recording && perms.accessibility && !fw.blocks_lanes() && copies.len() <= 1 {
            return;
        }
        notice_card(
            ui,
            WARNING,
            "Set up this Mac for sharing",
            "macOS asks once for each of these. Until then your other PCs can't see, control or reach this Mac.",
        );
        ui.add_space(6.0);
        let mut refresh = false;
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            if copies.len() > 1 {
                let names: Vec<String> =
                    copies.iter().map(|c| c.file_name().unwrap_or_default().to_string_lossy().to_string()).collect();
                let running = crate::mac::firewall::app_path()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                    .unwrap_or_else(|| "this one".into());
                let mut trash = false;
                setting_row(
                    ui,
                    &format!("{} copies of Lanes", copies.len()),
                    &format!(
                        "{}. macOS treats each copy as its own app with its own permissions. This window is {running}.",
                        names.join(", ")
                    ),
                    |ui| trash = secondary_button(ui, "Move the others to the Bin").clicked(),
                );
                if trash {
                    self.mac_note = Some(match crate::mac::trash_other_copies() {
                        Ok(n) => format!("Moved {n} other cop{} to the Bin.", if n == 1 { "y" } else { "ies" }),
                        Err(e) => format!("Couldn't move them ({e}). Drag the other copies to the Bin in Finder."),
                    });
                    refresh = true;
                }
            }
            let row = |ui: &mut Ui, ok: bool, title: &str, help: &str, action: &str| -> bool {
                let mut clicked = false;
                setting_row(ui, title, help, |ui| {
                    if ok {
                        chip(ui, "Allowed", SUCCESS);
                    } else {
                        clicked = secondary_button(ui, action).clicked();
                    }
                });
                clicked
            };
            if row(
                ui,
                perms.screen_recording,
                "Screen & System Audio Recording",
                "So your other PCs can see this Mac's screens. Restart Lanes after allowing it.",
                "Open System Settings",
            ) {
                permissions::request_screen_recording();
                permissions::open_settings(SCREEN_RECORDING_PANE);
            }
            if row(
                ui,
                perms.accessibility,
                "Accessibility",
                "So your other PCs can use this Mac's mouse and keyboard.",
                "Open System Settings",
            ) {
                permissions::request_accessibility();
                permissions::open_settings(ACCESSIBILITY_PANE);
            }
            if fw.enabled
                && row(
                    ui,
                    !fw.blocks_lanes(),
                    "Firewall",
                    if fw.block_all {
                        "The firewall blocks all incoming connections, so your PCs can't reach this Mac."
                    } else if fw.lanes_allowed {
                        "Lanes may accept connections from your PCs."
                    } else {
                        "Your PCs see this Mac but can't connect until Lanes may accept connections."
                    },
                    "Allow Lanes…",
                )
            {
                self.mac_note = Some(match firewall::allow_lanes() {
                    Ok(()) if fw.block_all => "Lanes is allowed, but \"Block all incoming connections\" is still on: \
                         turn it off in System Settings → Network → Firewall → Options."
                        .into(),
                    Ok(()) => "Lanes may now accept connections.".into(),
                    Err(e) if e == "cancelled" => "Nothing changed.".into(),
                    Err(e) => {
                        format!("Couldn't change the firewall ({e}). If IT manages this Mac, they have to allow Lanes.")
                    }
                });
                refresh = true;
            }
            if let Some(note) = &self.mac_note {
                ui.label(RichText::new(note).size(12.5).color(MUTED));
                ui.add_space(4.0);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if !perms.screen_recording && secondary_button(ui, "Restart Lanes").clicked() && crate::mac::relaunch()
                {
                    self.quitting = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if (!perms.screen_recording || !perms.accessibility)
                    && secondary_button(ui, "Reset and ask again").clicked()
                {
                    self.mac_note = Some(if permissions::reset() {
                        permissions::request_accessibility();
                        permissions::request_screen_recording();
                        "Removed the old entries. Allow Lanes again when macOS asks, then restart Lanes.".into()
                    } else {
                        "Couldn't reset. Remove Lanes from both lists in System Settings (−) and add it again.".into()
                    });
                    refresh = true;
                }
            });
            if !perms.screen_recording || !perms.accessibility {
                ui.label(
                    RichText::new(
                        "System Settings already shows Lanes as allowed? That entry belongs to an earlier Lanes \
                         build. Use Reset and ask again.",
                    )
                    .size(12.0)
                    .color(FAINT),
                );
            }
        });
        if refresh {
            self.mac_status = None;
        }
        ui.add_space(14.0);
    }

    fn lanes_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Lanes");
            ui.add_space(12.0);
            setting_row(ui, "Lanes per connection", "For PCs without their own choice (set it on a PC's card)", |ui| {
                if let Some(n) = segmented(ui, self.ctl.settings().desktop_count, MAX_DESKTOPS) {
                    self.ctl.set_lanes(n);
                }
            });
            let active = self.ctl.settings().desktop_count as usize;
            let mut changed = None;
            // The lane label's column, then four choices filling the rest (10 px apart).
            let w = ((ui.available_width() - 52.0 - 4.0 * 10.0) / 4.0).clamp(90.0, 240.0);
            egui::Grid::new("lanes").num_columns(5).spacing([10.0, 10.0]).show(ui, |ui| {
                for h in ["", "Their screen", "Your monitor", "Smoothness", "Quality"] {
                    ui.label(RichText::new(h).size(12.0).color(MUTED));
                }
                ui.end_row();
                let lanes = self.ctl.settings().desktops.clone();
                for (i, lane) in lanes.iter().enumerate() {
                    let on = i < active;
                    ui.label(RichText::new(format!("Lane {}", i + 1)).font(semibold(13.5)).color(if on {
                        TEXT
                    } else {
                        FAINT
                    }));
                    let mut d = lane.clone();
                    let screen = d.source_display_for(i);
                    combo(ui, ("src", i), w, &format!("Screen {}", screen + 1), |ui| {
                        for k in 0..3u32 {
                            if ui.selectable_label(screen == k, format!("Screen {}", k + 1)).clicked() {
                                d.source_display = Some(k);
                            }
                        }
                    });
                    // Auto: lane 1 on the main monitor, the next ones on the nearest (left first).
                    let monitors = crate::controller::local_monitors();
                    let name = |k: u32| {
                        if monitors.is_empty() {
                            format!("Monitor {}", k + 1)
                        } else {
                            lanes_core::geometry::describe(&monitors, k as usize)
                        }
                    };
                    let auto = lanes_core::geometry::default_order(&monitors)
                        .get(i)
                        .map(|&k| format!("Auto ({})", name(k as u32)))
                        .unwrap_or_else(|| "Auto".into());
                    let shown = d.monitor.map_or(auto.clone(), name);
                    combo(ui, ("mon", i), w, &shown, |ui| {
                        if ui.selectable_label(d.monitor.is_none(), &auto).clicked() {
                            d.monitor = None;
                        }
                        let count = if monitors.is_empty() { 3 } else { monitors.len() as u32 };
                        for k in 0..count {
                            if ui.selectable_label(d.monitor == Some(k), name(k)).clicked() {
                                d.monitor = Some(k);
                            }
                        }
                    });
                    combo(ui, ("fps", i), w, &format!("{} fps", d.fps), |ui| {
                        for f in [30u32, 60, 90, 120] {
                            if ui.selectable_label(d.fps == f, format!("{f} fps")).clicked() {
                                d.fps = f;
                            }
                        }
                    });
                    let quality = |kbps: u32| match kbps {
                        ..=12_000 => "Light",
                        12_001..=30_000 => "Balanced",
                        30_001..=60_000 => "High",
                        _ => "Max",
                    };
                    combo(ui, ("q", i), w, quality(d.bitrate_kbps), |ui| {
                        for (label, kbps) in
                            [("Light", 10_000u32), ("Balanced", 20_000), ("High", 40_000), ("Max", 80_000)]
                        {
                            if ui.selectable_label(quality(d.bitrate_kbps) == label, label).clicked() {
                                d.bitrate_kbps = kbps;
                            }
                        }
                    });
                    ui.end_row();
                    if d != *lane {
                        changed = Some((i, d));
                    }
                }
            });
            if let Some((i, d)) = changed {
                self.ctl.update_settings(|s| s.desktops[i] = d);
            }
            ui.add_space(10.0);
            setting_row(
                ui,
                "Start lanes full screen",
                "Off: normal windows. Ctrl+Alt+Shift+F or the overlay switches",
                |ui| {
                    let mut on = self.ctl.settings().client.fullscreen;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.update_settings(|s| s.client.fullscreen = on);
                    }
                },
            );
            setting_row(
                ui,
                "Decoder",
                "Hardware: the graphics card (Windows Media Foundation); Software: openh264",
                |ui| {
                    let current = self.ctl.settings().client.decoder;
                    combo(ui, "decoder", 110.0, decoder_label(current), |ui| {
                        for d in [DecoderPref::Auto, DecoderPref::Hardware, DecoderPref::Software] {
                            if ui.selectable_label(current == d, decoder_label(d)).clicked() {
                                self.ctl.update_settings(|s| s.client.decoder = d);
                            }
                        }
                    });
                },
            );
            setting_row(
                ui,
                "Frame pacing",
                "Lowest latency shows each frame at once (may tear slightly); Smooth waits for the screen's refresh",
                |ui| {
                    let current = self.ctl.settings().client.pacing;
                    combo(ui, "pacing", 130.0, pacing_label(current), |ui| {
                        for p in [Pacing::LowestLatency, Pacing::Smooth] {
                            if ui.selectable_label(current == p, pacing_label(p)).clicked() {
                                self.ctl.update_settings(|s| s.client.pacing = p);
                            }
                        }
                    });
                },
            );
            setting_row(
                ui,
                "Show the other PC's pointer",
                "Off: only this PC's pointer, which moves without delay (the other one arrives with the picture)",
                |ui| {
                    let mut on = self.ctl.settings().client.show_host_cursor;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.set_show_host_cursor(on);
                    }
                },
            );
        });
        ui.add_space(20.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Sound, camera and clipboard");
            ui.add_space(12.0);
            setting_row(
                ui,
                "Share the clipboard",
                "Text copied on either PC can be pasted on the other while you view it",
                |ui| {
                    let mut on = self.ctl.settings().client.clipboard;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.update_settings(|s| s.client.clipboard = on);
                    }
                },
            );
            setting_row(ui, "Sound", "Play the other PC's sound here (a Mac sends it; Windows PCs can't yet)", |ui| {
                let mut on = self.ctl.settings().client.sound;
                if toggle(ui, &mut on).changed() {
                    self.ctl.update_settings(|s| s.client.sound = on);
                }
            });
            setting_row(
                ui,
                "Send my microphone",
                "The Mac you view gets it as a microphone (BlackHole) for its calls. Use a headset: speakers echo",
                |ui| {
                    let mut on = self.ctl.settings().client.mic;
                    if toggle(ui, &mut on).changed() {
                        self.ctl.update_settings(|s| s.client.mic = on);
                    }
                },
            );
            #[cfg(windows)]
            let (mics, cameras) = self.devices.get(ui.ctx());
            #[cfg(windows)]
            let (mic_on, camera_on) = (self.ctl.settings().client.mic, self.ctl.settings().client.camera);
            #[cfg(windows)]
            if mic_on {
                setting_row(ui, "Microphone", "The one that's sent (the Mac shows whether it hears you)", |ui| {
                    let current = self.ctl.settings().client.mic_device.clone();
                    let default = mics.first().cloned().unwrap_or_else(|| "none found".into());
                    let label = if self.mic_test.running() { "Stop" } else { "Test" };
                    if secondary_button(ui, label).on_hover_text("Shows how loud it hears you").clicked() {
                        self.mic_test.toggle(current.clone(), ui.ctx());
                    }
                    if let Some(n) = device_combo(ui, "mic-device", &current, &default, &mics) {
                        self.ctl.update_settings(|s| s.client.mic_device = n);
                    }
                });
            }
            #[cfg(windows)]
            if self.mic_test.running() {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, CornerRadius::same(5), SURFACE_2);
                let level = self.mic_test.level().sqrt(); // closer to how loud it sounds
                let mut bar = rect;
                bar.set_width(rect.width() * level);
                ui.painter().rect_filled(bar, CornerRadius::same(5), if level > 0.9 { WARNING } else { SUCCESS });
                ui.add_space(6.0);
            }
            #[cfg(windows)]
            if let Some(e) = self.mic_test.error() {
                ui.label(RichText::new(e).size(12.5).color(DANGER));
            }
            if cfg!(windows) {
                setting_row(
                    ui,
                    "Send my camera",
                    "The Mac you view shows it as \"OBS Virtual Camera\" (its Lanes installs OBS for that)",
                    |ui| {
                        let mut on = self.ctl.settings().client.camera;
                        if toggle(ui, &mut on).changed() {
                            self.ctl.update_settings(|s| s.client.camera = on);
                        }
                    },
                );
                if self.ctl.settings().client.camera {
                    setting_row(
                        ui,
                        "Only while the Mac uses it",
                        "The camera turns on when an app on the Mac picks OBS Virtual Camera, and off a little after",
                        |ui| {
                            let mut on = self.ctl.settings().client.camera_on_demand;
                            if toggle(ui, &mut on).changed() {
                                self.ctl.update_settings(|s| s.client.camera_on_demand = on);
                            }
                        },
                    );
                }
            }
            #[cfg(windows)]
            if camera_on {
                setting_row(ui, "Camera", "The one that's sent, and its largest picture", |ui| {
                    let current = self.ctl.settings().client.camera_device.clone();
                    let height = self.ctl.settings().client.camera_height;
                    let default = cameras.first().cloned().unwrap_or_else(|| "none found".into());
                    let label = if self.camera_test.running() { "Stop" } else { "Preview" };
                    if secondary_button(ui, label).on_hover_text("A live picture for 20 seconds").clicked() {
                        self.camera_test.toggle(current.clone(), height, ui.ctx());
                    }
                    let size_label = |h: u32| match h {
                        2160 => "4K",
                        1080 => "1080p",
                        _ => "720p",
                    };
                    combo(ui, "camera-size", 70.0, size_label(height), |ui| {
                        for (h, hint) in [
                            (720, "Light on both PCs"),
                            (1080, "What OBS Virtual Camera shows"),
                            (
                                2160,
                                "Heavy: encoded in software here, decoded in software on the Mac; OBS Virtual Camera shows 1080p",
                            ),
                        ] {
                            if ui.selectable_label(height == h, size_label(h)).on_hover_text(hint).clicked() {
                                self.ctl.update_settings(|s| s.client.camera_height = h);
                            }
                        }
                    });
                    if let Some(n) = device_combo(ui, "camera-device", &current, &default, &cameras) {
                        self.ctl.update_settings(|s| s.client.camera_device = n);
                    }
                });
            }
            #[cfg(windows)]
            if let Some(t) = self.camera_test.texture(ui.ctx()) {
                let size = t.size_vec2();
                let w = ui.available_width().min(320.0);
                ui.add(egui::Image::new(t).fit_to_exact_size(vec2(w, w * size.y / size.x.max(1.0))).corner_radius(8));
                ui.add_space(6.0);
            }
            #[cfg(windows)]
            if let Some(e) = self.camera_test.error() {
                ui.label(RichText::new(e).size(12.5).color(DANGER));
            }
        });
    }

    fn devices_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Paired devices");
            ui.add_space(10.0);
            let devices = self.ctl.trusted_devices();
            if devices.is_empty() {
                ui.label(muted("None yet. Pairing happens the first time two PCs connect."));
            }
            let mut forget = None;
            for d in devices {
                let width = ui.available_width();
                ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("Remove").color(DANGER)).frame(false))
                        .on_hover_text("It asks again next time")
                        .clicked()
                    {
                        forget = Some(d.fingerprint);
                    }
                    ui.add_space(8.0);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let (tile, _) = ui.allocate_exact_size(vec2(32.0, 32.0), egui::Sense::hover());
                        ui.painter().rect_filled(tile, CornerRadius::same(8), SURFACE_2);
                        paint_monitor(ui.painter(), tile.shrink(6.0), ACCENT_2);
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(strong(&d.name, 14.0)).truncate());
                            let dir = match (d.can_connect_to, d.can_connect_here) {
                                (true, true) => "Both ways",
                                (true, false) => "You can connect to it",
                                _ => "It can connect to you",
                            };
                            ui.add(egui::Label::new(RichText::new(dir).size(12.0).color(MUTED)).truncate())
                                .on_hover_text(format!("ID {}", short_fingerprint(&d.fingerprint)));
                        });
                    });
                });
                ui.add_space(6.0);
            }
            if let Some(fp) = forget {
                self.ctl.forget(&fp);
            }
        });
    }

    fn about_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            let width = ui.available_width();
            ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Center), |ui| {
                let what = if cfg!(target_os = "macos") { "Check this Mac" } else { "Check this PC" };
                if secondary_button(ui, what).clicked() {
                    self.start_check(ui.ctx());
                }
                if secondary_button(ui, "Open log").clicked() {
                    open_path(&lanes_core::store::data_dir().join("logs").join("lanes.log"));
                }
                if secondary_button(ui, "Open data folder").clicked() {
                    open_path(&lanes_core::store::data_dir());
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), egui::Sense::hover());
                    paint_logo(ui.painter(), r);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.label(strong(brand::NAME, 15.0));
                        let id = short_fingerprint(&self.ctl.fingerprint());
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Version {}", crate::cli::VERSION)).size(12.0).color(MUTED),
                            )
                            .truncate(),
                        )
                        .on_hover_text(format!("Version {} · This PC's ID {id}", crate::cli::VERSION));
                    });
                });
            });
        });
    }

    // ----- Overlays -------------------------------------------------------------------------

    /// Runs the same checks as `lanes diagnose` in the background, with Lanes' own permissions.
    fn start_check(&mut self, ctx: &egui::Context) {
        let mut lines = Vec::new();
        let peers = self.ctl.peers();
        if peers.is_empty() {
            lines.push("Lanes lists: no other PCs".to_string());
        }
        for p in &peers {
            lines.push(format!(
                "Lanes lists: {} at {}{}; its connection to this PC: {}; this PC's connection to it: {}",
                p.name,
                p.address,
                if p.sharing { "" } else { " (not sharing)" },
                if self.ctl.has_standby_from(&p.id) { "open" } else { "none" },
                if self.ctl.has_standby_to(&p.id) { "open" } else { "none" },
            ));
        }
        lines.push(format!("sharing: {:?}, viewers: {}", self.ctl.host_state(), self.ctl.guests().len()));
        let remembered = &self.ctl.settings().discovery.addresses;
        lines.push(format!(
            "asked directly: {}",
            if remembered.is_empty() {
                "none (installing from a PC's download page adds that PC)".into()
            } else {
                remembered.join(", ")
            }
        ));
        let state = std::sync::Arc::new(std::sync::Mutex::new((lines, false)));
        let (shared, ctx) = (state.clone(), ctx.clone());
        let capture = self.ctl.guests().is_empty();
        std::thread::spawn(move || {
            let checks = crate::diagnose::Checks { capture, input: false };
            crate::diagnose::report(checks, &mut |line| {
                shared.lock().unwrap_or_else(|e| e.into_inner()).0.push(line.to_string());
                ctx.request_repaint();
            });
            shared.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            ctx.request_repaint();
        });
        self.check = Some(state);
    }

    fn check_modal(&mut self, ctx: &egui::Context) {
        let Some(state) = self.check.clone() else { return };
        let (lines, done) = state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let text = lines.join("\n");
        let mut close = false;
        let modal = egui::Modal::new(Id::unique("check"))
            .backdrop_color(Color32::from_black_alpha(170))
            .frame(
                egui::Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                ui.set_width(640.0);
                ui.horizontal(|ui| {
                    let title = if cfg!(target_os = "macos") { "Check this Mac" } else { "Check this PC" };
                    ui.label(strong(title, 19.0));
                    if !done {
                        spinner(ui);
                        ui.label(muted("a few seconds…"));
                    }
                });
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(RADIUS_SM))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(360.0).stick_to_bottom(true).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(RichText::new(&text).font(egui::FontId::monospace(12.0)).color(TEXT))
                                    .wrap()
                                    .selectable(true),
                            );
                        });
                    });
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.label(muted("Send this to whoever helps you set up Lanes."));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if secondary_button(ui, "Close").clicked() {
                            close = true;
                        }
                        if done && secondary_button(ui, "Copy").clicked() {
                            ui.ctx().copy_text(text.clone());
                        }
                    });
                });
            });
        if close || (done && modal.should_close()) {
            self.check = None;
        }
    }

    fn pairing_modal(&mut self, ctx: &egui::Context) {
        let Some(req) = self.ctl.incoming().first() else { return };
        let (id, name, code, left) = (
            req.id,
            req.name.clone(),
            req.code,
            lanes_engine::host::PAIRING_TIMEOUT.saturating_sub(req.since.elapsed()).as_secs(),
        );
        let mut answer = None;
        egui::Modal::new(Id::unique(("pairing", id)))
            .backdrop_color(Color32::from_black_alpha(170))
            .frame(
                egui::Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(28)),
            )
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.horizontal(|ui| {
                    let (tile, _) = ui.allocate_exact_size(vec2(48.0, 48.0), egui::Sense::hover());
                    ui.painter().rect_filled(tile, CornerRadius::same(12), ACCENT.gamma_multiply(0.18));
                    paint_monitor(ui.painter(), tile.shrink(9.0), ACCENT_2);
                    ui.vertical(|ui| {
                        ui.add_space(4.0);
                        chip(ui, "New device", WARNING);
                        ui.label(strong(format!("{name} wants to connect"), 19.0));
                    });
                });
                ui.add_space(14.0);
                ui.label(muted(format!("Allow it only if {name} shows the same code:")));
                ui.add_space(6.0);
                ui.vertical_centered(|ui| super::widgets::code(ui, code));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("{name} will be able to see and control this PC. Expires in {left} s."))
                        .size(12.0)
                        .color(FAINT),
                );
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 10.0) / 2.0;
                    if styled_button(ui, "Deny", SECONDARY, vec2(w, 40.0), 14.5).clicked() {
                        answer = Some(false);
                    }
                    if styled_button(ui, "Allow", PRIMARY, vec2(w, 40.0), 14.5).clicked() {
                        answer = Some(true);
                    }
                });
            });
        if let Some(a) = answer {
            self.ctl.answer(id, a);
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        let toasts = self.ctl.toasts().to_vec();
        if toasts.is_empty() {
            return;
        }
        let mut dismiss = None;
        egui::Area::new(Id::unique("toasts")).anchor(Align2::RIGHT_BOTTOM, vec2(-22.0, -22.0)).show(ctx, |ui| {
            ui.set_max_width(380.0);
            for (i, t) in toasts.iter().enumerate().rev() {
                let color = match t.level {
                    Level::Info => ACCENT_2,
                    Level::Success => SUCCESS,
                    Level::Error => DANGER,
                };
                let r = egui::Frame::new()
                    .fill(SURFACE_2)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin { left: 14, right: 16, top: 10, bottom: 10 })
                    .shadow(egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(110) })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            dot(ui, color);
                            ui.add(egui::Label::new(RichText::new(&t.text).color(TEXT)).wrap());
                        });
                    })
                    .response
                    .interact(egui::Sense::click());
                if r.clicked() {
                    dismiss = Some(i);
                }
                ui.add_space(8.0);
            }
        });
        if let Some(i) = dismiss {
            self.ctl.dismiss_toast(i);
        }
    }
}

fn notice_card(ui: &mut Ui, color: Color32, title: &str, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.08))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.4)))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(strong(title, 14.0));
            ui.label(muted(text));
        });
}

/// A title with a line of help on the left and its control on the right. The control gets its
/// room first; the text wraps in what's left, so the two never overlap.
fn setting_row(ui: &mut Ui, title: &str, help: &str, control: impl FnOnce(&mut Ui)) {
    status_row(ui, title, help, MUTED, control);
}

/// `setting_row` with the help line in a color (a status: ready, missing, failed).
fn status_row(ui: &mut Ui, title: &str, help: &str, color: Color32, control: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Center), |ui| {
        control(ui);
        ui.add_space(14.0);
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.label(strong(title, 14.0));
            if !help.is_empty() {
                ui.add(egui::Label::new(RichText::new(help).size(12.0).color(color)).wrap());
            }
        });
    });
    ui.add_space(10.0);
}

fn combo(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    width: f32,
    selected: &str,
    add: impl FnOnce(&mut Ui),
) {
    // Truncated: a long choice doesn't make the box wider than asked (rows stay aligned).
    egui::ComboBox::from_id_salt(id).selected_text(selected).width(width).truncate().show_ui(ui, add);
}

fn open_path(path: &std::path::Path) {
    let program = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(path).spawn();
}

/// "This PC → MacBook Pro · You're viewing · …  [Disconnect]". Returns true if the button was
/// clicked.
fn connection_row(ui: &mut Ui, from: &str, to: &str, color: Color32, detail: &str, button: &str) -> bool {
    let mut clicked = false;
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Center), |ui| {
        clicked = danger_button(ui, button).clicked();
        ui.add_space(8.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let me = |name: &str| name.starts_with("This ");
            chip(ui, from, if me(from) { MUTED } else { color });
            arrow(ui, color);
            chip(ui, to, if me(to) { MUTED } else { color });
            ui.add_space(6.0);
            ui.add(egui::Label::new(muted(detail)).truncate()).on_hover_text(detail);
        });
    });
    clicked
}

fn fps_label(fps: u32) -> String {
    if fps == 0 { "Lanes' fps".into() } else { format!("{fps} fps") }
}

fn resolution_label(height: u32) -> String {
    if height == 0 { "Full size".into() } else { format!("{height}p") }
}

fn virtual_label(v: VirtualScreens) -> String {
    match v {
        VirtualScreens::MatchMonitor => "Virtual, like my monitor".into(),
        VirtualScreens::Size(w, h) => format!("Virtual, {w}×{h}"),
        VirtualScreens::Off => "Leave empty".into(),
    }
}

fn codec_label(c: CodecPref) -> &'static str {
    match c {
        CodecPref::H264 => "H.264",
        CodecPref::Hevc => "HEVC",
    }
}

fn encoder_label(e: EncoderPref) -> &'static str {
    match e {
        EncoderPref::Auto => "Auto encoder",
        EncoderPref::Hardware => "Hardware",
        EncoderPref::Software => "Software",
    }
}

fn decoder_label(d: DecoderPref) -> &'static str {
    match d {
        DecoderPref::Auto => "Auto",
        DecoderPref::Hardware => "Hardware",
        DecoderPref::Software => "Software",
    }
}

fn pacing_label(p: Pacing) -> &'static str {
    match p {
        Pacing::LowestLatency => "Lowest latency",
        Pacing::Smooth => "Smooth",
    }
}

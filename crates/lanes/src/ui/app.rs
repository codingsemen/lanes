//! Pages and overlays of the Lanes window.

use super::theme::*;
use super::widgets::*;
use crate::controller::{ClientState, Controller, HostState, Level, PeerView};
use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Id, Layout, Margin, Rect, RichText, Stroke, Ui, vec2};
use lanes_core::brand;
use lanes_core::settings::{
    BASE_FPS, CodecPref, DecoderPref, EncoderPref, FRAME_RATES, HostPrefs, MAX_DESKTOPS, Pacing, RESOLUTIONS,
    VIRTUAL_SIZES, VirtualScreens,
};
use lanes_engine::trust::short_fingerprint;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Pcs,
    Lanes,
    Devices,
    Keys,
    Settings,
    About,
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
    /// The moving logo on the About page.
    living_logo: super::living_logo::LivingLogo,
    /// The PC picked in the list (its route and choices show under it).
    selected: Option<lanes_engine::trust::Fingerprint>,
    /// Frames per second of the session, once a second (the last minute).
    fps: std::collections::VecDeque<f32>,
    /// When `fps` got its last number, and when the session began.
    sampled: Option<std::time::Instant>,
    since: Option<std::time::Instant>,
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
            page: Page::Pcs,
            name_edit,
            hidden: background && cfg!(windows),
            quitting: false,
            check: None,
            surfaced_request: None,
            living_logo: Default::default(),
            selected: None,
            fps: Default::default(),
            sampled: None,
            since: None,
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
        // The session's frame rate, once a second, for the PCs page.
        if let ClientState::Connected { stats, .. } = self.ctl.client_state() {
            let fps = stats.fps;
            self.since.get_or_insert_with(std::time::Instant::now);
            if self.sampled.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                self.sampled = Some(std::time::Instant::now());
                self.fps.push_back(fps);
                while self.fps.len() > 60 {
                    self.fps.pop_front();
                }
            }
        } else {
            (self.since, self.sampled) = (None, None);
            self.fps.clear();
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
            .exact_size(48.0)
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(20, 0)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("footer")
            .exact_size(30.0)
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(20, 0)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| self.footer(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin { left: 24, right: 24, top: 20, bottom: 14 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    // Room on the right for the scroll bar, which floats over the content.
                    ui.set_max_width(ui.available_width() - 12.0);
                    match self.page {
                        Page::Pcs => self.pcs_page(ui),
                        Page::Lanes => self.lanes_page(ui),
                        Page::Devices => self.devices_page(ui),
                        Page::Keys => self.keys_page(ui),
                        Page::Settings => self.settings_page(ui),
                        Page::About => self.about_page(ui),
                    }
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
            ui.add_space(22.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            for (page, name) in [
                (Page::Pcs, "PCs"),
                (Page::Lanes, "Lanes"),
                (Page::Devices, "Devices"),
                (Page::Keys, "Keys"),
                (Page::Settings, "Settings"),
                (Page::About, "About"),
            ] {
                let selected = self.page == page;
                let text = RichText::new(name.to_uppercase())
                    .font(mono(12.0))
                    .extra_letter_spacing(1.0)
                    .color(if selected { BG } else { MUTED });
                let button = egui::Button::new(text)
                    .fill(if selected { TEXT } else { Color32::TRANSPARENT })
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(vec2(0.0, 28.0));
                if ui.add(button).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.page = page;
                }
            }
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut sharing = self.ctl.settings().host.enabled;
                if toggle(ui, &mut sharing).on_hover_text("Share this PC with your other PCs").changed() {
                    self.ctl.set_sharing(sharing);
                }
                ui.add_space(6.0);
                ui.label(RichText::new(self.ctl.name()).font(mono(12.0)).color(TEXT_2));
                ui.add_space(6.0);
                let (status, color) = match self.ctl.host_state() {
                    HostState::Sharing => ("Sharing", SUCCESS),
                    HostState::Starting => ("Starting", WARNING),
                    HostState::Failed(_) => ("Sharing failed", DANGER),
                    HostState::Off => ("Hidden", MUTED),
                };
                ui.label(RichText::new(status.to_uppercase()).font(mono(12.0)).extra_letter_spacing(1.0).color(color));
                if color == MUTED { dot_off(ui) } else { dot(ui, color) }
            });
        });
    }

    fn footer(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 22.0;
            let small =
                |t: String| RichText::new(t.to_uppercase()).font(mono(11.0)).extra_letter_spacing(0.6).color(MUTED);
            ui.label(small(format!("UDP {}", self.ctl.settings().host.port)));
            if let Some(url) = self.ctl.download_page_url() {
                ui.label(small("Get Lanes ·".into()));
                ui.add_space(-16.0);
                ui.add(egui::Label::new(RichText::new(&url).font(mono(11.0)).color(MUTED)).truncate());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let version = crate::cli::VERSION;
                let build = version.split('+').nth(1).and_then(|h| h.split('.').next()).unwrap_or(version);
                ui.label(small(format!("Build {build}"))).on_hover_text(format!("Lanes {version}"));
            });
        });
    }

    // ----- PCs -------------------------------------------------------------------------------

    fn pcs_page(&mut self, ui: &mut Ui) {
        #[cfg(target_os = "macos")]
        self.mac_setup_card(ui);
        self.session_card(ui);

        let peers = self.ctl.peers();
        let n = peers.len();
        ui.label(label(format!("Network — {n} PC{} found", if n == 1 { "" } else { "s" })));
        ui.add_space(6.0);
        if let Some(e) = self.ctl.discovery_error().map(str::to_string) {
            notice_card(ui, WARNING, "Can't search the network", &e);
            ui.add_space(12.0);
        }
        if peers.is_empty() {
            card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add_space(8.0);
                ui.label(strong("No other PCs yet", 15.0));
                ui.label(muted(format!(
                    "Open {} on another PC in this network. It shows up here on its own.",
                    brand::NAME
                )));
                if let Some(url) = self.ctl.download_page_url() {
                    ui.label(muted(format!("Not on it yet? Open {url} there to get it.")));
                }
                ui.add_space(12.0);
                radar(ui, (ui.available_width() / 2.0).min(220.0));
                ui.add_space(8.0);
            });
            return;
        }
        // The selected PC: the one viewed, else the one picked, else the first sharing one.
        let viewing = self.ctl.viewing();
        if viewing.is_some() {
            self.selected = viewing;
        }
        if !self.selected.is_some_and(|s| peers.iter().any(|p| p.id == s)) {
            self.selected = peers.iter().find(|p| p.sharing).or(peers.first()).map(|p| p.id);
        }
        self.pc_table(ui, &peers, viewing);
        ui.add_space(14.0);
        if let Some(p) = peers.iter().find(|p| Some(p.id) == self.selected) {
            self.route_card(ui, p, viewing == Some(p.id));
        }
    }

    /// The PCs on the network, one row each; a click selects one.
    fn pc_table(&mut self, ui: &mut Ui, peers: &[PeerView], viewing: Option<lanes_engine::trust::Fingerprint>) {
        let rtt = match self.ctl.client_state() {
            ClientState::Connected { stats, .. } => Some(stats.rtt_ms),
            _ => None,
        };
        let default_lanes = self.ctl.settings().desktop_count;
        egui::Frame::new().stroke(Stroke::new(1.0, BORDER)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let width = ui.available_width();
            // Fixed columns; the name gets the rest. Narrow windows drop the system column.
            let wide = width > 700.0;
            let cols = [120.0, 0.0, if wide { 100.0 } else { 0.0 }, 140.0, 60.0, 74.0];
            let name_w = width - 28.0 - cols.iter().sum::<f32>();
            let widths = [cols[0], name_w, cols[2], cols[3], cols[4], cols[5]];
            let row = |ui: &mut Ui, height: f32, fill: Option<Color32>, cells: &mut dyn FnMut(&mut Ui, usize)| {
                let (rect, resp) = ui.allocate_exact_size(vec2(width, height), egui::Sense::click());
                let hovered = resp.hovered() && fill.is_some();
                if let Some(f) = fill.filter(|f| *f != Color32::TRANSPARENT).or(hovered.then_some(SURFACE)) {
                    ui.painter().rect_filled(rect, CornerRadius::ZERO, f);
                }
                let inner = rect.shrink2(vec2(14.0, 0.0));
                let mut child =
                    ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
                child.spacing_mut().item_spacing.x = 0.0;
                for (i, w) in widths.iter().enumerate() {
                    if *w <= 0.0 {
                        continue;
                    }
                    child.allocate_ui_with_layout(vec2(*w, height), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_width(*w);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        cells(ui, i);
                    });
                }
                resp
            };
            row(ui, 34.0, None, &mut |ui, i| {
                let heads = ["State", "Name", "System", "Address", "Lanes", "Link"];
                let l = ui.label(label(heads[i]));
                let _ = l;
            });
            for p in peers {
                ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, BORDER));
                let selected = self.selected == Some(p.id);
                let active = viewing == Some(p.id);
                let lanes = self.ctl.host_prefs(&p.id).lanes.unwrap_or(default_lanes);
                let resp =
                    row(ui, 46.0, Some(if selected { SURFACE_2 } else { Color32::TRANSPARENT }), &mut |ui, i| {
                        let dim = if p.sharing { TEXT } else { MUTED };
                        match i {
                            0 => {
                                let (text, color) = if active {
                                    ("Viewing", ACCENT_2)
                                } else if !p.sharing {
                                    ("Not sharing", MUTED)
                                } else if p.paired {
                                    ("Ready", SUCCESS)
                                } else {
                                    ("New", WARNING)
                                };
                                if color == MUTED {
                                    dot_off(ui)
                                } else {
                                    dot(ui, if active { ACCENT } else { color })
                                }
                                ui.label(
                                    RichText::new(text.to_uppercase())
                                        .font(mono(11.0))
                                        .extra_letter_spacing(0.8)
                                        .color(color),
                                );
                            }
                            1 => {
                                ui.add(
                                    egui::Label::new(RichText::new(&p.name).font(semibold(14.0)).color(dim)).truncate(),
                                );
                                if p.paired {
                                    ui.label(RichText::new("PAIRED").font(mono(11.0)).color(MUTED));
                                }
                            }
                            2 => {
                                let os = match p.os.as_str() {
                                    "macos" => "macOS",
                                    "windows" => "Windows",
                                    "linux" => "Linux",
                                    _ => "—",
                                };
                                ui.label(RichText::new(os).color(if p.sharing { TEXT_2 } else { MUTED }));
                            }
                            3 => {
                                ui.label(
                                    RichText::new(p.address.ip().to_string()).font(mono(13.0)).color(if p.sharing {
                                        TEXT_2
                                    } else {
                                        MUTED
                                    }),
                                );
                            }
                            4 => {
                                ui.label(
                                    RichText::new(if p.sharing { lanes.to_string() } else { "—".into() })
                                        .font(mono(13.0))
                                        .color(dim),
                                );
                            }
                            _ => {
                                let text = match (active, rtt) {
                                    (true, Some(ms)) => format!("{ms:.1} ms"),
                                    _ => "—".into(),
                                };
                                let color = match (active, rtt) {
                                    (true, Some(ms)) if ms < 20.0 => SUCCESS,
                                    (true, Some(_)) => WARNING,
                                    _ => MUTED,
                                };
                                ui.label(RichText::new(text).font(mono(13.0)).color(color));
                            }
                        }
                    });
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.selected = Some(p.id);
                }
            }
        });
    }

    /// How the selected PC's screens reach this PC's monitors, its choices, and Connect.
    fn route_card(&mut self, ui: &mut Ui, p: &PeerView, active: bool) {
        let prefs = self.ctl.host_prefs(&p.id);
        let settings = self.ctl.settings().clone();
        let lanes = prefs.lanes.unwrap_or(settings.desktop_count).max(1) as usize;
        let mut change: Option<HostPrefs> = None;
        let mut connect = false;
        // A lane tag dropped on a monitor: (lane index, monitor index).
        let mut moved: Option<(usize, usize)> = None;
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(label(format!("Route — {} → this PC", p.name)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let r = ui.add(
                        egui::Label::new(
                            RichText::new("MONITORS: LANES TAB")
                                .font(mono(11.0))
                                .extra_letter_spacing(1.0)
                                .color(ACCENT_2),
                        )
                        .sense(egui::Sense::click()),
                    );
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.page = Page::Lanes;
                    }
                });
            });
            ui.add_space(10.0);

            // Its choices (kept for this PC) in two rows, and Connect: beside them when there's
            // room, else under them. They come first, so their menus open downwards.
            let (text, style) = if active {
                ("Viewing", MUTED_STYLE)
            } else if !p.sharing {
                ("Not sharing", MUTED_STYLE)
            } else if p.paired {
                ("Connect", PRIMARY)
            } else {
                ("Pair and connect", PRIMARY)
            };
            let width = ui.available_width();
            let beside = width >= 820.0;
            let mut choices = |ui: &mut Ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    ui.horizontal(|ui| {
                        ui.horizontal(|ui| {
                            field(ui, "Lanes");
                            if let Some(i) = pills(ui, &["1", "2", "3"], lanes.saturating_sub(1)) {
                                change = Some(HostPrefs { lanes: Some(i as u8 + 1), ..prefs.clone() });
                            }
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            field(ui, "Its screen");
                            let own = |v: bool| if v { "Mirrors lane 1" } else { "Used as a lane" };
                            combo(ui, ("own", p.id), 130.0, own(prefs.virtual_only), |ui| {
                                for v in [false, true] {
                                    if ui.selectable_label(prefs.virtual_only == v, own(v)).clicked() {
                                        change = Some(HostPrefs { virtual_only: v, ..prefs.clone() });
                                    }
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            field(ui, "Missing");
                            combo(ui, ("virtual", p.id), 170.0, &virtual_label(prefs.virtual_screens), |ui| {
                                let options = std::iter::once(VirtualScreens::MatchMonitor)
                                    .chain(VIRTUAL_SIZES.iter().map(|&(w, h)| VirtualScreens::Size(w, h)))
                                    .chain(std::iter::once(VirtualScreens::Off));
                                for v in options {
                                    if ui.selectable_label(prefs.virtual_screens == v, virtual_label(v)).clicked() {
                                        change = Some(HostPrefs { virtual_screens: v, ..prefs.clone() });
                                    }
                                }
                            });
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.horizontal(|ui| {
                            field(ui, "Size");
                            combo(ui, ("res", p.id), 90.0, &resolution_label(prefs.max_height), |ui| {
                                for h in RESOLUTIONS {
                                    if ui.selectable_label(prefs.max_height == h, resolution_label(h)).clicked() {
                                        change = Some(HostPrefs { max_height: h, ..prefs.clone() });
                                    }
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            field(ui, "Fps");
                            // Shown as what it sends: no more than its top rate.
                            let fps = prefs.fps.unwrap_or(0).min(p.top_fps);
                            combo(ui, ("fps", p.id), 90.0, &fps_label(fps), |ui| {
                                for f in std::iter::once(0).chain(FRAME_RATES).filter(|&f| f <= p.top_fps) {
                                    if ui.selectable_label(fps == f, fps_label(f)).clicked() {
                                        change = Some(HostPrefs { fps: (f > 0).then_some(f), ..prefs.clone() });
                                    }
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            field(ui, "Codec");
                            combo(ui, ("codec", p.id), 74.0, codec_label(prefs.codec), |ui| {
                                for c in [CodecPref::H264, CodecPref::Hevc] {
                                    if ui.selectable_label(prefs.codec == c, codec_label(c)).clicked() {
                                        change = Some(HostPrefs { codec: c, ..prefs.clone() });
                                    }
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            field(ui, "Encoder");
                            combo(ui, ("enc", p.id), 100.0, encoder_label(prefs.encoder), |ui| {
                                for e in [EncoderPref::Auto, EncoderPref::Hardware, EncoderPref::Software] {
                                    if ui.selectable_label(prefs.encoder == e, encoder_label(e)).clicked() {
                                        change = Some(HostPrefs { encoder: e, ..prefs.clone() });
                                    }
                                }
                            });
                        });
                    });
                });
            };
            if beside {
                ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Max), |ui| {
                    let r = styled_button(ui, text, style, vec2(150.0, 44.0), 13.0);
                    connect = p.sharing && !active && r.clicked();
                    ui.add_space(12.0);
                    ui.with_layout(Layout::left_to_right(Align::Min), |ui| choices(ui));
                });
            } else {
                choices(ui);
                ui.add_space(10.0);
                let r = styled_button(ui, text, style, vec2(width, 44.0), 13.0);
                connect = p.sharing && !active && r.clicked();
            }
            ui.add_space(18.0);
            // Their screens (left) → your monitors (right), one line per lane.
            let theirs: Vec<String> = (0..lanes)
                .map(|i| {
                    if prefs.virtual_only {
                        format!("Virtual {}", i + 1)
                    } else {
                        let s = settings.desktops.get(i).map(|d| d.source_display_for(i)).unwrap_or(i as u32);
                        format!("Screen {}", s + 1)
                    }
                })
                .collect();
            let mut monitors = crate::controller::local_monitors();
            if monitors.is_empty() {
                // No monitor list here (not Windows): a stand-in desk, for the picture.
                monitors = (0..lanes.max(2) as i32)
                    .map(|i| lanes_core::geometry::Monitor {
                        rect: lanes_core::geometry::Rect::new(i * 2560, 0, 2560, 1440),
                        primary: i == 0,
                    })
                    .collect();
            }
            let order = lanes_core::geometry::default_order(&monitors);
            let target = |i: usize| -> usize {
                settings
                    .desktops
                    .get(i)
                    .and_then(|d| d.monitor)
                    .map(|m| m as usize)
                    .filter(|&m| m < monitors.len())
                    .or_else(|| order.get(i).copied())
                    .unwrap_or(0)
            };
            let height = (lanes as f32 * 44.0 + 40.0).max(150.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            let left_w = 210.0_f32.min(rect.width() * 0.32);
            // Column heads.
            let head = |pos: egui::Pos2, text: &str| {
                painter.text(pos, Align2::LEFT_TOP, text.to_uppercase(), mono(11.0), MUTED);
            };
            head(rect.left_top(), "Their screens");
            let mon_area = Rect::from_min_max(rect.left_top() + vec2(left_w + 90.0, 0.0), rect.right_bottom());
            head(mon_area.left_top(), "Your monitors (drag a lane to move it)");
            // Their screens as boxes.
            let mut sources = Vec::new();
            for (i, name) in theirs.iter().enumerate() {
                let r = Rect::from_min_size(rect.left_top() + vec2(0.0, 20.0 + i as f32 * 44.0), vec2(left_w, 36.0));
                painter.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, BORDER_STRONG), egui::StrokeKind::Inside);
                painter.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, name, regular(13.0), TEXT);
                painter.text(
                    r.right_center() - vec2(10.0, 0.0),
                    Align2::RIGHT_CENTER,
                    format!("L{}", i + 1),
                    mono(11.0),
                    if i == 0 { ACCENT_2 } else { MUTED },
                );
                sources.push(r);
            }
            let note = if prefs.virtual_only {
                "Its own screen mirrors lane 1".to_string()
            } else {
                format!("Missing screens: {}", virtual_label(prefs.virtual_screens).to_lowercase())
            };
            painter.text(
                rect.left_top() + vec2(0.0, 26.0 + lanes as f32 * 44.0),
                Align2::LEFT_TOP,
                note,
                regular(12.0),
                MUTED,
            );
            // Your monitors to scale, side by side as on the desk.
            let area = Rect::from_min_max(mon_area.left_top() + vec2(0.0, 20.0), mon_area.right_bottom());
            let (min_x, min_y) =
                monitors.iter().fold((i32::MAX, i32::MAX), |(x, y), m| (x.min(m.rect.left), y.min(m.rect.top)));
            let (max_x, max_y) =
                monitors.iter().fold((i32::MIN, i32::MIN), |(x, y), m| (x.max(m.rect.right), y.max(m.rect.bottom)));
            let scale =
                (area.width() / (max_x - min_x).max(1) as f32).min(area.height() / (max_y - min_y).max(1) as f32);
            let gap = 8.0;
            let to_screen = |r: lanes_core::geometry::Rect| {
                let a = area.left_top() + vec2((r.left - min_x) as f32 * scale, (r.top - min_y) as f32 * scale);
                Rect::from_min_size(a, vec2(r.width() as f32 * scale, r.height() as f32 * scale)).shrink(gap / 2.0)
            };
            let mut tags_on: Vec<usize> = vec![0; monitors.len()];
            // Lane tags can be dragged onto another monitor.
            let tag_id = |i: usize| Id::unique(("lane-tag", p.id, i));
            let pointer = ui.ctx().pointer_latest_pos();
            let over = pointer.and_then(|p| monitors.iter().position(|m| to_screen(m.rect).contains(p)));
            let dragging = (0..lanes).any(|i| ui.ctx().is_being_dragged(tag_id(i)));
            let drop_on = over.filter(|_| dragging);
            for (k, m) in monitors.iter().enumerate() {
                let r = to_screen(m.rect);
                let lit = drop_on == Some(k) || (drop_on.is_none() && (0..lanes).any(|i| target(i) == k && i == 0));
                painter.rect_stroke(
                    r,
                    CornerRadius::ZERO,
                    Stroke::new(1.0, if lit { ACCENT } else { BORDER_STRONG }),
                    egui::StrokeKind::Inside,
                );
                let name = lanes_core::geometry::describe(&monitors, k).to_uppercase();
                painter.text(r.left_top() + vec2(8.0, 7.0), Align2::LEFT_TOP, name, mono(10.5), MUTED);
            }
            for (i, src) in sources.iter().enumerate() {
                let k = target(i);
                let r = to_screen(monitors[k].rect);
                let tag = Rect::from_min_size(
                    r.left_bottom() + vec2(8.0, -30.0 - tags_on[k] as f32 * 28.0),
                    vec2((r.width() - 16.0).max(40.0), 22.0),
                );
                tags_on[k] += 1;
                let resp = ui.interact(tag, tag_id(i), egui::Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
                if resp.drag_stopped()
                    && let Some(k) = over
                {
                    moved = Some((i, k));
                }
                let tag = match (resp.dragged(), pointer) {
                    (true, Some(p)) => Rect::from_center_size(p, tag.size()),
                    _ => tag,
                };
                let (fill, text_color) = if i == 0 { (ACCENT, BG) } else { (SURFACE_3, TEXT) };
                painter.rect_filled(tag, CornerRadius::ZERO, fill);
                painter.text(
                    tag.left_center() + vec2(8.0, 0.0),
                    Align2::LEFT_CENTER,
                    format!("L{} · {}", i + 1, theirs[i].to_uppercase()),
                    mono_semibold(11.0),
                    text_color,
                );
                // Each lane's arrow runs from its screen towards the monitors; the tag on the
                // monitor carries the same lane number.
                let end = egui::pos2(mon_area.left() - 14.0, src.center().y);
                paint_arrow(&painter, src.right_center() + vec2(10.0, 0.0), end, if i == 0 { ACCENT_2 } else { MUTED });
            }
        });
        if let Some(next) = change {
            self.ctl.set_host_prefs(&p.id, |p| *p = next);
        }
        if let Some((i, k)) = moved {
            self.ctl.update_settings(|s| {
                if let Some(d) = s.desktops.get_mut(i) {
                    d.monitor = Some(k as u32);
                }
            });
        }
        if connect {
            self.ctl.connect_peer(p);
        }
    }

    /// The session this PC runs (live numbers, what goes across) and anyone viewing this PC.
    fn session_card(&mut self, ui: &mut Ui) {
        let state = self.ctl.client_state().clone();
        let guests = self.ctl.guests().to_vec();
        if state == ClientState::Idle && guests.is_empty() {
            return;
        }
        let (mut disconnect, mut stop) = (false, false);
        let settings = self.ctl.settings().client.clone();
        match &state {
            ClientState::Idle => {}
            ClientState::Connecting { to } => {
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    disconnect = live_row(ui, &format!("Connecting to {to}"), "", "Cancel");
                });
            }
            ClientState::AwaitingApproval { to, code, confirm } => {
                let mut confirmed = false;
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if *confirm {
                        disconnect = live_row(ui, &format!("New PC: {to}"), "", "Cancel");
                        ui.add_space(6.0);
                        ui.label(muted(format!(
                            "First time only: {to} shows a code too. Same code: press Allow there and confirm here. \
                             Another code, or no question on {to}: cancel, it's another device using that name."
                        )));
                        super::widgets::code(ui, *code);
                        ui.add_space(8.0);
                        confirmed = styled_button(ui, "Same code, connect", PRIMARY, vec2(220.0, 40.0), 13.0).clicked();
                    } else {
                        disconnect = live_row(ui, &format!("Waiting for {to} to allow this PC"), "", "Cancel");
                        ui.add_space(6.0);
                        ui.label(muted(format!(
                            "First time only: check that {to} shows this code, then press Allow there."
                        )));
                        super::widgets::code(ui, *code);
                    }
                });
                if confirmed {
                    self.ctl.confirm_new_host();
                }
            }
            ClientState::Connected { host, lanes, stats } => {
                let elapsed = self.since.map(|t| t.elapsed().as_secs()).unwrap_or(0);
                let clock = format!("{:02}:{:02}:{:02}", elapsed / 3600, elapsed / 60 % 60, elapsed % 60);
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    disconnect = live_row(
                        ui,
                        &format!("Live · {host} · {lanes} lane{}", if *lanes == 1 { "" } else { "s" }),
                        &clock,
                        "Disconnect",
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 28.0;
                        // Frames per second, big, with the last minute drawn under it.
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("{:.0}", stats.fps)).font(mono(36.0)).color(TEXT));
                                ui.label(label("fps"));
                            });
                            let (r, _) = ui.allocate_exact_size(vec2(220.0, 36.0), egui::Sense::hover());
                            let n = self.fps.len().max(1);
                            let w = r.width() / 60.0;
                            let top = self.fps.iter().copied().fold(30.0_f32, f32::max);
                            for (i, v) in self.fps.iter().enumerate() {
                                let h = (v / top * r.height()).max(2.0);
                                let x = r.right() - (n - i) as f32 * w;
                                let color = if i + 1 == n { ACCENT } else { SURFACE_3 };
                                ui.painter().rect_filled(
                                    Rect::from_min_max(
                                        egui::pos2(x, r.bottom() - h),
                                        egui::pos2(x + w - 1.0, r.bottom()),
                                    ),
                                    CornerRadius::ZERO,
                                    color,
                                );
                            }
                        });
                        let metric = |ui: &mut Ui, value: String, unit: &str, name: &str, color: Color32| {
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    ui.label(RichText::new(value).font(mono(22.0)).color(color));
                                    ui.label(label(unit));
                                });
                                ui.label(label(name));
                            });
                        };
                        metric(ui, format!("{:.1}", stats.rtt_ms), "ms", "Round trip", TEXT);
                        metric(ui, format!("{:.1}", stats.kbps / 1000.0), "Mbit/s", "In", TEXT);
                        metric(
                            ui,
                            stats.frames_lost.to_string(),
                            "",
                            "Frames lost",
                            if stats.frames_lost == 0 { SUCCESS } else { WARNING },
                        );
                        metric(ui, format!("{:.1}", stats.decode_ms), "ms", "Decode", TEXT);
                        metric(ui, format!("{:.1}", stats.encode_ms), "ms", "Encode (Mac)", TEXT);
                    });
                    ui.add_space(12.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        let tile = |ui: &mut Ui, name: &str, state: &str, on: bool| {
                            egui::Frame::new()
                                .stroke(Stroke::new(1.0, BORDER))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(label(name));
                                        ui.label(
                                            RichText::new(state.to_uppercase())
                                                .font(mono(11.0))
                                                .extra_letter_spacing(0.8)
                                                .color(if on { SUCCESS } else { MUTED }),
                                        );
                                    });
                                });
                        };
                        tile(ui, "Microphone →", if settings.mic { "on" } else { "off" }, settings.mic);
                        let camera = if settings.camera { "when the Mac uses it" } else { "off" };
                        tile(ui, "Camera →", camera, settings.camera);
                        tile(ui, "← Sound", if settings.sound { "on" } else { "off" }, settings.sound);
                        tile(ui, "⇄ Clipboard", if settings.clipboard { "on" } else { "off" }, settings.clipboard);
                    });
                });
            }
        }
        for g in &guests {
            if state != ClientState::Idle {
                ui.add_space(8.0);
            }
            card(ui, |ui| {
                ui.set_width(ui.available_width());
                stop |= live_row(
                    ui,
                    &format!("{} is viewing this PC · {} lane{}", g.name, g.lanes, if g.lanes == 1 { "" } else { "s" }),
                    "",
                    "Stop sharing",
                );
            });
        }
        if disconnect {
            self.ctl.disconnect();
        }
        if stop {
            self.ctl.set_sharing(false);
        }
        ui.add_space(18.0);
    }

    // ----- Lanes, devices, keys, settings ----------------------------------------------------

    fn lanes_page(&mut self, ui: &mut Ui) {
        self.lanes_card(ui);
    }

    fn devices_page(&mut self, ui: &mut Ui) {
        #[cfg(target_os = "macos")]
        {
            self.mac_extras_card(ui);
            ui.add_space(18.0);
        }
        self.media_card(ui);
    }

    fn keys_page(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Keyboard on the Mac");
            let mut windows = self.ctl.settings().client.windows_shortcuts;
            setting_row(
                ui,
                "Windows shortcuts",
                "On a Mac, your Windows shortcuts do what they do on Windows: Home goes to the start of the line, Ctrl + ← jumps a word, Alt + Tab switches apps. Off: the Mac's own shortcuts.",
                |ui| {
                    if toggle(ui, &mut windows).changed() {
                        self.ctl.set_windows_shortcuts(windows);
                    }
                },
            );
            ui.add_space(6.0);
            ui.label(muted(
                "Keys go by position: the Mac's keyboard layout decides the letter. The bottom row becomes:",
            ));
            ui.add_space(12.0);
            let keys: [(&str, &str, f32, bool); 7] = [
                ("Ctrl", "⌘ Command", 1.3, true),
                ("Win", "⌃ Control", 1.0, true),
                ("Alt", "⌥ Option", 1.0, false),
                ("Space", "Space", 4.0, false),
                ("Alt Gr", "⌥ Option", 1.0, false),
                ("Menu", "Right-click", 1.0, false),
                ("Ctrl", "⌘ Command", 1.3, true),
            ];
            let total: f32 = keys.iter().map(|k| k.2).sum();
            let width = ui.available_width() - 6.0 * 6.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (pc, mac, grow, hot) in keys {
                    let w = width * grow / total;
                    ui.vertical(|ui| {
                        ui.set_width(w);
                        let (r, _) = ui.allocate_exact_size(vec2(w, 42.0), egui::Sense::hover());
                        ui.painter().rect_stroke(
                            r,
                            CornerRadius::ZERO,
                            Stroke::new(1.0, BORDER_STRONG),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, pc, semibold(13.5), TEXT);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(mac).font(mono(12.0)).color(if hot { ACCENT_2 } else { MUTED }));
                        });
                    });
                }
            });
            ui.add_space(18.0);
            let to_mac: Vec<(&str, &str)> = if windows {
                let mut list =
                    vec![("Ctrl + C / V / Z", "Copy, paste, undo"), ("Win + C", "Stop a command in Terminal")];
                list.extend(crate::keys::shortcuts());
                list
            } else {
                vec![
                    ("Ctrl + C / V", "Copy and paste"),
                    ("Ctrl + Tab", "Switch apps"),
                    ("Ctrl + Space", "Spotlight"),
                    ("Ctrl + Q", "Quit the app"),
                    ("Win + C", "Stop a command in Terminal"),
                    ("Alt + Tab", "Option + Tab"),
                ]
            };
            let here = [
                ("Ctrl + Alt + Shift + F", "Lane full screen"),
                ("Ctrl + Alt + Shift + Q", "Disconnect"),
                ("Ctrl + Shift + Esc", "Task Manager"),
                ("Win + L", "Lock this PC"),
                ("Ctrl + Alt + Del", "Windows security"),
            ];
            let half = (ui.available_width() - 24.0) / 2.0;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 24.0;
                for (title, rows) in
                    [("Go to the Mac while a lane is in front", &to_mac[..]), ("Stay on this PC", &here[..])]
                {
                    ui.vertical(|ui| {
                        ui.set_width(half);
                        ui.label(label(title));
                        ui.add_space(4.0);
                        for (keys, does) in rows.iter() {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(*keys).font(mono(13.0)).color(TEXT));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(muted(*does)));
                            });
                            ui.painter().hline(
                                ui.max_rect().x_range(),
                                ui.cursor().top() - 2.0,
                                Stroke::new(1.0, BORDER),
                            );
                            ui.add_space(4.0);
                        }
                    });
                }
            });
        });
    }

    fn settings_page(&mut self, ui: &mut Ui) {
        let full = ui.available_width() - 4.0;
        let two_cols = full >= 760.0;
        // Two columns 20 px apart (plus the layout's own spacing).
        let sp = ui.spacing().item_spacing.x;
        let col = if two_cols { ((full - 20.0 - sp) / 2.0).floor() } else { full };
        let row = if two_cols { Layout::left_to_right(Align::Min) } else { Layout::top_down(Align::Min) };
        ui.with_layout(row, |ui| {
            ui.vertical(|ui| {
                ui.set_width(col);
                self.this_pc_card(ui);
            });
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.set_width(col);
                self.devices_card(ui);
            });
        });
    }

    fn this_pc_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "This PC");
            ui.add_space(6.0);
            ui.label(muted("How others find and reach this PC. Size, frame rate and quality are theirs to choose."));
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
                    ("Keep running when closed", "Closing the window minimizes it. Quit with ⌘Q")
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
            section_title(ui, "When you view another PC");
            ui.add_space(6.0);
            ui.label(muted(
                "What you get from the PC you view and where its screens show up here. That PC sends what you \
                 choose. What others get from this PC, they choose themselves.",
            ));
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
                for h in ["", "Their screen", "Your monitor", "Frame rate", "Quality"] {
                    ui.label(label(h));
                }
                ui.end_row();
                let lanes = self.ctl.settings().desktops.clone();
                // Rates above 60 only once a PC around here measured it can send them.
                let top = self.ctl.peers().iter().map(|p| p.top_fps).max().unwrap_or(BASE_FPS).max(BASE_FPS);
                for (i, lane) in lanes.iter().enumerate() {
                    let on = i < active;
                    ui.label(RichText::new(format!("L{}", i + 1)).font(mono_semibold(13.0)).color(if on {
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
                        for f in FRAME_RATES.into_iter().filter(|&f| f <= top) {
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
                "Hardware: the graphics card (Windows Media Foundation). Software: openh264",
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
                "Lowest latency shows each frame at once (may tear slightly). Smooth waits for the screen's refresh",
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
    }

    /// Sound, microphone, camera and clipboard: what goes across while viewing.
    fn media_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "Sound, camera and clipboard while you view");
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
            setting_row(ui, "Sound", "Play the other PC's sound here (a Mac or a Windows PC sends it)", |ui| {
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
                    "The Mac you view offers it as \"OBS Virtual Camera\". It turns on only while an app there uses it",
                    |ui| {
                        let mut on = self.ctl.settings().client.camera;
                        if toggle(ui, &mut on).changed() {
                            self.ctl.update_settings(|s| s.client.camera = on);
                        }
                    },
                );
            }
            #[cfg(windows)]
            if camera_on {
                setting_row(ui, "Camera", "The one that's sent, and its largest picture", |ui| {
                    let current = self.ctl.settings().client.camera_device.clone();
                    let height = self.ctl.settings().client.camera_height.min(1080);
                    let default = cameras.first().cloned().unwrap_or_else(|| "none found".into());
                    let label = if self.camera_test.running() { "Stop" } else { "Preview" };
                    if secondary_button(ui, label).on_hover_text("A live picture for 20 seconds").clicked() {
                        self.camera_test.toggle(current.clone(), height, ui.ctx());
                    }
                    let size_label = |h: u32| if h >= 1080 { "1080p" } else { "720p" };
                    combo(ui, "camera-size", 70.0, size_label(height), |ui| {
                        for (h, hint) in [
                            (720, "Light on both PCs"),
                            (1080, "What OBS Virtual Camera on the Mac shows (the most it takes)"),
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

    // ----- About ---------------------------------------------------------------------------

    /// What Lanes is, who made it, where to get help, and the tools for when something's wrong.
    fn about_page(&mut self, ui: &mut Ui) {
        let full = ui.available_width() - 4.0;
        let two_cols = full >= 760.0;
        let sp = ui.spacing().item_spacing.x;
        let col = if two_cols { ((full - 20.0 - sp) / 2.0).floor() } else { full };
        let row = if two_cols { Layout::left_to_right(Align::Min) } else { Layout::top_down(Align::Min) };
        ui.with_layout(row, |ui| {
            ui.vertical(|ui| {
                ui.set_width(col);
                self.project_card(ui);
            });
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.set_width(col);
                // Animates only while the window can be seen (a hidden one asks for no frames).
                let minimized = ui.input(|i| i.viewport().minimized.unwrap_or(false));
                let animate = !self.hidden && !minimized;
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.living_logo.show(ui, 190.0, animate);
                });
                ui.add_space(16.0);
                self.help_card(ui);
            });
        });
    }

    fn project_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(44.0, 44.0), egui::Sense::hover());
                paint_logo(ui.painter(), r);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(strong(brand::NAME, 18.0));
                    ui.label(muted(brand::TAGLINE));
                });
            });
            ui.add_space(12.0);
            ui.label(
                RichText::new(
                    "Low-latency remote desktop between your own PCs and Macs on the local network. No account, \
                 no cloud: machines find each other and talk directly, encrypted. Free and open source.",
                )
                .color(TEXT_2),
            );
            ui.add_space(12.0);
            notice_card(
                ui,
                WARNING,
                "Built entirely by AI",
                "Every line was written by AI coding agents. The author directed the work and tests it on \
                 his own machines, but no human has reviewed the code.",
            );
            ui.add_space(14.0);
            let id = short_fingerprint(&self.ctl.fingerprint());
            for (name, value, link) in [
                ("Version", crate::cli::VERSION.to_string(), None),
                ("This PC's ID", id, None),
                ("Made by", format!("{} ↗", brand::AUTHOR), Some(brand::AUTHOR_URL)),
                ("License", "MIT or Apache-2.0".to_string(), None),
            ] {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(vec2(110.0, 20.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(110.0);
                        ui.label(label(name));
                    });
                    let text =
                        RichText::new(value).font(mono(12.5)).color(if link.is_some() { ACCENT_2 } else { TEXT });
                    let r = ui.add(egui::Label::new(text).truncate().sense(egui::Sense::click()));
                    if let Some(url) = link
                        && r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url).clicked()
                    {
                        open_url(url);
                    }
                });
            }
            ui.add_space(14.0);
            ui.horizontal_wrapped(|ui| {
                for (text, url) in [
                    ("Code on GitHub", brand::REPO_URL.to_string()),
                    ("Report a problem", format!("{}/issues/new/choose", brand::REPO_URL)),
                    ("Roadmap", format!("{}/blob/main/docs/ROADMAP.md", brand::REPO_URL)),
                ] {
                    if secondary_button(ui, text).on_hover_text(&url).clicked() {
                        open_url(&url);
                    }
                }
            });
        });
    }

    fn help_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            section_title(ui, "In a lane");
            ui.add_space(6.0);
            let keys: &[(&str, &str)] = if cfg!(target_os = "macos") {
                &[("⌃⌥⇧F", "Full screen on and off"), ("⌃⌥⇧Q", "Disconnect")]
            } else {
                &[
                    ("Ctrl+Alt+Shift+F", "Full screen on and off"),
                    ("Ctrl+Alt+Shift+Q", "Disconnect"),
                    ("Lanes button, top left", "Lanes, quality, sound and more"),
                ]
            };
            for (k, what) in keys {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(vec2(170.0, 20.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_width(170.0);
                        ui.label(RichText::new(*k).font(mono(12.5)).color(TEXT));
                    });
                    ui.label(RichText::new(*what).color(TEXT_2));
                });
            }
            ui.add_space(4.0);
            ui.label(muted("All the keys: Keys page."));
            ui.add_space(14.0);
            section_title(ui, "Something not working?");
            ui.add_space(6.0);
            ui.label(muted(
                "Check this PC tests the network, screen capture and permissions. The log helps with a problem \
                 report (it holds machine names and addresses, so look through it first).",
            ));
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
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
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new("Ports: UDP 47800 (connections), UDP 47801 (finding PCs), TCP 47800 (download page).")
                    .size(12.0)
                    .color(FAINT),
            );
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
                "Lanes lists: {} at {}{}. Its connection to this PC: {}. This PC's connection to it: {}",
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
        let top_fps = self.ctl.settings().host.top_fps;
        std::thread::spawn(move || {
            let checks = crate::diagnose::Checks { capture, input: false, top_fps };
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
        // What the check measured this PC can send is what it offers from now on.
        if done && let Some(c) = crate::diagnose::take_measured() {
            self.ctl.apply_calibration(&c);
        }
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

/// Opens a web page in the default browser.
fn open_url(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(not(windows))]
    let _ = std::process::Command::new(if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" })
        .arg(url)
        .spawn();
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

/// A small mono label as tall as the controls beside it (so they line up).
fn field(ui: &mut Ui, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_uppercase(), mono(11.0), MUTED);
    let w = galley.size().x + text.chars().count() as f32 * 1.1 + 2.0;
    ui.add_sized(vec2(w, 32.0), egui::Label::new(label(text)));
}

/// A session line: an orange light, what's going on, a time, and the button that ends it.
/// Returns true if the button was clicked.
fn live_row(ui: &mut Ui, text: &str, clock: &str, button: &str) -> bool {
    let mut clicked = false;
    let width = ui.available_width();
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::right_to_left(Align::Center), |ui| {
        clicked = danger_button(ui, button).clicked();
        ui.add_space(8.0);
        if !clock.is_empty() {
            ui.label(RichText::new(clock).font(mono(12.0)).color(MUTED));
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            dot(ui, ACCENT);
            ui.add(
                egui::Label::new(
                    RichText::new(text.to_uppercase()).font(mono(12.5)).extra_letter_spacing(1.0).color(ACCENT_2),
                )
                .truncate(),
            );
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

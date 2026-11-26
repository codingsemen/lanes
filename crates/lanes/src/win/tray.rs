//! Tray icon: keeps Lanes reachable while the window is closed. Left-click opens the window.

use eframe::egui;
use lanes_core::brand;
use std::sync::mpsc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub enum TrayAction {
    Open,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    open_id: tray_icon::menu::MenuId,
    quit_id: tray_icon::menu::MenuId,
    rx: mpsc::Receiver<TrayAction>,
    last_tooltip: String,
}

impl Tray {
    pub fn new(ctx: &egui::Context) -> Result<Self, Box<dyn std::error::Error>> {
        let status = MenuItem::new(brand::NAME, false, None);
        let open = MenuItem::new(format!("Open {}", brand::NAME), true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&status, &PredefinedMenuItem::separator(), &open, &quit])?;
        let (open_id, quit_id) = (open.id().clone(), quit.id().clone());

        let icon = Icon::from_rgba(crate::ui::ICON_RGBA_64.to_vec(), 64, 64)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(brand::NAME)
            .with_icon(icon)
            .build()?;

        // Events arrive on the UI thread's message loop; forward them and wake `logic()`.
        let (tx, rx) = mpsc::channel();
        let (menu_tx, menu_ctx) = (tx.clone(), ctx.clone());
        let (o, q) = (open_id.clone(), quit_id.clone());
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            let action = if e.id == o {
                Some(TrayAction::Open)
            } else if e.id == q {
                Some(TrayAction::Quit)
            } else {
                None
            };
            if let Some(a) = action {
                let _ = menu_tx.send(a);
                menu_ctx.request_repaint();
            }
        }));
        let click_ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                let _ = tx.send(TrayAction::Open);
                click_ctx.request_repaint();
            }
        }));

        Ok(Self { icon: tray, status, open_id, quit_id, rx, last_tooltip: String::new() })
    }

    pub fn poll(&mut self) -> Option<TrayAction> {
        self.rx.try_recv().ok()
    }

    pub fn set_status(&mut self, name: &str, sharing: bool) {
        let text = format!("{} · {name} · {}", brand::NAME, if sharing { "visible to your PCs" } else { "not shared" });
        if text != self.last_tooltip {
            let _ = self.icon.set_tooltip(Some(&text));
            self.status.set_text(&text);
            self.last_tooltip = text;
        }
        let _ = (&self.open_id, &self.quit_id);
    }
}

use eframe::egui;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::audio::{AudioCmd, AudioShared};
use crate::win_api::{
    get_foreground_hwnd, hide_hwnd, is_window_visible, show_hwnd_on_cursor_monitor,
};

pub enum TrayAction {
    OpenDataFolder,
    Quit,
}

pub struct AppTray {
    tray: TrayIcon,
    rx: Receiver<TrayAction>,
}

impl AppTray {
    pub fn new(
        ctx: egui::Context,
        shared: Arc<AudioShared>,
        cmd_tx: Sender<AudioCmd>,
        hwnd: isize,
    ) -> Result<Self, String> {
        let menu = Menu::new();
        let item_open = MenuItem::new("Открыть monomix", true, None);
        let item_switch = MenuItem::new("Переключить вывод", true, None);
        let item_mic = MenuItem::new("Вкл / выкл микрофон", true, None);
        let item_folder = MenuItem::new("Папка настроек", true, None);
        let item_quit = MenuItem::new("Выход", true, None);

        let id_open = item_open.id().clone();
        let id_switch = item_switch.id().clone();
        let id_mic = item_mic.id().clone();
        let id_folder = item_folder.id().clone();
        let id_quit = item_quit.id().clone();

        let _ = menu.append(&item_open);
        let _ = menu.append(&item_switch);
        let _ = menu.append(&item_mic);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_folder);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let rgba = include_bytes!("../assets/icon_32.rgba").to_vec();
        let icon = Icon::from_rgba(rgba, 32, 32).map_err(|e| e.to_string())?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("monomix — микшер звука")
            .with_icon(icon)
            .build()
            .map_err(|e| e.to_string())?;

        let (tx, rx) = mpsc::channel::<TrayAction>();

        let ctx_icon = ctx.clone();
        let sh_icon = shared.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let fg = get_foreground_hwnd();
                let open_and_focused = is_window_visible(hwnd) && fg == hwnd;
                if open_and_focused {
                    sh_icon.visible.store(false, Ordering::Relaxed);
                    hide_hwnd(hwnd);
                } else {
                    sh_icon.visible.store(true, Ordering::Relaxed);
                    let pinned = sh_icon.pinned.load(Ordering::Relaxed);
                    show_hwnd_on_cursor_monitor(hwnd, pinned);
                    ctx_icon.request_repaint();
                }
            }
        }));

        let ctx_menu = ctx;
        let sh_menu = shared;
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == id_open {
                sh_menu.visible.store(true, Ordering::Relaxed);
                let pinned = sh_menu.pinned.load(Ordering::Relaxed);
                show_hwnd_on_cursor_monitor(hwnd, pinned);
                ctx_menu.request_repaint();
            } else if event.id == id_switch {
                let _ = cmd_tx.send(AudioCmd::CyclePlaybackDevice { from_hotkey: true });
            } else if event.id == id_mic {
                let _ = cmd_tx.send(AudioCmd::ToggleMicMute { from_hotkey: true });
            } else if event.id == id_folder {
                let _ = tx.send(TrayAction::OpenDataFolder);
                ctx_menu.request_repaint();
            } else if event.id == id_quit {
                let pinned = sh_menu.pinned.load(Ordering::Relaxed);
                show_hwnd_on_cursor_monitor(hwnd, pinned);
                let _ = tx.send(TrayAction::Quit);
                ctx_menu.request_repaint();
            }
        }));

        Ok(Self { tray, rx })
    }

    pub fn set_tooltip(&self, text: &str) {
        let _ = self.tray.set_tooltip(Some(text));
    }

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(a) = self.rx.try_recv() {
            actions.push(a);
        }
        actions
    }
}

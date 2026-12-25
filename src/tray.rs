use eframe::egui;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::audio::{AudioCmd, AudioShared, UiEvent};
use crate::i18n::Lang;
use crate::win_api::{
    get_foreground_hwnd, get_system_dpi, hide_hwnd, is_window_visible, wake_hidden_hwnd,
};

pub enum TrayAction {
    OpenDataFolder,
    Quit,
}

pub struct AppTray {
    tray: TrayIcon,
    rx: Receiver<TrayAction>,
    item_open: MenuItem,
    item_switch: MenuItem,
    item_mic: MenuItem,
    item_folder: MenuItem,
    item_quit: MenuItem,
}

impl AppTray {
    pub fn new(
        ctx: egui::Context,
        shared: Arc<AudioShared>,
        cmd_tx: Sender<AudioCmd>,
        hwnd: isize,
        lang: Lang,
    ) -> Result<Self, String> {
        let menu = Menu::new();
        let item_open = MenuItem::new(lang.pick("Открыть mono.mix", "Open mono.mix"), true, None);
        let item_switch = MenuItem::new(lang.pick("Переключить вывод", "Switch output"), true, None);
        let item_mic = MenuItem::new(
            lang.pick("Вкл / выкл микрофон", "Toggle microphone"),
            true,
            None,
        );
        let item_folder = MenuItem::new(lang.pick("Папка настроек", "Settings folder"), true, None);
        let item_quit = MenuItem::new(lang.pick("Выход", "Quit"), true, None);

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

        let icon = if get_system_dpi() <= 96 {
            let rgba = include_bytes!("../assets/icon_16.rgba").to_vec();
            Icon::from_rgba(rgba, 16, 16).map_err(|e| e.to_string())?
        } else {
            let rgba = include_bytes!("../assets/icon_32.rgba").to_vec();
            Icon::from_rgba(rgba, 32, 32).map_err(|e| e.to_string())?
        };
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(lang.pick("mono.mix — микшер звука", "mono.mix — audio mixer"))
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
                    sh_icon.push_event(UiEvent::ShowPopup);
                    sh_icon.visible.store(true, Ordering::Relaxed);
                    wake_hidden_hwnd(hwnd);
                    ctx_icon.request_repaint();
                }
            }
        }));

        let ctx_menu = ctx;
        let sh_menu = shared;
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == id_open {
                sh_menu.push_event(UiEvent::ShowPopup);
                sh_menu.visible.store(true, Ordering::Relaxed);
                wake_hidden_hwnd(hwnd);
                ctx_menu.request_repaint();
            } else if event.id == id_switch {
                let _ = cmd_tx.send(AudioCmd::CyclePlaybackDevice { from_hotkey: true });
            } else if event.id == id_mic {
                let _ = cmd_tx.send(AudioCmd::ToggleMicMute { from_hotkey: true });
            } else if event.id == id_folder {
                let _ = tx.send(TrayAction::OpenDataFolder);
                if sh_menu.visible.load(Ordering::Relaxed) {
                    ctx_menu.request_repaint();
                } else {
                    wake_hidden_hwnd(hwnd);
                }
            } else if event.id == id_quit {
                let _ = tx.send(TrayAction::Quit);
                if sh_menu.visible.load(Ordering::Relaxed) {
                    ctx_menu.request_repaint();
                } else {
                    wake_hidden_hwnd(hwnd);
                }
            }
        }));

        Ok(Self {
            tray,
            rx,
            item_open,
            item_switch,
            item_mic,
            item_folder,
            item_quit,
        })
    }

    pub fn set_lang(&self, lang: Lang) {
        self.item_open.set_text(lang.pick("Открыть mono.mix", "Open mono.mix"));
        self.item_switch.set_text(lang.pick("Переключить вывод", "Switch output"));
        self.item_mic.set_text(lang.pick("Вкл / выкл микрофон", "Toggle microphone"));
        self.item_folder.set_text(lang.pick("Папка настроек", "Settings folder"));
        self.item_quit.set_text(lang.pick("Выход", "Quit"));
        let _ = self
            .tray
            .set_tooltip(Some(lang.pick("mono.mix — микшер звука", "mono.mix — audio mixer")));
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

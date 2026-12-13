use eframe::egui::{
    self, Align, Color32, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Id,
    Key, Layout, Margin, Rect, ResizeDirection, RichText, Rounding, Sense, Stroke, Vec2,
    ViewportCommand,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{spawn_audio_engine, AudioCmd, AudioShared, UiEvent};
use crate::hooks::{reload_hotkeys, shutdown_hooks, spawn_hooks};
use crate::i18n::Lang;
use crate::model::{AudioSnapshot, HotkeyBinding, MixSettings, WheelModifier};
use crate::osd::{OsdHandle, OsdPayload};
use crate::tray::{AppTray, TrayAction};
use crate::updater::{open_url, UpdaterHandle};
use crate::win_api::{
    apply_dwm_style, get_foreground_hwnd, hide_hwnd, is_autostart_enabled, is_window_visible,
    park_hwnd_offscreen, position_hwnd_on_cursor_monitor, set_autostart, set_hwnd_topmost,
    show_hwnd_on_cursor_monitor, spawn_hidden_poll_guard, stop_wav, wake_hidden_hwnd,
    SingleInstanceGuard,
};

// Monochrome Glass Palette
const BG_CANVAS: Color32 = Color32::from_rgb(9, 9, 11); // #09090B
const BG_CARD: Color32 = Color32::from_rgb(17, 17, 20); // #111114
const BG_SURFACE: Color32 = Color32::from_rgb(24, 24, 27); // #18181B
const BG_HOVER: Color32 = Color32::from_rgb(34, 34, 39); // #222227
const BORDER_SUBTLE: Color32 = Color32::from_rgb(34, 34, 40);
const BORDER_STRONG: Color32 = Color32::from_rgb(60, 60, 70);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(250, 250, 250); // #FAFAFA
const TEXT_SECONDARY: Color32 = Color32::from_rgb(161, 161, 170); // #A1A1AA
const TEXT_MUTED: Color32 = Color32::from_rgb(113, 113, 122); // #71717A
const BAR_EMPTY: Color32 = Color32::from_rgb(28, 28, 33);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Mixer,
    Devices,
    Ducking,
    Settings,
}

pub struct MonomixApp {
    shared: Arc<AudioShared>,
    cmd_tx: Sender<AudioCmd>,
    osd: OsdHandle,
    _instance_guard: Arc<SingleInstanceGuard>,
    tray: Option<AppTray>,
    updater: UpdaterHandle,
    hwnd: isize,
    tab: Tab,
    dwm_applied: bool,
    shown_at: Instant,
    startup_stage: u8,
    hide_after_first_frame: bool,
    was_visible: bool,
    pending_reveal: bool,
    repaint_burst: u8,

    new_voice_app: String,
    autostart_cached: bool,
    status_toast: Option<(String, Instant)>,
    last_tooltip_update: Option<Instant>,
    force_quit: bool,
}

impl MonomixApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<AudioShared>,
        instance_guard: SingleInstanceGuard,
        start_minimized: bool,
    ) -> Self {
        configure_fonts_and_style(&cc.egui_ctx);

        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                _ => None,
            })
            .unwrap_or(0);

        shared.main_hwnd.store(hwnd, Ordering::Relaxed);
        if start_minimized {
            park_hwnd_offscreen(hwnd);
        } else {
            position_hwnd_on_cursor_monitor(hwnd);
            apply_dwm_style(hwnd);
        }

        let osd = OsdHandle::spawn();
        let cmd_tx = spawn_audio_engine(shared.clone(), osd.clone(), cc.egui_ctx.clone());
        spawn_hooks(shared.clone(), cmd_tx.clone(), cc.egui_ctx.clone());

        let init_lang = shared
            .settings
            .lock()
            .map(|s| s.lang)
            .unwrap_or_default();
        let tray = AppTray::new(cc.egui_ctx.clone(), shared.clone(), cmd_tx.clone(), hwnd, init_lang).ok();
        let updater = {
            let sh_en = shared.clone();
            let sh_stop = shared.clone();
            let sh_vis = shared.clone();
            let ctx_u = cc.egui_ctx.clone();
            UpdaterHandle::spawn(
                "panicattack123123/monomix",
                env!("CARGO_PKG_VERSION"),
                move || sh_en.settings.lock().map(|s| s.check_updates).unwrap_or(true),
                move || sh_stop.stop.load(Ordering::Relaxed),
                move || {
                    if sh_vis.visible.load(Ordering::Relaxed) {
                        ctx_u.request_repaint();
                    }
                },
            )
        };
        let autostart_cached = is_autostart_enabled();

        let guard = Arc::new(instance_guard);
        {
            let g = guard.clone();
            let ctx = cc.egui_ctx.clone();
            let sh = shared.clone();
            std::thread::spawn(move || {
                while !sh.stop.load(Ordering::Relaxed) {
                    if g.wait_show_requested(200) {
                        sh.push_event(UiEvent::ShowPopup);
                        sh.visible.store(true, Ordering::Relaxed);
                        wake_hidden_hwnd(hwnd);
                        ctx.request_repaint();
                    }
                }
            });
        }

        spawn_hidden_poll_guard(
            hwnd,
            {
                let sh = shared.clone();
                move || sh.visible.load(Ordering::Relaxed)
            },
            {
                let sh = shared.clone();
                move || sh.stop.load(Ordering::Relaxed)
            },
        );

        Self {
            shared,
            cmd_tx,
            osd,
            _instance_guard: guard,
            tray,
            updater,
            hwnd,
            tab: Tab::Mixer,
            dwm_applied: !start_minimized,
            shown_at: Instant::now(),
            startup_stage: 0,
            hide_after_first_frame: start_minimized,
            was_visible: !start_minimized,
            pending_reveal: false,
            repaint_burst: 2,
            new_voice_app: String::new(),
            autostart_cached,
            status_toast: None,
            last_tooltip_update: None,
            force_quit: false,
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    fn set_visible(&mut self, ctx: &egui::Context, show: bool) {
        self.shared.visible.store(show, Ordering::Relaxed);
        if show {
            if !self.was_visible {
                self.was_visible = true;
                self.pending_reveal = true;
                self.shown_at = Instant::now();
                self.dwm_applied = false;
                ctx.request_repaint();
            } else {
                let pinned = self.shared.pinned.load(Ordering::Relaxed);
                show_hwnd_on_cursor_monitor(self.hwnd, pinned);
                apply_dwm_style(self.hwnd);
                self.shown_at = Instant::now();
                self.dwm_applied = true;
                self.repaint_burst = 2;
                ctx.request_repaint();
            }
        } else {
            self.was_visible = false;
            self.pending_reveal = false;
            self.repaint_burst = 0;
            hide_hwnd(self.hwnd);
        }
    }

    fn quit_app(&mut self, ctx: &egui::Context) {
        self.force_quit = true;
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(AudioCmd::Shutdown);
        shutdown_hooks(&self.shared);
        self.osd.shutdown();

        let deadline = Instant::now() + Duration::from_millis(1000);
        while !self.shared.audio_shutdown_done.load(Ordering::Acquire)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }

        stop_wav();
        self.shared.save_if_dirty();
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn handle_events_and_tray(&mut self, ctx: &egui::Context) {
        for ev in self.shared.drain_events() {
            match ev {
                UiEvent::ShowPopup => {
                    if self.shared.visible.load(Ordering::Relaxed) {
                        if !is_window_visible(self.hwnd) {
                            self.was_visible = false;
                        } else if self.startup_stage >= 2 {
                            let pinned = self.shared.pinned.load(Ordering::Relaxed);
                            show_hwnd_on_cursor_monitor(self.hwnd, pinned);
                            apply_dwm_style(self.hwnd);
                            self.shown_at = Instant::now();
                            self.dwm_applied = true;
                            self.repaint_burst = 2;
                        }
                    }
                }
            }
        }

        let actions = if let Some(ref tray) = self.tray {
            tray.poll_actions()
        } else {
            Vec::new()
        };

        for action in actions {
            match action {
                TrayAction::OpenDataFolder => {
                    let dir = MixSettings::data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer").arg(dir).spawn();
                }
                TrayAction::Quit => {
                    self.quit_app(ctx);
                }
            }
        }

        if self
            .last_tooltip_update
            .map(|t| t.elapsed() >= Duration::from_secs(2))
            .unwrap_or(true)
        {
            self.last_tooltip_update = Some(Instant::now());
            if let Some(ref tray) = self.tray {
                let lang = self
                    .shared
                    .settings
                    .lock()
                    .map(|s| s.lang)
                    .unwrap_or_default();
                if let Ok(snap) = self.shared.snapshot.lock() {
                    let vol_pct = (snap.master_volume * 100.0).round() as u8;
                    let mic_state = if !snap.has_mic {
                        lang.pick("нет микро", "no mic")
                    } else if snap.mic_muted {
                        lang.pick("микро: ВЫКЛ", "mic: OFF")
                    } else {
                        lang.pick("микро: ВКЛ", "mic: ON")
                    };
                    let tip = format!(
                        "monomix · {}% · {} · {}",
                        vol_pct,
                        truncate_chars(&snap.master_name, 24),
                        mic_state
                    );
                    tray.set_tooltip(&tip);
                }
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, snap: &AudioSnapshot, settings: &MixSettings) {
        let is_pinned = self.shared.pinned.load(Ordering::Relaxed);
        let screen_w = ctx.screen_rect().width();
        let upd = self.updater.snapshot();
        let show_upd_badge = upd
            .info
            .as_ref()
            .map(|i| i.is_newer && i.latest_tag != settings.skipped_update_tag)
            .unwrap_or(false);
        let wheel_min_w = if show_upd_badge { 770.0 } else { 715.0 };

        egui::TopBottomPanel::top("monomix_top")
            .frame(
                Frame::none()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::symmetric(12.0, 9.0))
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    ui.spacing_mut().button_padding = Vec2::new(8.0, 4.0);

                    let drag_resp = ui
                        .horizontal(|ui| {
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                            ui.painter().rect_filled(
                                dot_rect.shrink(1.0),
                                Rounding::same(3.0),
                                TEXT_PRIMARY,
                            );
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new("monomix")
                                    .font(FontId::new(14.5, FontFamily::Monospace))
                                    .color(TEXT_PRIMARY)
                                    .strong(),
                            );
                            if settings.wheel_enabled && screen_w >= wheel_min_w {
                                ui.add_space(2.0);
                                Frame::none()
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(5.0))
                                    .inner_margin(Margin::symmetric(5.0, 2.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(settings.wheel_modifier.short())
                                                .font(FontId::new(10.0, FontFamily::Monospace))
                                                .color(TEXT_MUTED),
                                        );
                                    });
                            }
                        })
                        .response
                        .interact(Sense::drag());
                    if drag_resp.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }

                    ui.add_space(6.0);

                    let lang = settings.lang;
                    self.nav_pill(ui, Tab::Mixer, lang.pick("Микшер", "Mixer"));
                    self.nav_pill(ui, Tab::Devices, lang.pick("Устройства", "Devices"));
                    let duck_word = lang.pick("Дакинг", "Ducking");
                    let duck_lbl = if snap.ducking_active {
                        format!("{} ●", duck_word)
                    } else if settings.ducking_enabled {
                        format!("{} (ON)", duck_word)
                    } else {
                        duck_word.to_string()
                    };
                    self.nav_pill(ui, Tab::Ducking, &duck_lbl);
                    self.nav_pill(ui, Tab::Settings, lang.pick("Настройки", "Settings"));

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let close_btn = ui.add(
                            egui::Button::new(
                                RichText::new("—")
                                    .font(FontId::new(12.5, FontFamily::Monospace))
                                    .color(TEXT_SECONDARY),
                            )
                            .fill(BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .rounding(Rounding::same(6.0))
                            .min_size(Vec2::new(26.0, 24.0)),
                        );
                        if close_btn
                            .on_hover_text(lang.pick("Свернуть в трей (Esc)", "Minimize to tray (Esc)"))
                            .clicked()
                        {
                            self.set_visible(ctx, false);
                        }

                        let pin_fill = if is_pinned { TEXT_PRIMARY } else { BG_SURFACE };
                        let pin_col = if is_pinned { BG_CANVAS } else { TEXT_SECONDARY };
                        let pin_btn = ui.add(
                            egui::Button::new(
                                RichText::new(if is_pinned { "PIN" } else { "pin" })
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(pin_col),
                            )
                            .fill(pin_fill)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .rounding(Rounding::same(6.0))
                            .min_size(Vec2::new(34.0, 24.0)),
                        );
                        if pin_btn
                            .on_hover_text(lang.pick("Поверх всех окон", "Always on top"))
                            .clicked()
                        {
                            let next = !is_pinned;
                            self.shared.pinned.store(next, Ordering::Relaxed);
                            set_hwnd_topmost(self.hwnd, next);
                        }

                        // Quiet Option B update badge (zero popups)
                        if show_upd_badge {
                            if let Some(ref info) = upd.info {
                                let upd_btn = egui::Button::new(
                                    RichText::new(format!("↑ {}", info.latest_tag))
                                        .font(FontId::new(10.5, FontFamily::Monospace))
                                        .color(TEXT_PRIMARY),
                                )
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                                .rounding(Rounding::same(6.0))
                                .min_size(Vec2::new(0.0, 24.0));
                                let resp = ui.add(upd_btn).on_hover_text(lang.pick(
                                    "Доступно обновление на GitHub Releases — открыть",
                                    "New release available on GitHub — click to open",
                                ));
                                if resp.clicked() {
                                    open_url(&info.release_url);
                                }
                            }
                        }

                        let avail = ui.available_size();
                        if avail.x > 16.0 {
                            let (_, r) = ui.allocate_exact_size(
                                Vec2::new(avail.x, 22.0),
                                Sense::drag(),
                            );
                            if r.drag_started() {
                                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                            }
                        }
                    });
                });
            });
    }

    fn nav_pill(&mut self, ui: &mut egui::Ui, tab: Tab, label: &str) {
        let active = self.tab == tab;
        let fill = if active { TEXT_PRIMARY } else { BG_SURFACE };
        let fg = if active { BG_CANVAS } else { TEXT_SECONDARY };
        if ui
            .add(
                egui::Button::new(
                    RichText::new(label)
                        .font(FontId::new(12.0, FontFamily::Proportional))
                        .color(fg),
                )
                .fill(fill)
                .stroke(Stroke::new(
                    1.0_f32,
                    if active { TEXT_PRIMARY } else { BORDER_SUBTLE },
                ))
                .rounding(Rounding::same(7.0))
                .min_size(Vec2::new(0.0, 26.0)),
            )
            .clicked()
        {
            self.tab = tab;
        }
    }

    fn render_mixer_tab(&mut self, ui: &mut egui::Ui, snap: &AudioSnapshot, settings: &MixSettings) {
        let lang = settings.lang;
        // Master & Mic Cards side-by-side (exact 10px gap, zero overflow)
        let avail_w = ui.available_width();
        let gap = 10.0_f32;
        let half_w = ((avail_w - gap) * 0.5).floor().max(200.0);

        ui.horizontal_top(|ui| {
            let saved_sp = ui.spacing().item_spacing.x;
            ui.spacing_mut().item_spacing.x = gap;

            // Master Output Card
            ui.allocate_ui_with_layout(
                Vec2::new(half_w, 108.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = saved_sp;
                    Frame::none()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::same(12.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.pick("ВЫВОД", "OUTPUT"))
                                        .font(FontId::new(10.5, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if snap.playback_devices.len() > 1 {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(lang.pick("Свитч", "Switch"))
                                                        .font(FontId::new(10.5, FontFamily::Monospace))
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .fill(BG_SURFACE)
                                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                                .rounding(Rounding::same(5.0)),
                                            )
                                            .on_hover_text(lang.pick(
                                                "Переключить устройство вывода",
                                                "Switch output device",
                                            ))
                                            .clicked()
                                        {
                                            let _ = self.cmd_tx.send(AudioCmd::CyclePlaybackDevice {
                                                from_hotkey: false,
                                            });
                                        }
                                    }
                                    let mut vol_pct = (snap.master_volume * 100.0).round() as u8;
                                    if snap.master_muted {
                                        vol_pct = 0;
                                    }
                                    ui.label(
                                        RichText::new(if snap.master_muted {
                                            "MUTE".to_string()
                                        } else {
                                            format!("{}%", vol_pct)
                                        })
                                        .font(FontId::new(13.0, FontFamily::Monospace))
                                        .color(if snap.master_muted {
                                            TEXT_MUTED
                                        } else {
                                            TEXT_PRIMARY
                                        })
                                        .strong(),
                                    );
                                });
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&snap.master_name)
                                        .font(FontId::new(12.5, FontFamily::Proportional))
                                        .color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&snap.master_name);
                            ui.add_space(6.0);

                            let mut m_vol = snap.master_volume;
                            ui.horizontal(|ui| {
                                let mute_fill = if snap.master_muted {
                                    TEXT_PRIMARY
                                } else {
                                    BG_SURFACE
                                };
                                let mute_fg = if snap.master_muted {
                                    BG_CANVAS
                                } else {
                                    TEXT_SECONDARY
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(if snap.master_muted { "M" } else { "V" })
                                                .font(FontId::new(11.0, FontFamily::Monospace))
                                                .color(mute_fg),
                                        )
                                        .fill(mute_fill)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(5.0))
                                        .min_size(Vec2::new(26.0, 22.0)),
                                    )
                                    .clicked()
                                {
                                    let _ = self.cmd_tx.send(AudioCmd::ToggleMasterMute);
                                }

                                if monochrome_slider(
                                    ui,
                                    &mut m_vol,
                                    snap.master_peak,
                                    snap.master_muted,
                                    ui.available_width(),
                                ) {
                                    let _ = self.cmd_tx.send(AudioCmd::SetMasterVolume(m_vol));
                                }
                            });
                        });
                },
            );

            // Microphone Card
            ui.allocate_ui_with_layout(
                Vec2::new(half_w, 108.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = saved_sp;
                    Frame::none()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(
                            1.0_f32,
                            if snap.has_mic && snap.mic_muted {
                                BORDER_STRONG
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::same(12.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.pick("МИКРОФОН", "MICROPHONE"))
                                        .font(FontId::new(10.5, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if snap.has_mic {
                                        let m_pct = (snap.mic_volume * 100.0).round() as u8;
                                        ui.label(
                                            RichText::new(if snap.mic_muted {
                                                "MIC OFF".to_string()
                                            } else {
                                                format!("{}%", m_pct)
                                            })
                                            .font(FontId::new(13.0, FontFamily::Monospace))
                                            .color(if snap.mic_muted {
                                                TEXT_MUTED
                                            } else {
                                                TEXT_PRIMARY
                                            })
                                            .strong(),
                                        );
                                    }
                                });
                            });

                            if !snap.has_mic {
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new(lang.pick(
                                        "Микрофон не подключён",
                                        "No microphone connected",
                                    ))
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&snap.mic_name)
                                            .font(FontId::new(12.5, FontFamily::Proportional))
                                            .color(TEXT_PRIMARY),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&snap.mic_name);
                                ui.add_space(6.0);

                                let mut mic_vol = snap.mic_volume;
                                ui.horizontal(|ui| {
                                    let mute_fill = if snap.mic_muted {
                                        TEXT_PRIMARY
                                    } else {
                                        BG_SURFACE
                                    };
                                    let mute_fg = if snap.mic_muted {
                                        BG_CANVAS
                                    } else {
                                        TEXT_SECONDARY
                                    };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(if snap.mic_muted { "M" } else { "MIC" })
                                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                                    .color(mute_fg),
                                            )
                                            .fill(mute_fill)
                                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .rounding(Rounding::same(5.0))
                                            .min_size(Vec2::new(34.0, 22.0)),
                                        )
                                        .clicked()
                                    {
                                        let _ = self.cmd_tx.send(AudioCmd::ToggleMicMute {
                                            from_hotkey: false,
                                        });
                                    }

                                    if monochrome_slider(
                                        ui,
                                        &mut mic_vol,
                                        snap.mic_peak,
                                        snap.mic_muted,
                                        ui.available_width(),
                                    ) {
                                        let _ = self.cmd_tx.send(AudioCmd::SetMicVolume(mic_vol));
                                    }
                                });
                            }
                        });
                },
            );
        });

        ui.add_space(10.0);

        // App Sessions Header
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(lang.pick("ПРИЛОЖЕНИЯ", "APPLICATIONS"))
                    .font(FontId::new(11.0, FontFamily::Monospace))
                    .color(TEXT_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{} {} · {} {}",
                            snap.sessions.len(),
                            lang.pick("активн.", "active"),
                            settings.wheel_modifier.label(lang),
                            lang.pick("поверх любого окна", "over any window")
                        ))
                        .font(FontId::new(11.0, FontFamily::Monospace))
                        .color(TEXT_MUTED),
                    )
                    .truncate(),
                );
            });
        });

        ui.add_space(6.0);

        // App Sessions List
        Frame::none()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::same(10.0))
            .show(ui, |ui| {
                ui.set_min_height((ui.available_height() - 12.0).max(80.0));
                ui.set_width(ui.available_width());

                if snap.sessions.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(lang.pick(
                                "Пока ни одно приложение не воспроизводит звук",
                                "No applications are playing audio right now",
                            ))
                            .color(TEXT_MUTED),
                        );
                    });
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("mixer_sessions_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for app in &snap.sessions {
                                let is_locked = settings.saved_volumes.contains_key(&app.key);
                                let is_voice = settings.voice_apps.contains(&app.key);
                                let mut vol = app.volume;

                                Frame::none()
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(8.0))
                                    .inner_margin(Margin::symmetric(12.0, 8.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            // Left name + badges (pixel-accurate truncation)
                                            let left_w = 180.0_f32;
                                            let tag_reserve = (if is_voice { 48.0 } else { 0.0 })
                                                + (if app.is_ducked { 44.0 } else { 0.0 });
                                            let name_w = (left_w - tag_reserve - 4.0).max(60.0);
                                            ui.allocate_ui_with_layout(
                                                Vec2::new(left_w, 26.0),
                                                Layout::left_to_right(Align::Center),
                                                |ui| {
                                                    ui.allocate_ui_with_layout(
                                                        Vec2::new(name_w, 22.0),
                                                        Layout::left_to_right(Align::Center),
                                                        |ui| {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(&app.display_name)
                                                                        .font(FontId::new(
                                                                            13.0,
                                                                            FontFamily::Proportional,
                                                                        ))
                                                                        .color(if app.muted {
                                                                            TEXT_MUTED
                                                                        } else {
                                                                            TEXT_PRIMARY
                                                                        }),
                                                                )
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(&app.display_name);
                                                        },
                                                    );
                                                    if is_voice {
                                                        mini_tag(ui, "VOICE");
                                                    }
                                                    if app.is_ducked {
                                                        mini_tag(ui, "DUCK");
                                                    }
                                                },
                                            );

                                            // Mute button
                                            let m_fill = if app.muted { TEXT_PRIMARY } else { BG_CARD };
                                            let m_fg = if app.muted { BG_CANVAS } else { TEXT_SECONDARY };
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new(if app.muted { "M" } else { "V" })
                                                            .font(FontId::new(10.5, FontFamily::Monospace))
                                                            .color(m_fg),
                                                    )
                                                    .fill(m_fill)
                                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                                    .rounding(Rounding::same(5.0))
                                                    .min_size(Vec2::new(24.0, 22.0)),
                                                )
                                                .clicked()
                                            {
                                                let _ = self.cmd_tx.send(AudioCmd::ToggleAppMute {
                                                    key: app.key.clone(),
                                                });
                                            }

                                            // Slider with live peak
                                            let slider_w = (ui.available_width() - 96.0).max(80.0);
                                            if monochrome_slider(
                                                ui,
                                                &mut vol,
                                                app.peak,
                                                app.muted,
                                                slider_w,
                                            ) {
                                                let _ = self.cmd_tx.send(AudioCmd::SetAppVolume {
                                                    key: app.key.clone(),
                                                    volume: vol,
                                                });
                                            }

                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    // Volume memory lock toggle
                                                    let lock_fill = if is_locked {
                                                        TEXT_PRIMARY
                                                    } else {
                                                        BG_CARD
                                                    };
                                                    let lock_fg = if is_locked {
                                                        BG_CANVAS
                                                    } else {
                                                        TEXT_MUTED
                                                    };
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new(if is_locked {
                                                                    "LOCK"
                                                                } else {
                                                                    "lock"
                                                                })
                                                                .font(FontId::new(
                                                                    9.5,
                                                                    FontFamily::Monospace,
                                                                ))
                                                                .color(lock_fg),
                                                            )
                                                            .fill(lock_fill)
                                                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                                            .rounding(Rounding::same(5.0))
                                                            .min_size(Vec2::new(36.0, 22.0)),
                                                        )
                                                        .on_hover_text(lang.pick(
                                                            "Запомнить громкость: восстанавливать при каждом запуске",
                                                            "Remember volume: restore automatically on launch",
                                                        ))
                                                        .clicked()
                                                    {
                                                        if let Ok(mut s) = self.shared.settings.lock()
                                                        {
                                                            if is_locked {
                                                                s.saved_volumes.remove(&app.key);
                                                            } else {
                                                                s.saved_volumes
                                                                    .insert(app.key.clone(), vol);
                                                            }
                                                            self.shared.mark_dirty();
                                                        }
                                                    }

                                                    let pct = (vol * 100.0).round() as u8;
                                                    ui.label(
                                                        RichText::new(format!("{:>3}%", pct))
                                                            .font(FontId::new(
                                                                12.0,
                                                                FontFamily::Monospace,
                                                            ))
                                                            .color(TEXT_SECONDARY),
                                                    );
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(5.0);
                            }
                        });
                }
            });
    }

    fn render_devices_tab(
        &mut self,
        ui: &mut egui::Ui,
        snap: &AudioSnapshot,
        settings: &MixSettings,
    ) {
        let lang = settings.lang;
        let total_w = ui.available_width();
        let gap = 10.0_f32;
        let half_w = ((total_w - gap) * 0.5).floor().max(200.0);
        let avail_h = ui.available_height();

        ui.horizontal_top(|ui| {
            let saved_sp = ui.spacing().item_spacing.x;
            ui.spacing_mut().item_spacing.x = gap;

            // Playback devices
            ui.allocate_ui_with_layout(
                Vec2::new(half_w, avail_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = saved_sp;
                    Frame::none()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::same(12.0))
                        .show(ui, |ui| {
                            ui.set_min_height((avail_h - 24.0).max(100.0));
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.pick("УСТРОЙСТВА ВЫВОДА", "OUTPUT DEVICES"))
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(lang.pick(
                                                "★ — быстрый свитч",
                                                "★ — quick switch",
                                            ))
                                            .font(FontId::new(10.5, FontFamily::Proportional))
                                            .color(TEXT_MUTED),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                            ui.add_space(8.0);

                            egui::ScrollArea::vertical()
                                .id_salt("playback_devs_scroll")
                                .show(ui, |ui| {
                                    for dev in &snap.playback_devices {
                                        let is_fav = settings.favorite_outputs.contains(&dev.id);
                                        let stroke = if dev.is_default {
                                            TEXT_PRIMARY
                                        } else {
                                            BORDER_SUBTLE
                                        };
                                        Frame::none()
                                            .fill(if dev.is_default { BG_HOVER } else { BG_SURFACE })
                                            .stroke(Stroke::new(1.0_f32, stroke))
                                            .rounding(Rounding::same(8.0))
                                            .inner_margin(Margin::symmetric(10.0, 7.0))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new(if is_fav {
                                                                    "★"
                                                                } else {
                                                                    "☆"
                                                                })
                                                                .color(if is_fav {
                                                                    TEXT_PRIMARY
                                                                } else {
                                                                    TEXT_MUTED
                                                                }),
                                                            )
                                                            .fill(Color32::TRANSPARENT)
                                                            .stroke(Stroke::NONE)
                                                            .min_size(Vec2::new(20.0, 22.0)),
                                                        )
                                                        .on_hover_text(lang.pick(
                                                            "Добавить в быстрый свитч (Ctrl+Alt+S)",
                                                            "Add to quick switch (Ctrl+Alt+S)",
                                                        ))
                                                        .clicked()
                                                    {
                                                        if let Ok(mut s) =
                                                            self.shared.settings.lock()
                                                        {
                                                            if let Some(pos) = s
                                                                .favorite_outputs
                                                                .iter()
                                                                .position(|x| x == &dev.id)
                                                            {
                                                                s.favorite_outputs.remove(pos);
                                                            } else {
                                                                s.favorite_outputs
                                                                    .push(dev.id.clone());
                                                            }
                                                            self.shared.mark_dirty();
                                                        }
                                                    }

                                                    let tag_w = if dev.is_default { 58.0 } else { 0.0 };
                                                    let name_w = (ui.available_width() - tag_w - 4.0)
                                                        .max(60.0);
                                                    let name_resp = ui
                                                        .allocate_ui_with_layout(
                                                            Vec2::new(name_w, 22.0),
                                                            Layout::left_to_right(Align::Center),
                                                            |ui| {
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        RichText::new(&dev.name)
                                                                            .font(FontId::new(
                                                                                12.5,
                                                                                FontFamily::Proportional,
                                                                            ))
                                                                            .color(if dev.is_default {
                                                                                TEXT_PRIMARY
                                                                            } else {
                                                                                TEXT_SECONDARY
                                                                            }),
                                                                    )
                                                                    .truncate()
                                                                    .selectable(false),
                                                                );
                                                            },
                                                        )
                                                        .response;
                                                    let mut click_resp = ui
                                                        .interact(
                                                            name_resp.rect,
                                                            ui.make_persistent_id((
                                                                "pb_dev_row",
                                                                &dev.id,
                                                            )),
                                                            Sense::click(),
                                                        )
                                                        .on_hover_text(&dev.name);
                                                    if !dev.is_default {
                                                        click_resp = click_resp
                                                            .on_hover_cursor(CursorIcon::PointingHand);
                                                    }
                                                    if click_resp.clicked() && !dev.is_default {
                                                        let _ = self.cmd_tx.send(
                                                            AudioCmd::SetDefaultPlayback(
                                                                dev.id.clone(),
                                                            ),
                                                        );
                                                    }

                                                    if dev.is_default {
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                mini_tag(ui, "ACTIVE");
                                                            },
                                                        );
                                                    }
                                                });
                                            });
                                        ui.add_space(5.0);
                                    }
                                });
                        });
                },
            );

            // Capture devices
            ui.allocate_ui_with_layout(
                Vec2::new(half_w, avail_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = saved_sp;
                    Frame::none()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::same(12.0))
                        .show(ui, |ui| {
                            ui.set_min_height((avail_h - 24.0).max(100.0));
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(lang.pick("МИКРОФОНЫ / ВВОД", "MICROPHONES / INPUT"))
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(8.0);

                            egui::ScrollArea::vertical()
                                .id_salt("capture_devs_scroll")
                                .show(ui, |ui| {
                                    for dev in &snap.capture_devices {
                                        let stroke = if dev.is_default {
                                            TEXT_PRIMARY
                                        } else {
                                            BORDER_SUBTLE
                                        };
                                        Frame::none()
                                            .fill(if dev.is_default { BG_HOVER } else { BG_SURFACE })
                                            .stroke(Stroke::new(1.0_f32, stroke))
                                            .rounding(Rounding::same(8.0))
                                            .inner_margin(Margin::symmetric(10.0, 7.0))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    let tag_w = if dev.is_default { 58.0 } else { 0.0 };
                                                    let name_w = (ui.available_width() - tag_w - 4.0)
                                                        .max(60.0);
                                                    let name_resp = ui
                                                        .allocate_ui_with_layout(
                                                            Vec2::new(name_w, 22.0),
                                                            Layout::left_to_right(Align::Center),
                                                            |ui| {
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        RichText::new(&dev.name)
                                                                            .font(FontId::new(
                                                                                12.5,
                                                                                FontFamily::Proportional,
                                                                            ))
                                                                            .color(if dev.is_default {
                                                                                TEXT_PRIMARY
                                                                            } else {
                                                                                TEXT_SECONDARY
                                                                            }),
                                                                    )
                                                                    .truncate()
                                                                    .selectable(false),
                                                                );
                                                            },
                                                        )
                                                        .response;
                                                    let mut click_resp = ui
                                                        .interact(
                                                            name_resp.rect,
                                                            ui.make_persistent_id((
                                                                "cap_dev_row",
                                                                &dev.id,
                                                            )),
                                                            Sense::click(),
                                                        )
                                                        .on_hover_text(&dev.name);
                                                    if !dev.is_default {
                                                        click_resp = click_resp
                                                            .on_hover_cursor(CursorIcon::PointingHand);
                                                    }
                                                    if click_resp.clicked() && !dev.is_default {
                                                        let _ = self.cmd_tx.send(
                                                            AudioCmd::SetDefaultCapture(
                                                                dev.id.clone(),
                                                            ),
                                                        );
                                                    }
                                                    if dev.is_default {
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                mini_tag(ui, "ACTIVE");
                                                            },
                                                        );
                                                    }
                                                });
                                            });
                                        ui.add_space(5.0);
                                    }
                                });
                        });
                },
            );
        });
    }

    fn render_ducking_tab(
        &mut self,
        ui: &mut egui::Ui,
        snap: &AudioSnapshot,
        settings_in: &MixSettings,
    ) {
        let lang = settings_in.lang;
        let mut ducking_enabled = settings_in.ducking_enabled;
        let mut ducking_level_pct = settings_in.ducking_level_pct;
        let mut ducking_hold_ms = settings_in.ducking_hold_ms;
        let mut ducking_threshold = settings_in.ducking_threshold;
        let mut rem_voice: Option<String> = None;
        let mut add_voice: Option<String> = None;
        let mut changed = false;

        egui::ScrollArea::vertical()
            .id_salt("ducking_scroll")
            .show(ui, |ui| {
                // Enable + Live Voice Activity Card
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(
                        1.0_f32,
                        if snap.ducking_active {
                            TEXT_PRIMARY
                        } else {
                            BORDER_SUBTLE
                        },
                    ))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let text_w = (ui.available_width() - 84.0).max(180.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.label(
                                        RichText::new(lang.pick(
                                            "AUTO-DUCKING (ПРИГЛУШЕНИЕ ПРИ ВОЙСЕ)",
                                            "AUTO-DUCKING (LOWER ON VOICE)",
                                        ))
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                    );
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(lang.pick(
                                                "Когда кто-то говорит в Discord/Telegram, музыка, браузер и игры плавно приглушаются.",
                                                "Smoothly lowers music, browsers, and games when someone speaks in Discord/Telegram.",
                                            ))
                                            .font(FontId::new(12.5, FontFamily::Proportional))
                                            .color(TEXT_SECONDARY),
                                        )
                                        .wrap(),
                                    );
                                },
                            );

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let lbl = if ducking_enabled {
                                    lang.pick("ВКЛ", "ON")
                                } else {
                                    lang.pick("ВЫКЛ", "OFF")
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(lbl)
                                                .font(FontId::new(12.5, FontFamily::Monospace))
                                                .color(if ducking_enabled {
                                                    BG_CANVAS
                                                } else {
                                                    TEXT_PRIMARY
                                                }),
                                        )
                                        .fill(if ducking_enabled {
                                            TEXT_PRIMARY
                                        } else {
                                            BG_SURFACE
                                        })
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(7.0))
                                        .min_size(Vec2::new(68.0, 30.0)),
                                    )
                                    .clicked()
                                {
                                    ducking_enabled = !ducking_enabled;
                                    changed = true;
                                }
                            });
                        });

                        ui.add_space(10.0);

                        // Live voice peak bar + threshold marker
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(if snap.ducking_active {
                                    lang.pick("Статус: ПРИГЛУШЕНО", "Status: DUCKED")
                                } else {
                                    lang.pick("Сигнал войса:", "Voice level:")
                                })
                                .font(FontId::new(11.5, FontFamily::Monospace))
                                .color(if snap.ducking_active {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_MUTED
                                }),
                            );
                            let (bar_rect, _) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 8.0),
                                Sense::hover(),
                            );
                            ui.painter()
                                .rect_filled(bar_rect, Rounding::same(4.0), BAR_EMPTY);
                            let frac = (snap.voice_peak * 4.0).clamp(0.0, 1.0);
                            if frac > 0.01 {
                                let f_rect = Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(bar_rect.width() * frac, bar_rect.height()),
                                );
                                ui.painter().rect_filled(
                                    f_rect,
                                    Rounding::same(4.0),
                                    TEXT_PRIMARY,
                                );
                            }
                            let thresh_x = bar_rect.left()
                                + bar_rect.width() * (ducking_threshold * 4.0).clamp(0.0, 1.0);
                            ui.painter().line_segment(
                                [
                                    egui::pos2(thresh_x, bar_rect.top() - 2.0),
                                    egui::pos2(thresh_x, bar_rect.bottom() + 2.0),
                                ],
                                Stroke::new(1.5_f32, TEXT_SECONDARY),
                            );
                        });
                    });

                ui.add_space(10.0);

                // Ducking tuning sliders
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(lang.pick("ПАРАМЕТРЫ", "PARAMETERS"))
                                .font(FontId::new(11.0, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);

                        let mut lvl = ducking_level_pct as f32;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick(
                                    "Громкость фона при дакинге:",
                                    "Background volume when ducked:",
                                ))
                                .color(TEXT_SECONDARY),
                            );
                            if ui
                                .add(
                                    egui::Slider::new(&mut lvl, 10.0..=80.0)
                                        .step_by(5.0)
                                        .suffix("%"),
                                )
                                .changed()
                            {
                                ducking_level_pct = lvl.round() as u8;
                                changed = true;
                            }
                        });

                        let mut hold = ducking_hold_ms as f32;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick(
                                    "Задержка возврата (Hold):",
                                    "Release delay (Hold):",
                                ))
                                .color(TEXT_SECONDARY),
                            );
                            if ui
                                .add(
                                    egui::Slider::new(&mut hold, 400.0..=3500.0)
                                        .step_by(100.0)
                                        .suffix(lang.pick(" мс", " ms")),
                                )
                                .changed()
                            {
                                ducking_hold_ms = hold.round() as u64;
                                changed = true;
                            }
                        });

                        let mut thresh = ducking_threshold * 100.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick(
                                    "Порог срабатывания:",
                                    "Trigger threshold:",
                                ))
                                .color(TEXT_SECONDARY),
                            );
                            if ui
                                .add(
                                    egui::Slider::new(&mut thresh, 0.5..=12.0)
                                        .step_by(0.5)
                                        .suffix("%"),
                                )
                                .changed()
                            {
                                ducking_threshold = thresh / 100.0;
                                changed = true;
                            }
                        });
                    });

                ui.add_space(10.0);

                // Voice apps list
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(lang.pick(
                                "ПРОГРАММЫ ВОЙСА (ТРИГГЕРЫ ДАКИНГА)",
                                "VOICE APPS (DUCKING TRIGGERS)",
                            ))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(6.0);

                        ui.horizontal_wrapped(|ui| {
                            for app in &settings_in.voice_apps {
                                Frame::none()
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(5.0))
                                    .inner_margin(Margin::symmetric(8.0, 4.0))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(app)
                                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                                    .color(TEXT_PRIMARY),
                                            );
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new("×").color(TEXT_MUTED),
                                                    )
                                                    .fill(Color32::TRANSPARENT)
                                                    .stroke(Stroke::NONE),
                                                )
                                                .clicked()
                                            {
                                                rem_voice = Some(app.clone());
                                                changed = true;
                                            }
                                        });
                                    });
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_voice_app)
                                    .desired_width(220.0)
                                    .hint_text(RichText::new("app.exe").color(TEXT_MUTED)),
                            );
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lang.pick("Добавить", "Add"))
                                            .color(TEXT_PRIMARY),
                                    )
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(6.0)),
                                )
                                .clicked()
                            {
                                let clean = self.new_voice_app.trim().to_lowercase();
                                if !clean.is_empty() {
                                    add_voice = Some(clean);
                                    self.new_voice_app.clear();
                                    changed = true;
                                }
                            }
                        });
                    });
            });

        if changed {
            if let Ok(mut s) = self.shared.settings.lock() {
                s.ducking_enabled = ducking_enabled;
                s.ducking_level_pct = ducking_level_pct;
                s.ducking_hold_ms = ducking_hold_ms;
                s.ducking_threshold = ducking_threshold;
                if let Some(ref v) = rem_voice {
                    s.voice_apps.remove(v);
                }
                if let Some(v) = add_voice {
                    s.voice_apps.insert(v);
                }
                self.shared.mark_dirty();
            }
        }
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, settings_in: &MixSettings) {
        let lang = settings_in.lang;
        let mut s_lang = settings_in.lang;
        let mut s_wheel_enabled = settings_in.wheel_enabled;
        let mut s_wheel_fallback = settings_in.wheel_fallback_master;
        let mut s_wheel_mod = settings_in.wheel_modifier;
        let mut s_wheel_step = settings_in.wheel_step_pct;
        let mut s_hk_mixer = settings_in.hotkey_mixer;
        let mut s_hk_switch = settings_in.hotkey_switch_output;
        let mut s_hk_mic = settings_in.hotkey_mic_mute;
        let mut s_osd = settings_in.osd_enabled;
        let mut s_mic_badge = settings_in.mic_muted_badge;
        let mut s_sound = settings_in.sound_feedback;
        let mut s_vol_mem = settings_in.volume_memory_enabled;
        let mut s_auto_hide = settings_in.auto_hide_on_blur;
        let mut s_check_updates = settings_in.check_updates;
        let mut clear_saved_volumes = false;
        let mut lang_changed_to: Option<Lang> = None;
        let mut changed = false;
        let mut reload_hk = false;

        let hk_errors = self
            .shared
            .hotkey_errors
            .lock()
            .map(|e| e.clone())
            .unwrap_or_default();

        egui::ScrollArea::vertical()
            .id_salt("mix_settings_scroll")
            .show(ui, |ui| {
                // Interface language card
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(lang.pick("ЯЗЫК ИНТЕРФЕЙСА", "INTERFACE LANGUAGE"))
                                .font(FontId::new(11.0, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            for l in Lang::ALL {
                                let active = s_lang == l;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(l.display_name())
                                                .font(FontId::new(12.0, FontFamily::Proportional))
                                                .color(if active { BG_CANVAS } else { TEXT_PRIMARY }),
                                        )
                                        .fill(if active { TEXT_PRIMARY } else { BG_SURFACE })
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(6.0)),
                                    )
                                    .clicked()
                                {
                                    s_lang = l;
                                    changed = true;
                                    lang_changed_to = Some(l);
                                    reload_hk = true;
                                }
                            }
                        });
                    });

                ui.add_space(10.0);

                // Wheel control card
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(lang.pick(
                                "КОЛЁСИКОМ ПО АКТИВНОМУ ОКНУ",
                                "SCROLL WHEEL OVER ACTIVE WINDOW",
                            ))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(6.0);

                        if ui
                            .checkbox(
                                &mut s_wheel_enabled,
                                lang.pick(
                                    "Крутить громкость активного окна поверх игр и браузера",
                                    "Adjust foreground app volume over games & browsers",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut s_wheel_fallback,
                                lang.pick(
                                    "Если у активного окна нет звука — регулировать общую громкость",
                                    "Fallback to master volume if active window has no audio",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(lang.pick("Модификатор:", "Modifier:"))
                                    .color(TEXT_SECONDARY),
                            );
                            for m in WheelModifier::ALL {
                                let active = s_wheel_mod == m;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(m.label(lang))
                                                .font(FontId::new(11.5, FontFamily::Monospace))
                                                .color(if active { BG_CANVAS } else { TEXT_PRIMARY }),
                                        )
                                        .fill(if active { TEXT_PRIMARY } else { BG_SURFACE })
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(6.0)),
                                    )
                                    .clicked()
                                {
                                    s_wheel_mod = m;
                                    changed = true;
                                }
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick("Шаг за прокрут:", "Step per tick:"))
                                    .color(TEXT_SECONDARY),
                            );
                            for step in [2u8, 5, 10] {
                                let active = s_wheel_step == step;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(format!("{}%", step))
                                                .font(FontId::new(11.5, FontFamily::Monospace))
                                                .color(if active { BG_CANVAS } else { TEXT_PRIMARY }),
                                        )
                                        .fill(if active { TEXT_PRIMARY } else { BG_SURFACE })
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(6.0)),
                                    )
                                    .clicked()
                                {
                                    s_wheel_step = step;
                                    changed = true;
                                }
                            }
                        });
                    });

                ui.add_space(10.0);

                // Global hotkeys card
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(lang.pick("ГЛОБАЛЬНЫЕ ХОТКЕИ", "GLOBAL HOTKEYS"))
                                .font(FontId::new(11.0, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);

                        hotkey_row(
                            ui,
                            lang.pick("Открыть микшер:", "Toggle mixer:"),
                            &HotkeyBinding::MIXER_OPTIONS,
                            &mut s_hk_mixer,
                            &mut changed,
                            &mut reload_hk,
                            lang,
                        );
                        ui.add_space(4.0);
                        hotkey_row(
                            ui,
                            lang.pick("Свитч Наушники/Колонки:", "Switch output device:"),
                            &HotkeyBinding::SWITCH_OPTIONS,
                            &mut s_hk_switch,
                            &mut changed,
                            &mut reload_hk,
                            lang,
                        );
                        ui.add_space(4.0);
                        hotkey_row(
                            ui,
                            lang.pick("Мут микрофона:", "Mute microphone:"),
                            &HotkeyBinding::MIC_OPTIONS,
                            &mut s_hk_mic,
                            &mut changed,
                            &mut reload_hk,
                            lang,
                        );

                        if !hk_errors.is_empty() {
                            ui.add_space(6.0);
                            for err in &hk_errors {
                                ui.label(
                                    RichText::new(err)
                                        .font(FontId::new(11.5, FontFamily::Proportional))
                                        .color(TEXT_PRIMARY),
                                );
                            }
                        }
                    });

                ui.add_space(10.0);

                // OSD, feedback, memory, autostart & updates
                Frame::none()
                    .fill(BG_CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin::same(14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(lang.pick(
                                "ИНТЕРФЕЙС И СИСТЕМА",
                                "INTERFACE & SYSTEM",
                            ))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);

                        if ui
                            .checkbox(
                                &mut s_osd,
                                lang.pick(
                                    "Показывать монохромный OSD при кручении громкости и свитче",
                                    "Show monochrome OSD on volume scroll & device switch",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut s_mic_badge,
                                lang.pick(
                                    "Показывать точку-индикатор MIC OFF в углу, пока микрофон замьючен",
                                    "Show corner MIC OFF badge while microphone is muted",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut s_sound,
                                lang.pick(
                                    "Тихий звуковой сигнал при свитче вывода и муте микрофона",
                                    "Subtle audio chime on device switch and mic mute",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut s_vol_mem,
                                lang.pick(
                                    "Память громкости (удерживать сохранённые уровни LOCK)",
                                    "Volume memory (restore LOCKed per-app levels)",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut s_auto_hide,
                                lang.pick(
                                    "Скрывать окно микшера при клике вне него",
                                    "Hide mixer window when clicking outside",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .checkbox(
                                &mut self.autostart_cached,
                                lang.pick(
                                    "Запускать вместе с Windows (свёрнутым в трей)",
                                    "Launch with Windows (minimized to tray)",
                                ),
                            )
                            .changed()
                        {
                            match set_autostart(self.autostart_cached) {
                                Ok(()) => self.show_toast(if self.autostart_cached {
                                    lang.pick("Автозапуск включён", "Autostart enabled")
                                } else {
                                    lang.pick("Автозапуск отключён", "Autostart disabled")
                                }),
                                Err(e) => {
                                    self.autostart_cached = is_autostart_enabled();
                                    self.show_toast(e);
                                }
                            }
                        }
                        if ui
                            .checkbox(
                                &mut s_check_updates,
                                lang.pick(
                                    "Тихая проверка обновлений (бейдж в шапке без всплывающих окон)",
                                    "Silent update check (subtle top-bar badge, no popups)",
                                ),
                            )
                            .changed()
                        {
                            changed = true;
                        }

                        // Inline Option B update status & manual check box
                        let upd = self.updater.snapshot();
                        ui.add_space(6.0);
                        Frame::none()
                            .fill(BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(Margin::symmetric(10.0, 8.0))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let status_txt = if upd.checking {
                                        lang.pick(
                                            "Проверка GitHub Releases…",
                                            "Checking GitHub Releases…",
                                        )
                                        .to_string()
                                    } else if let Some(ref info) = upd.info {
                                        if info.is_newer {
                                            format!(
                                                "{} {} ({} v{})",
                                                lang.pick("Доступен релиз", "Release available"),
                                                info.latest_tag,
                                                lang.pick("текущая", "current"),
                                                env!("CARGO_PKG_VERSION")
                                            )
                                        } else {
                                            format!(
                                                "monomix v{} · {}",
                                                env!("CARGO_PKG_VERSION"),
                                                lang.pick("актуальная версия", "up to date")
                                            )
                                        }
                                    } else if upd.last_error.is_some() {
                                        format!(
                                            "monomix v{} · {}",
                                            env!("CARGO_PKG_VERSION"),
                                            lang.pick(
                                                "не удалось проверить",
                                                "could not reach GitHub"
                                            )
                                        )
                                    } else {
                                        format!("monomix v{}", env!("CARGO_PKG_VERSION"))
                                    };

                                    let has_newer =
                                        upd.info.as_ref().map(|i| i.is_newer).unwrap_or(false);
                                    let btn_reserve = if has_newer { 255.0 } else { 95.0 };
                                    let label_w = (ui.available_width() - btn_reserve).max(120.0);
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(label_w, 24.0),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&status_txt)
                                                        .font(FontId::new(11.5, FontFamily::Monospace))
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(&status_txt);
                                        },
                                    );

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .add_enabled(
                                                !upd.checking,
                                                egui::Button::new(
                                                    RichText::new(lang.pick(
                                                        "Проверить",
                                                        "Check now",
                                                    ))
                                                    .font(FontId::new(
                                                        11.5,
                                                        FontFamily::Proportional,
                                                    ))
                                                    .color(if upd.checking {
                                                        TEXT_MUTED
                                                    } else {
                                                        TEXT_PRIMARY
                                                    }),
                                                )
                                                .fill(BG_CARD)
                                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                                .rounding(Rounding::same(6.0)),
                                            )
                                            .clicked()
                                        {
                                            self.updater.check_now();
                                        }

                                        if let Some(ref info) = upd.info {
                                            if info.is_newer {
                                                if ui
                                                    .add(
                                                        egui::Button::new(
                                                            RichText::new(lang.pick(
                                                                "Открыть релиз",
                                                                "Open release",
                                                            ))
                                                            .font(FontId::new(
                                                                11.5,
                                                                FontFamily::Proportional,
                                                            ))
                                                            .color(BG_CANVAS)
                                                            .strong(),
                                                        )
                                                        .fill(TEXT_PRIMARY)
                                                        .stroke(Stroke::new(1.0_f32, TEXT_PRIMARY))
                                                        .rounding(Rounding::same(6.0)),
                                                    )
                                                    .clicked()
                                                {
                                                    open_url(&info.release_url);
                                                }
                                                let skipped = info.latest_tag
                                                    == settings_in.skipped_update_tag;
                                                if !skipped
                                                    && ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new(
                                                                    lang.pick("Скрыть", "Skip"),
                                                                )
                                                                .font(FontId::new(
                                                                    11.5,
                                                                    FontFamily::Proportional,
                                                                ))
                                                                .color(TEXT_SECONDARY),
                                                            )
                                                            .fill(BG_CARD)
                                                            .stroke(Stroke::new(
                                                                1.0_f32,
                                                                BORDER_SUBTLE,
                                                            ))
                                                            .rounding(Rounding::same(6.0)),
                                                        )
                                                        .clicked()
                                                {
                                                    if let Ok(mut s) = self.shared.settings.lock() {
                                                        s.skipped_update_tag =
                                                            info.latest_tag.clone();
                                                        self.shared.mark_dirty();
                                                    }
                                                }
                                            }
                                        }
                                    });
                                });
                            });

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lang.pick("Тест OSD", "Test OSD"))
                                            .color(TEXT_PRIMARY),
                                    )
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(6.0)),
                                )
                                .clicked()
                            {
                                self.osd.show(OsdPayload::Volume {
                                    title: lang
                                        .pick("monomix · Проверка OSD", "monomix · OSD Test")
                                        .to_string(),
                                    percent: 65,
                                    muted: false,
                                });
                            }

                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lang.pick(
                                            "Папка настроек",
                                            "Settings folder",
                                        ))
                                        .color(TEXT_PRIMARY),
                                    )
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(6.0)),
                                )
                                .clicked()
                            {
                                let dir = MixSettings::data_dir();
                                let _ = std::fs::create_dir_all(&dir);
                                let _ = std::process::Command::new("explorer").arg(dir).spawn();
                            }

                            if !settings_in.saved_volumes.is_empty() {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(format!(
                                                "{} ({})",
                                                lang.pick("Сбросить LOCK", "Reset LOCK"),
                                                settings_in.saved_volumes.len()
                                            ))
                                            .color(TEXT_SECONDARY),
                                        )
                                        .fill(BG_SURFACE)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .rounding(Rounding::same(6.0)),
                                    )
                                    .clicked()
                                {
                                    clear_saved_volumes = true;
                                    changed = true;
                                    self.show_toast(lang.pick(
                                        "Сохранённые громкости сброшены",
                                        "Saved volumes cleared",
                                    ));
                                }
                            }
                        });
                    });
            });

        if changed {
            if let Ok(mut s) = self.shared.settings.lock() {
                s.lang = s_lang;
                s.wheel_enabled = s_wheel_enabled;
                s.wheel_fallback_master = s_wheel_fallback;
                s.wheel_modifier = s_wheel_mod;
                s.wheel_step_pct = s_wheel_step;
                s.hotkey_mixer = s_hk_mixer;
                s.hotkey_switch_output = s_hk_switch;
                s.hotkey_mic_mute = s_hk_mic;
                s.osd_enabled = s_osd;
                s.mic_muted_badge = s_mic_badge;
                s.sound_feedback = s_sound;
                s.volume_memory_enabled = s_vol_mem;
                s.auto_hide_on_blur = s_auto_hide;
                s.check_updates = s_check_updates;
                if clear_saved_volumes {
                    s.saved_volumes.clear();
                }
                self.shared.mark_dirty();
            }
            if let Some(new_lang) = lang_changed_to {
                if let Some(ref tray) = self.tray {
                    tray.set_lang(new_lang);
                }
                self.last_tooltip_update = None;
            }
            self.shared.sync_fast_hook_flags();
            if reload_hk {
                reload_hotkeys(&self.shared);
            }
        }
    }
}

fn hotkey_row(
    ui: &mut egui::Ui,
    label: &str,
    options: &[HotkeyBinding],
    current: &mut HotkeyBinding,
    changed: &mut bool,
    reload_hk: &mut bool,
    lang: Lang,
) {
    ui.horizontal_wrapped(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(190.0, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new(label).color(TEXT_SECONDARY));
            },
        );
        for &opt in options {
            let active = *current == opt;
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(opt.label_lang(lang))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(if active { BG_CANVAS } else { TEXT_PRIMARY }),
                    )
                    .fill(if active { TEXT_PRIMARY } else { BG_SURFACE })
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .rounding(Rounding::same(6.0)),
                )
                .clicked()
            {
                *current = opt;
                *changed = true;
                *reload_hk = true;
            }
        }
    });
}

fn mini_tag(ui: &mut egui::Ui, text: &str) {
    Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(5.0, 1.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::new(9.5, FontFamily::Monospace))
                    .color(TEXT_SECONDARY),
            );
        });
}

/// Custom monochrome slider with a live WASAPI audio peak meter drawn behind the track.
fn monochrome_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    peak: f32,
    muted: bool,
    width: f32,
) -> bool {
    let height = 22.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width.max(60.0), height), Sense::click_and_drag());

    let mut changed = false;
    if resp.dragged() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let pad = 6.0;
            let usable = (rect.width() - pad * 2.0).max(1.0);
            let next = ((pos.x - (rect.left() + pad)) / usable).clamp(0.0, 1.0);
            if (next - *value).abs() > 0.002 {
                *value = next;
                changed = true;
            }
        }
    }

    let track_h = 6.0;
    let pad = 6.0;
    let track_rect = Rect::from_min_max(
        egui::pos2(rect.left() + pad, rect.center().y - track_h * 0.5),
        egui::pos2(rect.right() - pad, rect.center().y + track_h * 0.5),
    );
    ui.painter()
        .rect_filled(track_rect, Rounding::same(3.0), BAR_EMPTY);

    // Live audio peak bar (subtle brighter zinc inside track)
    let peak_frac = peak.clamp(0.0, 1.0);
    if peak_frac > 0.005 && !muted {
        let peak_rect = Rect::from_min_size(
            track_rect.min,
            Vec2::new(track_rect.width() * peak_frac, track_rect.height()),
        );
        ui.painter().rect_filled(
            peak_rect,
            Rounding::same(3.0),
            Color32::from_rgb(76, 76, 88),
        );
    }

    // Current volume level line & thumb
    let vol_frac = value.clamp(0.0, 1.0);
    let fill_col = if muted {
        TEXT_MUTED
    } else {
        Color32::from_rgb(225, 225, 232)
    };
    let vol_rect = Rect::from_min_size(
        egui::pos2(track_rect.left(), track_rect.center().y - 1.5),
        Vec2::new(track_rect.width() * vol_frac, 3.0),
    );
    ui.painter()
        .rect_filled(vol_rect, Rounding::same(1.5), fill_col);

    let thumb_x = track_rect.left() + track_rect.width() * vol_frac;
    let thumb_r = if resp.hovered() || resp.dragged() {
        6.5
    } else {
        5.5
    };
    ui.painter().circle_filled(
        egui::pos2(thumb_x, track_rect.center().y),
        thumb_r,
        if muted { TEXT_SECONDARY } else { TEXT_PRIMARY },
    );

    changed
}

impl eframe::App for MonomixApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG_CANVAS.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events_and_tray(ctx);
        if self.force_quit {
            return;
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.force_quit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.set_visible(ctx, false);
        }

        let mut is_vis = self.shared.visible.load(Ordering::Relaxed);
        let is_pinned = self.shared.pinned.load(Ordering::Relaxed);

        // Detect visibility transition triggered from tray/hotkey/single-instance thread:
        // render 1 fresh UI frame while still hidden, then reveal on the very next frame so
        // DWM never flashes a stale/black OpenGL back-buffer.
        if self.startup_stage >= 2 {
            if is_vis && !self.was_visible {
                self.was_visible = true;
                self.pending_reveal = true;
                self.shown_at = Instant::now();
                self.dwm_applied = false;
            } else if !is_vis && self.was_visible {
                self.was_visible = false;
                self.pending_reveal = false;
                self.repaint_burst = 0;
                hide_hwnd(self.hwnd);
            } else if self.pending_reveal && is_vis {
                self.pending_reveal = false;
                show_hwnd_on_cursor_monitor(self.hwnd, is_pinned);
                apply_dwm_style(self.hwnd);
                self.shown_at = Instant::now();
                self.dwm_applied = true;
                self.repaint_burst = 3;
            }
        }

        // eframe 0.29 always calls window.set_visible(true) right after Frame 0.
        // Always paint full UI on Frame 0 (even when --minimized, parked offscreen) so
        // the GL swapchain is immediately valid and never solid black.
        let mut force_render_frame = false;
        if self.startup_stage == 0 {
            force_render_frame = true;
            if self.hide_after_first_frame {
                self.startup_stage = 2;
                self.hide_after_first_frame = false;
                self.was_visible = false;
                self.shared.visible.store(false, Ordering::Relaxed);
                is_vis = false;
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                self.startup_stage = 1;
                ctx.request_repaint();
            }
        } else if self.startup_stage == 1 {
            self.startup_stage = 2;
            show_hwnd_on_cursor_monitor(self.hwnd, is_pinned);
            apply_dwm_style(self.hwnd);
            self.shown_at = Instant::now();
            self.dwm_applied = true;
            self.was_visible = true;
            self.repaint_burst = 2;
        }

        if is_vis && !self.pending_reveal && !self.dwm_applied {
            apply_dwm_style(self.hwnd);
            self.dwm_applied = true;
        }

        if is_vis && !self.pending_reveal {
            let auto_hide = self
                .shared
                .settings
                .lock()
                .map(|s| s.auto_hide_on_blur)
                .unwrap_or(false);
            if auto_hide && !is_pinned && self.shown_at.elapsed() > Duration::from_millis(380) {
                let fg = get_foreground_hwnd();
                if fg != 0 && fg != self.hwnd {
                    self.set_visible(ctx, false);
                    is_vis = false;
                }
            }
        }

        if is_vis && !self.pending_reveal {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                if !ctx.wants_keyboard_input() {
                    self.set_visible(ctx, false);
                    is_vis = false;
                }
            } else if !ctx.wants_keyboard_input() {
                ctx.input(|i| {
                    if i.modifiers.ctrl {
                        if i.key_pressed(Key::Num1) {
                            self.tab = Tab::Mixer;
                        } else if i.key_pressed(Key::Num2) {
                            self.tab = Tab::Devices;
                        } else if i.key_pressed(Key::Num3) {
                            self.tab = Tab::Ducking;
                        } else if i.key_pressed(Key::Num4) {
                            self.tab = Tab::Settings;
                        }
                    }
                });
            }
            handle_frameless_resize(ctx);
        }

        if !is_vis && !force_render_frame {
            return;
        }

        if let Some((_, t)) = &self.status_toast {
            if t.elapsed() > Duration::from_secs(3) {
                self.status_toast = None;
            }
        }

        let snap = self
            .shared
            .snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let settings = self
            .shared
            .settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        self.render_top_bar(ctx, &snap, &settings);

        egui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::symmetric(16.0, 12.0)),
            )
            .show(ctx, |ui| {
                match self.tab {
                    Tab::Mixer => self.render_mixer_tab(ui, &snap, &settings),
                    Tab::Devices => self.render_devices_tab(ui, &snap, &settings),
                    Tab::Ducking => self.render_ducking_tab(ui, &snap, &settings),
                    Tab::Settings => self.render_settings_tab(ui, &settings),
                }

                if let Some((ref msg, _)) = self.status_toast {
                    egui::Area::new(Id::new("monomix_toast"))
                        .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -14.0))
                        .show(ctx, |ui| {
                            Frame::none()
                                .fill(TEXT_PRIMARY)
                                .rounding(Rounding::same(7.0))
                                .inner_margin(Margin::symmetric(12.0, 6.0))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(msg)
                                                .font(FontId::new(11.5, FontFamily::Proportional))
                                                .color(BG_CANVAS),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                });
                        });
                }
            });

        // Request next frame cleanly without repainting while hidden
        if self.pending_reveal {
            ctx.request_repaint();
            wake_hidden_hwnd(self.hwnd);
        } else if self.startup_stage < 2 {
            ctx.request_repaint();
        } else if self.repaint_burst > 0 {
            self.repaint_burst -= 1;
            ctx.request_repaint();
        } else if is_vis && self.shared.visible.load(Ordering::Relaxed) {
            ctx.request_repaint_after(Duration::from_millis(45));
        }
    }
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf")).into(),
    );
    fonts.font_data.insert(
        "jetbrains".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")).into(),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "inter".to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "jetbrains".to_owned());
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_CANVAS;
    visuals.panel_fill = BG_CANVAS;
    visuals.extreme_bg_color = BG_CARD;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SECONDARY);
    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.active.bg_fill = Color32::from_rgb(45, 45, 52);
    visuals.selection.bg_fill = Color32::from_rgb(240, 240, 245);
    visuals.selection.stroke = Stroke::new(1.0_f32, BG_CANVAS);
    visuals.window_rounding = Rounding::same(12.0);
    ctx.set_visuals(visuals);
}

fn handle_frameless_resize(ctx: &egui::Context) {
    let rect = ctx.screen_rect();
    let border = 6.0;
    let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
    let primary_down = ctx.input(|i| i.pointer.primary_pressed());

    if let Some(pos) = pointer_pos {
        let left = pos.x < rect.left() + border;
        let right = pos.x > rect.right() - border;
        let top = pos.y < rect.top() + border;
        let bottom = pos.y > rect.bottom() - border;

        let dir = match (left, right, top, bottom) {
            (true, false, true, false) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe)),
            (false, true, true, false) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw)),
            (true, false, false, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw)),
            (false, true, false, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe)),
            (true, false, false, false) => Some((ResizeDirection::West, CursorIcon::ResizeHorizontal)),
            (false, true, false, false) => Some((ResizeDirection::East, CursorIcon::ResizeHorizontal)),
            (false, false, true, false) => Some((ResizeDirection::North, CursorIcon::ResizeVertical)),
            (false, false, false, true) => Some((ResizeDirection::South, CursorIcon::ResizeVertical)),
            _ => None,
        };

        if let Some((resize_dir, cursor)) = dir {
            ctx.set_cursor_icon(cursor);
            if primary_down {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(resize_dir));
            }
        }
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

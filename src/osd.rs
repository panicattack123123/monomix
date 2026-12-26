use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, HBITMAP, HDC, HFONT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostMessageW,
    PostQuitMessage, RegisterClassW, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, HWND_TOPMOST, MA_NOACTIVATE, MSG, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_MOUSEACTIVATE, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::win_api::{active_monitor_for_hotkey, is_monitor_in_fullscreen, to_wide};

const OSD_W: i32 = 328;
const OSD_H: i32 = 64;
const BADGE_W: i32 = 92;
const BADGE_H: i32 = 28;

const TIMER_FADE_ID: usize = 1;
const WM_APP_SHOW_OSD: u32 = WM_APP + 10;
const WM_APP_SET_MIC_BADGE: u32 = WM_APP + 11;
const WM_APP_SHUTDOWN: u32 = WM_APP + 12;

#[derive(Debug, Clone)]
pub enum OsdPayload {
    Volume {
        title: String,
        percent: u8,
        muted: bool,
    },
    Notice {
        title: String,
        subtitle: String,
        accent_muted: bool,
    },
}

#[derive(Clone)]
pub struct OsdHandle {
    inner: Arc<OsdInner>,
}

struct OsdInner {
    osd_hwnd: AtomicIsize,
    badge_hwnd: AtomicIsize,
    shutdown_requested: AtomicBool,
    pending_payload: Mutex<Option<OsdPayload>>,
    badge_visible: Mutex<bool>,
}

struct OsdThreadState {
    inner: Arc<OsdInner>,
    shown_at: Option<Instant>,
    timer_running: bool,
    fading: bool,
}

static OSD_STATE: OnceLock<Mutex<OsdThreadState>> = OnceLock::new();

impl OsdHandle {
    pub fn spawn() -> Self {
        let inner = Arc::new(OsdInner {
            osd_hwnd: AtomicIsize::new(0),
            badge_hwnd: AtomicIsize::new(0),
            shutdown_requested: AtomicBool::new(false),
            pending_payload: Mutex::new(None),
            badge_visible: Mutex::new(false),
        });

        let _ = OSD_STATE.set(Mutex::new(OsdThreadState {
            inner: inner.clone(),
            shown_at: None,
            timer_running: false,
            fading: false,
        }));

        let inner_thread = inner.clone();
        std::thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let cls_name = to_wide("MonomixOsdLayerClass");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(osd_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: cls_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW;

            let title_osd = to_wide("monomix_osd");
            let osd_hwnd = CreateWindowExW(
                ex_style,
                cls_name.as_ptr(),
                title_osd.as_ptr(),
                WS_POPUP,
                0,
                0,
                OSD_W,
                OSD_H,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );

            let title_badge = to_wide("monomix_mic_badge");
            let badge_hwnd = CreateWindowExW(
                ex_style,
                cls_name.as_ptr(),
                title_badge.as_ptr(),
                WS_POPUP,
                0,
                0,
                BADGE_W,
                BADGE_H,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );

            inner_thread.osd_hwnd.store(osd_hwnd as isize, Ordering::SeqCst);
            inner_thread.badge_hwnd.store(badge_hwnd as isize, Ordering::SeqCst);

            if inner_thread.shutdown_requested.load(Ordering::SeqCst) {
                return;
            }

            // Flush any OSD payload or mic-muted badge queued before windows finished creating
            if !osd_hwnd.is_null()
                && inner_thread
                    .pending_payload
                    .lock()
                    .map(|p| p.is_some())
                    .unwrap_or(false)
            {
                PostMessageW(osd_hwnd, WM_APP_SHOW_OSD, 0, 0);
            }
            if !badge_hwnd.is_null()
                && inner_thread
                    .badge_visible
                    .lock()
                    .map(|b| *b)
                    .unwrap_or(false)
            {
                PostMessageW(badge_hwnd, WM_APP_SET_MIC_BADGE, 1, 0);
            }

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });

        Self { inner }
    }

    pub fn show(&self, payload: OsdPayload) {
        if let Ok(mut p) = self.inner.pending_payload.lock() {
            *p = Some(payload);
        }
        let hwnd = self.inner.osd_hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_SHOW_OSD, 0, 0);
            }
        }
    }

    pub fn set_mic_muted_badge(&self, visible: bool) {
        let changed = if let Ok(mut cur) = self.inner.badge_visible.lock() {
            if *cur == visible {
                false
            } else {
                *cur = visible;
                true
            }
        } else {
            false
        };
        if !changed {
            return;
        }
        let hwnd = self.inner.badge_hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                PostMessageW(
                    hwnd as HWND,
                    WM_APP_SET_MIC_BADGE,
                    if visible { 1 } else { 0 },
                    0,
                );
            }
        }
    }

    pub fn shutdown(&self) {
        self.inner.shutdown_requested.store(true, Ordering::SeqCst);
        let hwnd = self.inner.osd_hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_SHUTDOWN, 0, 0);
            }
        }
    }
}

unsafe extern "system" fn osd_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as isize,
        WM_APP_SHOW_OSD => {
            if let Some(lock) = OSD_STATE.get() {
                if let Ok(mut st) = lock.lock() {
                    let payload = st
                        .inner
                        .pending_payload
                        .lock()
                        .ok()
                        .and_then(|mut p| p.take());
                    if let Some(pl) = payload {
                        st.shown_at = Some(Instant::now());
                        st.fading = false;
                        render_and_update_osd(hwnd, &pl, 255);
                        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        // Raise HWND_TOPMOST AFTER ShowWindow so OSD always appears above Borderless/F11 fullscreen.
                        position_and_raise_osd(hwnd);
                        // Single one-shot timer for static hold phase (0 wakes during 1350ms hold).
                        SetTimer(hwnd, TIMER_FADE_ID, 1350, None);
                        st.timer_running = true;
                    }
                }
            }
            return 0;
        }
        WM_TIMER if wparam == TIMER_FADE_ID => {
            if let Some(lock) = OSD_STATE.get() {
                if let Ok(mut st) = lock.lock() {
                    if let Some(shown_at) = st.shown_at {
                        let elapsed = shown_at.elapsed();
                        let hold = Duration::from_millis(1350);
                        let fade = Duration::from_millis(280);
                        if elapsed < hold {
                            let rem = (hold - elapsed).as_millis().max(16) as u32;
                            SetTimer(hwnd, TIMER_FADE_ID, rem, None);
                        } else if elapsed < hold + fade {
                            if !st.fading {
                                st.fading = true;
                                SetTimer(hwnd, TIMER_FADE_ID, 16, None);
                            }
                            let t = (elapsed - hold).as_secs_f32() / fade.as_secs_f32();
                            let alpha = ((1.0 - t).clamp(0.0, 1.0) * 255.0) as u8;
                            // Update ONLY SourceConstantAlpha — zero disk I/O and zero GDI/DIB reallocation.
                            update_layered_alpha_only(hwnd, alpha);
                        } else {
                            ShowWindow(hwnd, SW_HIDE);
                            st.shown_at = None;
                            st.fading = false;
                            if st.timer_running {
                                KillTimer(hwnd, TIMER_FADE_ID);
                                st.timer_running = false;
                            }
                        }
                    }
                }
            }
            return 0;
        }
        WM_APP_SET_MIC_BADGE => {
            let show = OSD_STATE
                .get()
                .and_then(|lock| lock.lock().ok())
                .and_then(|st| st.inner.badge_visible.lock().ok().map(|b| *b))
                .unwrap_or(wparam != 0);
            if show {
                render_mic_badge(hwnd);
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                position_and_raise_badge(hwnd);
            } else {
                ShowWindow(hwnd, SW_HIDE);
            }
            return 0;
        }
        WM_APP_SHUTDOWN => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn update_layered_alpha_only(hwnd: HWND, alpha: u8) {
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null(),
        std::ptr::null_mut(),
        std::ptr::null(),
        0,
        &blend,
        ULW_ALPHA,
    );
}

unsafe fn position_and_raise_osd(hwnd: HWND) {
    if let Some(mon) = active_monitor_for_hotkey(0) {
        let area = if is_monitor_in_fullscreen(mon.hmonitor, 0) {
            mon.monitor
        } else {
            mon.work
        };
        let x = area.left + ((area.width() - OSD_W) / 2).max(0);
        let y = area.top + (36.0 * mon.scale()).round() as i32;
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

unsafe fn position_and_raise_badge(hwnd: HWND) {
    if let Some(mon) = active_monitor_for_hotkey(0) {
        let area = if is_monitor_in_fullscreen(mon.hmonitor, 0) {
            mon.monitor
        } else {
            mon.work
        };
        let x = (area.right - BADGE_W - (18.0 * mon.scale()).round() as i32).max(area.left);
        let y = area.top + (16.0 * mon.scale()).round() as i32;
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn sd_rounded_rect(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let dx = ((px - cx).abs() - (hw - r)).max(0.0);
    let dy = ((py - cy).abs() - (hh - r)).max(0.0);
    (dx * dx + dy * dy).sqrt() - r
}

unsafe fn create_dib_32(hdc: HDC, w: i32, h: i32) -> Option<(HBITMAP, *mut u8)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [std::mem::zeroed()],
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbm = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
    if hbm.is_null() || bits.is_null() {
        return None;
    }
    std::ptr::write_bytes(bits as *mut u8, 0, (w * h * 4) as usize);
    Some((hbm, bits as *mut u8))
}

unsafe fn create_ui_font(height: i32, weight: i32, face: &str) -> HFONT {
    let face_w = to_wide(face);
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        1, // DEFAULT_CHARSET
        0,
        0,
        5, // CLEARTYPE_QUALITY / ANTIALIASED
        0,
        face_w.as_ptr(),
    )
}

unsafe fn blend_text_layer(
    dst_bgra: &mut [u8],
    w: i32,
    h: i32,
    text: &str,
    rect: RECT,
    font: HFONT,
    color_rgb: [u8; 3],
    flags: u32,
    global_alpha: f32,
) {
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    if dc.is_null() {
        return;
    }
    if let Some((bmp, bits)) = create_dib_32(dc, w, h) {
        let old_bmp = SelectObject(dc, bmp as _);
        let old_font = SelectObject(dc, font as _);
        SetBkMode(dc, 1); // TRANSPARENT
        SetTextColor(dc, 0x00FFFFFF); // Draw pure white on black so max(R,G,B) is crisp mask
        let mut wide = to_wide(text);
        let mut r = rect;
        DrawTextW(dc, wide.as_mut_ptr(), (wide.len() - 1) as i32, &mut r, flags);

        let mask = std::slice::from_raw_parts(bits, (w * h * 4) as usize);
        let y0 = rect.top.max(0) as usize;
        let y1 = (rect.bottom.min(h)).max(0) as usize;
        let x0 = rect.left.max(0) as usize;
        let x1 = (rect.right.min(w)).max(0) as usize;

        for y in y0..y1 {
            for x in x0..x1 {
                let idx = (y * w as usize + x) * 4;
                let m = mask[idx].max(mask[idx + 1]).max(mask[idx + 2]);
                if m == 0 {
                    continue;
                }
                let a = (m as f32 / 255.0) * global_alpha;
                let inv = 1.0 - a;
                let dst_b = dst_bgra[idx] as f32;
                let dst_g = dst_bgra[idx + 1] as f32;
                let dst_r = dst_bgra[idx + 2] as f32;
                let dst_a = dst_bgra[idx + 3] as f32;

                dst_bgra[idx] = (color_rgb[2] as f32 * a + dst_b * inv).min(255.0) as u8;
                dst_bgra[idx + 1] = (color_rgb[1] as f32 * a + dst_g * inv).min(255.0) as u8;
                dst_bgra[idx + 2] = (color_rgb[0] as f32 * a + dst_r * inv).min(255.0) as u8;
                dst_bgra[idx + 3] = (255.0 * a + dst_a * inv).min(255.0) as u8;
            }
        }

        SelectObject(dc, old_font);
        SelectObject(dc, old_bmp);
        DeleteObject(bmp as _);
    }
    DeleteDC(dc);
}

unsafe fn render_and_update_osd(hwnd: HWND, payload: &OsdPayload, alpha_u8: u8) {
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    if dc.is_null() {
        return;
    }
    let Some((bmp, bits)) = create_dib_32(dc, OSD_W, OSD_H) else {
        DeleteDC(dc);
        return;
    };
    let old_bmp = SelectObject(dc, bmp as _);
    let buf = std::slice::from_raw_parts_mut(bits, (OSD_W * OSD_H * 4) as usize);
    let g_alpha = alpha_u8 as f32 / 255.0;

    let tokens = mono_core::theme::ThemeConfig::load().tokens();

    // 1. Draw Neutral Studio OSD panel (radius 8px, crisp 1px border, Dark/Light synced)
    let cx = (OSD_W as f32 - 1.0) * 0.5;
    let cy = (OSD_H as f32 - 1.0) * 0.5;
    let hw = OSD_W as f32 * 0.5 - 1.5;
    let hh = OSD_H as f32 * 0.5 - 1.5;
    let radius = tokens.radius_window;

    let bg_col = tokens.surface;
    let border_col = tokens.border_strong;
    let track_bg = tokens.elevated;
    let txt_rgb = [tokens.text.r(), tokens.text.g(), tokens.text.b()];
    let muted_rgb = [tokens.muted.r(), tokens.muted.g(), tokens.muted.b()];
    let accent_rgb = [tokens.accent.r(), tokens.accent.g(), tokens.accent.b()];

    let (bar_frac, bar_fill_col) = match payload {
        OsdPayload::Volume { percent, muted, .. } => (
            (*percent as f32 / 100.0).clamp(0.0, 1.0),
            if *muted { muted_rgb } else { accent_rgb },
        ),
        OsdPayload::Notice { accent_muted, .. } => (
            1.0,
            if *accent_muted { muted_rgb } else { accent_rgb },
        ),
    };

    let bar_left = 18.0_f32;
    let bar_right = OSD_W as f32 - 18.0;
    let bar_cy = OSD_H as f32 - 18.0;
    let bar_hh = 3.0_f32;
    let bar_cx = (bar_left + bar_right) * 0.5;
    let bar_hw = (bar_right - bar_left) * 0.5;

    for y in 0..OSD_H {
        for x in 0..OSD_W {
            let px = x as f32;
            let py = y as f32;
            let d = sd_rounded_rect(px, py, cx, cy, hw, hh, radius);
            if d > 0.75 {
                continue;
            }
            let edge_cov = (0.75 - d).clamp(0.0, 1.0);
            let is_border = d > -1.25;
            let (mut r, mut g, mut b, base_a) = if is_border {
                (border_col.r() as f32, border_col.g() as f32, border_col.b() as f32, 0.98_f32)
            } else {
                (bg_col.r() as f32, bg_col.g() as f32, bg_col.b() as f32, 0.96_f32)
            };

            if matches!(payload, OsdPayload::Volume { .. }) {
                let d_track = sd_rounded_rect(px, py, bar_cx, bar_cy, bar_hw, bar_hh, bar_hh);
                if d_track <= 0.6 {
                    let cov = (0.6 - d_track).clamp(0.0, 1.0);
                    let fill_x = bar_left + (bar_right - bar_left) * bar_frac;
                    let (tr, tg, tb) = if px <= fill_x {
                        (
                            bar_fill_col[0] as f32,
                            bar_fill_col[1] as f32,
                            bar_fill_col[2] as f32,
                        )
                    } else {
                        (track_bg.r() as f32, track_bg.g() as f32, track_bg.b() as f32)
                    };
                    r = r * (1.0 - cov) + tr * cov;
                    g = g * (1.0 - cov) + tg * cov;
                    b = b * (1.0 - cov) + tb * cov;
                }
            }

            let out_a = (base_a * edge_cov * g_alpha).clamp(0.0, 1.0);
            let idx = ((y * OSD_W + x) * 4) as usize;
            buf[idx] = (b * out_a) as u8;
            buf[idx + 1] = (g * out_a) as u8;
            buf[idx + 2] = (r * out_a) as u8;
            buf[idx + 3] = (out_a * 255.0) as u8;
        }
    }

    // 2. Draw crisp text
    let font_title = create_ui_font(15, 600, "Segoe UI");
    let font_mono = create_ui_font(15, 700, "Consolas");
    let font_sub = create_ui_font(13, 400, "Segoe UI");

    match payload {
        OsdPayload::Volume {
            title,
            percent,
            muted,
        } => {
            let right_str = if *muted {
                "MUTE".to_string()
            } else {
                format!("{}%", percent)
            };
            blend_text_layer(
                buf,
                OSD_W,
                OSD_H,
                title,
                RECT {
                    left: 18,
                    top: 12,
                    right: OSD_W - 88,
                    bottom: 36,
                },
                font_title,
                txt_rgb,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                g_alpha,
            );
            blend_text_layer(
                buf,
                OSD_W,
                OSD_H,
                &right_str,
                RECT {
                    left: OSD_W - 84,
                    top: 12,
                    right: OSD_W - 18,
                    bottom: 36,
                },
                font_mono,
                if *muted { muted_rgb } else { txt_rgb },
                DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                g_alpha,
            );
        }
        OsdPayload::Notice {
            title,
            subtitle,
            accent_muted,
        } => {
            blend_text_layer(
                buf,
                OSD_W,
                OSD_H,
                title,
                RECT {
                    left: 18,
                    top: 10,
                    right: OSD_W - 18,
                    bottom: 34,
                },
                font_title,
                if *accent_muted { muted_rgb } else { txt_rgb },
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                g_alpha,
            );
            blend_text_layer(
                buf,
                OSD_W,
                OSD_H,
                subtitle,
                RECT {
                    left: 18,
                    top: 34,
                    right: OSD_W - 18,
                    bottom: 54,
                },
                font_sub,
                muted_rgb,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                g_alpha,
            );
        }
    }

    DeleteObject(font_title as _);
    DeleteObject(font_mono as _);
    DeleteObject(font_sub as _);

    let pt_src = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: OSD_W,
        cy: OSD_H,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        std::ptr::null_mut(),
        std::ptr::null(),
        &size,
        dc,
        &pt_src,
        0,
        &blend,
        ULW_ALPHA,
    );

    SelectObject(dc, old_bmp);
    DeleteObject(bmp as _);
    DeleteDC(dc);
}

unsafe fn render_mic_badge(hwnd: HWND) {
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    if dc.is_null() {
        return;
    }
    let Some((bmp, bits)) = create_dib_32(dc, BADGE_W, BADGE_H) else {
        DeleteDC(dc);
        return;
    };
    let old_bmp = SelectObject(dc, bmp as _);
    let buf = std::slice::from_raw_parts_mut(bits, (BADGE_W * BADGE_H * 4) as usize);

    let tokens = mono_core::theme::ThemeConfig::load().tokens();
    let cx = (BADGE_W as f32 - 1.0) * 0.5;
    let cy = (BADGE_H as f32 - 1.0) * 0.5;
    let hw = BADGE_W as f32 * 0.5 - 1.0;
    let hh = BADGE_H as f32 * 0.5 - 1.0;

    for y in 0..BADGE_H {
        for x in 0..BADGE_W {
            let px = x as f32;
            let py = y as f32;
            let d = sd_rounded_rect(px, py, cx, cy, hw, hh, tokens.radius_card);
            if d > 0.75 {
                continue;
            }
            let cov = (0.75 - d).clamp(0.0, 1.0);
            let is_border = d > -1.2;
            let (mut r, mut g, mut b, base_a) = if is_border {
                (
                    tokens.border_strong.r() as f32,
                    tokens.border_strong.g() as f32,
                    tokens.border_strong.b() as f32,
                    0.96_f32,
                )
            } else {
                (
                    tokens.surface.r() as f32,
                    tokens.surface.g() as f32,
                    tokens.surface.b() as f32,
                    0.94_f32,
                )
            };

            // Semantic danger dot on left
            let dot_d = ((px - 14.0).powi(2) + (py - cy).powi(2)).sqrt() - 3.5;
            if dot_d <= 0.6 {
                let dc_cov = (0.6 - dot_d).clamp(0.0, 1.0);
                r = r * (1.0 - dc_cov) + tokens.danger.r() as f32 * dc_cov;
                g = g * (1.0 - dc_cov) + tokens.danger.g() as f32 * dc_cov;
                b = b * (1.0 - dc_cov) + tokens.danger.b() as f32 * dc_cov;
            }

            let out_a = (base_a * cov).clamp(0.0, 1.0);
            let idx = ((y * BADGE_W + x) * 4) as usize;
            buf[idx] = (b * out_a) as u8;
            buf[idx + 1] = (g * out_a) as u8;
            buf[idx + 2] = (r * out_a) as u8;
            buf[idx + 3] = (out_a * 255.0) as u8;
        }
    }

    let font = create_ui_font(12, 700, "Consolas");
    blend_text_layer(
        buf,
        BADGE_W,
        BADGE_H,
        "MIC OFF",
        RECT {
            left: 22,
            top: 2,
            right: BADGE_W - 8,
            bottom: BADGE_H - 2,
        },
        font,
        [tokens.text.r(), tokens.text.g(), tokens.text.b()],
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        1.0,
    );
    DeleteObject(font as _);

    let pt_src = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: BADGE_W,
        cy: BADGE_H,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        std::ptr::null_mut(),
        std::ptr::null(),
        &size,
        dc,
        &pt_src,
        0,
        &blend,
        ULW_ALPHA,
    );

    SelectObject(dc, old_bmp);
    DeleteObject(bmp as _);
    DeleteDC(dc);
}

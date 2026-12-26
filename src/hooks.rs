use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

use eframe::egui;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, VK_CONTROL, VK_MENU,
    VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, PostThreadMessageW, RegisterClassW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, HHOOK, HWND_MESSAGE, MSG, MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_APP, WM_HOTKEY,
    WM_MOUSEWHEEL, WM_QUIT, WNDCLASSW,
};

use crate::audio::{AudioCmd, AudioShared, UiEvent};
use crate::i18n::Lang;
use crate::model::WheelModifier;
use crate::win_api::{to_wide, wake_hidden_hwnd};

const HK_MIXER: i32 = 1;
const HK_SWITCH_OUTPUT: i32 = 2;
const HK_MIC_MUTE: i32 = 3;

const WM_APP_RELOAD_HOTKEYS: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;

struct HookCtx {
    shared: Arc<AudioShared>,
    cmd_tx: Sender<AudioCmd>,
    egui_ctx: egui::Context,
    mouse_hook: std::sync::atomic::AtomicIsize,
}

static HOOK_CTX: OnceLock<HookCtx> = OnceLock::new();

pub fn spawn_hooks(
    shared: Arc<AudioShared>,
    cmd_tx: Sender<AudioCmd>,
    egui_ctx: egui::Context,
) {
    let _ = HOOK_CTX.get_or_init(|| HookCtx {
        shared: shared.clone(),
        cmd_tx,
        egui_ctx,
        mouse_hook: std::sync::atomic::AtomicIsize::new(0),
    });
    let shared_for_mouse = shared.clone();

    std::thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls_name = to_wide("MonomixHookMsgWindow");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(hook_wnd_proc),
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

        let title = to_wide("monomix_hooks");
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        shared.hook_hwnd.store(hwnd as isize, Ordering::Relaxed);
        register_hotkeys(hwnd, &shared);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if shared.stop.load(Ordering::Relaxed) {
                break;
            }
        }

        let _ = UnregisterHotKey(hwnd, HK_MIXER);
        let _ = UnregisterHotKey(hwnd, HK_SWITCH_OUTPUT);
        let _ = UnregisterHotKey(hwnd, HK_MIC_MUTE);
        shared.hook_hwnd.store(0, Ordering::Relaxed);
    });

    // Dedicated pure WH_MOUSE_LL thread: never performs cross-thread UI/ShowWindow calls,
    // preventing LowLevelHooksTimeout stalls or silent unhooking during fullscreen switches.
    let shared_mouse = shared_for_mouse;
    std::thread::spawn(move || unsafe {
        let tid = GetCurrentThreadId();
        shared_mouse.mouse_hook_tid.store(tid, Ordering::SeqCst);
        let hinst = GetModuleHandleW(std::ptr::null());
        let hhook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), hinst, 0);
        if let Some(hctx) = HOOK_CTX.get() {
            hctx.mouse_hook.store(hhook as isize, Ordering::Relaxed);
        }
        if !hhook.is_null() {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                if shared_mouse.stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            let _ = UnhookWindowsHookEx(hhook);
        }
        shared_mouse.mouse_hook_tid.store(0, Ordering::SeqCst);
    });
}

pub fn reload_hotkeys(shared: &AudioShared) {
    let hwnd = shared.hook_hwnd.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_APP_RELOAD_HOTKEYS, 0, 0);
        }
    }
}

pub fn shutdown_hooks(shared: &AudioShared) {
    let hwnd = shared.hook_hwnd.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_APP_SHUTDOWN, 0, 0);
        }
    }
    let mtid = shared.mouse_hook_tid.load(Ordering::SeqCst);
    if mtid != 0 {
        unsafe {
            let _ = PostThreadMessageW(mtid, WM_QUIT, 0, 0);
        }
    }
}

unsafe fn register_hotkeys(hwnd: HWND, shared: &AudioShared) {
    let _ = UnregisterHotKey(hwnd, HK_MIXER);
    let _ = UnregisterHotKey(hwnd, HK_SWITCH_OUTPUT);
    let _ = UnregisterHotKey(hwnd, HK_MIC_MUTE);

    let (hk_mix, hk_sw, hk_mic, lang) = shared
        .settings
        .lock()
        .map(|s| (s.hotkey_mixer, s.hotkey_switch_output, s.hotkey_mic_mute, s.lang))
        .unwrap_or((
            crate::model::HotkeyBinding::CtrlAltA,
            crate::model::HotkeyBinding::CtrlAltS,
            crate::model::HotkeyBinding::CtrlAltM,
            Lang::default(),
        ));

    let mut errors = Vec::new();
    for (id, binding, name) in [
        (HK_MIXER, hk_mix, lang.pick("Микшер", "Mixer")),
        (HK_SWITCH_OUTPUT, hk_sw, lang.pick("Свитч вывода", "Output switch")),
        (HK_MIC_MUTE, hk_mic, lang.pick("Мут микрофона", "Mic mute")),
    ] {
        if let Some((mods, vk)) = binding.win32_mods_vk() {
            if RegisterHotKey(hwnd, id, mods | MOD_NOREPEAT, vk) == 0 {
                errors.push(format!(
                    "{}: {} {}",
                    name,
                    binding.label_lang(lang),
                    lang.pick("занят", "in use")
                ));
            }
        }
    }

    if let Ok(mut err_lock) = shared.hotkey_errors.lock() {
        *err_lock = errors;
    }
}

unsafe extern "system" fn hook_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(hctx) = HOOK_CTX.get() {
        match msg {
            WM_HOTKEY => {
                match wparam as i32 {
                    HK_MIXER => {
                        let main_hwnd = hctx.shared.main_hwnd.load(Ordering::Relaxed);
                        hctx.shared
                            .push_event(UiEvent::TogglePopup { from_hotkey: true });
                        wake_hidden_hwnd(main_hwnd);
                        hctx.egui_ctx.request_repaint();
                    }
                    HK_SWITCH_OUTPUT => {
                        let _ = hctx
                            .cmd_tx
                            .send(AudioCmd::CyclePlaybackDevice { from_hotkey: true });
                    }
                    HK_MIC_MUTE => {
                        let _ = hctx
                            .cmd_tx
                            .send(AudioCmd::ToggleMicMute { from_hotkey: true });
                    }
                    _ => {}
                }
                return 0;
            }
            WM_APP_RELOAD_HOTKEYS => {
                register_hotkeys(hwnd, &hctx.shared);
                if hctx.shared.visible.load(Ordering::Relaxed) {
                    hctx.egui_ctx.request_repaint();
                }
                return 0;
            }
            WM_APP_SHUTDOWN => {
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[inline]
unsafe fn is_key_down(vk: u16) -> bool {
    (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0
}

unsafe extern "system" fn mouse_ll_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode >= 0 && wparam as u32 == WM_MOUSEWHEEL {
        if let Some(hctx) = HOOK_CTX.get() {
            if hctx.shared.wheel_enabled_fast.load(Ordering::Relaxed) {
                let mod_code = hctx.shared.wheel_mod_fast.load(Ordering::Relaxed);
                let alt = is_key_down(VK_MENU);
                let ctrl = is_key_down(VK_CONTROL);
                let shift = is_key_down(VK_SHIFT);

                let matched = if mod_code == WheelModifier::Alt as u8 {
                    alt && !ctrl && !shift
                } else if mod_code == WheelModifier::CtrlAlt as u8 {
                    alt && ctrl && !shift
                } else {
                    alt && shift && !ctrl
                };

                if matched {
                    let info = &*(lparam as *const MSLLHOOKSTRUCT);
                    let raw_delta = ((info.mouseData >> 16) & 0xFFFF) as u16 as i16;
                    if raw_delta != 0 {
                        let step_pct = hctx.shared.wheel_step_fast.load(Ordering::Relaxed).max(1);
                        let dir = if raw_delta > 0 { 1.0 } else { -1.0 };
                        let delta = (step_pct as f32 / 100.0) * dir;
                        let _ = hctx.cmd_tx.send(AudioCmd::AdjustForegroundApp { delta });
                        return 1; // Consume scroll so foreground app doesn't scroll
                    }
                }
            }
        }
    }

    let hook = HOOK_CTX
        .get()
        .map(|h| h.mouse_hook.load(Ordering::Relaxed) as HHOOK)
        .unwrap_or(std::ptr::null_mut());
    CallNextHookEx(hook, ncode, wparam, lparam)
}

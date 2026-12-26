use std::path::Path;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows_sys::Win32::System::Threading::{
    OpenMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

pub use mono_core::win::{
    active_monitor_for_hotkey, apply_dwm_style_for_theme, atomic_write, get_foreground_hwnd,
    get_system_dpi, hide_hwnd, hide_window_and_restore_focus, is_monitor_in_fullscreen,
    is_window_visible, park_hwnd_offscreen, position_hwnd_on_cursor_monitor,
    resolve_real_window_pid, set_hwnd_topmost, show_window_fullscreen_aware, to_wide,
    truncate_utf8, wake_hidden_hwnd, MonitorTarget, RevealOptions, WindowAnchor,
};

const MUTEX_NAME: &str = "Local\\MonomixSingleInstanceMutex";
const SHOW_EVENT_NAME: &str = "Local\\MonomixShowWindowEvent";

pub fn should_hide_tray() -> bool {
    if std::env::args().any(|a| a == "--no-tray") {
        return true;
    }
    unsafe {
        let name = to_wide("Local\\monohub_hide_child_trays");
        let h = OpenMutexW(0x0010_0000, 0, name.as_ptr());
        if !h.is_null() {
            let _ = CloseHandle(h);
            true
        } else {
            false
        }
    }
}

pub struct SingleInstanceGuard(mono_core::win::SingleInstanceGuard);

impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        mono_core::win::SingleInstanceGuard::acquire(MUTEX_NAME, SHOW_EVENT_NAME).map(Self)
    }

    pub fn wait_show_until_stopped(&self) -> bool {
        self.0.wait_show_until_stopped()
    }

    pub fn signal_waiter(&self) {
        self.0.signal_waiter();
    }
}

pub fn get_process_exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return None;
        }
        let mut path_buf = [0u16; 1024];
        let mut size = path_buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut size);
        CloseHandle(proc_handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let full_path = String::from_utf16_lossy(&path_buf[..size as usize]);
        let exe_name = Path::new(&full_path)
            .file_name()
            .and_then(|s| s.to_str())?
            .to_lowercase();
        Some(exe_name)
    }
}

pub fn get_foreground_pid_and_exe() -> Option<(u32, Option<String>)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        // Unwrap UWP ApplicationFrameWindow hosts to their real child CoreWindow PID
        // so Alt+Wheel controls Xbox / Store / UWP fullscreen app volume directly.
        let pid = resolve_real_window_pid(hwnd as isize)?;
        let exe = get_process_exe_name(pid);
        Some((pid, exe))
    }
}

pub fn build_tone_wav(freq_a: f32, freq_b: f32) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 44100;
    const DURATION_SECS: f32 = 0.22;
    let num_samples = (SAMPLE_RATE as f32 * DURATION_SECS) as usize;
    let data_bytes = (num_samples * 2) as u32;
    let file_size = 36 + data_bytes;

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    buf.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    let two_pi = std::f32::consts::TAU;
    for i in 0..num_samples {
        let t = i as f32 / SAMPLE_RATE as f32;
        let env1 = if t < 0.006 { t / 0.006 } else { (-16.0 * (t - 0.006)).exp() };
        let s1 = (two_pi * freq_a * t).sin() * env1 * 0.26;
        let s2 = if t >= 0.075 {
            let dt = t - 0.075;
            let env2 = if dt < 0.006 { dt / 0.006 } else { (-16.0 * (dt - 0.006)).exp() };
            (two_pi * freq_b * dt).sin() * env2 * 0.28
        } else {
            0.0
        };
        let sample = ((s1 + s2).clamp(-0.95, 0.95) * i16::MAX as f32) as i16;
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    buf
}

pub fn play_wav(wav: &'static [u8]) {
    if wav.is_empty() {
        return;
    }
    unsafe {
        let _ = PlaySoundW(
            wav.as_ptr() as *const u16,
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

pub fn stop_wav() {
    unsafe {
        let _ = PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
}

const APP_VAL: &str = "Monomix";

pub fn is_autostart_enabled() -> bool {
    mono_core::win::is_autostart_enabled(APP_VAL)
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    mono_core::win::set_autostart(APP_VAL, enable)
}

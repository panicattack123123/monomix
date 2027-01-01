use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui;
use windows::core::{Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

use crate::i18n::Lang;
use crate::model::{
    friendly_app_name_lang, AppSessionInfo, AudioDeviceInfo, AudioSnapshot, MixSettings,
};
use crate::osd::{OsdHandle, OsdPayload};
use crate::win_api::{
    build_tone_wav, get_foreground_pid_and_exe, get_process_exe_name, play_wav, stop_wav, to_wide,
};

static TONE_SWITCH: OnceLock<Vec<u8>> = OnceLock::new();
static TONE_MUTE: OnceLock<Vec<u8>> = OnceLock::new();
static TONE_UNMUTE: OnceLock<Vec<u8>> = OnceLock::new();

#[derive(Debug, Clone, Copy)]
pub enum UiEvent {
    ShowPopup { from_hotkey: bool },
    TogglePopup { from_hotkey: bool },
}

#[derive(Debug, Clone)]
pub enum AudioCmd {
    SetMasterVolume(f32),
    ToggleMasterMute,
    SetMicVolume(f32),
    ToggleMicMute { from_hotkey: bool },
    SetAppVolume { key: String, volume: f32 },
    ToggleAppMute { key: String },
    AdjustForegroundApp { delta: f32 },
    SetDefaultPlayback(String),
    SetDefaultCapture(String),
    CyclePlaybackDevice { from_hotkey: bool },
    Shutdown,
}

pub struct AudioShared {
    pub settings: Mutex<MixSettings>,
    pub snapshot: Mutex<AudioSnapshot>,
    pub dirty: AtomicBool,
    pub stop: AtomicBool,
    pub audio_shutdown_done: AtomicBool,
    pub visible: AtomicBool,
    pub pinned: AtomicBool,
    pub main_hwnd: AtomicIsize,
    pub hook_hwnd: AtomicIsize,
    pub mouse_hook_tid: AtomicU32,
    pub wheel_enabled_fast: AtomicBool,
    pub wheel_mod_fast: AtomicU8,
    pub wheel_step_fast: AtomicU8,
    pub hotkey_errors: Mutex<Vec<String>>,
    pub ui_events: Mutex<Vec<UiEvent>>,
}

impl AudioShared {
    pub fn new(settings: MixSettings, start_visible: bool) -> Arc<Self> {
        let w_en = settings.wheel_enabled;
        let w_mod = settings.wheel_modifier as u8;
        let w_step = settings.wheel_step_pct;
        Arc::new(Self {
            settings: Mutex::new(settings),
            snapshot: Mutex::new(AudioSnapshot::default()),
            dirty: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            audio_shutdown_done: AtomicBool::new(false),
            visible: AtomicBool::new(start_visible),
            pinned: AtomicBool::new(false),
            main_hwnd: AtomicIsize::new(0),
            hook_hwnd: AtomicIsize::new(0),
            mouse_hook_tid: AtomicU32::new(0),
            wheel_enabled_fast: AtomicBool::new(w_en),
            wheel_mod_fast: AtomicU8::new(w_mod),
            wheel_step_fast: AtomicU8::new(w_step),
            hotkey_errors: Mutex::new(Vec::new()),
            ui_events: Mutex::new(Vec::new()),
        })
    }

    pub fn sync_fast_hook_flags(&self) {
        if let Ok(s) = self.settings.lock() {
            self.wheel_enabled_fast.store(s.wheel_enabled, Ordering::Relaxed);
            self.wheel_mod_fast.store(s.wheel_modifier as u8, Ordering::Relaxed);
            self.wheel_step_fast.store(s.wheel_step_pct, Ordering::Relaxed);
        }
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn save_if_dirty(&self) {
        if self.dirty.swap(false, Ordering::Relaxed) {
            if let Ok(s) = self.settings.lock() {
                if s.save().is_err() {
                    self.dirty.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    pub fn push_event(&self, ev: UiEvent) {
        if let Ok(mut q) = self.ui_events.lock() {
            q.push(ev);
        }
    }

    pub fn drain_events(&self) -> Vec<UiEvent> {
        if let Ok(mut q) = self.ui_events.lock() {
            std::mem::take(&mut *q)
        } else {
            Vec::new()
        }
    }
}

struct LiveSessionHandle {
    pid: u32,
    key: String,
    instance_id: Option<String>,
    is_system: bool,
    vol: ISimpleAudioVolume,
    meter: Option<IAudioMeterInformation>,
}

// Grouping by executable is a UI convenience, not an audio-session identity.
// Store both the original level and its exact WASAPI handle, including sessions
// on a previous endpoint so switching output cannot strand them ducked.
struct DuckVolumes<T> {
    entries: HashMap<String, (f32, T)>,
}
impl<T> DuckVolumes<T> {
    fn new() -> Self { Self { entries: HashMap::new() } }
    fn original(&self, id: Option<&str>) -> Option<f32> {
        self.entries.get(id?).map(|(volume, _)| *volume)
    }
    fn remember(&mut self, id: &str, volume: f32, handle: T) -> f32 {
        self.entries.entry(id.to_owned()).or_insert((volume, handle)).0
    }
    fn set_volume(&mut self, id: Option<&str>, volume: f32, multiplier: f32) -> f32 {
        if let Some(entry) = id.and_then(|id| self.entries.get_mut(id)) {
            entry.0 = volume;
            (volume * multiplier).clamp(0.0, 1.0)
        } else {
            volume
        }
    }
}

struct DuckState {
    last_voice_at: Option<Instant>,
    last_tick: Option<Instant>,
    mult: f32,
    pre_duck_vols: DuckVolumes<ISimpleAudioVolume>,
}

impl Default for DuckState {
    fn default() -> Self {
        Self {
            last_voice_at: None,
            last_tick: None,
            mult: 1.0,
            pre_duck_vols: DuckVolumes::new(),
        }
    }
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct AudioShutdownGuard(Arc<AudioShared>);

impl Drop for AudioShutdownGuard {
    fn drop(&mut self) {
        stop_wav();
        self.0.audio_shutdown_done.store(true, Ordering::Release);
    }
}

pub fn spawn_audio_engine(
    shared: Arc<AudioShared>,
    osd: OsdHandle,
    egui_ctx: egui::Context,
) -> Sender<AudioCmd> {
    let (tx, rx) = mpsc::channel::<AudioCmd>();

    std::thread::spawn(move || {
        let _shutdown_guard = AudioShutdownGuard(shared.clone());
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let _com_guard = ComGuard(com_ok);
        run_audio_loop(shared, osd, egui_ctx, rx);
    });

    tx
}

fn run_audio_loop(
    shared: Arc<AudioShared>,
    osd: OsdHandle,
    egui_ctx: egui::Context,
    rx: Receiver<AudioCmd>,
) {
    let tone_switch: &'static [u8] = TONE_SWITCH.get_or_init(|| build_tone_wav(660.0, 987.7));
    let tone_mute: &'static [u8] = TONE_MUTE.get_or_init(|| build_tone_wav(480.0, 340.0));
    let tone_unmute: &'static [u8] = TONE_UNMUTE.get_or_init(|| build_tone_wav(523.25, 783.99));

    let mut duck = DuckState::default();
    let mut last_device_scan: Option<Instant> = None;
    let mut cached_playback_devs: Vec<AudioDeviceInfo> = Vec::new();
    let mut cached_capture_devs: Vec<AudioDeviceInfo> = Vec::new();
    let mut last_save = Instant::now();

    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }

        // Process all pending commands immediately
        let mut quit_now = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, AudioCmd::Shutdown) {
                quit_now = true;
                break;
            }
            handle_cmd(
                cmd,
                &shared,
                &osd,
                &mut duck,
                &mut last_device_scan,
                tone_switch,
                tone_mute,
                tone_unmute,
            );
        }
        if quit_now {
            break;
        }

        let settings = shared
            .settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        // Rescan device list every ~1.2s (or immediately on startup / switch)
        let force_dev_scan = last_device_scan
            .map(|t| t.elapsed() >= Duration::from_millis(1200))
            .unwrap_or(true);
        let snap = unsafe {
            poll_wasapi_and_tick(
                &settings,
                &mut duck,
                force_dev_scan,
                &mut cached_playback_devs,
                &mut cached_capture_devs,
                &mut last_device_scan,
            )
        };

        // Update corner mic-muted badge
        let show_badge = settings.mic_muted_badge && snap.has_mic && snap.mic_muted;
        osd.set_mic_muted_badge(show_badge);

        if let Ok(mut s) = shared.snapshot.lock() {
            *s = snap;
        }

        if shared.visible.load(Ordering::Relaxed) {
            egui_ctx.request_repaint();
        }

        if last_save.elapsed() >= Duration::from_secs(2) {
            last_save = Instant::now();
            shared.save_if_dirty();
        }

        let wait_ms = if shared.visible.load(Ordering::Relaxed) {
            45
        } else if settings.ducking_enabled {
            if duck.mult < 0.995 {
                80
            } else {
                200
            }
        } else if settings.mic_muted_badge || settings.volume_memory_enabled {
            500
        } else {
            1500
        };
        match rx.recv_timeout(Duration::from_millis(wait_ms)) {
            Ok(cmd) => {
                if matches!(cmd, AudioCmd::Shutdown) {
                    break;
                }
                handle_cmd(
                    cmd,
                    &shared,
                    &osd,
                    &mut duck,
                    &mut last_device_scan,
                    tone_switch,
                    tone_mute,
                    tone_unmute,
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break;
            }
        }
    }

    restore_all_ducked(&mut duck);
    stop_wav();
    shared.audio_shutdown_done.store(true, Ordering::Release);
}

fn restore_all_ducked(duck: &mut DuckState) {
    for (_, (orig, handle)) in duck.pre_duck_vols.entries.drain() {
        if orig.is_finite() {
            unsafe { let _ = handle.SetMasterVolume(orig.clamp(0.0, 1.0), std::ptr::null()); }
        }
    }
    duck.mult = 1.0;
    duck.last_voice_at = None;
}

unsafe fn enumerate_devices(
    data_flow: windows::Win32::Media::Audio::EDataFlow,
    default_id: &str,
    lang: Lang,
) -> Vec<AudioDeviceInfo> {
    let mut list = Vec::new();
    let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
        return list;
    };
    let Ok(col) = en.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE) else {
        return list;
    };
    let count = col.GetCount().unwrap_or(0);
    for i in 0..count {
        if let Ok(dev) = col.Item(i) {
            let id = device_id(&dev).unwrap_or_default();
            let name = device_friendly_name(&dev).unwrap_or_else(|| {
                format!("{} {}", lang.pick("Устройство", "Device"), i + 1)
            });
            if !id.is_empty() {
                list.push(AudioDeviceInfo {
                    is_default: id == default_id,
                    id,
                    name,
                });
            }
        }
    }
    list
}

unsafe fn device_id(dev: &IMMDevice) -> Option<String> {
    let pw = dev.GetId().ok()?;
    let s = pw.to_string().ok();
    CoTaskMemFree(Some(pw.as_ptr() as *const _));
    s
}

unsafe fn device_friendly_name(dev: &IMMDevice) -> Option<String> {
    let store = dev.OpenPropertyStore(STGM_READ).ok()?;
    let val = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
    let name = val.to_string();
    if name.trim().is_empty() {
        None
    } else {
        Some(name)
    }
}

unsafe fn enumerate_render_sessions() -> windows::core::Result<Vec<LiveSessionHandle>> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
    let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
    let enum_sess = mgr.GetSessionEnumerator()?;
    let count = enum_sess.GetCount()?;

    let mut out = Vec::new();
    for i in 0..count {
        let Ok(ctrl) = enum_sess.GetSession(i) else {
            continue;
        };
        let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
            continue;
        };
        let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() else {
            continue;
        };
        let meter = ctrl.cast::<IAudioMeterInformation>().ok();
        let is_system = ctrl2.IsSystemSoundsSession() == HRESULT(0);
        let pid = ctrl2.GetProcessId().unwrap_or(0);

        let key = if is_system {
            "__system__".to_string()
        } else {
            get_process_exe_name(pid).unwrap_or_else(|| format!("pid_{}", pid))
        };

        if !is_system && (key == "monomix.exe" || key == "audiodg.exe") {
            continue;
        }

        let instance_id = ctrl2.GetSessionInstanceIdentifier().ok().and_then(|id| {
            if id.is_null() { return None; }
            let value = id.to_string().ok();
            CoTaskMemFree(Some(id.as_ptr() as *const _));
            value.filter(|v| !v.is_empty())
        });
        out.push(LiveSessionHandle {
            pid,
            key,
            instance_id,
            is_system,
            vol,
            meter,
        });
    }
    Ok(out)
}

unsafe fn poll_wasapi_and_tick(
    settings: &MixSettings,
    duck: &mut DuckState,
    force_dev_scan: bool,
    cached_playback_devs: &mut Vec<AudioDeviceInfo>,
    cached_capture_devs: &mut Vec<AudioDeviceInfo>,
    last_dev_scan: &mut Option<Instant>,
) -> AudioSnapshot {
    let mut snap = AudioSnapshot::default();

    let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
        return snap;
    };

    // Master playback endpoint
    if let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eConsole) {
        snap.master_id = device_id(&dev).unwrap_or_default();
        snap.master_name = device_friendly_name(&dev)
            .unwrap_or_else(|| settings.lang.pick("Динамики", "Speakers").to_string());
        if let Ok(ep) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
            snap.master_volume = ep.GetMasterVolumeLevelScalar().unwrap_or(1.0);
            snap.master_muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        }
        if let Ok(meter) = dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) {
            snap.master_peak = meter.GetPeakValue().unwrap_or(0.0);
        }
    }

    // Default mic capture endpoint
    if let Ok(mic_dev) = en.GetDefaultAudioEndpoint(eCapture, eCommunications)
        .or_else(|_| en.GetDefaultAudioEndpoint(eCapture, eConsole))
    {
        snap.has_mic = true;
        snap.mic_id = device_id(&mic_dev).unwrap_or_default();
        snap.mic_name = device_friendly_name(&mic_dev)
            .unwrap_or_else(|| settings.lang.pick("Микрофон", "Microphone").to_string());
        if let Ok(ep) = mic_dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
            snap.mic_volume = ep.GetMasterVolumeLevelScalar().unwrap_or(1.0);
            snap.mic_muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        }
        if let Ok(meter) = mic_dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) {
            snap.mic_peak = meter.GetPeakValue().unwrap_or(0.0);
        }
    }

    if force_dev_scan || cached_playback_devs.is_empty() {
        *cached_playback_devs = enumerate_devices(eRender, &snap.master_id, settings.lang);
        *cached_capture_devs = enumerate_devices(eCapture, &snap.mic_id, settings.lang);
        *last_dev_scan = Some(Instant::now());
    } else {
        for d in cached_playback_devs.iter_mut() {
            d.is_default = d.id == snap.master_id;
        }
        for d in cached_capture_devs.iter_mut() {
            d.is_default = d.id == snap.mic_id;
        }
    }
    snap.playback_devices = cached_playback_devs.clone();
    snap.capture_devices = cached_capture_devs.clone();

    // Sessions & peaks
    let live = enumerate_render_sessions().unwrap_or_default();

    struct Agg {
        display_name: String,
        vol: f32,
        muted: bool,
        peak: f32,
        is_system: bool,
        is_ducked: bool,
    }
    let mut grouped: BTreeMap<String, Agg> = BTreeMap::new();
    let mut voice_peak = 0.0_f32;

    for s in &live {
        let cur_vol = s.vol.GetMasterVolume().unwrap_or(1.0);
        let cur_mute = s.vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        let cur_peak = s
            .meter
            .as_ref()
            .and_then(|m| m.GetPeakValue().ok())
            .unwrap_or(0.0);

        if settings.voice_apps.contains(&s.key) && !cur_mute {
            voice_peak = voice_peak.max(cur_peak);
        }

        let entry = grouped.entry(s.key.clone()).or_insert_with(|| Agg {
            display_name: friendly_app_name_lang(&s.key, settings.lang),
            vol: cur_vol,
            muted: cur_mute,
            peak: 0.0,
            is_system: s.is_system,
            is_ducked: false,
        });
        entry.peak = entry.peak.max(cur_peak);
        entry.vol = cur_vol;
        entry.muted = entry.muted && cur_mute;
    }

    snap.voice_peak = voice_peak;

    // Auto-ducking logic
    let target_mult = if settings.ducking_enabled {
        if voice_peak >= settings.ducking_threshold {
            duck.last_voice_at = Some(Instant::now());
        }
        let hold_active = duck
            .last_voice_at
            .map(|t| t.elapsed() < Duration::from_millis(settings.ducking_hold_ms))
            .unwrap_or(false);
        if hold_active {
            (settings.ducking_level_pct as f32 / 100.0).clamp(0.05, 0.95)
        } else {
            1.0
        }
    } else {
        1.0
    };

    let now = Instant::now();
    let dt = duck
        .last_tick
        .map(|t| now.saturating_duration_since(t).as_secs_f32().clamp(0.005, 0.5))
        .unwrap_or(0.045);
    duck.last_tick = Some(now);

    if !settings.ducking_enabled && !duck.pre_duck_vols.entries.is_empty() {
        restore_all_ducked(duck);
    } else if settings.ducking_enabled {
        if target_mult < duck.mult {
            // Fast smooth attack scaled by elapsed dt (~250ms full drop)
            duck.mult = (duck.mult - 3.0 * dt).max(target_mult);
        } else if target_mult > duck.mult {
            // Smooth gentle release scaled by elapsed dt (~580ms full recovery)
            duck.mult = (duck.mult + 1.3 * dt).min(target_mult);
        }

        if duck.mult < 0.995 {
            snap.ducking_active = true;
            for s in &live {
                let Some(id) = s.instance_id.as_deref() else { continue; };
                if s.is_system
                    || settings.voice_apps.contains(&s.key)
                    || settings.duck_excluded_apps.contains(&s.key)
                {
                    if let Some((orig, handle)) = duck.pre_duck_vols.entries.remove(id) {
                        let _ = handle.SetMasterVolume(orig, std::ptr::null());
                    }
                    continue;
                }
                let orig = match duck.pre_duck_vols.original(Some(id)) {
                    Some(v) => v,
                    None => {
                        let Ok(v) = s.vol.GetMasterVolume() else { continue; };
                        if !v.is_finite() { continue; }
                        duck.pre_duck_vols.remember(id, v, s.vol.clone())
                    }
                };
                let desired = (orig * duck.mult).clamp(0.0, 1.0);
                let _ = s.vol.SetMasterVolume(desired, std::ptr::null());
                if let Some(g) = grouped.get_mut(&s.key) {
                    g.vol = orig;
                    g.is_ducked = true;
                }
            }
        } else if !duck.pre_duck_vols.entries.is_empty() {
            restore_all_ducked(duck);
        }
    }

    // Volume memory enforcement (skip if currently ducked)
    if settings.volume_memory_enabled && !snap.ducking_active {
        for s in &live {
            if let Some(&saved) = settings.saved_volumes.get(&s.key) {
                let cur = s.vol.GetMasterVolume().unwrap_or(saved);
                if (cur - saved).abs() > 0.025 {
                    let _ = s.vol.SetMasterVolume(saved.clamp(0.0, 1.0), std::ptr::null());
                    if let Some(g) = grouped.get_mut(&s.key) {
                        g.vol = saved;
                    }
                }
            }
        }
    }

    let mut sessions_vec: Vec<AppSessionInfo> = grouped
        .into_iter()
        .map(|(key, a)| AppSessionInfo {
            is_ducked: snap.ducking_active && a.is_ducked,
            key,
            display_name: a.display_name,
            volume: a.vol,
            muted: a.muted,
            peak: a.peak,
            is_system: a.is_system,
        })
        .collect();

    // Stable deterministic sort: apps alphabetically, system sounds last (prevents rows jumping on audio gaps)
    sessions_vec.sort_by(|a, b| {
        a.is_system
            .cmp(&b.is_system)
            .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });

    snap.sessions = sessions_vec;
    snap
}

fn handle_cmd(
    cmd: AudioCmd,
    shared: &Arc<AudioShared>,
    osd: &OsdHandle,
    duck: &mut DuckState,
    last_device_scan: &mut Option<Instant>,
    tone_switch: &'static [u8],
    tone_mute: &'static [u8],
    tone_unmute: &'static [u8],
) {
    let settings = shared
        .settings
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();

    unsafe {
        match cmd {
            AudioCmd::SetMasterVolume(vol) => {
                let clamped = vol.clamp(0.0, 1.0);
                if let Ok(ep) = get_default_endpoint_vol(eRender, eConsole) {
                    let _ = ep.SetMasterVolumeLevelScalar(clamped, std::ptr::null());
                    if clamped > 0.0 {
                        let _ = ep.SetMute(false, std::ptr::null());
                    }
                }
            }
            AudioCmd::ToggleMasterMute => {
                if let Ok(ep) = get_default_endpoint_vol(eRender, eConsole) {
                    let muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                    let _ = ep.SetMute(!muted, std::ptr::null());
                }
            }
            AudioCmd::SetMicVolume(vol) => {
                let clamped = vol.clamp(0.0, 1.0);
                if let Ok(ep) = get_default_endpoint_vol(eCapture, eCommunications)
                    .or_else(|_| get_default_endpoint_vol(eCapture, eConsole))
                {
                    let _ = ep.SetMasterVolumeLevelScalar(clamped, std::ptr::null());
                }
            }
            AudioCmd::ToggleMicMute { from_hotkey } => {
                if let Ok(ep) = get_default_endpoint_vol(eCapture, eCommunications)
                    .or_else(|_| get_default_endpoint_vol(eCapture, eConsole))
                {
                    let was_muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                    let next_muted = !was_muted;
                    let _ = ep.SetMute(next_muted, std::ptr::null());
                    osd.set_mic_muted_badge(settings.mic_muted_badge && next_muted);
                    if from_hotkey && settings.osd_enabled {
                        osd.show(OsdPayload::Notice {
                            title: if next_muted {
                                settings
                                    .lang
                                    .pick("Микрофон выключен", "Microphone muted")
                                    .to_string()
                            } else {
                                settings
                                    .lang
                                    .pick("Микрофон включён", "Microphone unmuted")
                                    .to_string()
                            },
                            subtitle: if next_muted {
                                settings.lang.pick("MUTE активен", "MUTE active").to_string()
                            } else {
                                settings.lang.pick("Запись активна", "Input active").to_string()
                            },
                            accent_muted: next_muted,
                        });
                    }
                    if from_hotkey && settings.sound_feedback {
                        play_wav(if next_muted { tone_mute } else { tone_unmute });
                    }
                }
            }
            AudioCmd::SetAppVolume { key, volume } => {
                let clamped = volume.clamp(0.0, 1.0);
                if let Ok(sessions) = enumerate_render_sessions() {
                    for s in &sessions {
                        if s.key == key {
                            let apply_vol = duck.pre_duck_vols.set_volume(s.instance_id.as_deref(), clamped, duck.mult);
                            let _ = s.vol.SetMasterVolume(apply_vol, std::ptr::null());
                            if clamped > 0.0 {
                                let _ = s.vol.SetMute(false, std::ptr::null());
                            }
                        }
                    }
                }
                if let Ok(mut st) = shared.settings.lock() {
                    if let std::collections::btree_map::Entry::Occupied(mut e) =
                        st.saved_volumes.entry(key)
                    {
                        e.insert(clamped);
                        shared.mark_dirty();
                    }
                }
            }
            AudioCmd::ToggleAppMute { key } => {
                if let Ok(sessions) = enumerate_render_sessions() {
                    let first_muted = sessions
                        .iter()
                        .find(|s| s.key == key)
                        .and_then(|s| s.vol.GetMute().ok())
                        .map(|b| b.as_bool())
                        .unwrap_or(false);
                    let next = !first_muted;
                    for s in &sessions {
                        if s.key == key {
                            let _ = s.vol.SetMute(next, std::ptr::null());
                        }
                    }
                }
            }
            AudioCmd::AdjustForegroundApp { delta } => {
                adjust_foreground_app(delta, shared, osd, duck, &settings);
            }
            AudioCmd::SetDefaultPlayback(id) => {
                // Restore ducked sessions on the previous endpoint before switching
                restore_all_ducked(duck);
                if set_default_audio_endpoint(&id).is_ok() {
                    *last_device_scan = None;
                    let name = if let Ok(mut s) = shared.snapshot.lock() {
                        s.master_id = id.clone();
                        let mut found = None;
                        for d in s.playback_devices.iter_mut() {
                            d.is_default = d.id == id;
                            if d.is_default {
                                found = Some(d.name.clone());
                            }
                        }
                        if let Some(ref n) = found {
                            s.master_name = n.clone();
                        }
                        found
                    } else {
                        None
                    }
                    .unwrap_or_else(|| {
                        settings
                            .lang
                            .pick("Устройство переключено", "Device switched")
                            .to_string()
                    });
                    if settings.osd_enabled {
                        osd.show(OsdPayload::Notice {
                            title: settings.lang.pick("Вывод звука", "Audio Output").to_string(),
                            subtitle: name,
                            accent_muted: false,
                        });
                    }
                }
            }
            AudioCmd::SetDefaultCapture(id) => {
                if set_default_audio_endpoint(&id).is_ok() {
                    *last_device_scan = None;
                    if let Ok(mut s) = shared.snapshot.lock() {
                        s.mic_id = id.clone();
                        let mut found = None;
                        for d in s.capture_devices.iter_mut() {
                            d.is_default = d.id == id;
                            if d.is_default {
                                found = Some(d.name.clone());
                            }
                        }
                        if let Some(n) = found {
                            s.mic_name = n;
                        }
                    }
                }
            }
            AudioCmd::CyclePlaybackDevice { from_hotkey } => {
                let cur_id = get_default_endpoint_id(eRender, eConsole).unwrap_or_else(|| {
                    shared
                        .snapshot
                        .lock()
                        .map(|s| s.master_id.clone())
                        .unwrap_or_default()
                });
                let live_devs = enumerate_devices(eRender, &cur_id, settings.lang);
                let devices = if !live_devs.is_empty() {
                    live_devs
                } else {
                    shared
                        .snapshot
                        .lock()
                        .map(|s| s.playback_devices.clone())
                        .unwrap_or_default()
                };

                let candidates: Vec<AudioDeviceInfo> = if settings.favorite_outputs.len() >= 2 {
                    let favs: Vec<AudioDeviceInfo> = devices
                        .iter()
                        .filter(|d| settings.favorite_outputs.contains(&d.id))
                        .cloned()
                        .collect();
                    if favs.len() >= 2 { favs } else { devices.clone() }
                } else {
                    devices.clone()
                };

                if candidates.len() >= 2 {
                    let cur_idx = candidates.iter().position(|d| d.id == cur_id).unwrap_or(0);
                    let next_dev = &candidates[(cur_idx + 1) % candidates.len()];
                    // Restore ducked sessions before switching default playback endpoint
                    restore_all_ducked(duck);
                    if set_default_audio_endpoint(&next_dev.id).is_ok() {
                        *last_device_scan = None;
                        if let Ok(mut s) = shared.snapshot.lock() {
                            s.master_id = next_dev.id.clone();
                            s.master_name = next_dev.name.clone();
                            s.playback_devices = devices
                                .into_iter()
                                .map(|mut d| {
                                    d.is_default = d.id == next_dev.id;
                                    d
                                })
                                .collect();
                        }
                        if settings.osd_enabled {
                            osd.show(OsdPayload::Notice {
                                title: settings.lang.pick("Вывод звука", "Audio Output").to_string(),
                                subtitle: next_dev.name.clone(),
                                accent_muted: false,
                            });
                        }
                        if from_hotkey && settings.sound_feedback {
                            play_wav(tone_switch);
                        }
                    }
                }
            }
            AudioCmd::Shutdown => {}
        }
    }
}

unsafe fn adjust_foreground_app(
    delta: f32,
    shared: &Arc<AudioShared>,
    osd: &OsdHandle,
    duck: &mut DuckState,
    settings: &MixSettings,
) {
    let fg = get_foreground_pid_and_exe();
    let sessions = enumerate_render_sessions().unwrap_or_default();

    if let Some((fg_pid, fg_exe)) = fg {
        // Match both the exact foreground PID (covers elevated/protected processes where OpenProcess
        // failed) AND all sibling sessions of the same executable (Chrome/Discord/Electron audio children).
        let matched: Vec<&LiveSessionHandle> = sessions
            .iter()
            .filter(|s| {
                !s.is_system
                    && (s.pid == fg_pid
                        || fg_exe.as_deref().map(|e| s.key == e).unwrap_or(false))
            })
            .collect();

        if !matched.is_empty() {
            let key = matched
                .iter()
                .find(|s| s.pid == fg_pid)
                .unwrap_or(&matched[0])
                .key
                .clone();
            let selected = matched.iter().find(|s| {
                s.meter.as_ref().and_then(|m| m.GetPeakValue().ok()).unwrap_or(0.0) > 0.001
            }).unwrap_or(&matched[0]);
            let base_vol = duck.pre_duck_vols.original(selected.instance_id.as_deref())
                .unwrap_or_else(|| selected.vol.GetMasterVolume().unwrap_or(1.0));
            let new_vol = (base_vol + delta).clamp(0.0, 1.0);

            let mut all_muted = delta <= 0.0;
            for s in &matched {
                let apply_vol = duck.pre_duck_vols.set_volume(s.instance_id.as_deref(), new_vol, duck.mult);
                let _ = s.vol.SetMasterVolume(apply_vol, std::ptr::null());
                if delta > 0.0 {
                    let _ = s.vol.SetMute(false, std::ptr::null());
                } else {
                    all_muted &= s.vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                }
            }

            if let Ok(mut st) = shared.settings.lock() {
                if st.saved_volumes.contains_key(&key) {
                    st.saved_volumes.insert(key.clone(), new_vol);
                    shared.mark_dirty();
                }
            }

            if settings.osd_enabled {
                osd.show(OsdPayload::Volume {
                    title: friendly_app_name_lang(&key, settings.lang),
                    percent: (new_vol * 100.0).round() as u8,
                    muted: all_muted || new_vol <= 0.001,
                });
            }
            return;
        }
    }

    // Fallback to Master volume if foreground app has no active audio session
    if settings.wheel_fallback_master {
        if let Ok(ep) = get_default_endpoint_vol(eRender, eConsole) {
            let cur = ep.GetMasterVolumeLevelScalar().unwrap_or(0.5);
            let next = (cur + delta).clamp(0.0, 1.0);
            let _ = ep.SetMasterVolumeLevelScalar(next, std::ptr::null());
            let mut muted = false;
            if delta > 0.0 {
                let _ = ep.SetMute(false, std::ptr::null());
            } else {
                muted = ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            }
            if settings.osd_enabled {
                osd.show(OsdPayload::Volume {
                    title: settings
                        .lang
                        .pick("Общая громкость", "Master Volume")
                        .to_string(),
                    percent: (next * 100.0).round() as u8,
                    muted: muted || next <= 0.001,
                });
            }
        }
    }
}

unsafe fn get_default_endpoint_id(
    flow: windows::Win32::Media::Audio::EDataFlow,
    role: windows::Win32::Media::Audio::ERole,
) -> Option<String> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let dev = en.GetDefaultAudioEndpoint(flow, role).ok()?;
    device_id(&dev)
}

unsafe fn get_default_endpoint_vol(
    flow: windows::Win32::Media::Audio::EDataFlow,
    role: windows::Win32::Media::Audio::ERole,
) -> windows::core::Result<IAudioEndpointVolume> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let dev = en.GetDefaultAudioEndpoint(flow, role)?;
    dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
}

/// Switches the Windows default audio endpoint across Console, Multimedia, and Communications roles
/// via the undocumented COM `IPolicyConfig` client.
unsafe fn set_default_audio_endpoint(device_id: &str) -> windows::core::Result<()> {
    // CLSID_CPolicyConfigClient: {870af99c-171d-4f9e-af0d-e63df40c2bc9}
    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    // IID_IPolicyConfig: {f8679f50-850a-41cf-9c72-430f290290c8}
    const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

    #[repr(C)]
    struct PolicyConfigVtbl {
        // IUnknown (0..2) + 10 IPolicyConfig methods before SetDefaultEndpoint (index 13)
        base: [*const core::ffi::c_void; 13],
        set_default_endpoint:
            unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, u32) -> HRESULT,
    }

    #[repr(C)]
    struct PolicyConfigObj {
        vtbl: *const PolicyConfigVtbl,
    }

    let unk: windows::core::IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
    let mut raw_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    unk.query(&IID_POLICY_CONFIG, &mut raw_ptr).ok()?;
    if raw_ptr.is_null() {
        return Err(windows::core::Error::from_hresult(HRESULT(-1)));
    }

    let wide = to_wide(device_id);
    let obj = raw_ptr as *mut PolicyConfigObj;
    let set_fn = (*(*obj).vtbl).set_default_endpoint;

    for role in [eConsole.0 as u32, eMultimedia.0 as u32, eCommunications.0 as u32] {
        let hr = set_fn(raw_ptr, PCWSTR(wide.as_ptr()), role);
        if hr.is_err() {
            // Release raw_ptr via IUnknown::Release (vtable[2])
            let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 =
                std::mem::transmute((*(*obj).vtbl).base[2]);
            release(raw_ptr);
            return Err(windows::core::Error::from_hresult(hr));
        }
    }

    let release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 =
        std::mem::transmute((*(*obj).vtbl).base[2]);
    release(raw_ptr);
    Ok(())
}


#[cfg(test)]
mod duck_volume_tests {
    use super::*;
    #[test]
    fn duck_levels_belong_to_individual_sessions() {
        let mut levels = DuckVolumes::new();
        // Two handles may share an executable but always have distinct IDs.
        assert_eq!(levels.remember("same-exe/session-1", 0.2, 1u8), 0.2);
        assert_eq!(levels.remember("same-exe/session-2", 0.8, 2u8), 0.8);
        assert_eq!(levels.remember("same-exe/session-1", 0.01, 3u8), 0.2);
        assert_eq!(levels.original(Some("same-exe/session-2")), Some(0.8));
        assert_eq!(levels.original(None), None);
        let mut restored: Vec<_> = levels.entries.drain().map(|(_, (level, handle))| (handle, level)).collect();
        restored.sort_by_key(|(handle, _)| *handle);
        assert_eq!(restored, vec![(1, 0.2), (2, 0.8)]);
    }
    #[test]
    fn explicit_group_volume_change_updates_each_saved_session() {
        let mut levels = DuckVolumes::new();
        levels.remember("one", 0.2, ());
        levels.remember("two", 0.8, ());
        assert_eq!(levels.set_volume(Some("one"), 0.6, 0.5), 0.3);
        assert_eq!(levels.original(Some("one")), Some(0.6));
        assert_eq!(levels.original(Some("two")), Some(0.8));
        assert_eq!(levels.set_volume(Some("two"), 0.6, 0.5), 0.3);
        assert_eq!(levels.original(Some("two")), Some(0.6));
    }
}

use crate::i18n::Lang;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WheelModifier {
    Alt,
    CtrlAlt,
    ShiftAlt,
}

impl WheelModifier {
    pub const ALL: [WheelModifier; 3] = [
        WheelModifier::Alt,
        WheelModifier::CtrlAlt,
        WheelModifier::ShiftAlt,
    ];

    pub fn label(&self, lang: Lang) -> &'static str {
        match self {
            WheelModifier::Alt => lang.pick("Alt + Колёсико", "Alt + Wheel"),
            WheelModifier::CtrlAlt => lang.pick("Ctrl+Alt + Колёсико", "Ctrl+Alt + Wheel"),
            WheelModifier::ShiftAlt => lang.pick("Shift+Alt + Колёсико", "Shift+Alt + Wheel"),
        }
    }

    pub fn short(&self) -> &'static str {
        match self {
            WheelModifier::Alt => "Alt+Wheel",
            WheelModifier::CtrlAlt => "Ctrl+Alt+Wheel",
            WheelModifier::ShiftAlt => "Shift+Alt+Wheel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HotkeyBinding {
    CtrlAltA,
    CtrlShiftA,
    AltA,
    CtrlAltS,
    CtrlShiftS,
    AltS,
    CtrlAltM,
    CtrlShiftM,
    AltM,
    F9,
    F10,
    None,
}

impl HotkeyBinding {
    pub const MIXER_OPTIONS: [HotkeyBinding; 5] = [
        HotkeyBinding::CtrlAltA,
        HotkeyBinding::CtrlShiftA,
        HotkeyBinding::AltA,
        HotkeyBinding::F9,
        HotkeyBinding::None,
    ];

    pub const SWITCH_OPTIONS: [HotkeyBinding; 5] = [
        HotkeyBinding::CtrlAltS,
        HotkeyBinding::CtrlShiftS,
        HotkeyBinding::AltS,
        HotkeyBinding::F10,
        HotkeyBinding::None,
    ];

    pub const MIC_OPTIONS: [HotkeyBinding; 4] = [
        HotkeyBinding::CtrlAltM,
        HotkeyBinding::CtrlShiftM,
        HotkeyBinding::AltM,
        HotkeyBinding::None,
    ];

    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        self.label_lang(Lang::Ru)
    }

    pub fn label_lang(&self, lang: Lang) -> &'static str {
        match self {
            HotkeyBinding::CtrlAltA => "Ctrl+Alt+A",
            HotkeyBinding::CtrlShiftA => "Ctrl+Shift+A",
            HotkeyBinding::AltA => "Alt+A",
            HotkeyBinding::CtrlAltS => "Ctrl+Alt+S",
            HotkeyBinding::CtrlShiftS => "Ctrl+Shift+S",
            HotkeyBinding::AltS => "Alt+S",
            HotkeyBinding::CtrlAltM => "Ctrl+Alt+M",
            HotkeyBinding::CtrlShiftM => "Ctrl+Shift+M",
            HotkeyBinding::AltM => "Alt+M",
            HotkeyBinding::F9 => "F9",
            HotkeyBinding::F10 => "F10",
            HotkeyBinding::None => lang.pick("Выкл", "Off"),
        }
    }

    pub fn win32_mods_vk(&self) -> Option<(u32, u32)> {
        const MOD_ALT: u32 = 0x0001;
        const MOD_CONTROL: u32 = 0x0002;
        const MOD_SHIFT: u32 = 0x0004;
        const VK_A: u32 = 0x41;
        const VK_M: u32 = 0x4D;
        const VK_S: u32 = 0x53;
        const VK_F9: u32 = 0x78;
        const VK_F10: u32 = 0x79;

        match self {
            HotkeyBinding::CtrlAltA => Some((MOD_CONTROL | MOD_ALT, VK_A)),
            HotkeyBinding::CtrlShiftA => Some((MOD_CONTROL | MOD_SHIFT, VK_A)),
            HotkeyBinding::AltA => Some((MOD_ALT, VK_A)),
            HotkeyBinding::CtrlAltS => Some((MOD_CONTROL | MOD_ALT, VK_S)),
            HotkeyBinding::CtrlShiftS => Some((MOD_CONTROL | MOD_SHIFT, VK_S)),
            HotkeyBinding::AltS => Some((MOD_ALT, VK_S)),
            HotkeyBinding::CtrlAltM => Some((MOD_CONTROL | MOD_ALT, VK_M)),
            HotkeyBinding::CtrlShiftM => Some((MOD_CONTROL | MOD_SHIFT, VK_M)),
            HotkeyBinding::AltM => Some((MOD_ALT, VK_M)),
            HotkeyBinding::F9 => Some((0, VK_F9)),
            HotkeyBinding::F10 => Some((0, VK_F10)),
            HotkeyBinding::None => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_wheel_mod() -> WheelModifier {
    WheelModifier::Alt
}

fn default_step() -> u8 {
    5
}

fn default_hotkey_mixer() -> HotkeyBinding {
    HotkeyBinding::CtrlAltA
}

fn default_hotkey_switch() -> HotkeyBinding {
    HotkeyBinding::CtrlAltS
}

fn default_hotkey_mic() -> HotkeyBinding {
    HotkeyBinding::CtrlAltM
}

fn default_duck_level() -> u8 {
    25
}

fn default_duck_threshold() -> f32 {
    0.025
}

fn default_duck_hold() -> u64 {
    1200
}

fn default_voice_apps() -> BTreeSet<String> {
    [
        "discord.exe",
        "telegram.exe",
        "teamspeak3.exe",
        "ts3client_win64.exe",
        "skype.exe",
        "zoom.exe",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MixSettings {
    #[serde(default = "default_true")]
    pub wheel_enabled: bool,
    #[serde(default = "default_wheel_mod")]
    pub wheel_modifier: WheelModifier,
    #[serde(default = "default_step")]
    pub wheel_step_pct: u8,
    #[serde(default = "default_true")]
    pub wheel_fallback_master: bool,
    #[serde(default = "default_true")]
    pub osd_enabled: bool,
    #[serde(default = "default_true")]
    pub mic_muted_badge: bool,
    #[serde(default = "default_true")]
    pub sound_feedback: bool,
    #[serde(default)]
    pub auto_hide_on_blur: bool,

    #[serde(default = "default_hotkey_mixer")]
    pub hotkey_mixer: HotkeyBinding,
    #[serde(default = "default_hotkey_switch")]
    pub hotkey_switch_output: HotkeyBinding,
    #[serde(default = "default_hotkey_mic")]
    pub hotkey_mic_mute: HotkeyBinding,

    #[serde(default)]
    pub ducking_enabled: bool,
    #[serde(default = "default_duck_level")]
    pub ducking_level_pct: u8,
    #[serde(default = "default_duck_threshold")]
    pub ducking_threshold: f32,
    #[serde(default = "default_duck_hold")]
    pub ducking_hold_ms: u64,
    #[serde(default = "default_voice_apps")]
    pub voice_apps: BTreeSet<String>,
    #[serde(default)]
    pub duck_excluded_apps: BTreeSet<String>,

    #[serde(default = "default_true")]
    pub volume_memory_enabled: bool,
    #[serde(default)]
    pub saved_volumes: BTreeMap<String, f32>,
    #[serde(default)]
    pub favorite_outputs: Vec<String>,
    #[serde(default)]
    pub lang: Lang,
    #[serde(default = "default_true")]
    pub check_updates: bool,
    #[serde(default)]
    pub skipped_update_tag: String,
}

impl Default for MixSettings {
    fn default() -> Self {
        Self {
            wheel_enabled: true,
            wheel_modifier: WheelModifier::Alt,
            wheel_step_pct: 5,
            wheel_fallback_master: true,
            osd_enabled: true,
            mic_muted_badge: true,
            sound_feedback: true,
            auto_hide_on_blur: false,
            hotkey_mixer: HotkeyBinding::CtrlAltA,
            hotkey_switch_output: HotkeyBinding::CtrlAltS,
            hotkey_mic_mute: HotkeyBinding::CtrlAltM,
            ducking_enabled: false,
            ducking_level_pct: 25,
            ducking_threshold: 0.025,
            ducking_hold_ms: 1200,
            voice_apps: default_voice_apps(),
            duck_excluded_apps: BTreeSet::new(),
            volume_memory_enabled: true,
            saved_volumes: BTreeMap::new(),
            favorite_outputs: Vec::new(),
            lang: Lang::default(),
            check_updates: true,
            skipped_update_tag: String::new(),
        }
    }
}

impl MixSettings {
    pub fn data_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("monomix")
    }

    pub fn config_file() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_file();
        if path.exists() {
            if let Ok(raw) = fs::read_to_string(&path) {
                let clean = raw.trim_start_matches('\u{feff}');
                if let Ok(parsed) = serde_json::from_str::<MixSettings>(clean) {
                    return parsed;
                }
            }
            // Do not overwrite an existing unreadable/locked config file
            return Self::default();
        }
        let def = Self::default();
        let _ = def.save();
        def
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = Self::data_dir();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let target = Self::config_file();
        let tmp = dir.join("config.json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, json).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &target).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub struct AppSessionInfo {
    pub key: String,
    pub display_name: String,
    pub volume: f32,
    pub muted: bool,
    pub peak: f32,
    pub is_system: bool,
    pub is_ducked: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AudioSnapshot {
    pub master_id: String,
    pub master_name: String,
    pub master_volume: f32,
    pub master_muted: bool,
    pub master_peak: f32,

    pub mic_id: String,
    pub mic_name: String,
    pub mic_volume: f32,
    pub mic_muted: bool,
    pub mic_peak: f32,
    pub has_mic: bool,

    pub playback_devices: Vec<AudioDeviceInfo>,
    pub capture_devices: Vec<AudioDeviceInfo>,
    pub sessions: Vec<AppSessionInfo>,

    pub ducking_active: bool,
    pub voice_peak: f32,
}

#[allow(dead_code)]
pub fn friendly_app_name(exe_name: &str) -> String {
    friendly_app_name_lang(exe_name, Lang::Ru)
}

pub fn friendly_app_name_lang(exe_name: &str, lang: Lang) -> String {
    let lower = exe_name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "__system__" => lang.pick("Системные звуки", "System Sounds").to_string(),
        "cs2.exe" => "CS2".to_string(),
        "dota2.exe" => "Dota 2".to_string(),
        "chrome.exe" => "Chrome".to_string(),
        "msedge.exe" => "Edge".to_string(),
        "firefox.exe" => "Firefox".to_string(),
        "opera.exe" => "Opera".to_string(),
        "brave.exe" => "Brave".to_string(),
        "discord.exe" => "Discord".to_string(),
        "telegram.exe" => "Telegram".to_string(),
        "spotify.exe" => "Spotify".to_string(),
        "vlc.exe" => "VLC".to_string(),
        "mpv.exe" => "mpv".to_string(),
        "obs64.exe" => "OBS Studio".to_string(),
        "steam.exe" | "steamwebhelper.exe" => "Steam".to_string(),
        "code.exe" => "VS Code".to_string(),
        "antigravity.exe" => "Antigravity".to_string(),
        "jellyfinmediaplayer.exe" => "Jellyfin".to_string(),
        _ => {
            let base = lower.strip_suffix(".exe").unwrap_or(&lower);
            let mut chars = base.chars();
            match chars.next() {
                None => "App".to_string(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_friendly_names() {
        assert_eq!(friendly_app_name("cs2.exe"), "CS2");
        assert_eq!(friendly_app_name("dota2.exe"), "Dota 2");
        assert_eq!(friendly_app_name("discord.exe"), "Discord");
        assert_eq!(friendly_app_name("mytool.exe"), "Mytool");
        assert_eq!(friendly_app_name("__system__"), "Системные звуки");
    }

    #[test]
    fn test_hotkey_bindings() {
        assert!(HotkeyBinding::CtrlAltA.win32_mods_vk().is_some());
        assert!(HotkeyBinding::None.win32_mods_vk().is_none());
        assert_eq!(HotkeyBinding::CtrlAltS.label(), "Ctrl+Alt+S");
    }

    #[test]
    fn test_settings_roundtrip() {
        let s = MixSettings::default();
        let json = serde_json::to_string(&s).unwrap();
        let back: MixSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.wheel_step_pct, 5);
        assert_eq!(back.ducking_level_pct, 25);
        assert!(back.voice_apps.contains("discord.exe"));
    }
}

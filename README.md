# monomix

Minimalist monochrome Windows 11 audio mixer — per-app WASAPI volume, `Alt+Wheel` control, native OSD, output switching, voice ducking, and built-in 1-click SHA-256 auto-updates.

[![Download](https://img.shields.io/badge/Download-Latest_.exe-FAFAFA?style=flat-square&labelColor=09090B)](https://github.com/panicattack123123/monomix/releases/latest)
[![monohub](https://img.shields.io/badge/Install_via-monohub-18181B?style=flat-square&labelColor=09090B)](https://github.com/panicattack123123/monohub/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows_11-18181B?style=flat-square&labelColor=09090B)](https://panicattack123123.github.io/mono/)
[![License](https://img.shields.io/badge/License-MIT-18181B?style=flat-square&labelColor=09090B)](LICENSE)

![monomix screenshot](assets/screenshot.png)

## Features

- **Per-App Audio Mixer**: WASAPI-powered live session control with real-time peak meters, per-app volume and mute, system sounds, master output & microphone controls, and automatic per-app volume memory.
- **Scroll-Wheel Volume Control**: Hold `Alt` (configurable: `Alt`, `Ctrl+Alt`, `Shift+Alt`) + mouse wheel anywhere to adjust the foreground app's volume with customizable step size and optional master-volume fallback.
- **Native Click-Through OSD & Mic Badge**: Lightweight Win32 layered-window volume overlay and optional on-screen "mic muted" indicator badge.
- **Device Switching**: Switch default playback and capture devices, pin favorite outputs, and cycle playback devices via hotkey (`Ctrl+Alt+S`).
- **Automatic Voice Ducking**: Automatically attenuates background app volume when voice activity is detected in configured voice apps (`discord.exe`, `telegram.exe`, `teamspeak3.exe`, `ts3client_win64.exe`, `skype.exe`, `zoom.exe`), with adjustable attenuation, threshold, hold duration, and app exclusions.
- **Global Hotkeys & Tray**: Bilingual English/Russian UI (live switcher + tray menu), configurable hotkeys for mixer popup (`Ctrl+Alt+A`), output switch (`Ctrl+Alt+S`), and mic mute (`Ctrl+Alt+M`), single-instance guard, `--minimized` launch flag, and Windows autostart toggle.

## Download

Grab the portable single-file executable for Windows 10/11 from [Releases](https://github.com/panicattack123123/monomix/releases/latest).

## Build from Source

Requires Rust (`x86_64-pc-windows-gnu` recommended so `windres` embeds the Windows icon resource via `build.rs`; if `windres` is absent, the build still succeeds without the embedded `.ico`).

```powershell
cargo build --release
```

The compiled binary will be at `target/release/monomix.exe`.

## Data Storage & Privacy

100% local with zero telemetry. Configuration and saved per-app volumes are stored under:

- `%LOCALAPPDATA%\monomix\config.json`

## Notes

- Designed for Windows 10/11.
- Supports English and Russian UI (auto-detected from Windows language on first launch, with instant switching in Settings).

## mono suite

Part of a minimalist monochrome Windows utility suite:

- **[monobar](https://github.com/panicattack123123/monobar)** — Quick-bar for clipboard history, inline calculator, notes, and timers
- **[monoled](https://github.com/panicattack123123/monoled)** — Bluetooth LE LED strip controller with Ambilight & WASAPI Music Sync
- **[monomix](https://github.com/panicattack123123/monomix)** — Per-app audio mixer, `Alt+Wheel` volume control, native OSD, and voice ducking
- **[monotrack](https://github.com/panicattack123123/monotrack)** — Screen-time & activity tracker with smart media AFK bypass
- **[monovpn](https://github.com/panicattack123123/monovpn)** — Minimalist sing-box VPN client (VLESS/Reality, TUN & System Proxy)

## License

[MIT](LICENSE)

<sub>Made with love & Antigravity.</sub>

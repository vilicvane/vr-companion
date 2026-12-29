use crate::logging::data_dir;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum LanguageSetting {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-CN")]
    ZhCn,
}

impl LanguageSetting {
    /// Ordered list of selectable language options shown in the Settings
    /// language dropdown (append new locales here without changing UI layout).
    pub const ALL: &'static [Self] = &[Self::Auto, Self::En, Self::ZhCn];

    pub const fn to_code(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::En => 1,
            Self::ZhCn => 2,
        }
    }

    pub const fn from_code(code: usize) -> Self {
        match code {
            1 => Self::En,
            2 => Self::ZhCn,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum TrayClickAction {
    #[default]
    #[serde(rename = "scan_code")]
    ScanCode,
    #[serde(rename = "open_settings")]
    OpenSettings,
}

impl TrayClickAction {
    pub const ALL: &'static [Self] = &[Self::ScanCode, Self::OpenSettings];

    pub const fn to_code(self) -> usize {
        match self {
            Self::ScanCode => 0,
            Self::OpenSettings => 1,
        }
    }

    pub const fn from_code(code: usize) -> Self {
        match code {
            1 => Self::OpenSettings,
            _ => Self::ScanCode,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub language: LanguageSetting,
    pub tray_click_action: TrayClickAction,
    pub auto_disable_touch: bool,
    pub hotkey: HotkeySpec,
    pub qr_poll_interval_ms: u32,
    pub qr_miss_threshold: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: LanguageSetting::Auto,
            tray_click_action: TrayClickAction::ScanCode,
            auto_disable_touch: false,
            hotkey: HotkeySpec::default(),
            qr_poll_interval_ms: 250,
            qr_miss_threshold: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: Vec<String>,
    pub key: String,
}

impl Default for HotkeySpec {
    fn default() -> Self {
        Self {
            modifiers: vec!["Win".into(), "Shift".into()],
            key: "Q".into(),
        }
    }
}

impl HotkeySpec {
    pub fn display_label(&self) -> String {
        let mut parts = self.modifiers.clone();
        parts.push(self.key.to_uppercase());
        parts.join("+")
    }

    pub fn to_win32(&self) -> Option<(HOT_KEY_MODIFIERS, u32)> {
        let mut mods = MOD_NOREPEAT;

        for m in &self.modifiers {
            match m.trim().to_ascii_lowercase().as_str() {
                "win" | "super" | "meta" => mods |= MOD_WIN,
                "ctrl" | "control" => mods |= MOD_CONTROL,
                "alt" => mods |= MOD_ALT,
                "shift" => mods |= MOD_SHIFT,
                _ => return None,
            }
        }

        if mods == MOD_NOREPEAT {
            return None;
        }

        let vk = parse_virtual_key(&self.key)?;
        Some((mods, vk))
    }

    pub fn from_recorded(ctrl: bool, alt: bool, shift: bool, win: bool, vk: u32) -> Option<Self> {
        let mut modifiers = Vec::new();
        if win {
            modifiers.push("Win".into());
        }
        if ctrl {
            modifiers.push("Ctrl".into());
        }
        if alt {
            modifiers.push("Alt".into());
        }
        if shift {
            modifiers.push("Shift".into());
        }
        if modifiers.is_empty() {
            return None;
        }

        let key = format_virtual_key(vk)?;
        Some(Self { modifiers, key })
    }
}

fn format_virtual_key(vk: u32) -> Option<String> {
    if (0x41..=0x5A).contains(&vk) || (0x30..=0x39).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x70..=0x87).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    match vk {
        0x20 => Some("Space".into()),
        0x09 => Some("Tab".into()),
        _ => None,
    }
}

fn parse_virtual_key(key: &str) -> Option<u32> {
    let trimmed = key.trim().to_ascii_uppercase();

    if trimmed.len() == 1 {
        let b = trimmed.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }

    if let Some(num) = trimmed.strip_prefix('F')
        && let Ok(n) = num.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Some(0x70 + (n - 1));
    }

    match trimmed.as_str() {
        "SPACE" => Some(0x20),
        "ENTER" | "RETURN" => Some(0x0D),
        "TAB" => Some(0x09),
        "ESC" | "ESCAPE" => Some(0x1B),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedState {
    pub disabled_touch_instances: Vec<String>,
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn state_path() -> PathBuf {
    data_dir().join("state.json")
}

pub fn load_config() -> AppConfig {
    let path = config_path();

    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => {
            let cfg = AppConfig::default();
            let _ = save_config(&cfg);
            cfg
        }
    }
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let content = serde_json::to_string_pretty(cfg)?;
    fs::write(path, content)?;
    Ok(())
}

pub fn load_state() -> PersistedState {
    let path = state_path();

    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_state(state: &PersistedState) -> Result<()> {
    let path = state_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let content = serde_json::to_string_pretty(state)?;
    fs::write(path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_hotkey_parses_to_win_shift_q() {
        let spec = HotkeySpec::default();
        let (mods, vk) = spec.to_win32().expect("valid hotkey");
        assert_eq!(mods, MOD_NOREPEAT | MOD_WIN | MOD_SHIFT);
        assert_eq!(vk, u32::from(b'Q'));
        assert_eq!(spec.display_label(), "Win+Shift+Q");
    }

    #[test]
    fn function_key_hotkey_parses() {
        let spec = HotkeySpec {
            modifiers: vec!["Ctrl".into(), "Alt".into()],
            key: "F9".into(),
        };
        let (mods, vk) = spec.to_win32().expect("valid hotkey");
        assert_eq!(mods, MOD_NOREPEAT | MOD_CONTROL | MOD_ALT);
        assert_eq!(vk, 0x78);
    }

    #[test]
    fn modifierless_hotkey_rejected() {
        let spec = HotkeySpec {
            modifiers: vec![],
            key: "Q".into(),
        };
        assert!(spec.to_win32().is_none());
    }

    #[test]
    fn recorded_hotkey_round_trips() {
        let spec = HotkeySpec::from_recorded(true, true, false, false, u32::from(b'Q'))
            .expect("valid recorded hotkey");
        assert_eq!(spec.display_label(), "Ctrl+Alt+Q");
        assert_eq!(
            spec.to_win32(),
            Some((MOD_NOREPEAT | MOD_CONTROL | MOD_ALT, u32::from(b'Q')))
        );
        // Bare modifier or Esc is rejected
        assert!(HotkeySpec::from_recorded(false, false, false, false, u32::from(b'Q')).is_none());
        assert!(HotkeySpec::from_recorded(true, false, false, false, 0x1B).is_none());
    }
}

//! Persistent desktop configuration (`%APPDATA%\iScrcpy\config.toml`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Last known window placement & chrome preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowPrefs {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub always_on_top: bool,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub borderless: bool,
    #[serde(default = "default_true")]
    pub show_overlay: bool,
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
}

fn default_true() -> bool {
    true
}
fn default_ui_scale() -> f32 {
    1.0
}
fn default_volume() -> f32 {
    1.0
}

/// All persisted user preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub window: WindowPrefs,
    #[serde(default = "default_sharpen")]
    pub sharpen: f32,
    #[serde(default)]
    pub audio_muted: bool,
    #[serde(default = "default_volume")]
    pub audio_volume: f32,
    #[serde(default)]
    pub audio_enabled: bool,
    #[serde(default = "default_true")]
    pub show_hud: bool,
    #[serde(default = "default_true")]
    pub reconnect: bool,
    #[serde(default)]
    pub sync_control: bool,
    #[serde(default)]
    pub gamepad: bool,
    #[serde(default)]
    pub screenshot_dir: String,
    #[serde(default)]
    pub record_dir: String,
    #[serde(default)]
    pub keymap_path: Option<String>,
    #[serde(default)]
    pub last_macro_path: Option<String>,
    #[serde(default)]
    pub keymap_overlay_visible: bool,
    #[serde(default)]
    pub keymap_enabled: bool,
}

fn default_sharpen() -> f32 {
    0.35
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            window: WindowPrefs {
                show_overlay: true,
                ui_scale: 1.0,
                ..WindowPrefs::default()
            },
            sharpen: default_sharpen(),
            audio_muted: false,
            audio_volume: 1.0,
            audio_enabled: false,
            show_hud: true,
            reconnect: true,
            sync_control: false,
            gamepad: false,
            screenshot_dir: "screenshots".into(),
            record_dir: "recordings".into(),
            keymap_path: None,
            last_macro_path: None,
            keymap_overlay_visible: false,
            keymap_enabled: false,
        }
    }
}

impl AppConfig {
    /// Config file path (`%APPDATA%\iScrcpy\config.toml` on Windows).
    pub fn default_path() -> PathBuf {
        let base = std::env::var("APPDATA")
            .ok()
            .map(PathBuf::from)
            .or_else(|| std::env::var("XDG_CONFIG_HOME").ok().map(PathBuf::from))
            .or_else(|| std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("iScrcpy").join("config.toml")
    }

    /// Load from the default location, falling back to defaults on missing/corrupt files.
    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    pub fn load_from(path: &std::path::Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                log::warn!("{}", crate::t!("配置文件解析失败，使用默认配置: {}", e));
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> crate::error::Result<()> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &std::path::Path) -> crate::error::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| crate::error::IscrcpyError::Config(crate::t!("序列化配置失败: {}", e)))?;
        std::fs::write(path, text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_toml() {
        let mut cfg = AppConfig::default();
        cfg.sharpen = 0.75;
        cfg.audio_muted = true;
        cfg.window.width = Some(1280);
        cfg.window.x = Some(-120);
        cfg.keymap_path = Some("profiles/fps.json".into());
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert!((back.sharpen - 0.75).abs() < 1e-6);
        assert!(back.audio_muted);
        assert_eq!(back.window.width, Some(1280));
        assert_eq!(back.window.x, Some(-120));
        assert_eq!(back.keymap_path.as_deref(), Some("profiles/fps.json"));
        assert!(back.window.show_overlay);
    }

    #[test]
    fn audio_defaults_keep_device_speaker_on() {
        assert!(!AppConfig::default().audio_enabled);
        let parsed: AppConfig = toml::from_str("").unwrap();
        assert!(!parsed.audio_enabled);
        assert!(!crate::SessionConfig::default().audio);
        assert!(!crate::SessionConfig::default().quicktime_audio);
    }

    #[test]
    fn config_save_and_load_round_trip_file() {
        let dir = std::env::temp_dir().join(format!("iscrcpy_cfg_test_{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = std::fs::remove_file(&path);
        let mut cfg = AppConfig::default();
        cfg.record_dir = "D:/rec".into();
        cfg.save_to(&path).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.record_dir, "D:/rec");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

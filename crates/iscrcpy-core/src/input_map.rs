//! JSON key/mouse mapping profiles and overlay metadata (used by the render window & gamepad).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::keymap::vk_name_to_vk;

fn default_name() -> String {
    crate::t!("未命名键位")
}
fn default_opacity() -> f32 {
    0.5
}
fn default_true() -> bool {
    true
}
fn default_sensitivity() -> f32 {
    1.0
}
fn default_stick_center() -> [f32; 2] {
    [0.18, 0.78]
}
fn default_stick_radius() -> f32 {
    0.14
}
fn default_look_center() -> [f32; 2] {
    [0.72, 0.50]
}

/// A single key/mouse binding inside a [`KeymapProfile`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Binding {
    /// Tap the screen once when the key is pressed.
    Tap { key: String, x: f32, y: f32 },
    /// Hold a touch contact while the key is held.
    Hold { key: String, x: f32, y: f32 },
    /// Virtual joystick driven by directional keys around `center` with `radius` (normalized).
    Stick {
        center: [f32; 2],
        radius: f32,
        #[serde(default)]
        up: Option<String>,
        #[serde(default)]
        down: Option<String>,
        #[serde(default)]
        left: Option<String>,
        #[serde(default)]
        right: Option<String>,
    },
    /// Relative mouse/stick look around a screen point (`mouse_button`: `left`/`middle`/`right`).
    Look {
        x: f32,
        y: f32,
        #[serde(default)]
        mouse_button: Option<String>,
        #[serde(default)]
        key: Option<String>,
        #[serde(default = "default_sensitivity")]
        sensitivity: f32,
    },
}

/// Resolved binding with Windows VK codes (ready for the Win32 message loop).
#[derive(Debug, Clone)]
pub enum ResolvedBinding {
    Tap {
        vk: u16,
        key_label: String,
        x: f32,
        y: f32,
    },
    Hold {
        vk: u16,
        key_label: String,
        x: f32,
        y: f32,
    },
    Stick {
        center: [f32; 2],
        radius: f32,
        up: Option<u16>,
        down: Option<u16>,
        left: Option<u16>,
        right: Option<u16>,
    },
    Look {
        x: f32,
        y: f32,
        mouse_button: Option<u8>,
        vk: Option<u16>,
        sensitivity: f32,
    },
}

impl Binding {
    fn parse_key(name: &str) -> Result<u16, String> {
        vk_name_to_vk(name).ok_or_else(|| crate::t!("未知按键名: {}", name))
    }

    pub fn resolve(&self) -> Result<ResolvedBinding, String> {
        Ok(match self {
            Binding::Tap { key, x, y } => ResolvedBinding::Tap {
                vk: Self::parse_key(key)?,
                key_label: key.clone(),
                x: *x,
                y: *y,
            },
            Binding::Hold { key, x, y } => ResolvedBinding::Hold {
                vk: Self::parse_key(key)?,
                key_label: key.clone(),
                x: *x,
                y: *y,
            },
            Binding::Stick {
                center,
                radius,
                up,
                down,
                left,
                right,
            } => ResolvedBinding::Stick {
                center: *center,
                radius: *radius,
                up: up.as_deref().map(Self::parse_key).transpose()?,
                down: down.as_deref().map(Self::parse_key).transpose()?,
                left: left.as_deref().map(Self::parse_key).transpose()?,
                right: right.as_deref().map(Self::parse_key).transpose()?,
            },
            Binding::Look {
                x,
                y,
                mouse_button,
                key,
                sensitivity,
            } => ResolvedBinding::Look {
                x: *x,
                y: *y,
                mouse_button: match mouse_button.as_deref() {
                    Some("left") => Some(0),
                    Some("middle") => Some(1),
                    Some("right") => Some(2),
                    Some(other) => return Err(crate::t!("未知鼠标按键: {}", other)),
                    None => None,
                },
                vk: key.as_deref().map(Self::parse_key).transpose()?,
                sensitivity: *sensitivity,
            },
        })
    }
}

/// Gamepad mapping (XInput). Buttons keys: `a`,`b`,`x`,`y`,`lb`,`rb`,`start`,`back`,`ls`,`rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GamepadConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_stick_center")]
    pub stick_center: [f32; 2],
    #[serde(default = "default_stick_radius")]
    pub stick_radius: f32,
    #[serde(default = "default_look_center")]
    pub look_center: [f32; 2],
    #[serde(default = "default_sensitivity")]
    pub look_sensitivity: f32,
    #[serde(default = "default_deadzone")]
    pub deadzone: f32,
    #[serde(default)]
    pub buttons: BTreeMap<String, [f32; 2]>,
}

fn default_deadzone() -> f32 {
    0.18
}

impl Default for GamepadConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            stick_center: default_stick_center(),
            stick_radius: default_stick_radius(),
            look_center: default_look_center(),
            look_sensitivity: default_sensitivity(),
            deadzone: default_deadzone(),
            buttons: BTreeMap::new(),
        }
    }
}

/// Deserializable keymapping profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeymapProfile {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default = "default_true")]
    pub show_overlay: bool,
    #[serde(default)]
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub gamepad: GamepadConfig,
}

/// Profile with bindings resolved to Windows VK codes.
#[derive(Debug, Clone)]
pub struct ResolvedKeymap {
    pub name: String,
    pub opacity: f32,
    pub show_overlay: bool,
    pub bindings: Vec<ResolvedBinding>,
    pub gamepad: GamepadConfig,
}

impl KeymapProfile {
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let text = std::fs::read_to_string(path.as_ref())
            .map_err(|e| crate::t!("读取键位配置失败: {}", e))?;
        serde_json::from_str(&text).map_err(|e| crate::t!("解析键位配置失败: {}", e))
    }

    pub fn save(&self, path: impl AsRef<std::path::Path>) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| crate::t!("序列化键位配置失败: {}", e))?;
        std::fs::write(path.as_ref(), text).map_err(|e| crate::t!("写入键位配置失败: {}", e))
    }

    pub fn resolve(&self) -> Result<ResolvedKeymap, String> {
        let mut bindings = Vec::with_capacity(self.bindings.len());
        for (i, b) in self.bindings.iter().enumerate() {
            bindings.push(
                b.resolve()
                    .map_err(|e| crate::t!("键位条目 #{} 解析失败: {}", i, e))?,
            );
        }
        Ok(ResolvedKeymap {
            name: self.name.clone(),
            opacity: self.opacity.clamp(0.0, 1.0),
            show_overlay: self.show_overlay,
            bindings,
            gamepad: self.gamepad.clone(),
        })
    }

    /// Built-in FPS/action-game preset (WASD joystick + mouse look + Space/E taps).
    pub fn builtin_default() -> Self {
        Self {
            name: crate::t!("内置 FPS 方案"),
            opacity: 0.55,
            show_overlay: true,
            bindings: vec![
                Binding::Stick {
                    center: [0.16, 0.78],
                    radius: 0.14,
                    up: Some("KeyW".into()),
                    down: Some("KeyS".into()),
                    left: Some("KeyA".into()),
                    right: Some("KeyD".into()),
                },
                Binding::Look {
                    x: 0.72,
                    y: 0.50,
                    mouse_button: Some("right".into()),
                    key: None,
                    sensitivity: 1.0,
                },
                Binding::Tap {
                    key: "Space".into(),
                    x: 0.86,
                    y: 0.82,
                },
                Binding::Hold {
                    key: "KeyE".into(),
                    x: 0.72,
                    y: 0.64,
                },
            ],
            gamepad: GamepadConfig {
                enabled: true,
                buttons: BTreeMap::from([
                    ("a".into(), [0.86, 0.82]),
                    ("b".into(), [0.80, 0.74]),
                    ("x".into(), [0.72, 0.64]),
                    ("y".into(), [0.78, 0.56]),
                ]),
                ..GamepadConfig::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_profile_resolves_and_serializes() {
        let p = KeymapProfile::builtin_default();
        let resolved = p.resolve().expect("builtin profile must resolve");
        assert_eq!(resolved.bindings.len(), 4);
        assert!(matches!(resolved.bindings[0], ResolvedBinding::Stick { .. }));
        let json = serde_json::to_string_pretty(&p).unwrap();
        let back: KeymapProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, p.name);
        assert_eq!(back.bindings.len(), p.bindings.len());
        assert!(back.gamepad.enabled);
    }

    #[test]
    fn invalid_key_name_reports_error() {
        let p = KeymapProfile {
            name: "bad".into(),
            opacity: 0.3,
            show_overlay: true,
            bindings: vec![Binding::Tap {
                key: "NotARealKey".into(),
                x: 0.5,
                y: 0.5,
            }],
            gamepad: GamepadConfig::default(),
        };
        assert!(p.resolve().is_err());
    }
}

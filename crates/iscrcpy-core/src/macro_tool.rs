//! Operation macro recording & replay (JSON) for automated tests, daily tasks, and loops.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::control::{ControlCommand, ControlHandle, NormPoint};
use crate::error::{IscrcpyError, Result};

pub const MACRO_VERSION: u32 = 1;

/// Serialized macro file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacroFile {
    pub version: u32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub created_unix: u64,
    pub events: Vec<MacroEvent>,
}

/// One timed control event; `delay_ms` is the wait before executing this event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacroEvent {
    #[serde(default)]
    pub delay_ms: u64,
    #[serde(flatten)]
    pub command: MacroCommand,
}

/// Serializable subset of [`ControlCommand`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MacroCommand {
    Tap {
        x: f32,
        y: f32,
    },
    TouchDown {
        id: u8,
        x: f32,
        y: f32,
    },
    TouchMove {
        id: u8,
        x: f32,
        y: f32,
    },
    TouchUp {
        id: u8,
        x: f32,
        y: f32,
    },
    Drag {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        steps: u32,
        step_delay_ms: u64,
    },
    Scroll {
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
    },
    Pinch {
        x: f32,
        y: f32,
        delta: f32,
    },
    KeyDown {
        usage: u16,
    },
    KeyUp {
        usage: u16,
    },
    KeyChord {
        usages: Vec<u16>,
    },
    InputText {
        text: String,
    },
    SetClipboard {
        text: String,
    },
    Home,
    AppSwitcher,
    ControlCenter,
    NotificationCenter,
    LockScreen,
    Rotate {
        clockwise: bool,
    },
    VolumeUp,
    VolumeDown,
    VolumeMute,
    PowerButton,
    AutoConnectMirroring,
}

impl MacroCommand {
    pub fn from_control_command(cmd: &ControlCommand) -> Option<Self> {
        Some(match cmd {
            ControlCommand::Tap { point } => Self::Tap {
                x: point.x,
                y: point.y,
            },
            ControlCommand::TouchDown { id, point } => Self::TouchDown {
                id: *id,
                x: point.x,
                y: point.y,
            },
            ControlCommand::TouchMove { id, point } => Self::TouchMove {
                id: *id,
                x: point.x,
                y: point.y,
            },
            ControlCommand::TouchUp { id, point } => Self::TouchUp {
                id: *id,
                x: point.x,
                y: point.y,
            },
            ControlCommand::Drag {
                from,
                to,
                steps,
                step_delay_ms,
            } => Self::Drag {
                x1: from.x,
                y1: from.y,
                x2: to.x,
                y2: to.y,
                steps: *steps,
                step_delay_ms: *step_delay_ms,
            },
            ControlCommand::Scroll {
                origin,
                delta_x,
                delta_y,
            } => Self::Scroll {
                x: origin.x,
                y: origin.y,
                delta_x: *delta_x,
                delta_y: *delta_y,
            },
            ControlCommand::Pinch { center, delta } => Self::Pinch {
                x: center.x,
                y: center.y,
                delta: *delta,
            },
            ControlCommand::KeyDown { usage } => Self::KeyDown { usage: *usage },
            ControlCommand::KeyUp { usage } => Self::KeyUp { usage: *usage },
            ControlCommand::KeyChord { usages } => Self::KeyChord {
                usages: usages.clone(),
            },
            ControlCommand::InputText { text } => Self::InputText { text: text.clone() },
            ControlCommand::SetClipboard { text } => Self::SetClipboard { text: text.clone() },
            ControlCommand::Home => Self::Home,
            ControlCommand::AppSwitcher => Self::AppSwitcher,
            ControlCommand::ControlCenter => Self::ControlCenter,
            ControlCommand::NotificationCenter => Self::NotificationCenter,
            ControlCommand::LockScreen => Self::LockScreen,
            ControlCommand::Rotate { clockwise } => Self::Rotate {
                clockwise: *clockwise,
            },
            ControlCommand::VolumeUp => Self::VolumeUp,
            ControlCommand::VolumeDown => Self::VolumeDown,
            ControlCommand::VolumeMute => Self::VolumeMute,
            ControlCommand::PowerButton => Self::PowerButton,
            ControlCommand::AutoConnectMirroring => Self::AutoConnectMirroring,
            // Non-serializable / UI state commands are not captured.
            ControlCommand::GetClipboard { .. }
            | ControlCommand::SetOrientation { .. }
            | ControlCommand::SetClipboardImage { .. } => return None,
        })
    }

    pub fn to_control_command(&self) -> ControlCommand {
        match self {
            Self::Tap { x, y } => ControlCommand::Tap {
                point: NormPoint::new(*x, *y),
            },
            Self::TouchDown { id, x, y } => ControlCommand::TouchDown {
                id: *id,
                point: NormPoint::new(*x, *y),
            },
            Self::TouchMove { id, x, y } => ControlCommand::TouchMove {
                id: *id,
                point: NormPoint::new(*x, *y),
            },
            Self::TouchUp { id, x, y } => ControlCommand::TouchUp {
                id: *id,
                point: NormPoint::new(*x, *y),
            },
            Self::Drag {
                x1,
                y1,
                x2,
                y2,
                steps,
                step_delay_ms,
            } => ControlCommand::Drag {
                from: NormPoint::new(*x1, *y1),
                to: NormPoint::new(*x2, *y2),
                steps: *steps,
                step_delay_ms: *step_delay_ms,
            },
            Self::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => ControlCommand::Scroll {
                origin: NormPoint::new(*x, *y),
                delta_x: *delta_x,
                delta_y: *delta_y,
            },
            Self::Pinch { x, y, delta } => ControlCommand::Pinch {
                center: NormPoint::new(*x, *y),
                delta: *delta,
            },
            Self::KeyDown { usage } => ControlCommand::KeyDown { usage: *usage },
            Self::KeyUp { usage } => ControlCommand::KeyUp { usage: *usage },
            Self::KeyChord { usages } => ControlCommand::KeyChord {
                usages: usages.clone(),
            },
            Self::InputText { text } => ControlCommand::InputText { text: text.clone() },
            Self::SetClipboard { text } => ControlCommand::SetClipboard { text: text.clone() },
            Self::Home => ControlCommand::Home,
            Self::AppSwitcher => ControlCommand::AppSwitcher,
            Self::ControlCenter => ControlCommand::ControlCenter,
            Self::NotificationCenter => ControlCommand::NotificationCenter,
            Self::LockScreen => ControlCommand::LockScreen,
            Self::Rotate { clockwise } => ControlCommand::Rotate {
                clockwise: *clockwise,
            },
            Self::VolumeUp => ControlCommand::VolumeUp,
            Self::VolumeDown => ControlCommand::VolumeDown,
            Self::VolumeMute => ControlCommand::VolumeMute,
            Self::PowerButton => ControlCommand::PowerButton,
            Self::AutoConnectMirroring => ControlCommand::AutoConnectMirroring,
        }
    }
}

/// Captures control commands with millisecond timing into a [`MacroFile`].
pub struct MacroRecorder {
    started: Instant,
    last: Instant,
    events: Vec<MacroEvent>,
}

impl Default for MacroRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl MacroRecorder {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last: now,
            events: Vec::new(),
        }
    }

    pub fn record(&mut self, cmd: &ControlCommand) {
        let Some(command) = MacroCommand::from_control_command(cmd) else {
            return;
        };
        let now = Instant::now();
        let delay_ms = now.duration_since(self.last).as_millis() as u64;
        self.last = now;
        self.events.push(MacroEvent { delay_ms, command });
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    pub fn finish(self, name: Option<String>) -> MacroFile {
        let created_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        MacroFile {
            version: MACRO_VERSION,
            name,
            created_unix,
            events: self.events,
        }
    }
}

impl MacroFile {
    pub fn duration_ms(&self) -> u64 {
        self.events.iter().map(|e| e.delay_ms).sum()
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| IscrcpyError::Config(crate::t!("序列化宏失败: {}", e)))?;
        std::fs::write(path, text)?;
        Ok(())
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let text = std::fs::read_to_string(path.as_ref())?;
        let m: Self = serde_json::from_str(&text)
            .map_err(|e| IscrcpyError::Config(crate::t!("解析宏文件失败: {}", e)))?;
        if m.version > MACRO_VERSION {
            return Err(IscrcpyError::Config(crate::t!(
                "不支持的宏版本 {}（当前支持 {}）",
                m.version,
                MACRO_VERSION
            )));
        }
        Ok(m)
    }
}

/// Replay a macro through a control handle. `speed` > 1 plays faster, `loops == 0` repeats until
/// `stop` is set.
pub async fn replay_macro(
    handle: &ControlHandle,
    macro_file: &MacroFile,
    speed: f64,
    loops: u32,
    stop: Option<Arc<AtomicBool>>,
) -> Result<()> {
    let speed = speed.clamp(0.1, 20.0);
    let mut iteration = 0u32;
    loop {
        for ev in &macro_file.events {
            if stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
                return Ok(());
            }
            if ev.delay_ms > 0 {
                let ms = (ev.delay_ms as f64 / speed).round().max(1.0) as u64;
                tokio::time::sleep(Duration::from_millis(ms.min(3_600_000))).await;
            }
            handle.send(ev.command.to_control_command())?;
        }
        iteration += 1;
        if loops != 0 && iteration >= loops {
            break;
        }
        if loops == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_round_trips_commands_and_timing() {
        let mut rec = MacroRecorder::new();
        rec.record(&ControlCommand::Tap {
            point: NormPoint::new(0.25, 0.75),
        });
        std::thread::sleep(Duration::from_millis(5));
        rec.record(&ControlCommand::Home);
        rec.record(&ControlCommand::KeyChord {
            usages: vec![0xE3, 0x06],
        });
        rec.record(&ControlCommand::VolumeUp);
        let m = rec.finish(Some("demo".into()));
        assert_eq!(m.events.len(), 4);
        assert!(m.events[1].delay_ms >= 4);
        let text = serde_json::to_string_pretty(&m).unwrap();
        let back: MacroFile = serde_json::from_str(&text).unwrap();
        assert_eq!(back.events.len(), 4);
        match &back.events[0].command {
            MacroCommand::Tap { x, y } => {
                assert!((*x - 0.25).abs() < 1e-6);
                assert!((*y - 0.75).abs() < 1e-6);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match back.events[2].command.to_control_command() {
            ControlCommand::KeyChord { usages } => assert_eq!(usages, vec![0xE3, 0x06]),
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(matches!(
            back.events[3].command.to_control_command(),
            ControlCommand::VolumeUp
        ));
        assert!(MacroCommand::from_control_command(&ControlCommand::SetOrientation {
            orientation: crate::control::DeviceOrientation::Portrait,
        })
        .is_none());
    }

    #[test]
    fn macro_file_save_and_load() {
        let dir = std::env::temp_dir().join(format!("iscrcpy_macro_test_{}", std::process::id()));
        let path = dir.join("demo.json");
        let mut rec = MacroRecorder::new();
        rec.record(&ControlCommand::Tap {
            point: NormPoint::new(0.5, 0.5),
        });
        let m = rec.finish(None);
        m.save(&path).unwrap();
        let back = MacroFile::load(&path).unwrap();
        assert_eq!(back.version, MACRO_VERSION);
        assert_eq!(back.events.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

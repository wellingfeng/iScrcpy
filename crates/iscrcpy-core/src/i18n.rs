//! Minimal runtime i18n for iScrcpy: Chinese (`zh`) and English (`en`).
//!
//! Design:
//! - Source strings in code remain Chinese; English is provided via lookup tables
//!   registered per-crate through [`register`].
//! - The active language is a process-wide atomic ([`set_lang`] / [`lang`]) so that
//!   both the CLI and the renderer window see the same selection.
//! - Use the exported [`crate::t`] macro (`t!("...")`, `t!("... {}", arg)`) everywhere
//!   user-visible text is produced.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{OnceLock, RwLock};

/// Supported UI languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    /// Simplified Chinese (default / fallback).
    #[default]
    Zh,
    /// English.
    En,
}

impl Lang {
    /// Short code, e.g. for `--lang` output.
    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
        }
    }
}

/// Parse a language preference string.
///
/// Returns `None` for `auto` / empty / unrecognized input (meaning "auto-detect").
pub fn parse_lang(s: &str) -> Option<Lang> {
    let s = s.trim().to_ascii_lowercase();
    if s.is_empty() || s == "auto" {
        return None;
    }
    if s.starts_with("zh") {
        Some(Lang::Zh)
    } else if s.starts_with("en") {
        Some(Lang::En)
    } else {
        None
    }
}

/// Detect the preferred language from environment and the OS UI language.
///
/// Order: `ISCRCPY_LANG`, `LANG`, then Windows user UI language (Chinese variants
/// select `Zh`, everything else `En`).
pub fn detect_system_lang() -> Lang {
    for var in ["ISCRCPY_LANG", "LANG"] {
        if let Ok(v) = std::env::var(var) {
            if let Some(l) = parse_lang(&v) {
                return l;
            }
        }
    }
    #[cfg(windows)]
    {
        // Primary language id from the LANGID: 0x04 = Chinese (zh-* family).
        let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        if lang_id & 0x03FF == 0x0004 {
            return Lang::Zh;
        }
    }
    Lang::En
}

/// Current process-wide language.
static LANG: AtomicU8 = AtomicU8::new(0); // 0 = Zh, 1 = En

/// Set the process-wide language (called once at startup by the CLI).
pub fn set_lang(l: Lang) {
    LANG.store(
        match l {
            Lang::Zh => 0,
            Lang::En => 1,
        },
        Ordering::Relaxed,
    );
}

/// Get the current process-wide language.
pub fn lang() -> Lang {
    match LANG.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Zh,
    }
}

/// English translation table contributed by `iscrcpy-core` itself.
pub const CORE_EN: &[(&str, &str)] = include!("i18n_en.rs");

/// Global English lookup table: core entries are seeded on first access, extra
/// entries (CLI / renderer tables) are appended via [`register`].
static TABLE: OnceLock<RwLock<HashMap<&'static str, &'static str>>> = OnceLock::new();

fn table() -> &'static RwLock<HashMap<&'static str, &'static str>> {
    TABLE.get_or_init(|| RwLock::new(CORE_EN.iter().copied().collect()))
}

/// Register an additional English translation table (`(Chinese source, English)` pairs).
///
/// Call once per crate at startup, before any [`tr`] / [`tr_fmt`] call.
pub fn register(map: &'static [(&'static str, &'static str)]) {
    let mut m = table().write().expect("i18n table poisoned");
    for (k, v) in map {
        m.insert(*k, *v);
    }
}

fn lookup(key: &str) -> Option<&'static str> {
    table().read().expect("i18n table poisoned").get(key).copied()
}

/// Translate a message (no placeholder substitution).
pub fn tr(key: &str) -> String {
    if lang() == Lang::En {
        if let Some(e) = lookup(key) {
            return e.to_string();
        }
    }
    key.to_string()
}

/// Translate a template and substitute positional `{}` placeholders in order.
pub fn tr_fmt(key: &str, args: &[&dyn Display]) -> String {
    let tpl = if lang() == Lang::En {
        lookup(key).unwrap_or(key)
    } else {
        key
    };
    fmt_template(tpl, args)
}

/// Sequential `{}` substitution; leftover placeholders are kept verbatim.
fn fmt_template(tpl: &str, args: &[&dyn Display]) -> String {
    if args.is_empty() {
        return tpl.to_string();
    }
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;
    let mut i = 0;
    while let Some(pos) = rest.find("{}") {
        out.push_str(&rest[..pos]);
        match args.get(i) {
            Some(a) => {
                out.push_str(&a.to_string());
                i += 1;
            }
            None => out.push_str("{}"),
        }
        rest = &rest[pos + 2..];
    }
    out.push_str(rest);
    out
}

/// Translate a message: `t!("中文")` or `t!("中文 {} 参数", value)`.
///
/// In `zh` mode the literal is returned as-is; in `en` mode the registered
/// English template is used when available.
#[macro_export]
macro_rules! t {
    ($s:literal) => {
        $crate::i18n::tr($s)
    };
    ($s:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::tr_fmt($s, &[$(&$arg as &dyn std::fmt::Display),+])
    };
}

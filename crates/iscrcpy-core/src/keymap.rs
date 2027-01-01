//! Mapping between Windows Virtual-Key codes / ASCII characters and USB HID Keyboard usages (Page 0x07).

/// Standard USB HID Keyboard/Keypad usage codes (Usage Page 0x07).
pub mod hid_key {
    pub const A: u16 = 0x04;
    pub const C: u16 = 0x06;
    pub const H: u16 = 0x0B;
    pub const L: u16 = 0x0F;
    pub const Q: u16 = 0x14;
    pub const V: u16 = 0x19;
    pub const X: u16 = 0x1B;
    pub const Z: u16 = 0x1D;

    pub const ENTER: u16 = 0x28;
    pub const ESCAPE: u16 = 0x29;
    pub const BACKSPACE: u16 = 0x2A;
    pub const TAB: u16 = 0x2B;
    pub const SPACE: u16 = 0x2C;
    pub const MINUS: u16 = 0x2D;
    pub const EQUAL: u16 = 0x2E;
    pub const LEFT_BRACKET: u16 = 0x2F;
    pub const RIGHT_BRACKET: u16 = 0x30;
    pub const BACKSLASH: u16 = 0x31;
    pub const SEMICOLON: u16 = 0x33;
    pub const APOSTROPHE: u16 = 0x34;
    pub const GRAVE: u16 = 0x35;
    pub const COMMA: u16 = 0x36;
    pub const DOT: u16 = 0x37;
    pub const SLASH: u16 = 0x38;
    pub const CAPS_LOCK: u16 = 0x39;

    pub const F1: u16 = 0x3A;
    pub const HOME: u16 = 0x4A;
    pub const PAGE_UP: u16 = 0x4B;
    pub const DELETE_FWD: u16 = 0x4C;
    pub const END: u16 = 0x4D;
    pub const PAGE_DOWN: u16 = 0x4E;
    pub const RIGHT_ARROW: u16 = 0x4F;
    pub const LEFT_ARROW: u16 = 0x50;
    pub const DOWN_ARROW: u16 = 0x51;
    pub const UP_ARROW: u16 = 0x52;

    pub const LEFT_CTRL: u16 = 0xE0;
    pub const LEFT_SHIFT: u16 = 0xE1;
    pub const LEFT_ALT: u16 = 0xE2;
    pub const LEFT_GUI: u16 = 0xE3; // Command key on iOS/iPadOS
    pub const RIGHT_CTRL: u16 = 0xE4;
    pub const RIGHT_SHIFT: u16 = 0xE5;
    pub const RIGHT_ALT: u16 = 0xE6;
    pub const RIGHT_GUI: u16 = 0xE7;
}

/// Map a Windows Virtual-Key code (`VK_*`) to a USB HID Keyboard usage (Page 0x07).
pub fn windows_vk_to_hid(vk: u16) -> Option<u16> {
    match vk {
        // Letters A..Z -> 0x04..0x1D
        0x41..=0x5A => Some(0x04 + (vk - 0x41)),
        // Digits 1..9 -> 0x1E..0x26, 0 -> 0x27
        0x31..=0x39 => Some(0x1E + (vk - 0x31)),
        0x30 => Some(0x27),
        // Function keys F1..F12 -> 0x3A..0x45
        0x70..=0x7B => Some(0x3A + (vk - 0x70)),
        // Control & navigation
        0x0D => Some(hid_key::ENTER),
        0x1B => Some(hid_key::ESCAPE),
        0x08 => Some(hid_key::BACKSPACE),
        0x09 => Some(hid_key::TAB),
        0x20 => Some(hid_key::SPACE),
        0xBD => Some(hid_key::MINUS),
        0xBB => Some(hid_key::EQUAL),
        0xDB => Some(hid_key::LEFT_BRACKET),
        0xDD => Some(hid_key::RIGHT_BRACKET),
        0xDC => Some(hid_key::BACKSLASH),
        0xBA => Some(hid_key::SEMICOLON),
        0xDE => Some(hid_key::APOSTROPHE),
        0xC0 => Some(hid_key::GRAVE),
        0xBC => Some(hid_key::COMMA),
        0xBE => Some(hid_key::DOT),
        0xBF => Some(hid_key::SLASH),
        0x14 => Some(hid_key::CAPS_LOCK),
        0x24 => Some(hid_key::HOME),
        0x21 => Some(hid_key::PAGE_UP),
        0x2E => Some(hid_key::DELETE_FWD),
        0x23 => Some(hid_key::END),
        0x22 => Some(hid_key::PAGE_DOWN),
        0x27 => Some(hid_key::RIGHT_ARROW),
        0x25 => Some(hid_key::LEFT_ARROW),
        0x28 => Some(hid_key::DOWN_ARROW),
        0x26 => Some(hid_key::UP_ARROW),
        // Modifiers
        0xA0 | 0x10 => Some(hid_key::LEFT_SHIFT),
        0xA1 => Some(hid_key::RIGHT_SHIFT),
        0xA2 | 0x11 => Some(hid_key::LEFT_CTRL),
        0xA3 => Some(hid_key::RIGHT_CTRL),
        0xA4 | 0x12 => Some(hid_key::LEFT_ALT),
        0xA5 => Some(hid_key::RIGHT_ALT),
        0x5B => Some(hid_key::LEFT_GUI),
        0x5C => Some(hid_key::RIGHT_GUI),
        _ => None,
    }
}

/// Parse a user-friendly key name (e.g. `KeyW`, `Space`, `F1`, `ControlLeft`, `Digit1`) into a
/// Windows Virtual-Key code. Returns `None` for unknown names.
pub fn vk_name_to_vk(name: &str) -> Option<u16> {
    let n = name.trim();
    if n.len() == 1 {
        let ch = n.chars().next()?.to_ascii_uppercase();
        if ch.is_ascii_alphanumeric() {
            return Some(ch as u16);
        }
    }
    let lower = n.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("key") {
        let ch = rest.chars().next()?.to_ascii_uppercase();
        if ch.is_ascii_alphabetic() && rest.len() == 1 {
            return Some(ch as u16);
        }
    }
    if let Some(rest) = lower.strip_prefix("digit") {
        if rest.len() == 1 {
            let d = rest.chars().next()?;
            if d.is_ascii_digit() {
                return Some(d as u16);
            }
        }
    }
    match lower.as_str() {
        "space" => Some(0x20),
        "enter" | "return" => Some(0x0D),
        "tab" => Some(0x09),
        "escape" | "esc" => Some(0x1B),
        "backspace" => Some(0x08),
        "shift" | "shiftleft" => Some(0xA0),
        "shiftright" => Some(0xA1),
        "control" | "controlleft" | "ctrl" => Some(0xA2),
        "controlright" => Some(0xA3),
        "alt" | "altleft" => Some(0xA4),
        "altright" => Some(0xA5),
        "meta" | "metaleft" | "win" => Some(0x5B),
        "up" | "arrowup" => Some(0x26),
        "down" | "arrowdown" => Some(0x28),
        "left" | "arrowleft" => Some(0x25),
        "right" | "arrowright" => Some(0x27),
        "capslock" => Some(0x14),
        "insert" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" => Some(0x21),
        "pagedown" => Some(0x22),
        "minus" => Some(0xBD),
        "equal" => Some(0xBB),
        "comma" => Some(0xBC),
        "period" | "dot" => Some(0xBE),
        "slash" => Some(0xBF),
        "backquote" | "grave" => Some(0xC0),
        "bracketleft" => Some(0xDB),
        "bracketright" => Some(0xDD),
        "backslash" => Some(0xDC),
        "semicolon" => Some(0xBA),
        "quote" => Some(0xDE),
        s if s.starts_with('f') && s.len() <= 3 => {
            let num: u16 = s[1..].parse().ok()?;
            if (1..=12).contains(&num) {
                Some(0x70 + (num - 1))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Map a printable ASCII character to `(hid_usage, needs_shift)`.
pub fn ascii_to_hid(ch: char) -> Option<(u16, bool)> {
    match ch {
        'a'..='z' => Some((0x04 + (ch as u16 - 'a' as u16), false)),
        'A'..='Z' => Some((0x04 + (ch as u16 - 'A' as u16), true)),
        '1'..='9' => Some((0x1E + (ch as u16 - '1' as u16), false)),
        '0' => Some((0x27, false)),
        '\n' | '\r' => Some((hid_key::ENTER, false)),
        '\t' => Some((hid_key::TAB, false)),
        ' ' => Some((hid_key::SPACE, false)),
        '-' => Some((hid_key::MINUS, false)),
        '_' => Some((hid_key::MINUS, true)),
        '=' => Some((hid_key::EQUAL, false)),
        '+' => Some((hid_key::EQUAL, true)),
        '[' => Some((hid_key::LEFT_BRACKET, false)),
        '{' => Some((hid_key::LEFT_BRACKET, true)),
        ']' => Some((hid_key::RIGHT_BRACKET, false)),
        '}' => Some((hid_key::RIGHT_BRACKET, true)),
        '\\' => Some((hid_key::BACKSLASH, false)),
        '|' => Some((hid_key::BACKSLASH, true)),
        ';' => Some((hid_key::SEMICOLON, false)),
        ':' => Some((hid_key::SEMICOLON, true)),
        '\'' => Some((hid_key::APOSTROPHE, false)),
        '"' => Some((hid_key::APOSTROPHE, true)),
        '`' => Some((hid_key::GRAVE, false)),
        '~' => Some((hid_key::GRAVE, true)),
        ',' => Some((hid_key::COMMA, false)),
        '<' => Some((hid_key::COMMA, true)),
        '.' => Some((hid_key::DOT, false)),
        '>' => Some((hid_key::DOT, true)),
        '/' => Some((hid_key::SLASH, false)),
        '?' => Some((hid_key::SLASH, true)),
        '!' => Some((0x1E, true)),
        '@' => Some((0x1F, true)),
        '#' => Some((0x20, true)),
        '$' => Some((0x21, true)),
        '%' => Some((0x22, true)),
        '^' => Some((0x23, true)),
        '&' => Some((0x24, true)),
        '*' => Some((0x25, true)),
        '(' => Some((0x26, true)),
        ')' => Some((0x27, true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_letters_and_digits() {
        assert_eq!(windows_vk_to_hid(0x41), Some(0x04));
        assert_eq!(windows_vk_to_hid(0x5A), Some(0x1D));
        assert_eq!(windows_vk_to_hid(0x30), Some(0x27));
        assert_eq!(ascii_to_hid('a'), Some((0x04, false)));
        assert_eq!(ascii_to_hid('A'), Some((0x04, true)));
        assert_eq!(ascii_to_hid('!'), Some((0x1E, true)));
    }

    #[test]
    fn parses_key_names_case_insensitively() {
        assert_eq!(vk_name_to_vk("KeyW"), Some(0x57));
        assert_eq!(vk_name_to_vk("w"), Some(0x57));
        assert_eq!(vk_name_to_vk("Digit1"), Some(0x31));
        assert_eq!(vk_name_to_vk("Space"), Some(0x20));
        assert_eq!(vk_name_to_vk("shiftleft"), Some(0xA0));
        assert_eq!(vk_name_to_vk("F12"), Some(0x7B));
        assert_eq!(vk_name_to_vk("ControlLeft"), Some(0xA2));
        assert_eq!(vk_name_to_vk("MouseRight"), None);
        assert_eq!(vk_name_to_vk("F13"), None);
    }
}

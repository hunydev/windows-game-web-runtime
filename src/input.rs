use serde::Serialize;

use crate::{PeError, Result, wasm_api::RuntimeInputSnapshot};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum VirtualKey {
    Return,
    Escape,
    Space,
    Up,
    Down,
    Left,
    Right,
    Z,
    X,
    C,
    Shift,
    Control,
}

impl VirtualKey {
    pub fn code(self) -> u8 {
        match self {
            VirtualKey::Return => 0x0d,
            VirtualKey::Escape => 0x1b,
            VirtualKey::Space => 0x20,
            VirtualKey::Up => 0x26,
            VirtualKey::Down => 0x28,
            VirtualKey::Left => 0x25,
            VirtualKey::Right => 0x27,
            VirtualKey::Z => 0x5a,
            VirtualKey::X => 0x58,
            VirtualKey::C => 0x43,
            VirtualKey::Shift => 0x10,
            VirtualKey::Control => 0x11,
        }
    }

    pub(crate) fn from_code(code: u32) -> Option<Self> {
        match code as u8 {
            0x0d => Some(VirtualKey::Return),
            0x1b => Some(VirtualKey::Escape),
            0x20 => Some(VirtualKey::Space),
            0x26 => Some(VirtualKey::Up),
            0x28 => Some(VirtualKey::Down),
            0x25 => Some(VirtualKey::Left),
            0x27 => Some(VirtualKey::Right),
            0x5a => Some(VirtualKey::Z),
            0x58 => Some(VirtualKey::X),
            0x43 => Some(VirtualKey::C),
            0x10 => Some(VirtualKey::Shift),
            0x11 => Some(VirtualKey::Control),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VirtualKey::Return => "Return",
            VirtualKey::Escape => "Escape",
            VirtualKey::Space => "Space",
            VirtualKey::Up => "Up",
            VirtualKey::Down => "Down",
            VirtualKey::Left => "Left",
            VirtualKey::Right => "Right",
            VirtualKey::Z => "Z",
            VirtualKey::X => "X",
            VirtualKey::C => "C",
            VirtualKey::Shift => "Shift",
            VirtualKey::Control => "Control",
        }
    }

    pub(crate) fn scan_code(self) -> u32 {
        match self {
            VirtualKey::Escape => 0x01,
            VirtualKey::Return => 0x1c,
            VirtualKey::Control => 0x1d,
            VirtualKey::Shift => 0x2a,
            VirtualKey::Space => 0x39,
            VirtualKey::Z => 0x2c,
            VirtualKey::X => 0x2d,
            VirtualKey::C => 0x2e,
            VirtualKey::Up => 0x48,
            VirtualKey::Left => 0x4b,
            VirtualKey::Right => 0x4d,
            VirtualKey::Down => 0x50,
        }
    }

    pub(crate) fn char_code(self) -> Option<u32> {
        match self {
            VirtualKey::Return => Some(0x0d),
            VirtualKey::Space => Some(0x20),
            VirtualKey::Z => Some(b'z' as u32),
            VirtualKey::X => Some(b'x' as u32),
            VirtualKey::C => Some(b'c' as u32),
            _ => None,
        }
    }
}

pub(crate) const KNOWN_VIRTUAL_KEYS: &[VirtualKey] = &[
    VirtualKey::Return,
    VirtualKey::Escape,
    VirtualKey::Space,
    VirtualKey::Up,
    VirtualKey::Down,
    VirtualKey::Left,
    VirtualKey::Right,
    VirtualKey::Z,
    VirtualKey::X,
    VirtualKey::C,
    VirtualKey::Shift,
    VirtualKey::Control,
];

pub(crate) const CONTROLLER_KEY_MAPPINGS: &[(usize, VirtualKey)] = &[
    (0, VirtualKey::Left),
    (1, VirtualKey::Right),
    (2, VirtualKey::Up),
    (3, VirtualKey::Down),
    (4, VirtualKey::Return),
    (5, VirtualKey::Space),
    (6, VirtualKey::Z),
    (7, VirtualKey::X),
    (8, VirtualKey::C),
    (9, VirtualKey::Escape),
];

pub fn parse_virtual_key_name(value: &str) -> Result<VirtualKey> {
    let normalized = value
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '_', ' '], "");
    let key = match normalized.as_str() {
        "enter" | "return" | "confirm" | "ok" => VirtualKey::Return,
        "esc" | "escape" | "cancel" => VirtualKey::Escape,
        "space" | "spacebar" => VirtualKey::Space,
        "up" | "arrowup" => VirtualKey::Up,
        "down" | "arrowdown" => VirtualKey::Down,
        "left" | "arrowleft" => VirtualKey::Left,
        "right" | "arrowright" => VirtualKey::Right,
        "z" => VirtualKey::Z,
        "x" => VirtualKey::X,
        "c" => VirtualKey::C,
        "shift" => VirtualKey::Shift,
        "ctrl" | "control" => VirtualKey::Control,
        _ => {
            return Err(PeError::Format(format!(
                "unknown virtual key {value:?}; expected Enter, Escape, Space, arrows, Z, X, C, Shift, or Control"
            )));
        }
    };
    Ok(key)
}

pub(crate) fn runtime_input_snapshot(keyboard_state: &[u8]) -> RuntimeInputSnapshot {
    RuntimeInputSnapshot {
        keys_down: down_key_labels(keyboard_state)
            .into_iter()
            .map(str::to_string)
            .collect(),
        raw_keyboard_state: keyboard_state.to_vec(),
    }
}

pub(crate) fn active_key_summary(keyboard_state: &[u8]) -> String {
    let active = down_key_labels(keyboard_state);
    if active.is_empty() {
        "none".to_string()
    } else {
        active.join("+")
    }
}

fn down_key_labels(keyboard_state: &[u8]) -> Vec<&'static str> {
    KNOWN_VIRTUAL_KEYS
        .iter()
        .copied()
        .filter(|key| {
            keyboard_state
                .get(key.code() as usize)
                .is_some_and(|state| state & 0x80 != 0)
        })
        .map(VirtualKey::label)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_browser_and_alias_key_names() {
        assert_eq!(parse_virtual_key_name("Enter").unwrap(), VirtualKey::Return);
        assert_eq!(
            parse_virtual_key_name("arrow-left").unwrap(),
            VirtualKey::Left
        );
        assert_eq!(parse_virtual_key_name("ctrl").unwrap(), VirtualKey::Control);
        assert!(parse_virtual_key_name("unknown").is_err());
    }

    #[test]
    fn converts_browser_virtual_key_codes() {
        assert_eq!(VirtualKey::from_code(0x0d), Some(VirtualKey::Return));
        assert_eq!(VirtualKey::from_code(0x5a), Some(VirtualKey::Z));
        assert_eq!(VirtualKey::from_code(0xff), None);
    }

    #[test]
    fn snapshots_active_keys_in_stable_order() {
        let mut keyboard_state = vec![0; 256];
        keyboard_state[VirtualKey::Z.code() as usize] = 0x80;
        keyboard_state[VirtualKey::Return.code() as usize] = 0x80;

        let snapshot = runtime_input_snapshot(&keyboard_state);
        assert_eq!(snapshot.keys_down, vec!["Return", "Z"]);
        assert_eq!(active_key_summary(&keyboard_state), "Return+Z");
        assert_eq!(snapshot.raw_keyboard_state, keyboard_state);
    }
}

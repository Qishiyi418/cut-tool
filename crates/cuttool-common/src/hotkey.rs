//! Global hotkey string parsing, canonical formatting, validation, and Win32
//! `RegisterHotKey` virtual-key / modifier constants.

use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};
use std::str::FromStr;

use thiserror::Error;

/// Win32 `MOD_ALT` modifier flag for `RegisterHotKey`.
pub const MOD_ALT: u32 = 0x0001;
/// Win32 `MOD_CONTROL` modifier flag for `RegisterHotKey`.
pub const MOD_CONTROL: u32 = 0x0002;
/// Win32 `MOD_SHIFT` modifier flag for `RegisterHotKey`.
pub const MOD_SHIFT: u32 = 0x0004;
/// Win32 `MOD_WIN` modifier flag for `RegisterHotKey`.
pub const MOD_WIN: u32 = 0x0008;
/// Win32 `MOD_NOREPEAT` modifier flag for `RegisterHotKey` (Windows 7+).
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Win32 virtual-key (`VK_*`) constants supported by CutTool hotkeys.
pub mod vk {
    pub const BACKSPACE: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const RETURN: u32 = 0x0D;
    pub const ESCAPE: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const PAGE_UP: u32 = 0x21;
    pub const PAGE_DOWN: u32 = 0x22;
    pub const END: u32 = 0x23;
    pub const HOME: u32 = 0x24;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const PRINT_SCREEN: u32 = 0x2C;
    pub const INSERT: u32 = 0x2D;
    pub const DELETE: u32 = 0x2E;

    pub const KEY_0: u32 = 0x30;
    pub const KEY_9: u32 = 0x39;
    pub const KEY_A: u32 = 0x41;
    pub const KEY_Z: u32 = 0x5A;

    pub const F1: u32 = 0x70;
    pub const F24: u32 = 0x87;

    /// Backquote / tilde key (`VK_OEM_3`, typically `` ` `` on US keyboards).
    pub const OEM_3: u32 = 0xC0;
}

/// Bitmask of Win32 `RegisterHotKey` modifier flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers(u32);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const ALT: Self = Self(MOD_ALT);
    pub const CONTROL: Self = Self(MOD_CONTROL);
    pub const SHIFT: Self = Self(MOD_SHIFT);
    pub const WIN: Self = Self(MOD_WIN);
    pub const NOREPEAT: Self = Self(MOD_NOREPEAT);

    const ALL_KEYS_MASK: u32 = MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_WIN;
    const ALL_VALID_MASK: u32 = Self::ALL_KEYS_MASK | MOD_NOREPEAT;

    /// Creates a `Modifiers` mask keeping only valid Win32 hotkey modifier bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL_VALID_MASK)
    }

    /// Returns the raw Win32 bitmask.
    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns `true` if no bits are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if at least one key modifier (`Ctrl`, `Alt`, `Shift`, `Win`) is set.
    #[inline]
    pub const fn has_key_modifier(self) -> bool {
        (self.0 & Self::ALL_KEYS_MASK) != 0
    }

    /// Returns a copy with `other` enabled.
    #[inline]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns a copy with `other` cleared.
    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns a copy with `MOD_NOREPEAT` enabled.
    #[inline]
    pub const fn with_norepeat(self) -> Self {
        Self(self.0 | MOD_NOREPEAT)
    }
}

impl BitOr for Modifiers {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Modifiers {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Modifiers {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

/// Errors produced when parsing or validating a global hotkey string.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HotkeyError {
    #[error("hotkey string cannot be empty")]
    Empty,
    #[error("duplicate modifier '{0}' in hotkey")]
    DuplicateModifier(String),
    #[error("hotkey specifies multiple main keys ('{first}' and '{second}')")]
    MultipleKeys { first: String, second: String },
    #[error("hotkey must include a main key (e.g. 'Ctrl+Shift+A')")]
    MissingKey,
    #[error("unrecognized hotkey token '{0}'")]
    UnknownKey(String),
    #[error("key '{0}' requires at least one modifier (Ctrl, Alt, Shift, or Win)")]
    ModifierRequired(String),
}

/// Parsed, validated Win32 global hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hotkey {
    pub modifiers: Modifiers,
    pub vk: u32,
}

impl Hotkey {
    /// Default capture hotkey string (`"Ctrl+Shift+A"`).
    pub const DEFAULT_STR: &'static str = "Ctrl+Shift+A";

    /// Constructs a `Hotkey` directly from modifiers and a Win32 virtual-key code.
    #[inline]
    pub const fn new(modifiers: Modifiers, vk: u32) -> Self {
        Self { modifiers, vk }
    }

    /// Returns the default capture hotkey (`Ctrl+Shift+A`).
    #[inline]
    pub const fn default_capture() -> Self {
        Self {
            modifiers: Modifiers(MOD_CONTROL | MOD_SHIFT),
            vk: vk::KEY_A,
        }
    }

    /// Parses a human-readable hotkey string such as `"Ctrl+Shift+A"`, `"Alt+F1"`, or `"PrintScreen"`.
    pub fn parse(input: &str) -> Result<Self, HotkeyError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(HotkeyError::Empty);
        }

        let mut modifiers = Modifiers::NONE;
        let mut main_key: Option<(u32, String)> = None;

        for raw in trimmed.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                return Err(HotkeyError::UnknownKey(String::new()));
            }

            if let Some((flag, canonical_name)) = parse_modifier_token(token) {
                if modifiers.contains(flag) {
                    return Err(HotkeyError::DuplicateModifier(canonical_name.to_string()));
                }
                modifiers |= flag;
                continue;
            }

            let parsed_vk =
                parse_key_token(token).ok_or_else(|| HotkeyError::UnknownKey(token.to_string()))?;

            if let Some((_, ref first)) = main_key {
                return Err(HotkeyError::MultipleKeys {
                    first: first.clone(),
                    second: token.to_string(),
                });
            }
            main_key = Some((parsed_vk, token.to_string()));
        }

        let (vk_code, raw_name) = main_key.ok_or(HotkeyError::MissingKey)?;

        if !modifiers.has_key_modifier() && !is_standalone_allowed(vk_code) {
            return Err(HotkeyError::ModifierRequired(
                format_vk_name(vk_code).unwrap_or(raw_name),
            ));
        }

        Ok(Self {
            modifiers,
            vk: vk_code,
        })
    }

    /// Validates a hotkey string without returning the parsed struct.
    pub fn validate(input: &str) -> Result<(), HotkeyError> {
        Self::parse(input).map(|_| ())
    }

    /// Parses and formats a hotkey into canonical form (`Ctrl+Alt+Shift+Win+<Key>`).
    pub fn normalize(input: &str) -> Result<String, HotkeyError> {
        Ok(Self::parse(input)?.to_string())
    }

    /// Returns Win32 modifier flags suitable for `RegisterHotKey`.
    #[inline]
    pub const fn win32_modifiers(&self, no_repeat: bool) -> u32 {
        let base = self.modifiers.bits() & Modifiers::ALL_KEYS_MASK;
        if no_repeat {
            base | MOD_NOREPEAT
        } else {
            base
        }
    }

    /// Returns the Win32 virtual-key code suitable for `RegisterHotKey`.
    #[inline]
    pub const fn win32_vk(&self) -> u32 {
        self.vk
    }

    /// Returns the canonical name of the main key, if recognized.
    pub fn key_name(&self) -> Option<String> {
        format_vk_name(self.vk)
    }
}

impl Default for Hotkey {
    fn default() -> Self {
        Self::default_capture()
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if self.modifiers.contains(Modifiers::CONTROL) {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.contains(Modifiers::ALT) {
            parts.push("Alt".to_string());
        }
        if self.modifiers.contains(Modifiers::SHIFT) {
            parts.push("Shift".to_string());
        }
        if self.modifiers.contains(Modifiers::WIN) {
            parts.push("Win".to_string());
        }
        match format_vk_name(self.vk) {
            Some(name) => parts.push(name),
            None => parts.push(format!("0x{:02X}", self.vk)),
        }
        f.write_str(&parts.join("+"))
    }
}

impl FromStr for Hotkey {
    type Err = HotkeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

fn is_standalone_allowed(vk_code: u32) -> bool {
    (vk::F1..=vk::F24).contains(&vk_code) || vk_code == vk::PRINT_SCREEN
}

fn parse_modifier_token(token: &str) -> Option<(Modifiers, &'static str)> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some((Modifiers::CONTROL, "Ctrl")),
        "alt" | "menu" => Some((Modifiers::ALT, "Alt")),
        "shift" => Some((Modifiers::SHIFT, "Shift")),
        "win" | "super" | "meta" | "windows" => Some((Modifiers::WIN, "Win")),
        _ => None,
    }
}

fn parse_key_token(token: &str) -> Option<u32> {
    if token.len() == 1 {
        let ch = token.as_bytes()[0].to_ascii_uppercase();
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            return Some(ch as u32);
        }
        if ch == b'`' || ch == b'~' {
            return Some(vk::OEM_3);
        }
        return None;
    }

    let lower = token.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('f') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = rest.parse::<u32>() {
                if (1..=24).contains(&num) {
                    return Some(vk::F1 + (num - 1));
                }
            }
        }
    }

    match lower.as_str() {
        "space" => Some(vk::SPACE),
        "tab" => Some(vk::TAB),
        "enter" | "return" => Some(vk::RETURN),
        "esc" | "escape" => Some(vk::ESCAPE),
        "backspace" | "bksp" => Some(vk::BACKSPACE),
        "insert" | "ins" => Some(vk::INSERT),
        "delete" | "del" => Some(vk::DELETE),
        "home" => Some(vk::HOME),
        "end" => Some(vk::END),
        "pageup" | "pgup" => Some(vk::PAGE_UP),
        "pagedown" | "pgdn" => Some(vk::PAGE_DOWN),
        "left" => Some(vk::LEFT),
        "up" => Some(vk::UP),
        "right" => Some(vk::RIGHT),
        "down" => Some(vk::DOWN),
        "printscreen" | "prtsc" | "prtscr" | "snapshot" => Some(vk::PRINT_SCREEN),
        "backquote" | "tilde" => Some(vk::OEM_3),
        _ => None,
    }
}

fn format_vk_name(vk_code: u32) -> Option<String> {
    match vk_code {
        vk::KEY_0..=vk::KEY_9 | vk::KEY_A..=vk::KEY_Z => Some((vk_code as u8 as char).to_string()),
        vk::F1..=vk::F24 => Some(format!("F{}", (vk_code - vk::F1) + 1)),
        vk::SPACE => Some("Space".to_string()),
        vk::TAB => Some("Tab".to_string()),
        vk::RETURN => Some("Enter".to_string()),
        vk::ESCAPE => Some("Escape".to_string()),
        vk::BACKSPACE => Some("Backspace".to_string()),
        vk::INSERT => Some("Insert".to_string()),
        vk::DELETE => Some("Delete".to_string()),
        vk::HOME => Some("Home".to_string()),
        vk::END => Some("End".to_string()),
        vk::PAGE_UP => Some("PageUp".to_string()),
        vk::PAGE_DOWN => Some("PageDown".to_string()),
        vk::LEFT => Some("Left".to_string()),
        vk::UP => Some("Up".to_string()),
        vk::RIGHT => Some("Right".to_string()),
        vk::DOWN => Some("Down".to_string()),
        vk::PRINT_SCREEN => Some("PrintScreen".to_string()),
        vk::OEM_3 => Some("Backquote".to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_default_hotkey() {
        let hk = Hotkey::parse("shift + ctrl + a").unwrap();
        assert_eq!(hk, Hotkey::default_capture());
        assert_eq!(hk.win32_modifiers(false), MOD_CONTROL | MOD_SHIFT);
        assert_eq!(
            hk.win32_modifiers(true),
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT
        );
        assert_eq!(hk.win32_vk(), vk::KEY_A);
        assert_eq!(hk.to_string(), "Ctrl+Shift+A");
        assert_eq!(Hotkey::normalize("SUPER+alt+f12").unwrap(), "Alt+Win+F12");
    }

    #[test]
    fn allows_standalone_function_keys_and_print_screen() {
        let f1 = Hotkey::parse("F1").unwrap();
        assert_eq!(f1.modifiers, Modifiers::NONE);
        assert_eq!(f1.vk, vk::F1);
        assert_eq!(f1.to_string(), "F1");

        let f24 = Hotkey::parse("f24").unwrap();
        assert_eq!(f24.vk, vk::F24);

        let prt = Hotkey::parse("PrtSc").unwrap();
        assert_eq!(prt.vk, vk::PRINT_SCREEN);
        assert_eq!(prt.to_string(), "PrintScreen");
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        assert_eq!(Hotkey::parse(""), Err(HotkeyError::Empty));
        assert_eq!(Hotkey::parse("   "), Err(HotkeyError::Empty));
        assert_eq!(Hotkey::parse("Ctrl+Shift"), Err(HotkeyError::MissingKey));
        assert_eq!(
            Hotkey::parse("Ctrl+Ctrl+A"),
            Err(HotkeyError::DuplicateModifier("Ctrl".to_string()))
        );
        assert_eq!(
            Hotkey::parse("Ctrl+A+B"),
            Err(HotkeyError::MultipleKeys {
                first: "A".to_string(),
                second: "B".to_string(),
            })
        );
        assert_eq!(
            Hotkey::parse("A"),
            Err(HotkeyError::ModifierRequired("A".to_string()))
        );
        assert_eq!(
            Hotkey::parse("Space"),
            Err(HotkeyError::ModifierRequired("Space".to_string()))
        );
        assert!(matches!(
            Hotkey::parse("Ctrl+F25"),
            Err(HotkeyError::UnknownKey(_))
        ));
        assert!(matches!(
            Hotkey::parse("Ctrl+"),
            Err(HotkeyError::UnknownKey(_))
        ));
    }
}

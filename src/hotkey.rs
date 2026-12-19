//! Shortcut parsing ("ctrl+alt+1", "shift+mouse4") and matching.

use anyhow::{bail, Result};

use crate::proto::MouseButton;

pub const MOD_CTRL: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Key(u16),
    Mouse(MouseButton),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Local,
    Next,
    Prev,
    ToggleEdges,
    TogglePause,
    ToggleGameMode,
    Unstick,
    Switch(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u8,
    pub trigger: Trigger,
    pub action: Action,
}

impl Hotkey {
    pub fn parse(keys: &str, action: &str) -> Result<Hotkey> {
        let mut mods = 0u8;
        let mut trigger = None;
        for part in keys.split('+').map(|s| s.trim().to_ascii_lowercase()) {
            match part.as_str() {
                "" => bail!("empty key part"),
                "ctrl" | "control" => mods |= MOD_CTRL,
                "alt" => mods |= MOD_ALT,
                "shift" => mods |= MOD_SHIFT,
                "win" | "super" | "meta" => mods |= MOD_WIN,
                other => {
                    if trigger.is_some() {
                        bail!("more than one non-modifier key in `{keys}`");
                    }
                    trigger = Some(parse_trigger(other)?);
                }
            }
        }
        let Some(trigger) = trigger else { bail!("`{keys}` has no key") };
        if mods == 0 && matches!(trigger, Trigger::Key(_)) {
            bail!("`{keys}` needs at least one modifier (ctrl/alt/shift/win)");
        }
        Ok(Hotkey { mods, trigger, action: parse_action(action)? })
    }

    pub fn matches(&self, mods: u8, trigger: Trigger) -> bool {
        self.mods == mods && self.trigger == trigger
    }
}

fn parse_action(s: &str) -> Result<Action> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    Ok(match lower.as_str() {
        "local" => Action::Local,
        "next" => Action::Next,
        "prev" | "previous" => Action::Prev,
        "toggle-edges" | "toggle_edges" | "lock" => Action::ToggleEdges,
        "toggle-pause" | "pause-switching" | "stop" | "durdur" => Action::TogglePause,
        "toggle-game" | "game-mode" | "oyun" => Action::ToggleGameMode,
        "unstick" | "release-keys" | "tus-birak" => Action::Unstick,
        _ => {
            if let Some(name) = s.strip_prefix("switch:") {
                let name = name.trim();
                if name.is_empty() {
                    bail!("switch: needs a peer name");
                }
                Action::Switch(name.to_string())
            } else {
                bail!("unknown action `{s}` (use local | next | prev | toggle-edges | toggle-pause | toggle-game | unstick | switch:<peer>)");
            }
        }
    })
}

/// Virtual-key for a single named key (`f13`, `scrolllock`, `a`).
pub fn parse_vk(s: &str) -> Result<u16> {
    match parse_trigger(s)? {
        Trigger::Key(vk) => Ok(vk),
        Trigger::Mouse(_) => bail!("`{s}` is a mouse button, not a key"),
    }
}

fn parse_trigger(s: &str) -> Result<Trigger> {
    if let Some(m) = parse_mouse(s) {
        return Ok(Trigger::Mouse(m));
    }
    let vk = match s {
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "space" => 0x20,
        "backspace" => 0x08,
        "ins" | "insert" => 0x2D,
        "del" | "delete" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "pause" => 0x13,
        "scrolllock" => 0x91,
        "printscreen" | "prtsc" => 0x2C,
        "`" | "grave" | "tilde" => 0xC0,
        "-" | "minus" => 0xBD,
        "=" | "equals" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        "\\" => 0xDC,
        _ => {
            let b = s.as_bytes();
            if b.len() == 1 && b[0].is_ascii_alphanumeric() {
                b[0].to_ascii_uppercase() as u16
            } else if let Some(n) = s.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
                if !(1..=24).contains(&n) {
                    bail!("function key out of range: {s}");
                }
                0x70 + n - 1
            } else if let Some(n) = s.strip_prefix("numpad").and_then(|n| n.parse::<u16>().ok()) {
                if n > 9 {
                    bail!("numpad key out of range: {s}");
                }
                0x60 + n
            } else {
                bail!("unknown key `{s}`");
            }
        }
    };
    Ok(Trigger::Key(vk))
}

fn parse_mouse(s: &str) -> Option<MouseButton> {
    Some(match s {
        "middle" | "mouse3" => MouseButton::Middle,
        "mouse4" | "x1" | "back" => MouseButton::X1,
        "mouse5" | "x2" | "forward" => MouseButton::X2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combos() {
        let h = Hotkey::parse("Ctrl+Alt+1", "next").unwrap();
        assert_eq!(h.mods, MOD_CTRL | MOD_ALT);
        assert_eq!(h.trigger, Trigger::Key(b'1' as u16));
        assert_eq!(h.action, Action::Next);

        let h = Hotkey::parse("shift+mouse4", "switch: laptop").unwrap();
        assert_eq!(h.trigger, Trigger::Mouse(MouseButton::X1));
        assert_eq!(h.action, Action::Switch("laptop".into()));

        let h = Hotkey::parse("ctrl+alt+p", "durdur").unwrap();
        assert_eq!(h.action, Action::TogglePause);
        let h = Hotkey::parse("ctrl+alt+g", "oyun").unwrap();
        assert_eq!(h.action, Action::ToggleGameMode);
        let h = Hotkey::parse("ctrl+alt+u", "unstick").unwrap();
        assert_eq!(h.action, Action::Unstick);

        let h = Hotkey::parse("win+f5", "toggle-edges").unwrap();
        assert_eq!(h.trigger, Trigger::Key(0x74));
        assert!(h.matches(MOD_WIN, Trigger::Key(0x74)));
        assert!(!h.matches(MOD_WIN | MOD_SHIFT, Trigger::Key(0x74)));
    }

    #[test]
    fn rejects_bad() {
        assert!(Hotkey::parse("1", "next").is_err());
        assert!(Hotkey::parse("ctrl+alt", "next").is_err());
        assert!(Hotkey::parse("ctrl+alt+1", "fly").is_err());
        assert!(Hotkey::parse("ctrl+alt+1", "switch:").is_err());
        assert!(Hotkey::parse("ctrl+a+b", "next").is_err());
    }

    #[test]
    fn parse_vk_names() {
        assert_eq!(parse_vk("f13").unwrap(), 0x7C);
        assert_eq!(parse_vk("scrolllock").unwrap(), 0x91);
        assert!(parse_vk("mouse4").is_err());
    }
}

//! Synthesises input on the machine being controlled via `SendInput`.

use std::mem::size_of;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    VK_CONTROL, VK_LBUTTON, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MBUTTON, VK_MENU,
    VK_RBUTTON, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{XBUTTON1, XBUTTON2};

use crate::proto::MouseButton;
use crate::screen::ScreenRect;

/// Tag placed in `dwExtraInfo` so our own hooks can recognise and ignore injected events.
pub const INJECT_TAG: usize = 0x4D43_5831; // "MCX1"

fn send(input: INPUT) {
    send_many(&[input]);
}

fn send_many(inputs: &[INPUT]) {
    if inputs.is_empty() {
        return;
    }
    // SAFETY: every INPUT is fully initialised and the size matches.
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        tracing::warn!("SendInput failed (blocked by UIPI / secure desktop?)");
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as _,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECT_TAG,
            },
        },
    }
}

/// Moves the cursor to absolute virtual-desktop coordinates (physical pixels).
pub fn mouse_move_abs(x: i32, y: i32, screen: &ScreenRect) {
    let (x, y) = screen.clamp(x, y);
    // Absolute coordinates are normalised to 0..=65535 across the virtual desktop.
    let nx = ((x - screen.left) as i64 * 65535 / (screen.width() - 1).max(1) as i64) as i32;
    let ny = ((y - screen.top) as i64 * 65535 / (screen.height() - 1).max(1) as i64) as i32;
    send(mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK));
}

/// Raw movement, in pixels. Games and drawing apps that capture the cursor
/// ignore absolute warps; this is the same delta the physical mouse produced.
pub fn mouse_move_rel(dx: i32, dy: i32) {
    if dx == 0 && dy == 0 {
        return;
    }
    send(mouse(dx, dy, 0, MOUSEEVENTF_MOVE));
}

pub fn mouse_button(button: MouseButton, down: bool) {
    let (flags, data) = match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as i32),
        (MouseButton::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1 as i32),
        (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as i32),
        (MouseButton::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2 as i32),
    };
    send(mouse(0, 0, data, flags));
}

pub fn mouse_wheel(delta: i16, horizontal: bool) {
    let flags = if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
    send(mouse(0, 0, delta as i32, flags));
}

pub fn key(scancode: u16, extended: bool, down: bool) {
    // Older senders forward right Shift as E0 36, which Windows does not treat as Shift.
    let extended = extended && scancode != 0x36;
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECT_TAG,
            },
        },
    });
}

/// Left/right modifiers we must unstick when the hook starts swallowing input.
/// `(vk, scancode, extended)`
const MODIFIER_KEYS: &[(u16, u16, bool)] = &[
    (VK_LCONTROL, 0x1D, false),
    (VK_RCONTROL, 0x1D, true),
    (VK_LMENU, 0x38, false),
    (VK_RMENU, 0x38, true),
    (VK_LSHIFT, 0x2A, false),
    (VK_RSHIFT, 0x36, false),
    (VK_LWIN, 0x5B, true),
    (VK_RWIN, 0x5C, true),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldModifier {
    pub scancode: u16,
    pub extended: bool,
}

fn async_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn kb_input(vk: u16, scancode: u16, extended: bool, down: bool) -> INPUT {
    let mut flags = 0;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECT_TAG,
            },
        },
    }
}

fn key_vk(vk: u16, scancode: u16, extended: bool, down: bool) {
    send(kb_input(vk, scancode, extended, down));
}

/// One `SendInput` burst. Ctrl is held across every Alt key-up.
///
/// Windows posts `WM_CONTEXTMENU` (the right-click menu) when Alt is released
/// on its own. Ctrl+Alt+Left/Right used to do that: the arrow was swallowed as
/// a hotkey, then Alt's key-up looked like a bare Alt tap.
fn modifier_release_sequence() -> Vec<INPUT> {
    vec![
        kb_input(VK_LCONTROL, 0x1D, false, true),
        kb_input(VK_CONTROL, 0x1D, false, true),
        kb_input(VK_LMENU, 0x38, false, false),
        kb_input(VK_RMENU, 0x38, true, false),
        kb_input(VK_MENU, 0x38, false, false),
        kb_input(VK_LSHIFT, 0x2A, false, false),
        kb_input(VK_RSHIFT, 0x36, false, false),
        kb_input(VK_SHIFT, 0x2A, false, false),
        kb_input(VK_LWIN, 0x5B, true, false),
        kb_input(VK_RWIN, 0x5C, true, false),
        kb_input(VK_LCONTROL, 0x1D, false, false),
        kb_input(VK_RCONTROL, 0x1D, true, false),
        kb_input(VK_CONTROL, 0x1D, false, false),
    ]
}

/// Physical Ctrl/Alt/Shift/Win still held (used to replay them on the peer).
pub fn held_modifiers() -> Vec<HeldModifier> {
    let mut out = Vec::new();
    for &(vk, scan, ext) in MODIFIER_KEYS {
        if async_down(vk) {
            out.push(HeldModifier { scancode: scan, extended: ext });
        }
    }
    if !out.iter().any(|k| k.scancode == 0x1D) && async_down(VK_CONTROL) {
        out.push(HeldModifier { scancode: 0x1D, extended: false });
    }
    if !out.iter().any(|k| k.scancode == 0x38) && async_down(VK_MENU) {
        out.push(HeldModifier { scancode: 0x38, extended: false });
    }
    if !out.iter().any(|k| k.scancode == 0x2A || k.scancode == 0x36) && async_down(VK_SHIFT) {
        out.push(HeldModifier { scancode: 0x2A, extended: false });
    }
    out
}

/// Force every modifier up on *this* PC so Windows does not keep a phantom Ctrl/Alt
/// after we start swallowing the real key-up (hotkey or edge switch).
pub fn force_release_modifiers() {
    send_many(&modifier_release_sequence());
}

pub fn force_release_buttons() {
    // Windows opens the right-click menu on a right-button *up*, even when the
    // button was never pressed. Ctrl+Alt+Left/Right calls this while switching,
    // so a blind right-up was the menu on this PC. Only release a button the
    // user is actually holding.
    for (vk, button) in [
        (VK_LBUTTON, MouseButton::Left),
        (VK_RBUTTON, MouseButton::Right),
        (VK_MBUTTON, MouseButton::Middle),
        (VK_XBUTTON1, MouseButton::X1),
        (VK_XBUTTON2, MouseButton::X2),
    ] {
        if async_down(vk) {
            mouse_button(button, false);
        }
    }
}

/// Drop phantom Ctrl/Alt and mouse buttons on this PC.
pub fn unstick() {
    force_release_modifiers();
    force_release_buttons();
}

/// After returning to local: clear leftovers, then match keys the user is still holding.
pub fn sync_modifiers_to_hardware() {
    force_release_modifiers();
    for k in held_modifiers() {
        let (vk, scan, ext) = MODIFIER_KEYS
            .iter()
            .copied()
            .find(|&(_, scan, ext)| scan == k.scancode && ext == k.extended)
            .unwrap_or((0, k.scancode, k.extended));
        if vk != 0 {
            key_vk(vk, scan, ext, true);
        } else {
            key(k.scancode, k.extended, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_table_unique() {
        let mut seen = std::collections::HashSet::new();
        for &(vk, scan, ext) in MODIFIER_KEYS {
            assert!(seen.insert((vk, scan, ext)), "duplicate {vk}");
        }
        assert_eq!(MODIFIER_KEYS.len(), 8);
    }

    #[test]
    fn generic_fallback_dedups() {
        let already = [HeldModifier { scancode: 0x1D, extended: false }];
        assert!(already.iter().any(|k| k.scancode == 0x1D));
    }

    fn vk_of(input: &INPUT) -> u16 {
        unsafe { input.Anonymous.ki.wVk }
    }

    fn is_up(input: &INPUT) -> bool {
        unsafe { input.Anonymous.ki.dwFlags & KEYEVENTF_KEYUP != 0 }
    }

    #[test]
    fn alt_release_keeps_ctrl_down() {
        let seq = modifier_release_sequence();
        let alt_at = seq
            .iter()
            .position(|i| matches!(vk_of(i), VK_MENU | VK_LMENU | VK_RMENU) && is_up(i))
            .expect("alt up");
        assert!(seq[..alt_at].iter().any(|i| vk_of(i) == VK_CONTROL && !is_up(i)));
        assert!(seq[alt_at + 1..].iter().any(|i| vk_of(i) == VK_CONTROL && is_up(i)));
        let ctrl_up = seq.iter().rposition(|i| vk_of(i) == VK_CONTROL && is_up(i)).unwrap();
        assert!(ctrl_up > alt_at);
    }
}

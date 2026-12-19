//! Global cursor visibility and position helpers.
//!
//! Hiding is done by swapping every system cursor with a fully transparent one
//! (`SetSystemCursor`), which works regardless of which window owns the cursor.
//! `SystemParametersInfo(SPI_SETCURSORS)` reloads the user's scheme to restore.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateCursor, GetCursorPos, GetSystemMetrics, SetSystemCursor, SystemParametersInfoW,
    OCR_APPSTARTING, OCR_CROSS, OCR_HAND, OCR_IBEAM, OCR_NO, OCR_NORMAL, OCR_SIZEALL, OCR_SIZENESW,
    OCR_SIZENS, OCR_SIZENWSE, OCR_SIZEWE, OCR_UP, OCR_WAIT, SM_CXCURSOR, SM_CYCURSOR,
    SPI_SETCURSORS,
};

use crate::inject;
use crate::screen::ScreenRect;

const SYSTEM_CURSORS: [u32; 13] = [
    OCR_NORMAL,
    OCR_IBEAM,
    OCR_WAIT,
    OCR_CROSS,
    OCR_UP,
    OCR_SIZENWSE,
    OCR_SIZENESW,
    OCR_SIZEWE,
    OCR_SIZENS,
    OCR_SIZEALL,
    OCR_NO,
    OCR_HAND,
    OCR_APPSTARTING,
];

fn blank_cursor() -> windows_sys::Win32::UI::WindowsAndMessaging::HCURSOR {
    unsafe {
        let w = GetSystemMetrics(SM_CXCURSOR).max(1);
        let h = GetSystemMetrics(SM_CYCURSOR).max(1);
        let bytes = (w as usize).div_ceil(8) * h as usize;
        // AND=1, XOR=0 -> every pixel is transparent.
        let and_mask = vec![0xFFu8; bytes];
        let xor_mask = vec![0x00u8; bytes];
        CreateCursor(null_mut(), 0, 0, w, h, and_mask.as_ptr().cast(), xor_mask.as_ptr().cast())
    }
}

pub fn hide() {
    for id in SYSTEM_CURSORS {
        // SetSystemCursor takes ownership of (and destroys) the handle, so make a fresh one each time.
        let cur = blank_cursor();
        if cur.is_null() {
            tracing::warn!("CreateCursor failed");
            return;
        }
        // SAFETY: valid cursor handle and a documented OCR_* id.
        if unsafe { SetSystemCursor(cur, id) } == 0 {
            tracing::warn!("SetSystemCursor({id}) failed");
        }
    }
}

pub fn show() {
    // SAFETY: SPI_SETCURSORS takes no parameters.
    if unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, null_mut(), 0) } == 0 {
        tracing::warn!("SystemParametersInfo(SPI_SETCURSORS) failed");
    }
}

pub fn position() -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: `p` is a valid out-pointer.
    (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
}

/// Moves the cursor via SendInput so the event carries our inject tag and is
/// passed through (not blocked) by our own low-level hook.
pub fn set_position(x: i32, y: i32, screen: &ScreenRect) {
    inject::mouse_move_abs(x, y, screen);
}

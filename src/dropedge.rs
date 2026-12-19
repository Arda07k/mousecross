//! A thin strip along the outer screen edge while the left button is held.
//! Explorer can drop files onto it; they are then streamed to the neighbour
//! on that edge. The strip is hidden the rest of the time so it never blocks
//! clicks or edge switching.

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, RegisterClassW, SetTimer, SetWindowPos,
    ShowWindow, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_DROPFILES,
    WM_POWERBROADCAST, WM_TIMER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WNDCLASSW, HWND_TOPMOST,
};

use crate::capture::{self, CaptureEvent};
use crate::config::Edge;
use crate::screen::Desktop;

const EDGE_LEFT: u8 = 1;
const EDGE_RIGHT: u8 = 2;
const EDGE_TOP: u8 = 4;
const EDGE_BOTTOM: u8 = 8;

static HWND_DROP: AtomicIsize = AtomicIsize::new(0);
static EDGE_MASK: AtomicU8 = AtomicU8::new(0);

pub fn set_edges(has_left: bool, has_right: bool, has_top: bool, has_bottom: bool) {
    let mut m = 0u8;
    if has_left {
        m |= EDGE_LEFT;
    }
    if has_right {
        m |= EDGE_RIGHT;
    }
    if has_top {
        m |= EDGE_TOP;
    }
    if has_bottom {
        m |= EDGE_BOTTOM;
    }
    EDGE_MASK.store(m, Ordering::Relaxed);
}

pub fn install() {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class: Vec<u16> = "MouseCrossDrop\0".encode_utf16().collect();
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(drop_proc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        wc.hbrBackground = GetStockObject(BLACK_BRUSH);
        if RegisterClassW(&wc) == 0 && wc.lpszClassName.is_null() {
            return;
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        DragAcceptFiles(hwnd, 1);
        SetTimer(hwnd, 1, 80, None);
        HWND_DROP.store(hwnd as isize, Ordering::Relaxed);
    }
}

unsafe extern "system" fn drop_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        tick(hwnd);
        return 0;
    }
    if msg == WM_DROPFILES {
        take_files(hwnd, wparam as HDROP);
        return 0;
    }
    if msg == WM_POWERBROADCAST {
        // PBT_APMRESUMEAUTOMATIC = 0x12, PBT_APMRESUMESUSPEND = 0x7
        let ev = wparam as u32;
        if ev == 0x12 || ev == 0x7 {
            capture::emit_public(CaptureEvent::Resume);
        }
        return 1;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn tick(hwnd: HWND) {
    if capture::is_remote() || EDGE_MASK.load(Ordering::Relaxed) == 0 {
        hide(hwnd);
        return;
    }
    let down = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) } as u16 & 0x8000 != 0;
    if !down {
        hide(hwnd);
        return;
    }
    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        hide(hwnd);
        return;
    }
    let Some((edge, x, y, w, h)) = approaching(pt.x, pt.y) else {
        hide(hwnd);
        return;
    };
    let bit = match edge {
        Edge::Left => EDGE_LEFT,
        Edge::Right => EDGE_RIGHT,
        Edge::Top => EDGE_TOP,
        Edge::Bottom => EDGE_BOTTOM,
    };
    if EDGE_MASK.load(Ordering::Relaxed) & bit == 0 {
        hide(hwnd);
        return;
    }
    unsafe {
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

fn hide(hwnd: HWND) {
    unsafe { ShowWindow(hwnd, SW_HIDE) };
}

fn approaching(x: i32, y: i32) -> Option<(Edge, i32, i32, i32, i32)> {
    let desk = Desktop::query();
    let mon = desk.monitor_at(x, y)?;
    let pad = 28i32;
    let thick = 18i32;
    let sides = [
        (Edge::Left, x - mon.left, mon.left, mon.top, thick, mon.height()),
        (Edge::Right, mon.right - 1 - x, mon.right - thick, mon.top, thick, mon.height()),
        (Edge::Top, y - mon.top, mon.left, mon.top, mon.width(), thick),
        (Edge::Bottom, mon.bottom - 1 - y, mon.left, mon.bottom - thick, mon.width(), thick),
    ];
    let mut best: Option<(i32, Edge, i32, i32, i32, i32)> = None;
    for (edge, dist, sx, sy, w, h) in sides {
        if dist < 0 || dist > pad {
            continue;
        }
        let (ox, oy) = match edge {
            Edge::Left => (x - 1, y),
            Edge::Right => (x + 1, y),
            Edge::Top => (x, y - 1),
            Edge::Bottom => (x, y + 1),
        };
        if desk.contains(ox, oy) {
            continue;
        }
        if best.map(|(d, ..)| dist < d).unwrap_or(true) {
            best = Some((dist, edge, sx, sy, w, h));
        }
    }
    best.map(|(_, edge, sx, sy, w, h)| (edge, sx, sy, w, h))
}

fn take_files(hwnd: HWND, drop: HDROP) {
    unsafe {
        let count = DragQueryFileW(drop, 0xFFFF, std::ptr::null_mut(), 0);
        let mut paths = Vec::new();
        for i in 0..count {
            let n = DragQueryFileW(drop, i, std::ptr::null_mut(), 0);
            if n == 0 {
                continue;
            }
            let mut buf = vec![0u16; n as usize + 1];
            DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
            let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            let s = String::from_utf16_lossy(&buf[..len]);
            if !s.is_empty() {
                paths.push(PathBuf::from(s));
            }
        }
        DragFinish(drop);
        ShowWindow(hwnd, SW_HIDE);
        if paths.is_empty() {
            return;
        }
        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let edge = approaching(pt.x, pt.y).map(|(e, ..)| e).unwrap_or(Edge::Right);
        capture::emit_public(CaptureEvent::DropFiles { edge, paths });
    }
}

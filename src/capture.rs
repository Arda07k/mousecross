//! Captures physical input on the machine that owns the mouse/keyboard.
//!
//! Runs on a dedicated OS thread with its own message loop:
//! * Raw Input (`WM_INPUT`) delivers relative mouse deltas even while the
//!   cursor is pinned, which is what we forward to the remote machine.
//! * `WH_MOUSE_LL` / `WH_KEYBOARD_LL` hooks observe button/key events and,
//!   while control is remote, swallow them so they never reach local windows.
//! * The same thread hosts the tray icon (it needs a message loop too).

use std::cell::Cell;
use std::collections::HashSet;
use std::mem::{size_of, MaybeUninit};
use std::ptr::null_mut;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;
use std::sync::{OnceLock, RwLock};

use anyhow::{anyhow, Result};
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
    RegisterClassW, SetWindowsHookExW, TranslateMessage, HC_ACTION, HWND_MESSAGE,
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_INPUT, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, XBUTTON1, XBUTTON2,
};

use crate::config::Edge;
use crate::hotkey::{Hotkey, Trigger, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
use crate::inject::INJECT_TAG;
use crate::proto::MouseButton;
use crate::screen::{self, ScreenRect};
use crate::tray::{self, TrayInit, WM_TRAY_UPDATE};

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureEvent {
    /// Physical cursor touched an edge while control is local.
    EdgeHit { edge: Edge, ratio: f32 },
    MouseMove { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, down: bool },
    MouseWheel { delta: i16, horizontal: bool },
    Key { scancode: u16, extended: bool, down: bool },
    /// Ctrl+Alt+Shift+Esc pressed.
    Emergency,
    /// A configured shortcut fired (index into the hotkey table).
    Hotkey(usize),
    /// Files dropped on the outer-edge strip.
    DropFiles { edge: Edge, paths: Vec<PathBuf> },
    /// The PC resumed from sleep.
    Resume,
}

pub struct CaptureOptions {
    pub emergency_hotkey: bool,
    pub hotkeys: Vec<Hotkey>,
    pub tray: Option<TrayInit>,
}

/// When true, hooks swallow local input and forward it instead.
static REMOTE: AtomicBool = AtomicBool::new(false);
static TX: OnceLock<UnboundedSender<CaptureEvent>> = OnceLock::new();
static EMERGENCY_ENABLED: AtomicBool = AtomicBool::new(true);
static HOTKEYS: RwLock<Vec<Hotkey>> = RwLock::new(Vec::new());
static EDGE_DWELL_MS: AtomicU32 = AtomicU32::new(0);
static EDGE_CORNER_PX: AtomicU32 = AtomicU32::new(8);
static EDGE_PRIMARY: AtomicBool = AtomicBool::new(false);
static MEDIA_KEYS_LOCAL: AtomicBool = AtomicBool::new(true);
static LOCAL_WIN: AtomicBool = AtomicBool::new(false);
static LOCAL_ALT_TAB: AtomicBool = AtomicBool::new(false);
static LOCAL_PRINT: AtomicBool = AtomicBool::new(false);
static LOCAL_EXTRA: OnceLock<RwLock<HashSet<u16>>> = OnceLock::new();
static FULLSCREEN_LOCK: AtomicBool = AtomicBool::new(false);

pub fn set_remote(on: bool) {
    REMOTE.store(on, Ordering::SeqCst);
}

pub fn is_remote() -> bool {
    REMOTE.load(Ordering::SeqCst)
}

pub fn set_hotkeys(hotkeys: Vec<Hotkey>) {
    *HOTKEYS.write().unwrap_or_else(|e| e.into_inner()) = hotkeys;
}

pub fn apply_runtime(cfg: &crate::config::Config) {
    EDGE_DWELL_MS.store(cfg.edge_dwell_ms, Ordering::Relaxed);
    EDGE_CORNER_PX.store(cfg.edge_corner_px, Ordering::Relaxed);
    EDGE_PRIMARY.store(cfg.edge_primary_only, Ordering::Relaxed);
    MEDIA_KEYS_LOCAL.store(cfg.media_keys_local, Ordering::Relaxed);
    LOCAL_WIN.store(cfg.local_win, Ordering::Relaxed);
    LOCAL_ALT_TAB.store(cfg.local_alt_tab, Ordering::Relaxed);
    LOCAL_PRINT.store(cfg.local_print_screen, Ordering::Relaxed);
    let extra: HashSet<u16> = cfg
        .local_extra_keys
        .iter()
        .filter_map(|n| crate::hotkey::parse_vk(n).ok())
        .collect();
    *LOCAL_EXTRA
        .get_or_init(|| RwLock::new(HashSet::new()))
        .write()
        .unwrap_or_else(|e| e.into_inner()) = extra;
    FULLSCREEN_LOCK.store(cfg.fullscreen_lock, Ordering::Relaxed);
    EMERGENCY_ENABLED.store(cfg.emergency_hotkey, Ordering::Relaxed);
    let has = |edge: Edge| cfg.peers.iter().any(|p| p.enabled && p.edge == edge);
    crate::dropedge::set_edges(has(Edge::Left), has(Edge::Right), has(Edge::Top), has(Edge::Bottom));
}

fn emit(ev: CaptureEvent) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(ev);
    }
}

pub fn emit_public(ev: CaptureEvent) {
    emit(ev);
}

/// Starts the capture thread. Returns once hooks are installed (or fails).
pub fn spawn(tx: UnboundedSender<CaptureEvent>, opts: CaptureOptions) -> Result<()> {
    TX.set(tx).map_err(|_| anyhow!("capture already started"))?;
    EMERGENCY_ENABLED.store(opts.emergency_hotkey, Ordering::SeqCst);
    set_hotkeys(opts.hotkeys);

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let tray_init = opts.tray;
    std::thread::Builder::new()
        .name("mc-capture".into())
        .spawn(move || {
            match unsafe { init(tray_init) } {
                Ok(()) => {
                    let _ = ready_tx.send(Ok(()));
                    unsafe { message_loop() };
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })?;
    ready_rx.recv().map_err(|_| anyhow!("capture thread died during init"))?
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn init(tray_init: Option<TrayInit>) -> Result<()> {
    let hinst: HINSTANCE = GetModuleHandleW(null_mut());
    let class_name = wide("MouseCrossCapture");

    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinst;
    wc.lpszClassName = class_name.as_ptr();
    if RegisterClassW(&wc) == 0 {
        return Err(anyhow!("RegisterClassW failed: {}", last_error()));
    }

    let hwnd: HWND = CreateWindowExW(
        0,
        class_name.as_ptr(),
        class_name.as_ptr(),
        0,
        0,
        0,
        0,
        0,
        HWND_MESSAGE,
        null_mut(),
        hinst,
        null_mut(),
    );
    if hwnd.is_null() {
        return Err(anyhow!("CreateWindowExW failed: {}", last_error()));
    }
    // A non-elevated second launch must still be able to ask for the window.
    windows_sys::Win32::UI::WindowsAndMessaging::ChangeWindowMessageFilterEx(
        hwnd,
        crate::window::WM_SHOW_WINDOW,
        windows_sys::Win32::UI::WindowsAndMessaging::MSGFLT_ALLOW,
        null_mut(),
    );

    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01, // Generic Desktop
        usUsage: 0x02,     // Mouse
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    if RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) == 0 {
        return Err(anyhow!("RegisterRawInputDevices failed: {}", last_error()));
    }

    if SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0).is_null() {
        return Err(anyhow!("SetWindowsHookEx(WH_MOUSE_LL) failed: {}", last_error()));
    }
    if SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hinst, 0).is_null() {
        return Err(anyhow!("SetWindowsHookEx(WH_KEYBOARD_LL) failed: {}", last_error()));
    }

    if let Some(t) = tray_init {
        if let Err(e) = tray::init_on_ui_thread(hwnd, t) {
            tracing::warn!("tray icon unavailable: {e:#}");
        }
    }
    crate::dropedge::install();
    Ok(())
}

unsafe fn message_loop() {
    let mut msg: MSG = std::mem::zeroed();
    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT && is_remote() {
        handle_raw_input(lparam);
    } else if msg == WM_TRAY_UPDATE {
        tray::apply_pending();
        return 0;
    } else if msg == crate::window::WM_SHOW_WINDOW {
        crate::window::open();
        return 0;
    }
    // WM_INPUT must still reach DefWindowProc for buffer cleanup.
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn handle_raw_input(lparam: LPARAM) {
    let mut raw = MaybeUninit::<RAWINPUT>::uninit();
    let mut size = size_of::<RAWINPUT>() as u32;
    let got = GetRawInputData(
        lparam as _,
        RID_INPUT,
        raw.as_mut_ptr().cast(),
        &mut size,
        size_of::<RAWINPUTHEADER>() as u32,
    );
    if got == u32::MAX || (got as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    let raw = raw.assume_init();
    if raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    let m = raw.data.mouse;
    const MOUSE_MOVE_ABSOLUTE: u16 = 0x01;
    // Absolute-mode devices (RDP, tablets, our own SendInput) are not forwarded.
    if m.usFlags & MOUSE_MOVE_ABSOLUTE != 0 || m.ulExtraInformation as usize == INJECT_TAG {
        return;
    }
    if m.lLastX != 0 || m.lLastY != 0 {
        emit(CaptureEvent::MouseMove { dx: m.lLastX, dy: m.lLastY });
    }
}

thread_local! {
    static MODS: Cell<u8> = const { Cell::new(0) };
    /// Virtual key whose release must be swallowed because its press was a hotkey.
    static SWALLOW_KEY_UP: Cell<u16> = const { Cell::new(0) };
    static SWALLOW_MOUSE_UP: Cell<Option<MouseButton>> = const { Cell::new(None) };
    /// Modifier bits (ctrl/alt/…) whose key-up must not reach the focused window.
    /// A bare Alt key-up is what opens the right-click menu after Ctrl+Alt+arrows.
    static CHORD_SWALLOW: Cell<u8> = const { Cell::new(0) };
    static EDGE_WATCH: Cell<Option<(Edge, Instant, bool)>> = const { Cell::new(None) };
    static FS_CACHE: Cell<Option<(Instant, bool)>> = const { Cell::new(None) };
}

fn arm_hotkey_chord() {
    let mods = MODS.with(|m| m.get());
    CHORD_SWALLOW.with(|c| c.set(mods));
}

fn take_chord_bit(bit: u8) -> bool {
    CHORD_SWALLOW.with(|c| {
        let cur = c.get();
        if cur & bit == 0 {
            return false;
        }
        c.set(cur & !bit);
        true
    })
}

fn modifier_bit(vk: u16) -> u8 {
    match vk {
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => MOD_CTRL,
        VK_MENU | VK_LMENU | VK_RMENU => MOD_ALT,
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => MOD_SHIFT,
        VK_LWIN | VK_RWIN => MOD_WIN,
        _ => 0,
    }
}

fn hotkey_index(mods: u8, trigger: Trigger) -> Option<usize> {
    let table = HOTKEYS.read().unwrap_or_else(|e| e.into_inner());
    table.iter().position(|h| h.matches(mods, trigger))
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }
    let info = &*(lparam as *const MSLLHOOKSTRUCT);
    if info.flags & LLMHF_INJECTED != 0 || info.dwExtraInfo == INJECT_TAG {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    let msg = wparam as u32;
    let hi = (info.mouseData >> 16) as u16;
    let (button, down) = match msg {
        WM_LBUTTONDOWN => (Some(MouseButton::Left), true),
        WM_LBUTTONUP => (Some(MouseButton::Left), false),
        WM_RBUTTONDOWN => (Some(MouseButton::Right), true),
        WM_RBUTTONUP => (Some(MouseButton::Right), false),
        WM_MBUTTONDOWN => (Some(MouseButton::Middle), true),
        WM_MBUTTONUP => (Some(MouseButton::Middle), false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let b = if hi == XBUTTON1 {
                Some(MouseButton::X1)
            } else if hi == XBUTTON2 {
                Some(MouseButton::X2)
            } else {
                None
            };
            (b, msg == WM_XBUTTONDOWN)
        }
        _ => (None, false),
    };

    // Mouse-button shortcuts take priority in both local and remote mode.
    if let Some(b) = button {
        if down {
            if let Some(idx) = hotkey_index(MODS.with(|m| m.get()), Trigger::Mouse(b)) {
                arm_hotkey_chord();
                SWALLOW_MOUSE_UP.with(|s| s.set(Some(b)));
                emit(CaptureEvent::Hotkey(idx));
                return 1;
            }
        } else if SWALLOW_MOUSE_UP.with(|s| s.get()) == Some(b) {
            SWALLOW_MOUSE_UP.with(|s| s.set(None));
            return 1;
        }
    }

    if !is_remote() {
        if msg == WM_MOUSEMOVE {
            consider_edge(info.pt.x, info.pt.y);
        }
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    // Remote: movement comes from raw input; here we only forward buttons/wheel.
    match msg {
        WM_MOUSEWHEEL => emit(CaptureEvent::MouseWheel { delta: hi as i16, horizontal: false }),
        WM_MOUSEHWHEEL => emit(CaptureEvent::MouseWheel { delta: hi as i16, horizontal: true }),
        _ => {
            if let Some(b) = button {
                emit(CaptureEvent::MouseButton { button: b, down });
            }
        }
    }
    1 // swallow
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }
    let info = &*(lparam as *const KBDLLHOOKSTRUCT);
    if info.flags & LLKHF_INJECTED != 0 || info.dwExtraInfo == INJECT_TAG {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    let down = info.flags & LLKHF_UP == 0;
    let vk = info.vkCode as u16;
    let Some((scancode, extended)) = wire_key(vk, info.scanCode, info.flags & LLKHF_EXTENDED != 0) else {
        return if is_remote() { 1 } else { CallNextHookEx(null_mut(), code, wparam, lparam) };
    };
    let altgr_ctrl = is_altgr_ctrl(vk, info.scanCode);

    let bit = if altgr_ctrl { 0 } else { modifier_bit(vk) };
    if bit != 0 {
        MODS.with(|m| {
            let cur = m.get();
            m.set(if down { cur | bit } else { cur & !bit });
        });
    }
    let mods = MODS.with(|m| m.get());

    if EMERGENCY_ENABLED.load(Ordering::Relaxed)
        && down
        && vk == VK_ESCAPE
        && mods & (MOD_CTRL | MOD_ALT | MOD_SHIFT) == MOD_CTRL | MOD_ALT | MOD_SHIFT
    {
        // Flip the flag here too so the very next event is already local even
        // if the coordinator is momentarily busy.
        set_remote(false);
        arm_hotkey_chord();
        emit(CaptureEvent::Emergency);
        return 1;
    }

    if bit == 0 && !altgr_ctrl {
        if down {
            if let Some(idx) = hotkey_index(mods, Trigger::Key(vk)) {
                arm_hotkey_chord();
                SWALLOW_KEY_UP.with(|s| s.set(vk));
                emit(CaptureEvent::Hotkey(idx));
                return 1;
            }
        } else if SWALLOW_KEY_UP.with(|s| s.get()) == vk {
            SWALLOW_KEY_UP.with(|s| s.set(0));
            return 1;
        }
    }

    // Hotkey modifiers were already delivered on the way down. Swallow the
    // matching key-ups so Explorer never sees a bare Alt release (context menu).
    // If we are still remote, the peer did receive the downs and still needs the ups.
    if bit != 0 && !down && take_chord_bit(bit) {
        if is_remote() {
            emit(CaptureEvent::Key { scancode, extended, down: false });
        }
        return 1;
    }

    if is_remote() && stays_local(vk, mods) {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    if !is_remote() {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    emit(CaptureEvent::Key { scancode, extended, down });
    1 // swallow
}

/// The Ctrl that Windows adds in front of AltGr on layouts such as Turkish Q.
/// It is not a key the user pressed, so it must not complete Ctrl+Alt shortcuts.
fn is_altgr_ctrl(vk: u16, scan: u32) -> bool {
    vk == VK_LCONTROL && scan & 0x200 != 0
}

/// Scancode as the peer must inject it, or `None` for keyboard noise.
///
/// The hook reports right Shift as extended; E0 36 is not Shift when injected,
/// so Shift+. (`:` on Turkish Q) arrived as a plain `.`. The keyboard's fake
/// E0 2A / E0 36 shifts around navigation keys carry no key at all.
fn wire_key(vk: u16, scan: u32, extended: bool) -> Option<(u16, bool)> {
    let sc = (scan & 0xFF) as u16;
    match vk {
        VK_RSHIFT => Some((0x36, false)),
        VK_LSHIFT => Some((0x2A, false)),
        0xFF if extended && matches!(sc, 0x2A | 0x36) => None,
        _ if is_altgr_ctrl(vk, scan) => Some((0x1D, false)),
        _ => Some((sc, extended)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_shift_goes_out_as_plain_shift() {
        assert_eq!(wire_key(VK_RSHIFT, 0x36, true), Some((0x36, false)));
        assert_eq!(wire_key(VK_LSHIFT, 0x2A, false), Some((0x2A, false)));
        assert_eq!(wire_key(0x2E, 0x53, true), Some((0x53, true)));
    }

    #[test]
    fn fake_shift_and_altgr_ctrl() {
        assert_eq!(wire_key(0xFF, 0x2A, true), None);
        assert!(is_altgr_ctrl(VK_LCONTROL, 0x21D));
        assert!(!is_altgr_ctrl(VK_LCONTROL, 0x1D));
        assert_eq!(wire_key(VK_LCONTROL, 0x21D, false), Some((0x1D, false)));
    }
}

fn consider_edge(x: i32, y: i32) {
    if FULLSCREEN_LOCK.load(Ordering::Relaxed) && cached_fullscreen() {
        EDGE_WATCH.with(|w| w.set(None));
        return;
    }
    let corner = EDGE_CORNER_PX.load(Ordering::Relaxed);
    let hit = if EDGE_PRIMARY.load(Ordering::Relaxed) {
        ScreenRect::primary().edge_hit_filtered(x, y, corner)
    } else {
        screen::Desktop::query().outer_edge_hit(x, y, corner)
    };
    let Some((edge, ratio)) = hit else {
        EDGE_WATCH.with(|w| w.set(None));
        return;
    };
    let dwell = EDGE_DWELL_MS.load(Ordering::Relaxed);
    let now = Instant::now();
    let fire = EDGE_WATCH.with(|w| match w.get() {
        Some((prev, since, emitted)) if prev == edge => {
            if emitted {
                false
            } else if dwell == 0 || now.saturating_duration_since(since).as_millis() as u32 >= dwell {
                w.set(Some((edge, since, true)));
                true
            } else {
                false
            }
        }
        _ => {
            w.set(Some((edge, now, dwell == 0)));
            dwell == 0
        }
    });
    if fire {
        emit(CaptureEvent::EdgeHit { edge, ratio });
    }
}

fn stays_local(vk: u16, mods: u8) -> bool {
    if MEDIA_KEYS_LOCAL.load(Ordering::Relaxed) && is_media_vk(vk) {
        return true;
    }
    if LOCAL_WIN.load(Ordering::Relaxed) && matches!(vk, VK_LWIN | VK_RWIN) {
        return true;
    }
    if LOCAL_PRINT.load(Ordering::Relaxed) && vk == 0x2C {
        return true;
    }
    if LOCAL_ALT_TAB.load(Ordering::Relaxed) {
        if vk == 0x09 && mods & MOD_ALT != 0 {
            return true;
        }
        if matches!(vk, VK_MENU | VK_LMENU | VK_RMENU) && mods & MOD_ALT != 0 {
            return true;
        }
    }
    LOCAL_EXTRA
        .get_or_init(|| RwLock::new(HashSet::new()))
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&vk)
}

fn cached_fullscreen() -> bool {
    const TTL: std::time::Duration = std::time::Duration::from_millis(200);
    FS_CACHE.with(|c| {
        let now = Instant::now();
        if let Some((at, was)) = c.get() {
            if now.saturating_duration_since(at) < TTL {
                return was;
            }
        }
        let now_fs = screen::foreground_is_fullscreen();
        c.set(Some((now, now_fs)));
        now_fs
    })
}

fn is_media_vk(vk: u16) -> bool {
    (0xAD..=0xB7).contains(&vk)
}

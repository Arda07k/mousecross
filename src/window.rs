//! App window: the local settings UI hosted in WebView2 instead of a browser tab.
//!
//! Runs on its own thread so the page never competes with the input hooks on
//! the capture thread. Closing the window leaves MouseCross running in the tray.

use std::num::NonZeroIsize;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, Ordering};

use anyhow::{anyhow, Result};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::CreateSolidBrush;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowExW, GetMessageW, IsIconic, LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, ShowWindow, TranslateMessage, CW_USEDEFAULT, HWND_MESSAGE, MSG,
    SW_RESTORE, SW_SHOW, WM_APP, WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

/// Posted to the capture window (by a second launch) to open this window.
pub const WM_SHOW_WINDOW: u32 = WM_APP + 2;

static PORT: AtomicU16 = AtomicU16::new(0);
static OPEN_HWND: AtomicIsize = AtomicIsize::new(0);
static STARTING: AtomicBool = AtomicBool::new(false);

pub fn set_port(port: u16) {
    PORT.store(port, Ordering::SeqCst);
}

fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/?app=1")
}

fn is_settings_nav(dest: &str, port: u16) -> bool {
    let dest = dest.trim();
    if dest.starts_with("about:") {
        return true;
    }
    let prefixes = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    prefixes.iter().any(|p| dest == p.as_str() || dest.starts_with(&format!("{p}/")) || dest.starts_with(&format!("{p}?")))
}

/// Show the window, creating it if needed. Falls back to the browser when
/// WebView2 is unavailable.
pub fn open() {
    let port = PORT.load(Ordering::SeqCst);
    if port == 0 {
        return;
    }
    let existing = OPEN_HWND.load(Ordering::SeqCst);
    if existing != 0 {
        bring_to_front(existing as HWND);
        return;
    }
    if STARTING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("mousecross-window".into()).spawn(move || {
        if let Err(e) = run(port) {
            tracing::warn!("app window unavailable, opening the browser instead: {e:#}");
            crate::tray::open_url(&format!("http://127.0.0.1:{port}"));
        }
        OPEN_HWND.store(0, Ordering::SeqCst);
        STARTING.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        STARTING.store(false, Ordering::SeqCst);
        crate::tray::open_url(&format!("http://127.0.0.1:{port}"));
    }
}

pub fn run_blocking(port: u16) -> Result<()> {
    run(port)
}

/// From a second launch: ask the running copy to show its window.
pub fn signal_running_instance() -> bool {
    let class = wide("MouseCrossCapture");
    unsafe {
        let target = FindWindowExW(HWND_MESSAGE, null_mut(), class.as_ptr(), null_mut());
        if target.is_null() {
            return false;
        }
        AllowSetForegroundWindow(u32::MAX);
        PostMessageW(target, WM_SHOW_WINDOW, 0, 0) != 0
    }
}

fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Handle(HWND);

impl HasWindowHandle for Handle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?;
        let mut h = Win32WindowHandle::new(hwnd);
        h.hinstance = NonZeroIsize::new(unsafe { GetModuleHandleW(null_mut()) } as isize);
        // SAFETY: the window outlives the webview; both live on this thread.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(h)) })
    }
}

fn run(port: u16) -> Result<()> {
    let hwnd = unsafe { create_window()? };
    OPEN_HWND.store(hwnd as isize, Ordering::SeqCst);
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }

    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("MouseCross")
        .join("WebView2");
    let mut ctx = WebContext::new(Some(data_dir));
    let built = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url(url(port))
        .with_background_color((10, 10, 10, 255))
        .with_devtools(false)
        .with_new_window_req_handler(|url, _| {
            crate::tray::open_url(&url);
            NewWindowResponse::Deny
        })
        .with_navigation_handler(move |dest| {
            if is_settings_nav(&dest, port) {
                return true;
            }
            crate::tray::open_url(&dest);
            false
        })
        .build(&Handle(hwnd));
    let webview = match built {
        Ok(w) => w,
        Err(e) => {
            unsafe { DestroyWindow(hwnd) };
            return Err(anyhow!("WebView2: {e}"));
        }
    };
    let _ = webview.focus();

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    drop(webview);
    Ok(())
}

unsafe fn create_window() -> Result<HWND> {
    let hinst = GetModuleHandleW(null_mut());
    let class = wide("MouseCrossWindow");
    let title = wide("MouseCross");

    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinst;
    wc.lpszClassName = class.as_ptr();
    wc.hIcon = LoadIconW(hinst, 1 as _);
    wc.hbrBackground = CreateSolidBrush(0x000A_0A0A);
    // Fails harmlessly when the class survives from an earlier window.
    RegisterClassW(&wc);

    let scale = GetDpiForSystem().max(96) as i32;
    let (w, h) = (1120 * scale / 96, 780 * scale / 96);
    let hwnd = CreateWindowExW(
        0,
        class.as_ptr(),
        title.as_ptr(),
        WS_OVERLAPPEDWINDOW,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        w,
        h,
        null_mut(),
        null_mut(),
        hinst,
        null_mut(),
    );
    if hwnd.is_null() {
        return Err(anyhow!("CreateWindowExW failed"));
    }
    // Dark title bar to match the page (DWMWA_USE_IMMERSIVE_DARK_MODE).
    let dark: u32 = 1;
    DwmSetWindowAttribute(hwnd, 20, &dark as *const u32 as *const _, 4);
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use super::is_settings_nav;

    #[test]
    fn settings_nav_stays_in_window() {
        assert!(is_settings_nav("http://127.0.0.1:24950/?app=1", 24950));
        assert!(is_settings_nav("http://127.0.0.1:24950/", 24950));
        assert!(is_settings_nav("about:blank", 24950));
        assert!(!is_settings_nav("http://192.168.1.15:24951/", 24950));
        assert!(!is_settings_nav("https://github.com/", 24950));
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        OPEN_HWND.store(0, Ordering::SeqCst);
        PostQuitMessage(0);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

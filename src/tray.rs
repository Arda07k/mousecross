//! System tray icon and menu. Lives on the capture thread because tray-icon
//! needs a Win32 message loop; other threads update it via `PostMessage`.

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use tokio::sync::mpsc::UnboundedSender;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_TRAY_UPDATE: u32 = WM_APP + 1;

const ICON_32: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tray_32.rgba"));

#[derive(Debug, Clone)]
pub enum TrayEvent {
    OpenSettings,
    ReturnLocal,
    Switch(String),
    ToggleEdges,
    TogglePause,
    ToggleGameMode,
    Unstick,
    PushPhone,
    PushClipboard,
    OpenLogs,
    OpenUpdate,
    Quit,
}

#[derive(Debug, Clone, Default)]
pub struct TrayState {
    pub status: String,
    pub tooltip: String,
    pub edges_enabled: bool,
    pub paused: bool,
    pub game_mode: bool,
}

pub struct TrayInit {
    pub peers: Vec<String>,
    pub settings_url: Option<String>,
    pub events: UnboundedSender<TrayEvent>,
}

struct Handles {
    tray: TrayIcon,
    status: MenuItem,
    edges: MenuItem,
    pause: MenuItem,
    game: MenuItem,
}

thread_local! {
    static HANDLES: RefCell<Option<Handles>> = const { RefCell::new(None) };
}
static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static PENDING: Mutex<Option<TrayState>> = Mutex::new(None);
static EVENTS: OnceLock<UnboundedSender<TrayEvent>> = OnceLock::new();

const ID_STATUS: &str = "status";
const ID_SETTINGS: &str = "settings";
const ID_LOCAL: &str = "local";
const ID_EDGES: &str = "edges";
const ID_PAUSE: &str = "pause";
const ID_GAME: &str = "game";
const ID_UNSTICK: &str = "unstick";
const ID_PHONE: &str = "phone";
const ID_CLIP: &str = "clip";
const ID_LOGS: &str = "logs";
const ID_UPDATE: &str = "update";
const ID_QUIT: &str = "quit";
const ID_SWITCH_PREFIX: &str = "switch:";

/// Must run on the thread that owns `hwnd`'s message loop.
pub fn init_on_ui_thread(hwnd: HWND, init: TrayInit) -> Result<()> {
    let _ = EVENTS.set(init.events);
    TARGET_HWND.store(hwnd as isize, Ordering::SeqCst);

    let menu = Menu::new();
    let status = MenuItem::with_id(ID_STATUS, "MouseCross", false, None);
    menu.append(&status)?;
    menu.append(&PredefinedMenuItem::separator())?;
    if init.settings_url.is_some() {
        menu.append(&MenuItem::with_id(ID_SETTINGS, "Ayarları aç…", true, None))?;
    }
    menu.append(&MenuItem::with_id(ID_LOCAL, "Kontrolü bu bilgisayara al", true, None))?;
    if !init.peers.is_empty() {
        let sub = Submenu::new("Şu ekrana geç", true);
        for p in &init.peers {
            sub.append(&MenuItem::with_id(format!("{ID_SWITCH_PREFIX}{p}"), p, true, None))?;
        }
        menu.append(&sub)?;
    }
    let edges = MenuItem::with_id(ID_EDGES, "Kenar geçişi: açık", true, None);
    menu.append(&edges)?;
    let pause = MenuItem::with_id(ID_PAUSE, "Geçişi durdur", true, None);
    menu.append(&pause)?;
    let game = MenuItem::with_id(ID_GAME, "Oyun modu: kapalı", true, None);
    menu.append(&game)?;
    menu.append(&MenuItem::with_id(ID_UNSTICK, "Takılı tuşları bırak", true, None))?;
    menu.append(&MenuItem::with_id(ID_CLIP, "Panoyu komşuya gönder", true, None))?;
    menu.append(&MenuItem::with_id(ID_PHONE, "Panoyu iPhone'a gönder", true, None))?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&MenuItem::with_id(ID_LOGS, "Günlük klasörü", true, None))?;
    menu.append(&MenuItem::with_id(ID_UPDATE, "Güncelle ve kur…", true, None))?;
    menu.append(&MenuItem::with_id(ID_QUIT, "Çıkış", true, None))?;

    MenuEvent::set_event_handler(Some(|ev: MenuEvent| {
        let id = ev.id().0.as_str();
        let event = match id {
            ID_SETTINGS => TrayEvent::OpenSettings,
            ID_LOCAL => TrayEvent::ReturnLocal,
            ID_EDGES => TrayEvent::ToggleEdges,
            ID_PAUSE => TrayEvent::TogglePause,
            ID_GAME => TrayEvent::ToggleGameMode,
            ID_UNSTICK => TrayEvent::Unstick,
            ID_PHONE => TrayEvent::PushPhone,
            ID_CLIP => TrayEvent::PushClipboard,
            ID_LOGS => TrayEvent::OpenLogs,
            ID_UPDATE => TrayEvent::OpenUpdate,
            ID_QUIT => TrayEvent::Quit,
            other => match other.strip_prefix(ID_SWITCH_PREFIX) {
                Some(p) => TrayEvent::Switch(p.to_string()),
                None => return,
            },
        };
        if let Some(tx) = EVENTS.get() {
            let _ = tx.send(event);
        }
    }));

    let icon = Icon::from_rgba(ICON_32.to_vec(), 32, 32).context("tray icon")?;
    let tray = TrayIconBuilder::new()
        .with_id("mousecross")
        .with_tooltip("MouseCross")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .build()
        .context("create tray icon")?;

    HANDLES.with(|h| *h.borrow_mut() = Some(Handles { tray, status, edges, pause, game }));
    Ok(())
}

/// Thread-safe: stores the new state and pokes the UI thread.
pub fn update(state: TrayState) {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
    let hwnd = TARGET_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_TRAY_UPDATE, 0, 0) };
    }
}

/// Called by the capture window procedure on `WM_TRAY_UPDATE`.
pub fn apply_pending() {
    let Some(state) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    HANDLES.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            h.status.set_text(&state.status);
            h.edges.set_text(if state.edges_enabled { "Kenar geçişi: açık" } else { "Kenar geçişi: kapalı" });
            h.pause.set_text(if state.paused { "▶ Geçişi aç" } else { "⏸ Geçişi durdur" });
            h.game.set_text(if state.game_mode { "Oyun modu: açık" } else { "Oyun modu: kapalı" });
            let _ = h.tray.set_tooltip(Some(&state.tooltip));
        }
    });
}

pub fn open_folder(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

pub fn open_url(url: &str) {
    if try_open_url(url) {
        return;
    }
    tracing::warn!("could not open settings URL {url}");
    crate::clipboard::set_text(url);
    message_box(
        "MouseCross ayarlar",
        &format!(
            "Tarayıcı açılamadı.\nYeni Windows'ta varsayılan tarayıcı henüz seçilmemiş olabilir, veya yönetici uygulaması tarayıcıyı açamaz.\n\nAdres panoya kopyalandı. Edge'i açıp yapıştır:\n\n{url}"
        ),
    );
}

fn try_open_url(url: &str) -> bool {
    let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    let pf = std::env::var_os("ProgramFiles").map(std::path::PathBuf::from);
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(std::path::PathBuf::from);

    let mut browsers = Vec::new();
    for root in [pf86.clone(), pf.clone()].into_iter().flatten() {
        browsers.push(root.join(r"Microsoft\Edge\Application\msedge.exe"));
        browsers.push(root.join(r"Google\Chrome\Application\chrome.exe"));
        browsers.push(root.join(r"Mozilla Firefox\firefox.exe"));
        browsers.push(root.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
    }
    if let Some(local) = local {
        browsers.push(local.join(r"Microsoft\Edge\Application\msedge.exe"));
        browsers.push(local.join(r"Google\Chrome\Application\chrome.exe"));
    }

    for exe in browsers {
        if exe.is_file() && shell_execute(&exe.to_string_lossy(), Some(url)) {
            return true;
        }
    }

    // Drops elevation and does not need a default-browser association.
    if shell_execute(
        r"C:\Windows\System32\rundll32.exe",
        Some(&format!("url.dll,FileProtocolHandler {url}")),
    ) {
        return true;
    }
    if shell_execute("explorer.exe", Some(url)) {
        return true;
    }
    shell_execute(url, None)
}

fn shell_execute(file: &str, params: Option<&str>) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let verb = wide("open");
    let file_w = wide(file);
    let params_w = params.map(wide);
    let n = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ref().map(|p| p.as_ptr()).unwrap_or(std::ptr::null()),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (n as isize) > 32
}

fn message_box(title: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST};

    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let title = wide(title);
    let body = wide(body);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

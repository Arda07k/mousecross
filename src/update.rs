//! Download MouseCross-Setup.exe from GitHub Releases and launch it.
//! Setup still shows UAC and replaces the installed copy; we never patch the running exe.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};

pub const RELEASES_URL: &str = "https://github.com/Arda07k/mousecross/releases/latest";
const SETUP_URL: &str = "https://github.com/Arda07k/mousecross/releases/latest/download/MouseCross-Setup.exe";
const CREATE_NO_WINDOW: u32 = 0x08000000;

static BUSY: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<String> = Mutex::new(String::new());

pub fn status() -> String {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_status(s: &str) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = s.to_string();
}

pub fn open_page() {
    crate::tray::open_url(RELEASES_URL);
}

pub fn start_install() {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    set_status("GitHub’dan indiriliyor…");
    std::thread::Builder::new()
        .name("mc-update".into())
        .spawn(|| {
            let result = run();
            BUSY.store(false, Ordering::SeqCst);
            match result {
                Ok(()) => set_status("Kurulum açıldı. UAC’ı onayla."),
                Err(e) => {
                    set_status(&format!("Güncelleme alınamadı: {e:#}"));
                    open_page();
                }
            }
        })
        .ok();
}

fn run() -> Result<()> {
    let dest = dest_path()?;
    download(&dest)?;
    if !launch(&dest) {
        bail!("kurulum başlatılamadı");
    }
    Ok(())
}

fn dest_path() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("MouseCross");
    std::fs::create_dir_all(&dir).context("geçici klasör")?;
    Ok(dir.join("MouseCross-Setup.exe"))
}

fn download(dest: &PathBuf) -> Result<()> {
    let _ = std::fs::remove_file(dest);
    let out = dest.to_str().context("yol")?;
    let status = Command::new("curl.exe")
        .args(["-L", "--fail", "--retry", "2", "--connect-timeout", "20", "-o", out, SETUP_URL])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .context("curl")?;
    if !status.success() {
        bail!("indirme başarısız");
    }
    let len = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    if len < 200_000 {
        bail!("dosya eksik ({len} bayt)");
    }
    set_status("Kurulum başlatılıyor…");
    Ok(())
}

fn launch(path: &PathBuf) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let file = wide(&path.to_string_lossy());
    let verb = wide("open");
    let n = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    (n as isize) > 32
}

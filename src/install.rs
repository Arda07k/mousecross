//! One-click install / uninstall for a fresh Windows machine.
//!
//! Copies this binary into Program Files, opens the firewall, creates Start
//! Menu + desktop shortcuts, writes a first-run config, registers a logon
//! task, then launches the installed copy.

use std::fs;
use std::path::{Path, PathBuf};
use std::os::windows::process::CommandExt;
use std::process::Command;

/// Console programs spawned from this window-less app otherwise flash a terminal.
const CREATE_NO_WINDOW: u32 = 0x08000000;

fn quiet(mut cmd: Command) -> Command {
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

use anyhow::{bail, Context, Result};

use crate::config::{self, Config};
use crate::tray;

pub const APP_DIR_NAME: &str = "MouseCross";
pub const EXE_NAME: &str = "mousecross.exe";
pub const FIREWALL_RULE: &str = "MouseCross";
pub const FIREWALL_PHONE: &str = "MouseCross iPhone";
pub const FIREWALL_WIFI: &str = "MouseCross Wi-Fi";
pub const FIREWALL_PHONE80: &str = "MouseCross iPhone 80";
pub const FIREWALL_PHONE443: &str = "MouseCross iPhone 443";
pub const TASK_NAME: &str = "MouseCross";

pub fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into()))
        .join(APP_DIR_NAME)
}

pub fn installed_exe() -> PathBuf {
    install_dir().join(EXE_NAME)
}

pub fn is_running_from_install_dir() -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    same_path(&me, &installed_exe())
}

fn same_path(a: &Path, b: &Path) -> bool {
    fn canon(p: &Path) -> String {
        fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_ascii_lowercase()
    }
    canon(a) == canon(b)
}

pub struct InstallOpts {
    pub copy_self: bool,
    pub autostart: bool,
    pub launch: bool,
    pub open_settings: bool,
    pub shortcuts: bool,
}

impl Default for InstallOpts {
    fn default() -> Self {
        Self {
            copy_self: true,
            autostart: true,
            launch: true,
            open_settings: true,
            shortcuts: true,
        }
    }
}

pub fn install(opts: InstallOpts) -> Result<()> {
    let dest_dir = install_dir();
    let dest_exe = dest_dir.join(EXE_NAME);
    let me = std::env::current_exe().context("current exe path")?;

    fs::create_dir_all(&dest_dir).with_context(|| format!("cannot create {}", dest_dir.display()))?;

    if opts.copy_self && !same_path(&me, &dest_exe) {
        tracing::info!("copying {} -> {}", me.display(), dest_exe.display());
        fs::copy(&me, &dest_exe).with_context(|| {
            format!(
                "cannot copy to {} (is MouseCross already running? close it from the tray and retry)",
                dest_exe.display()
            )
        })?;
    }

    add_firewall_rule(&dest_exe)?;
    allow_inbound_tcp(config::DEFAULT_PHONE_PORT, FIREWALL_PHONE);
    allow_inbound_udp(crate::lan::PORT, FIREWALL_WIFI);
    if opts.shortcuts {
        create_shortcut(
            &start_menu_dir().join("MouseCross.lnk"),
            &dest_exe,
            "MouseCross — fare ve klavye paylaşımı",
        )?;
        for dir in desktop_dirs() {
            create_shortcut(&dir.join("MouseCross.lnk"), &dest_exe, "MouseCross")?;
        }
    }

    let cfg_path = Config::default_path();
    if !cfg_path.exists() {
        ensure_config(&cfg_path)?;
        tracing::info!("first-run config written to {}", cfg_path.display());
    }

    if opts.autostart {
        set_autostart(true, &dest_exe)?;
    }

    println!("MouseCross kuruldu: {}", dest_exe.display());
    println!("Ayarlar: http://127.0.0.1:{}", config::DEFAULT_UI_PORT);
    println!("Config:  {}", cfg_path.display());

    if opts.launch {
        let mut cmd = Command::new(&dest_exe);
        cmd.arg("run");
        if opts.open_settings {
            cmd.arg("--setup");
        }
        cmd.spawn().context("could not start MouseCross")?;
    }
    Ok(())
}

pub fn uninstall(keep_config: bool, keep_files: bool) -> Result<()> {
    let _ = set_autostart(false, &installed_exe());
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_RULE}")])
        .status();
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_PHONE}")])
        .status();
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_WIFI}")])
        .status();
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_PHONE80}")])
        .status();
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_PHONE443}")])
        .status();

    let start = start_menu_dir().join("MouseCross.lnk");
    let _ = fs::remove_file(&start);
    for dir in desktop_dirs() {
        let _ = fs::remove_file(dir.join("MouseCross.lnk"));
    }

    if !keep_files {
        let dir = install_dir();
        if dir.exists() {
            // The running exe cannot delete itself; Inno Setup handles that case.
            match fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(e) => tracing::warn!("could not remove {}: {e} (reboot or use the Setup uninstaller)", dir.display()),
            }
        }
    }

    if !keep_config {
        let data = Config::data_dir();
        if data.exists() {
            let _ = fs::remove_dir_all(&data);
        }
    }
    // WebView2 cache of the app window; holds no settings.
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let _ = fs::remove_dir_all(std::path::PathBuf::from(local).join("MouseCross").join("WebView2"));
    }

    println!("MouseCross kaldırıldı");
    Ok(())
}

pub fn ensure_config(path: &Path) -> Result<Config> {
    if path.exists() {
        return Config::load(path);
    }
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this-pc".into()).to_lowercase();
    let cfg = Config::fresh(&name);
    cfg.save(path)?;
    Ok(cfg)
}

fn add_firewall_rule(exe: &Path) -> Result<()> {
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_RULE}")])
        .status();
    let status = quiet(Command::new("netsh"))
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={FIREWALL_RULE}"),
            "dir=in",
            "action=allow",
            "program",
            &exe.display().to_string(),
            "enable=yes",
            "profile=any",
        ])
        .status()
        .context("netsh")?;
    if !status.success() {
        tracing::warn!("firewall rule could not be added (run as administrator)");
    } else {
        tracing::info!("firewall rule `{FIREWALL_RULE}` added for {}", exe.display());
    }
    Ok(())
}

/// Port rule so iPhone can reach 24951 even if the program-path rule missed.
pub fn allow_inbound_tcp(port: u16, name: &str) {
    if port == 0 {
        return;
    }
    let exists = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "show", "rule", &format!("name={name}")])
        .stdout(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if exists {
        return;
    }
    let _ = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "delete", "rule", &format!("name={name}")])
        .status();
    let status = quiet(Command::new("netsh"))
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={name}"),
            "dir=in",
            "action=allow",
            "protocol=TCP",
            &format!("localport={port}"),
            "enable=yes",
            "profile=any",
        ])
        .status();
    match status {
        Ok(s) if s.success() => tracing::info!("firewall TCP {port} ({name}) allowed"),
        other => tracing::warn!("firewall TCP {port} ({name}) failed: {other:?}"),
    }
}

pub fn allow_inbound_udp(port: u16, name: &str) {
    if port == 0 {
        return;
    }
    let exists = quiet(Command::new("netsh"))
        .args(["advfirewall", "firewall", "show", "rule", &format!("name={name}")])
        .stdout(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if exists {
        return;
    }
    let status = quiet(Command::new("netsh"))
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={name}"),
            "dir=in",
            "action=allow",
            "protocol=UDP",
            &format!("localport={port}"),
            "enable=yes",
            "profile=any",
        ])
        .status();
    match status {
        Ok(s) if s.success() => tracing::info!("firewall UDP {port} ({name}) allowed"),
        other => tracing::warn!("firewall UDP {port} ({name}) failed: {other:?}"),
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Per-user logon entry. Starts without elevation (`run --autostart`): an
/// unsigned exe registering an elevated logon task is flagged by Defender as
/// Behavior:Win32/Persistence.
pub fn set_autostart(enable: bool, exe: &Path) -> Result<()> {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    remove_legacy_task();
    let key = wide(RUN_KEY);
    let name = wide(TASK_NAME);
    if enable {
        let data = wide(&format!("\"{}\" run --autostart", exe.display()));
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if rc != 0 {
            bail!("autostart entry could not be written (error {rc})");
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
    }
    Ok(())
}

/// Older versions used an elevated logon task.
fn remove_legacy_task() {
    let _ = quiet(Command::new("schtasks")).args(["/Delete", "/F", "/TN", TASK_NAME]).status();
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn start_menu_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into()))
        .join(r"Microsoft\Windows\Start Menu\Programs")
}

fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(p) = public_desktop() {
        dirs.push(p);
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        for rel in ["Desktop", "Masaüstü", r"OneDrive\Desktop", r"OneDrive\Masaüstü"] {
            let p = PathBuf::from(&home).join(rel);
            if p.is_dir() && !dirs.iter().any(|d| d == &p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

fn public_desktop() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("PUBLIC")?).join("Desktop");
    p.is_dir().then_some(p)
}

fn create_shortcut(path: &Path, target: &Path, description: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).ok();
    }
    // WScript.Shell is available on every Windows install; no extra tools needed.
    let script = format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut({lnk}); \
         $s.TargetPath = {exe}; \
         $s.WorkingDirectory = {dir}; \
         $s.Description = {desc}; \
         $s.Save()",
        lnk = ps_quote(&path.display().to_string()),
        exe = ps_quote(&target.display().to_string()),
        dir = ps_quote(&target.parent().unwrap_or(target).display().to_string()),
        desc = ps_quote(description),
    );
    let status = quiet(Command::new("powershell"))
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .status()
        .context("powershell shortcut")?;
    if !status.success() {
        tracing::warn!("shortcut not created: {}", path.display());
    }
    Ok(())
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub fn open_settings(port: u16) {
    tray::open_url(&format!("http://127.0.0.1:{port}"));
}

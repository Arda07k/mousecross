#![cfg(windows)]
#![windows_subsystem = "windows"]

mod capture;
mod clipboard;
mod dropedge;
mod lan;
mod config;
mod crypto;
mod cursor;
mod hotkey;
mod inject;
mod install;
mod net;
mod pairing;
mod phone;
mod proto;
mod glow;
mod screen;
mod sound;
mod state;
mod transfer;
mod tray;
mod ui;
mod update;
mod window;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::EnvFilter;

use crate::config::Config;

#[derive(Parser)]
#[command(
    name = "mousecross",
    version,
    about = "Share one mouse and keyboard across Windows machines",
    subcommand_required = false
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Start sharing using the given config. (Default if launched with no arguments.)
    Run {
        /// Path to config.toml (default: %APPDATA%\\MouseCross\\config.toml)
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Open the settings UI in the browser after start (used on first install).
        #[arg(long)]
        setup: bool,
        /// Started by the logon entry: stay unelevated instead of asking for UAC.
        #[arg(long)]
        autostart: bool,
    },
    /// Copy this exe into Program Files, open the firewall, create shortcuts, and start.
    Install {
        /// Already copied by the Setup.exe; skip the self-copy.
        #[arg(long)]
        no_copy: bool,
        /// Do not start MouseCross after installing.
        #[arg(long)]
        no_launch: bool,
        /// Do not register the logon autostart task.
        #[arg(long)]
        no_autostart: bool,
        /// Do not create Start Menu / desktop shortcuts (Setup.exe creates its own).
        #[arg(long)]
        no_shortcuts: bool,
    },
    /// Remove Program Files copy, shortcuts, firewall rule and autostart.
    Uninstall {
        /// Keep %APPDATA%\\MouseCross (config + logs).
        #[arg(long)]
        keep_config: bool,
        /// Leave Program Files in place (Setup.exe deletes it afterwards).
        #[arg(long)]
        keep_files: bool,
    },
    /// Write an example config file.
    Init {
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Name for this machine (default: computer name)
        #[arg(short, long)]
        name: Option<String>,
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Print the virtual screen geometry this machine reports.
    Screen,
    /// Open only the app window against an already running copy.
    #[command(hide = true)]
    Window {
        #[arg(long, default_value_t = 24950)]
        port: u16,
    },
    /// Register (or remove) the per-user logon entry.
    Autostart {
        #[arg(long)]
        disable: bool,
    },
}

fn main() -> Result<()> {
    attach_parent_console();
    if relaunch_elevated()? {
        return Ok(());
    }

    let cli = Cli::parse();
    match cli.cmd.unwrap_or(Command::Run { config: None, setup: false, autostart: false }) {
        Command::Init { config, name, force } => {
            init_logging(false);
            init(config, name, force)
        }
        Command::Screen => {
            init_logging(false);
            set_dpi_awareness();
            let r = screen::ScreenRect::query();
            let p = screen::ScreenRect::primary();
            println!("virtual screen: {}x{} at ({}, {})", r.width(), r.height(), r.left, r.top);
            println!("primary monitor: {}x{} at ({}, {})", p.width(), p.height(), p.left, p.top);
            for m in screen::describe_monitors() {
                println!(
                    "{} {}x{} at ({}, {}){}",
                    if m.internal { "laptop" } else { "monitor" },
                    m.rect.width(),
                    m.rect.height(),
                    m.rect.left,
                    m.rect.top,
                    if m.primary { " primary" } else { "" }
                );
            }
            Ok(())
        }
        Command::Window { port } => {
            init_logging(false);
            set_dpi_awareness();
            window::run_blocking(port)
        }
        Command::Autostart { disable } => {
            init_logging(false);
            let exe = std::env::current_exe()?;
            install::set_autostart(!disable, &exe)?;
            println!("autostart {}", if disable { "disabled" } else { "enabled" });
            Ok(())
        }
        Command::Install { no_copy, no_launch, no_autostart, no_shortcuts } => {
            init_logging(true);
            install::install(install::InstallOpts {
                copy_self: !no_copy,
                autostart: !no_autostart,
                launch: !no_launch,
                open_settings: true,
                shortcuts: !no_shortcuts,
            })
        }
        Command::Uninstall { keep_config, keep_files } => {
            init_logging(false);
            install::uninstall(keep_config, keep_files)
        }
        Command::Run { config, setup, .. } => {
            init_logging(true);
            set_dpi_awareness();
            let path = config.unwrap_or_else(Config::default_path);
            if !claim_single_instance() {
                if !window::signal_running_instance() {
                    if let Ok(cfg) = Config::load(&path) {
                        if cfg.ui_port != 0 {
                            crate::tray::open_url(&format!("http://127.0.0.1:{}", cfg.ui_port));
                        }
                    }
                }
                tracing::info!("MouseCross already running; opened settings");
                return Ok(());
            }
            let first_run = !path.exists();
            let cfg = if first_run {
                tracing::info!("no config yet; writing first-run defaults to {}", path.display());
                install::ensure_config(&path)?
            } else {
                Config::load(&path)?
            };
            tracing::info!(
                "MouseCross v{} - this machine is `{}`, {} peer(s) configured",
                env!("CARGO_PKG_VERSION"),
                cfg.name,
                cfg.peers.len()
            );
            let elevated = is_elevated();
            if !elevated {
                tracing::warn!("not running as administrator: input into elevated windows and UAC prompts will be ignored");
            }
            let open_ui = setup || first_run;
            let exit = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(state::run(cfg, path.clone(), elevated, open_ui))?;
            if let state::Exit::Restart = exit {
                tracing::info!("restarting");
                let exe = std::env::current_exe()?;
                std::process::Command::new(exe)
                    .arg("run")
                    .arg("--config")
                    .arg(&path)
                    .spawn()
                    .context("spawn new instance")?;
            }
            Ok(())
        }
    }
}

fn init(path: Option<PathBuf>, name: Option<String>, force: bool) -> Result<()> {
    let path = path.unwrap_or_else(Config::default_path);
    if path.exists() && !force {
        bail!("{} already exists (use --force to overwrite)", path.display());
    }
    let name = name
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "this-pc".to_string())
        .to_lowercase();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::write(&path, Config::example(&name))?;
    println!("wrote {}", path.display());
    println!("edit the [[peers]] section (and copy the same `secret` to every machine), then run: mousecross run");
    Ok(())
}

fn init_logging(to_file: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if to_file {
        let dir = Config::data_dir().join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let file = tracing_appender::rolling::daily(dir, "mousecross.log");
        let writer = std::io::stderr.and(file);
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_ansi(false)
            .with_writer(writer)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
    }
}

/// We are a GUI-subsystem binary (no console flash from the tray); when
/// launched from a terminal, re-attach so `--help`, `init` etc. still print.
/// CreateProcess cannot start a requireAdministrator exe (error 740). We ship
/// asInvoker and, when needed, relaunch ourselves with ShellExecute("runas").
/// Returns true if a new elevated process was started (caller should exit).
fn relaunch_elevated() -> Result<bool> {
    if !needs_elevation() || is_elevated() || std::env::var_os("MOUSECROSS_NO_ELEVATE").is_some() {
        return Ok(false);
    }
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let exe = std::env::current_exe().context("current exe")?;
    let params = std::env::args()
        .skip(1)
        .map(|a| {
            if a.chars().any(|c| c.is_whitespace()) {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params_w = wide(&params);
    let n = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            if params.is_empty() { std::ptr::null() } else { params_w.as_ptr() },
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (n as isize) <= 32 {
        bail!("yönetici izni gerekli (UAC iptal edildi veya hata {})", n as isize);
    }
    Ok(true)
}

fn needs_elevation() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version" | "--autostart")) {
        return false;
    }
    match args.first().map(String::as_str) {
        None | Some("run") | Some("install") | Some("uninstall") => true,
        Some(s) if s.starts_with('-') => true,
        _ => false,
    }
}

fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Per-monitor DPI awareness so every coordinate we see is in physical pixels.
fn set_dpi_awareness() {
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    // SAFETY: plain FFI call with a documented constant.
    if unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } == 0 {
        tracing::debug!("SetProcessDpiAwarenessContext failed (already set by manifest)");
    }
}

/// One elevated copy at a time. A second launch just opens the settings page.
fn claim_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\MouseCross.SingleInstance\0".encode_utf16().collect();
    let h = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if h.is_null() {
        return true;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(h) };
        return false;
    }
    static HELD: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
    let _ = HELD.set(h as isize);
    true
}

fn is_elevated() -> bool {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

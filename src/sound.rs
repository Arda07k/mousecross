//! Soft chime when control moves to another machine.
//!
//! `assets/ping.mp3` is embedded in the exe and unpacked under
//! `%APPDATA%\MouseCross` so the MCI player can open it.
//!
//! MCI binds a device to the thread that opened it. A fresh thread per chime
//! plays once, then every later `play` fails because the alias died with the
//! first thread. One thread owns the device for the life of the process.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::OnceLock;

use crate::config::Config;

const PING_MP3: &[u8] = include_bytes!("../assets/ping.mp3");

pub fn play_switch() {
    static TX: OnceLock<Sender<()>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        if let Err(e) = std::thread::Builder::new().name("mc-ping".into()).spawn(move || audio_thread(rx)) {
            tracing::warn!("switch sound unavailable: {e}");
        }
        tx
    });
    let _ = tx.send(());
}

fn audio_thread(rx: Receiver<()>) {
    let mut opened = false;
    while rx.recv().is_ok() {
        while rx.try_recv().is_ok() {}
        if play(&mut opened).is_err() {
            let _ = mci("close mcping");
            opened = false;
            if let Err(e) = play(&mut opened) {
                tracing::warn!("switch sound failed: {e}");
            }
        }
    }
}

fn play(opened: &mut bool) -> Result<(), String> {
    if !*opened {
        let path = unpack()?;
        let quoted = mci_path(&path);
        if mci(&format!("open \"{quoted}\" type mpegvideo alias mcping")).is_err() {
            mci(&format!("open \"{quoted}\" alias mcping"))?;
        }
        *opened = true;
    }
    let _ = mci("stop mcping");
    let _ = mci("seek mcping to start");
    mci("play mcping")
}

fn unpack() -> Result<PathBuf, String> {
    let path = Config::data_dir().join("ping.mp3");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() == PING_MP3.len() as u64 {
            return Ok(path);
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, PING_MP3).map_err(|e| e.to_string())?;
    Ok(path)
}

fn mci_path(path: &Path) -> String {
    path.display().to_string().replace('"', "")
}

fn mci(cmd: &str) -> Result<(), String> {
    let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
    let err = unsafe { mciSendStringW(wide.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut()) };
    if err == 0 {
        Ok(())
    } else {
        Err(format!("mci {err}: {cmd}"))
    }
}

#[link(name = "winmm")]
extern "system" {
    fn mciSendStringW(
        cmd: *const u16,
        ret: *mut u16,
        ret_len: u32,
        hwnd: *mut core::ffi::c_void,
    ) -> u32;
}

//! Clipboard access: text (CF_UNICODETEXT) and file lists (CF_HDROP).

use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

const CF_UNICODETEXT: u32 = 13;
/// Anything larger is almost certainly not something you want to sync by accident.
pub const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

struct Guard;

impl Guard {
    fn open() -> Option<Guard> {
        // The clipboard may be briefly held by another process; retry a few times.
        for _ in 0..5 {
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                return Some(Guard);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

/// Bumped by Windows on every clipboard change; cheap enough to poll often.
pub fn sequence() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

pub fn get_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let _g = Guard::open()?;
        let h: HANDLE = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            return None;
        }
        let ptr = GlobalLock(h as HGLOBAL) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len * 2 < MAX_TEXT_BYTES {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        GlobalUnlock(h as HGLOBAL);
        Some(text)
    }
}

pub fn set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        let Some(_g) = Guard::open() else { return false };
        if EmptyClipboard() == 0 {
            return false;
        }
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if h.is_null() {
            return false;
        }
        let dst = GlobalLock(h) as *mut u16;
        if dst.is_null() {
            GlobalFree(h);
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        GlobalUnlock(h);
        if SetClipboardData(CF_UNICODETEXT, h as HANDLE).is_null() {
            GlobalFree(h);
            return false;
        }
        // Ownership of `h` passed to the system.
        true
    }
}

// ------------------------------------------------------------------ files

const CF_HDROP: u32 = 15;

/// Files currently on the clipboard (Explorer "Copy"), if any.
pub fn get_files() -> Option<Vec<PathBuf>> {
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 {
            return None;
        }
        let _g = Guard::open()?;
        let h = GetClipboardData(CF_HDROP);
        if h.is_null() {
            return None;
        }
        let hdrop = h as HDROP;
        let count = DragQueryFileW(hdrop, u32::MAX, null_mut(), 0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, null_mut(), 0);
            let mut buf = vec![0u16; len as usize + 1];
            let got = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
        }
        (!out.is_empty()).then_some(out)
    }
}

/// Puts a CF_HDROP file list on the clipboard so Explorer can paste it.
pub fn set_files(paths: &[PathBuf]) -> bool {
    use windows_sys::Win32::UI::Shell::DROPFILES;

    let header = std::mem::size_of::<DROPFILES>();
    let mut wide: Vec<u16> = Vec::new();
    for p in paths {
        wide.extend(p.as_os_str().encode_wide());
        wide.push(0);
    }
    wide.push(0);
    let total = header + wide.len() * 2;

    unsafe {
        let Some(_g) = Guard::open() else { return false };
        if EmptyClipboard() == 0 {
            return false;
        }
        let h = GlobalAlloc(GMEM_MOVEABLE, total);
        if h.is_null() {
            return false;
        }
        let base = GlobalLock(h) as *mut u8;
        if base.is_null() {
            GlobalFree(h);
            return false;
        }
        let df = base as *mut DROPFILES;
        (*df).pFiles = header as u32;
        (*df).pt.x = 0;
        (*df).pt.y = 0;
        (*df).fNC = 0;
        (*df).fWide = 1;
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, base.add(header), wide.len() * 2);
        GlobalUnlock(h);
        if SetClipboardData(CF_HDROP, h as HANDLE).is_null() {
            GlobalFree(h);
            return false;
        }
        true
    }
}

/// Where files received from peers are stored (one sub-directory per transfer).
pub fn inbox_dir() -> PathBuf {
    std::env::temp_dir().join("MouseCross").join("clipboard")
}

/// Removes transfer folders older than a day so the inbox does not grow forever.
pub fn prune_inbox() {
    let Ok(entries) = std::fs::read_dir(inbox_dir()) else { return };
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600);
    for e in entries.flatten() {
        if let Ok(meta) = e.metadata() {
            if meta.modified().map(|m| m < cutoff).unwrap_or(false) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// Cheap fingerprint used to avoid re-sending unchanged clipboard contents.
pub fn fingerprint<T: std::hash::Hash + ?Sized>(value: &T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

pub const CLIP_IMAGE_NAME: &str = "MouseCross-clipboard.bmp";
const CF_DIB: u32 = 8;
const MAX_DIB_BYTES: usize = 32 * 1024 * 1024;

/// Raw CF_DIB payload currently on the clipboard, if any.
pub fn get_dib() -> Option<Vec<u8>> {
    unsafe {
        if IsClipboardFormatAvailable(CF_DIB) == 0 {
            return None;
        }
        let _g = Guard::open()?;
        let h: HANDLE = GetClipboardData(CF_DIB);
        if h.is_null() {
            return None;
        }
        let size = GlobalSize(h as HGLOBAL);
        if size == 0 || size as usize > MAX_DIB_BYTES {
            return None;
        }
        let ptr = GlobalLock(h as HGLOBAL) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size as usize).to_vec();
        GlobalUnlock(h as HGLOBAL);
        (!bytes.is_empty()).then_some(bytes)
    }
}

pub fn set_dib(dib: &[u8]) -> bool {
    if dib.len() < 40 || dib.len() > MAX_DIB_BYTES {
        return false;
    }
    unsafe {
        let Some(_g) = Guard::open() else { return false };
        if EmptyClipboard() == 0 {
            return false;
        }
        let h = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if h.is_null() {
            return false;
        }
        let dst = GlobalLock(h) as *mut u8;
        if dst.is_null() {
            GlobalFree(h);
            return false;
        }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), dst, dib.len());
        GlobalUnlock(h);
        if SetClipboardData(CF_DIB, h as HANDLE).is_null() {
            GlobalFree(h);
            return false;
        }
        true
    }
}

fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let bi_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    if bi_size < 40 || bi_size as usize > dib.len() {
        return None;
    }
    let bitcount = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let mut off = bi_size as usize;
    if bitcount <= 8 {
        let colors = u32::from_le_bytes(dib[32..36].try_into().ok()?);
        let n = if colors == 0 { 1u32 << bitcount.min(8) } else { colors };
        off += (n as usize).saturating_mul(4);
    } else if compression == 3 {
        off += 12;
    }
    if off > dib.len() {
        return None;
    }
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(14u32 + dib.len() as u32).to_le_bytes());
    bmp.extend_from_slice(&0u16.to_le_bytes());
    bmp.extend_from_slice(&0u16.to_le_bytes());
    bmp.extend_from_slice(&(14u32 + off as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

/// Writes a BMP the file-transfer path can send, outside the inbox (so it is not bounced).
pub fn write_temp_bmp(dib: &[u8]) -> Option<std::path::PathBuf> {
    let bmp = dib_to_bmp(dib)?;
    let dir = std::env::temp_dir().join("MouseCross").join("outgoing");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(CLIP_IMAGE_NAME);
    std::fs::write(&path, bmp).ok()?;
    Some(path)
}

pub fn set_bmp_file(path: &std::path::Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else { return false };
    let dib = if bytes.starts_with(b"BM") && bytes.len() > 14 {
        &bytes[14..]
    } else {
        bytes.as_slice()
    };
    set_dib(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_header_roundtrip_size() {
        let mut dib = vec![0u8; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes()); // biSize
        dib[14..16].copy_from_slice(&24u16.to_le_bytes()); // 24-bit
        let bmp = dib_to_bmp(&dib).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(&bmp[14..], dib.as_slice());
    }
}

//! Clipboard file transfer: copy files or folders in Explorer on one machine,
//! switch screens, paste on the other. Files stream over the peer link in
//! chunks and land in `%TEMP%\MouseCross\clipboard\<stamp>\`, keeping the
//! folder tree. A CF_HDROP pointing at the top-level items is then placed on
//! the receiving clipboard.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};

use crate::clipboard;
use crate::proto::Message;

const CHUNK: usize = 64 * 1024;
const MAX_FILES: usize = 4096;
const MAX_DEPTH: u32 = 24;

struct Xfer {
    sent: u64,
    total: u64,
    label: String,
    cancel: Arc<AtomicBool>,
}

static XFER: Mutex<Option<Xfer>> = Mutex::new(None);

#[derive(Clone, Debug)]
pub struct XferStatus {
    pub sent: u64,
    pub total: u64,
    pub label: String,
}

pub fn xfer_status() -> Option<XferStatus> {
    let g = XFER.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().map(|x| XferStatus { sent: x.sent, total: x.total, label: x.label.clone() })
}

pub fn cancel_xfer() {
    if let Some(x) = XFER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        x.cancel.store(true, Ordering::Relaxed);
    }
}

fn begin_xfer(label: &str, total: u64) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    *XFER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Xfer {
        sent: 0,
        total,
        label: label.to_string(),
        cancel: cancel.clone(),
    });
    cancel
}

fn bump_xfer(sent: u64) {
    if let Some(x) = XFER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        x.sent = sent;
    }
}

fn end_xfer() {
    *XFER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

struct Outgoing {
    path: PathBuf,
    name: String,
    size: u64,
}

/// Sender side: streams `paths` to `tx`. A copied folder is walked and each
/// file is sent as `Folder/rel/path` so the receiver can rebuild the tree.
pub async fn send_files(paths: Vec<PathBuf>, max_bytes: u64, tx: UnboundedSender<Message>) {
    let files = gather(&paths, max_bytes);
    if files.is_empty() {
        return;
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    info!("sending {} clipboard file(s), {} KB", files.len(), total >> 10);
    let label = paths.first().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("dosya");
    let cancel = begin_xfer(label, total);
    if tx.send(Message::FileSetBegin { count: files.len() as u32, total }).is_err() {
        end_xfer();
        return;
    }
    let mut sent = 0u64;
    for (id, file) in files.into_iter().enumerate() {
        let id = id as u32;
        let Outgoing { path, name, size } = file;
        if tx.send(Message::FileBegin { id, name, size }).is_err() {
            end_xfer();
            return;
        }
        let Ok(mut f) = tokio::fs::File::open(&path).await else {
            warn!("cannot open {}", path.display());
            let _ = tx.send(Message::FileEnd { id });
            continue;
        };
        let mut buf = vec![0u8; CHUNK];
        loop {
            if cancel.load(Ordering::Relaxed) {
                info!("file transfer cancelled");
                end_xfer();
                return;
            }
            match f.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Message::FileChunk { id, data: buf[..n].to_vec() }).is_err() {
                        end_xfer();
                        return;
                    }
                    sent += n as u64;
                    bump_xfer(sent);
                    tokio::task::yield_now().await;
                }
                Err(e) => {
                    warn!("read error on {}: {e}", path.display());
                    break;
                }
            }
        }
        let _ = tx.send(Message::FileEnd { id });
    }
    let _ = tx.send(Message::FileSetEnd);
    end_xfer();
}

/// Receiver side state machine.
#[derive(Default)]
pub struct Inbox {
    dir: Option<PathBuf>,
    open: HashMap<u32, (PathBuf, File)>,
    done: Vec<PathBuf>,
    budget: u64,
}

impl Inbox {
    pub fn handle(&mut self, msg: Message, max_bytes: u64) {
        match msg {
            Message::FileSetBegin { count, total } => {
                self.reset();
                if total > max_bytes {
                    warn!("peer offered {} MB of files, above the {} MB limit; ignoring", total >> 20, max_bytes >> 20);
                    return;
                }
                clipboard::prune_inbox();
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let dir = clipboard::inbox_dir().join(stamp.to_string());
                match std::fs::create_dir_all(&dir) {
                    Ok(()) => {
                        info!("receiving {count} clipboard file(s) into {}", dir.display());
                        self.dir = Some(dir);
                        self.budget = max_bytes;
                    }
                    Err(e) => warn!("cannot create {}: {e}", dir.display()),
                }
            }
            Message::FileBegin { id, name, size } => {
                let Some(dir) = &self.dir else { return };
                if size > self.budget {
                    warn!("file `{name}` exceeds remaining budget; dropping transfer");
                    self.reset();
                    return;
                }
                let rel = relative_path(&name);
                let path = dir.join(&rel);
                if let Some(parent) = path.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        warn!("cannot create {}: {e}", parent.display());
                        return;
                    }
                }
                match File::create(&path) {
                    Ok(f) => {
                        self.open.insert(id, (path, f));
                    }
                    Err(e) => warn!("cannot create {}: {e}", path.display()),
                }
            }
            Message::FileChunk { id, data } => {
                if self.dir.is_none() {
                    return;
                }
                if (data.len() as u64) > self.budget {
                    warn!("peer exceeded file budget; dropping transfer");
                    self.reset();
                    return;
                }
                self.budget -= data.len() as u64;
                if let Some((path, f)) = self.open.get_mut(&id) {
                    if let Err(e) = f.write_all(&data) {
                        warn!("write error on {}: {e}", path.display());
                    }
                }
            }
            Message::FileEnd { id } => {
                if let Some((path, f)) = self.open.remove(&id) {
                    drop(f);
                    self.done.push(path);
                }
            }
            Message::FileSetEnd => {
                if let (Some(dir), false) = (self.dir.clone(), self.done.is_empty()) {
                    let image = self.done.len() == 1
                        && self.done[0].parent() == Some(dir.as_path())
                        && self.done[0].file_name().and_then(|n| n.to_str()) == Some(clipboard::CLIP_IMAGE_NAME);
                    let targets = paste_targets(&dir, &self.done);
                    if image {
                        if clipboard::set_bmp_file(&self.done[0]) {
                            info!("clipboard image placed on the clipboard");
                        } else {
                            warn!("could not place received clipboard image");
                        }
                    } else if clipboard::set_files(&targets) {
                        info!("{} item(s) placed on the clipboard", targets.len());
                    } else {
                        warn!("could not place received files on the clipboard");
                    }
                }
                self.reset();
            }
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.dir = None;
        self.open.clear();
        self.done.clear();
        self.budget = 0;
    }
}

fn gather(paths: &[PathBuf], max_bytes: u64) -> Vec<Outgoing> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut stopped_for_size = false;
    for p in paths {
        match push_path(p, None, 0, &mut out, &mut total, max_bytes) {
            Walk::Continue => {}
            Walk::Cap => break,
            Walk::TooBig => {
                stopped_for_size = true;
                break;
            }
        }
    }
    if stopped_for_size || total > max_bytes {
        warn!(
            "clipboard files are {} MB, above the {} MB limit; not sending",
            total >> 20,
            max_bytes >> 20
        );
        return Vec::new();
    }
    out
}

enum Walk {
    Continue,
    Cap,
    TooBig,
}

fn push_path(
    path: &std::path::Path,
    rel: Option<&str>,
    depth: u32,
    out: &mut Vec<Outgoing>,
    total: &mut u64,
    max_bytes: u64,
) -> Walk {
    if out.len() >= MAX_FILES {
        warn!("clipboard has more than {MAX_FILES} files; sending the first {MAX_FILES}");
        return Walk::Cap;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            warn!("cannot stat {}: {e}", path.display());
            return Walk::Continue;
        }
    };
    if meta.file_type().is_symlink() {
        debug!("skipping symlink {}", path.display());
        return Walk::Continue;
    }
    if meta.is_file() {
        let size = meta.len();
        if total.saturating_add(size) > max_bytes {
            *total = total.saturating_add(size);
            return Walk::TooBig;
        }
        let name = rel
            .map(|s| s.to_string())
            .unwrap_or_else(|| sanitize(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        *total += size;
        out.push(Outgoing { path: path.to_path_buf(), name, size });
        return Walk::Continue;
    }
    if !meta.is_dir() {
        debug!("skipping non-file {}", path.display());
        return Walk::Continue;
    }
    if depth >= MAX_DEPTH {
        warn!("skipping {} (folder nesting is over {MAX_DEPTH})", path.display());
        return Walk::Continue;
    }
    let prefix = rel
        .map(|s| s.to_string())
        .unwrap_or_else(|| sanitize(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    let entries = match std::fs::read_dir(path) {
        Ok(e) => e,
        Err(e) => {
            warn!("cannot read {}: {e}", path.display());
            return Walk::Continue;
        }
    };
    for ent in entries {
        let Ok(ent) = ent else { continue };
        let child_name = sanitize(&ent.file_name().to_string_lossy());
        let child_rel = if prefix.is_empty() { child_name } else { format!("{prefix}/{child_name}") };
        match push_path(&ent.path(), Some(&child_rel), depth + 1, out, total, max_bytes) {
            Walk::Continue => {}
            other => return other,
        }
    }
    Walk::Continue
}

/// Top-level clipboard items: a folder if every file lives under it, otherwise
/// each file. Explorer then pastes the folder instead of a flat file list.
fn paste_targets(dir: &std::path::Path, files: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for f in files {
        let rel = f.strip_prefix(dir).unwrap_or(f.as_path());
        let Some(top) = rel.components().next() else { continue };
        let p = dir.join(top);
        if !roots.iter().any(|r| r == &p) {
            roots.push(p);
        }
    }
    roots
}

/// Relative path inside the inbox. `..`, drive prefixes and empty segments
/// are dropped; each component is sanitized.
fn relative_path(name: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        out.push(sanitize(part));
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("file")
    } else {
        out
    }
}

/// Keeps only the final path component and strips characters Windows rejects.
fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 32 { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() { "file".to_string() } else { trimmed.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(sanitize("a:b?c.txt"), "a_b_c.txt");
        assert_eq!(sanitize("..."), "file");
        assert_eq!(sanitize("rapor.pdf"), "rapor.pdf");
    }

    #[test]
    fn relative_paths_stay_inside() {
        assert_eq!(relative_path("Photos/a.txt"), PathBuf::from("Photos").join("a.txt"));
        assert_eq!(relative_path(r"..\..\Photos\a.txt"), PathBuf::from("Photos").join("a.txt"));
        assert_eq!(relative_path(r"C:\Windows\note.txt").components().next().unwrap().as_os_str(), "C_");
        assert_eq!(relative_path("..."), PathBuf::from("file"));
    }

    #[test]
    fn gather_keeps_folder_tree() {
        let root = std::env::temp_dir().join(format!("mc-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Photos").join("sub")).unwrap();
        std::fs::write(root.join("Photos").join("a.txt"), b"a").unwrap();
        std::fs::write(root.join("Photos").join("sub").join("b.txt"), b"bb").unwrap();
        std::fs::write(root.join("note.txt"), b"n").unwrap();
        let got = gather(&[root.join("Photos"), root.join("note.txt")], 10_000_000);
        let names: Vec<_> = got.iter().map(|f| f.name.clone()).collect();
        assert!(names.iter().any(|n| n == "Photos/a.txt"), "{names:?}");
        assert!(names.iter().any(|n| n == "Photos/sub/b.txt"), "{names:?}");
        assert!(names.iter().any(|n| n == "note.txt"), "{names:?}");
        let dir = root.join("inbox");
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        for f in &got {
            let path = dir.join(relative_path(&f.name));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
            files.push(path);
        }
        let targets = paste_targets(&dir, &files);
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().any(|p| p.ends_with("Photos")));
        assert!(targets.iter().any(|p| p.ends_with("note.txt")));
        let _ = std::fs::remove_dir_all(&root);
    }
}

//! Local settings/status web UI (127.0.0.1 only), served by axum.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::extract::{DefaultBodyLimit, Multipart, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;
use tracing::info;

use crate::config::{Config, Edge};
use crate::pairing::{self, Invite};

const INDEX_HTML: &str = include_str!("../assets/ui.html");

#[derive(Serialize, Clone, Debug)]
pub struct PeerStatus {
    pub name: String,
    pub addr: String,
    pub edge: Edge,
    pub connected: bool,
    pub encrypted: bool,
    pub last_error: Option<String>,
    pub last_seen_ms: Option<u64>,
    pub enabled: bool,
    pub rtt_ms: Option<u32>,
    pub slot: u32,
}

#[derive(Serialize, Clone, Debug)]
pub struct MonitorView {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// Built-in panel, as opposed to a monitor plugged into this PC.
    pub internal: bool,
    pub primary: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct FoundView {
    pub name: String,
    pub addr: String,
    pub same_secret: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct TransferView {
    pub sent: u64,
    pub total: u64,
    pub label: String,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Snapshot {
    pub name: String,
    pub version: String,
    /// "local" | "remote" | "controlled"
    pub control: String,
    pub control_peer: Option<String>,
    pub peers: Vec<PeerStatus>,
    pub edges_enabled: bool,
    pub paused: bool,
    pub game_mode: bool,
    pub encrypted: bool,
    pub restart_required: bool,
    pub config: Option<Config>,
    pub config_path: String,
    pub screen: Option<(i32, i32, i32, i32)>,
    pub elevated: bool,
    pub local_ip: Option<String>,
    pub hints: Vec<String>,
    pub phone_url: Option<String>,
    pub phone_qr: Option<String>,
    pub phone_links: Vec<PhoneLink>,
    pub phone_listening: bool,
    pub phone_firewall: bool,
    pub monitors: Vec<MonitorView>,
    pub discovered: Vec<FoundView>,
    pub transfer: Option<TransferView>,
    pub events: Vec<String>,
    pub update_url: String,
    pub update_status: String,
    pub pair_pin: Option<String>,
    pub pair_pin_left: u32,
}

#[derive(Serialize, Clone, Debug)]
pub struct PhoneLink {
    pub ip: String,
    pub label: String,
    pub url: String,
    pub qr: String,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    ConfigSaved(Config),
    ReturnLocal,
    Switch(String),
    ToggleEdges,
    TogglePause,
    ToggleGameMode,
    PhoneText(String),
    PhoneFiles(Vec<PathBuf>),
    Restart,
    Quit,
    Unstick,
    OpenLogs,
    OpenUpdate,
    TestSound,
    TestGlow,
    CancelXfer,
    JoinLan(String),
    PhonePtr {
        dx: i32,
        dy: i32,
        down: Option<bool>,
        wheel: i16,
        horizontal: bool,
        target: Option<String>,
    },
}

pub struct UiShared {
    pub config_path: PathBuf,
    pub snapshot: Mutex<Snapshot>,
    pub tx: UnboundedSender<UiEvent>,
}

impl UiShared {
    pub fn set_snapshot(&self, s: Snapshot) {
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }
}

pub async fn serve(port: u16, shared: Arc<UiShared>) -> Result<()> {
    let app = Router::new()
        .route("/", get(index))
        .route("/api/state", get(state))
        .route("/api/config", post(save_config))
        .route("/api/action", post(action))
        .route("/api/invite", post(invite))
        .route("/api/pair", post(pair))
        .route("/api/phone-push", post(phone_push))
        .route("/api/phone-push-files", post(phone_push_files))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .layer(middleware::from_fn(local_only))
        .with_state(shared);
    let addr = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("UI cannot listen on {addr}"))?;
    info!("settings UI at http://{addr}");
    axum::serve(listener, app).await.context("ui server")
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

fn host_name(host: &str) -> &str {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    }
}

fn host_is_local(host: &str) -> bool {
    matches!(host_name(host), "127.0.0.1" | "localhost" | "::1")
}

/// Settings API is loopback-only. Reject a rebinding Host (`evil.com` → 127.0.0.1)
/// and cross-site fetches that would otherwise read the shared secret.
fn ui_headers_ok(headers: &HeaderMap) -> bool {
    let host = headers.get(axum::http::header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !host_is_local(host) {
        return false;
    }
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if site == "cross-site" {
            return false;
        }
    }
    if let Some(origin) = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if !(origin.is_empty() || origin == "null") {
            let bare = origin
                .strip_prefix("http://")
                .or_else(|| origin.strip_prefix("https://"))
                .unwrap_or(origin);
            if !host_is_local(bare) {
                return false;
            }
        }
    }
    true
}

async fn local_only(req: Request, next: Next) -> Response {
    if !ui_headers_ok(req.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

async fn state(State(s): State<Arc<UiShared>>) -> Json<Snapshot> {
    Json(s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

#[derive(Serialize)]
struct SaveResponse {
    ok: bool,
    restart_required: bool,
    error: Option<String>,
}

async fn save_config(State(s): State<Arc<UiShared>>, Json(cfg): Json<Config>) -> impl IntoResponse {
    let prev = s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).config.clone();
    match cfg.save(&s.config_path) {
        Ok(()) => {
            let restart_required = prev.map(|p| p.needs_restart(&cfg)).unwrap_or(true);
            let _ = s.tx.send(UiEvent::ConfigSaved(cfg));
            (StatusCode::OK, Json(SaveResponse { ok: true, restart_required, error: None }))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(SaveResponse { ok: false, restart_required: false, error: Some(format!("{e:#}")) }),
        ),
    }
}

#[derive(Deserialize)]
struct ActionRequest {
    action: String,
    peer: Option<String>,
}

async fn action(State(s): State<Arc<UiShared>>, Json(req): Json<ActionRequest>) -> impl IntoResponse {
    let ev = match req.action.as_str() {
        "local" => UiEvent::ReturnLocal,
        "switch" => match req.peer {
            Some(p) => UiEvent::Switch(p),
            None => return (StatusCode::BAD_REQUEST, "peer required").into_response(),
        },
        "toggle-edges" => UiEvent::ToggleEdges,
        "toggle-pause" | "pause" => UiEvent::TogglePause,
        "toggle-game" | "game-mode" => UiEvent::ToggleGameMode,
        "restart" => UiEvent::Restart,
        "quit" => UiEvent::Quit,
        "unstick" => UiEvent::Unstick,
        "open-logs" => UiEvent::OpenLogs,
        "open-update" | "install-update" => UiEvent::OpenUpdate,
        "test-sound" => UiEvent::TestSound,
        "test-glow" => UiEvent::TestGlow,
        "cancel-xfer" => UiEvent::CancelXfer,
        "join-lan" => match req.peer {
            Some(p) => UiEvent::JoinLan(p),
            None => return (StatusCode::BAD_REQUEST, "peer required").into_response(),
        },
        _ => return (StatusCode::BAD_REQUEST, "unknown action").into_response(),
    };
    let _ = s.tx.send(ev);
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct InviteRequest {
    edge: Edge,
    #[serde(default)]
    short: bool,
}

#[derive(Serialize)]
struct InviteResponse {
    ok: bool,
    code: Option<String>,
    error: Option<String>,
}

async fn invite(State(s): State<Arc<UiShared>>, Json(req): Json<InviteRequest>) -> impl IntoResponse {
    let cfg = s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).config.clone();
    let Some(cfg) = cfg else {
        return (
            StatusCode::BAD_REQUEST,
            Json(InviteResponse { ok: false, code: None, error: Some("config yok".into()) }),
        );
    };
    if req.short {
        let pin = pairing::offer_pin(req.edge);
        return (StatusCode::OK, Json(InviteResponse { ok: true, code: Some(pin), error: None }));
    }
    match pairing::make_invite(&cfg, req.edge).and_then(|inv| inv.encode().map(|code| (inv, code))) {
        Ok((_inv, code)) => (StatusCode::OK, Json(InviteResponse { ok: true, code: Some(code), error: None })),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(InviteResponse { ok: false, code: None, error: Some(format!("{e:#}")) }),
        ),
    }
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
}

async fn pair(State(s): State<Arc<UiShared>>, Json(req): Json<PairRequest>) -> impl IntoResponse {
    let prev = s.snapshot.lock().unwrap_or_else(|e| e.into_inner()).config.clone();
    let Some(mut cfg) = prev.clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(SaveResponse { ok: false, restart_required: false, error: Some("config yok".into()) }),
        )
            .into_response();
    };
    if pairing::looks_like_pin(&req.code) {
        crate::lan::request_pin_join(pairing::digits_only(&req.code));
        return (StatusCode::OK, Json(SaveResponse { ok: true, restart_required: false, error: None }))
            .into_response();
    }
    let inv = match Invite::decode(&req.code) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(SaveResponse { ok: false, restart_required: false, error: Some(format!("{e:#}")) }),
            )
                .into_response();
        }
    };
    if let Err(e) = pairing::apply_invite(&mut cfg, inv) {
        return (
            StatusCode::BAD_REQUEST,
            Json(SaveResponse { ok: false, restart_required: false, error: Some(format!("{e:#}")) }),
        )
            .into_response();
    }
    match cfg.save(&s.config_path) {
        Ok(()) => {
            let restart_required = prev.map(|p| p.needs_restart(&cfg)).unwrap_or(true);
            let _ = s.tx.send(UiEvent::ConfigSaved(cfg));
            (StatusCode::OK, Json(SaveResponse { ok: true, restart_required, error: None })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(SaveResponse { ok: false, restart_required: false, error: Some(format!("{e:#}")) }),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct PhonePushRequest {
    #[serde(default)]
    clipboard: bool,
    #[serde(default)]
    text: String,
}

#[derive(Serialize)]
struct PhonePushResponse {
    ok: bool,
    summary: String,
}

fn push_limit(s: &UiShared) -> u64 {
    s.snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .config
        .as_ref()
        .map(|c| c.clipboard_files_max_mb as u64 * 1024 * 1024)
        .unwrap_or(256 * 1024 * 1024)
}

async fn phone_push(State(s): State<Arc<UiShared>>, Json(req): Json<PhonePushRequest>) -> Json<PhonePushResponse> {
    let staged = if req.clipboard {
        let max = push_limit(&s);
        match tokio::task::spawn_blocking(move || crate::phone::stage_clipboard(max)).await {
            Ok(v) => v,
            Err(_) => crate::phone::Staged { ok: false, summary: "pano okunamadı".into() },
        }
    } else {
        crate::phone::stage_text(req.text)
    };
    Json(PhonePushResponse { ok: staged.ok, summary: staged.summary })
}

async fn phone_push_files(State(s): State<Arc<UiShared>>, mut multipart: Multipart) -> Json<PhonePushResponse> {
    let max = push_limit(&s);
    let dir = std::env::temp_dir().join("MouseCross").join("phone-out");
    if std::fs::create_dir_all(&dir).is_err() {
        return Json(PhonePushResponse { ok: false, summary: "geçici klasör açılamadı".into() });
    }
    let mut text = String::new();
    let mut saved = Vec::new();
    let mut total = 0u64;
    while let Ok(Some(field)) = multipart.next_field().await {
        let is_text = field.name() == Some("text");
        if is_text {
            text = field.text().await.unwrap_or_default();
            continue;
        }
        let name = field.file_name().unwrap_or("file").to_string();
        let bytes = match field.bytes().await {
            Ok(b) => b,
            Err(e) => return Json(PhonePushResponse { ok: false, summary: format!("okunamadı: {e}") }),
        };
        total += bytes.len() as u64;
        if total > max {
            return Json(PhonePushResponse { ok: false, summary: "dosya limiti aşıldı".into() });
        }
        let raw = name.rsplit(['/', '\\']).next().unwrap_or("file");
        let cleaned: String = raw.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') || (c as u32) < 32 { '_' } else { c }).collect();
        let trimmed = cleaned.trim_matches(['.', ' ']);
        let leaf = if trimmed.is_empty() { "file".to_string() } else { trimmed.to_string() };
        let path = dir.join(format!("up-{}-{leaf}", saved.len()));
        if std::fs::write(&path, &bytes).is_err() {
            return Json(PhonePushResponse { ok: false, summary: "dosya yazılamadı".into() });
        }
        saved.push((leaf, path, bytes.len() as u64));
    }
    let staged = crate::phone::stage_saved(text, saved);
    Json(PhonePushResponse { ok: staged.ok, summary: staged.summary })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_host_must_be_loopback() {
        assert!(host_is_local("127.0.0.1:24950"));
        assert!(host_is_local("localhost"));
        assert!(host_is_local("[::1]:24950"));
        assert!(!host_is_local("evil.example:24950"));
        assert!(!host_is_local("192.168.1.15:24950"));
    }
}

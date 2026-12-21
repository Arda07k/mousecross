//! LAN page so an iPhone can push text/files onto this PC's clipboard.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;
use axum::http::HeaderMap;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

use crate::config::Config;
use crate::ui::UiEvent;

const PHONE_HTML: &str = include_str!("../assets/phone.html");
const PHONE_ICON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/phone_icon.png"));
const PHONE_MANIFEST: &str = r##"{
  "name": "MouseCross",
  "short_name": "MouseCross",
  "start_url": "/mc",
  "display": "standalone",
  "background_color": "#09090b",
  "theme_color": "#09090b",
  "icons": [{"src":"/icon.png","sizes":"180x180","type":"image/png","purpose":"any"}]
}"##;

static LISTENING: AtomicBool = AtomicBool::new(false);
static LIVE_TOKEN: RwLock<String> = RwLock::new(String::new());

pub fn is_listening() -> bool {
    LISTENING.load(Ordering::Relaxed)
}

/// QR / Safari URL. Always includes the real listen port.
///
/// iOS Camera upgrades `http://IP/mc` (port 80) to `https://IP/mc` and the
/// page stays white. A non-80 port is opened as HTTP, which the camera can
/// actually follow. Path `/mc` keeps it a page URL, not a bare host.
pub fn advertised_url(ip: IpAddr, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/mc?k={token}")
}

pub fn set_token(token: String) {
    if let Ok(mut g) = LIVE_TOKEN.write() {
        *g = token;
    }
}

fn live_token() -> String {
    LIVE_TOKEN.read().map(|g| g.clone()).unwrap_or_default()
}

pub struct PhoneShared {
    pub max_bytes: u64,
    pub tx: UnboundedSender<UiEvent>,
}

pub fn qr_svg(url: &str) -> Option<String> {
    let code = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M).ok()?;
    let raw = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(280, 280)
        .quiet_zone(true)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    Some(html_svg(raw))
}

/// The `qrcode` SVG starts with `<?xml …?>`. Dropping that into `innerHTML`
/// makes the browser discard the image, so the camera has nothing to scan.
/// Width/height must land on the `<svg>` tag, not the XML declaration.
fn html_svg(raw: String) -> String {
    let Some(start) = raw.find("<svg") else {
        return raw;
    };
    let svg = &raw[start..];
    let Some(end) = svg.find('>') else {
        return svg.to_string();
    };
    let (head, tail) = svg.split_at(end);
    let head = head.replace(" width=\"", " data-w=\"").replace(" height=\"", " data-h=\"");
    format!("{head} width=\"100%\" height=\"100%\"{tail}")
}

/// Safari / iOS Camera often try HTTPS first on the same port. A TLS
/// ClientHello on an HTTP socket is accepted, then the handshake never
/// finishes — white spinner forever. Reset those sockets immediately.
fn is_tls_record(first: u8) -> bool {
    first == 0x16 || first == 0x80
}

async fn looks_like_tls(stream: &TcpStream) -> bool {
    let mut buf = [0u8; 1];
    match tokio::time::timeout(Duration::from_secs(3), stream.peek(&mut buf)).await {
        Ok(Ok(1)) => is_tls_record(buf[0]),
        _ => false,
    }
}

fn rst_drop(stream: TcpStream) {
    drop(stream);
}

/// Accepts HTTP; RSTs TLS probes so Safari HTTPS-first falls back quickly.
struct HttpOnlyListener {
    inner: TcpListener,
}

impl axum::serve::Listener for HttpOnlyListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.inner.accept().await {
                Ok(tup) => tup,
                Err(e) => {
                    warn!("phone accept: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if !crate::config::is_lan_ip(addr.ip()) {
                info!("phone: refusing non-LAN {addr}");
                rst_drop(stream);
                continue;
            }
            if looks_like_tls(&stream).await {
                info!("Safari TLS probe from {addr} — reset (HTTP-only port)");
                rst_drop(stream);
                continue;
            }
            return (stream, addr);
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

pub async fn serve(cfg: Arc<Config>, tx: UnboundedSender<UiEvent>) -> Result<()> {
    if !cfg.phone || cfg.phone_port == 0 {
        return Ok(());
    }
    set_token(cfg.phone_token());
    if let Ok(mut name) = PC_NAME.write() {
        *name = cfg.name.clone();
    }
    crate::install::allow_inbound_tcp(cfg.phone_port, crate::install::FIREWALL_PHONE);
    let shared = Arc::new(PhoneShared {
        max_bytes: cfg.clipboard_files_max_mb as u64 * 1024 * 1024,
        tx,
    });
    let app = phone_router(shared);
    let addr = format!("0.0.0.0:{}", cfg.phone_port);
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("phone page cannot listen on {addr}"))?;

    LISTENING.store(true, Ordering::SeqCst);
    if let Some(ip) = crate::config::preferred_lan_ip() {
        info!("iPhone page http://{ip}:{}/mc", cfg.phone_port);
    }
    info!("iPhone page listening on port {} (QR carries an access token)", cfg.phone_port);
    let res = axum::serve(HttpOnlyListener { inner: listener }, app)
        .await
        .context("phone server");
    LISTENING.store(false, Ordering::SeqCst);
    res
}

fn phone_router(shared: Arc<PhoneShared>) -> Router {
    Router::new()
        .route("/", get(page_open))
        .route("/index.html", get(page_open))
        .route("/mc", get(page_open))
        .route("/mc/", get(page_open))
        .route("/MC", get(page_open))
        .route("/MC/", get(page_open))
        .route("/ping", get(ping))
        .route("/who", get(who))
        .route("/mc/who", get(who))
        .route("/MC/who", get(who))
        .route("/ptr", post(ptr_open))
        .route("/mc/ptr", post(ptr_open))
        .route("/MC/ptr", post(ptr_open))
        .route("/manifest.webmanifest", get(manifest))
        .route("/icon.png", get(icon_png))
        .route("/apple-touch-icon.png", get(icon_png))
        .route("/apple-touch-icon-precomposed.png", get(icon_png))
        .route("/text", post(text_open))
        .route("/files", post(files_open))
        .route("/raw", post(raw_open))
        .route("/mc/text", post(text_open))
        .route("/mc/files", post(files_open))
        .route("/mc/raw", post(raw_open))
        .route("/MC/text", post(text_open))
        .route("/MC/files", post(files_open))
        .route("/MC/raw", post(raw_open))
        .route("/outbox", get(outbox_view))
        .route("/mc/outbox", get(outbox_view))
        .route("/MC/outbox", get(outbox_view))
        .route("/outbox/file/{id}", get(outbox_file))
        .route("/mc/outbox/file/{id}", get(outbox_file))
        .route("/MC/outbox/file/{id}", get(outbox_file))
        .route("/t/{token}", get(page))
        .route("/t/{token}/", get(page))
        .route("/t/{token}/text", post(text))
        .route("/t/{token}/files", post(files))
        .route("/t/{token}/raw", post(raw))
        .route("/t/{token}/outbox", get(outbox_view_path))
        .route("/t/{token}/outbox/file/{id}", get(outbox_file_path))
        .layer(DefaultBodyLimit::max(body_limit(shared.max_bytes)))
        .with_state(shared)
}

fn html_page() -> Response {
    let mut res = Html(PHONE_HTML).into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store, no-cache"));
    // Never hint HTTPS — iOS would then hang on this HTTP port.
    res.headers_mut().remove(header::STRICT_TRANSPORT_SECURITY);
    res
}

async fn ping() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "MOUSECROSS-OK\n",
    )
}

async fn who() -> impl IntoResponse {
    let roster = PHONE_ROSTER.read().map(|g| g.clone()).unwrap_or_default();
    let name = if roster.name.is_empty() {
        PC_NAME.read().map(|g| g.clone()).unwrap_or_default()
    } else {
        roster.name.clone()
    };
    let machines = if roster.machines.is_empty() {
        vec![PhoneMachine { name: name.clone(), me: true, connected: true }]
    } else {
        roster.machines.clone()
    };
    Json(serde_json::json!({ "ok": true, "name": name, "machines": machines }))
}

#[derive(Deserialize)]
struct PtrBody {
    #[serde(default)]
    dx: i32,
    #[serde(default)]
    dy: i32,
    #[serde(default)]
    down: Option<bool>,
    #[serde(default)]
    wheel: i16,
    #[serde(default)]
    horizontal: bool,
    #[serde(default)]
    target: Option<String>,
}

async fn ptr_open(
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    State(s): State<Arc<PhoneShared>>,
    Json(body): Json<PtrBody>,
) -> impl IntoResponse {
    if !presented_ok(&headers, &q.k) {
        return (StatusCode::NOT_FOUND, Json(OkResp { ok: false, error: Some("kod".into()) }));
    }
    let dx = body.dx.clamp(-500, 500);
    let dy = body.dy.clamp(-500, 500);
    let wheel = body.wheel.clamp(-800, 800);
    let target = body.target.and_then(|s| {
        let t = s.trim().to_string();
        if t.is_empty() { None } else { Some(t) }
    });
    if dx != 0 || dy != 0 || body.down.is_some() || wheel != 0 || target.is_some() {
        let _ = s.tx.send(UiEvent::PhonePtr {
            dx,
            dy,
            down: body.down,
            wheel,
            horizontal: body.horizontal,
            target,
        });
    }
    (StatusCode::OK, Json(OkResp { ok: true, error: None }))
}

async fn manifest() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        PHONE_MANIFEST,
    )
}

async fn icon_png() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        PHONE_ICON,
    )
}

/// No ConnectInfo: a missing peer address used to 500 an empty body (white page).
async fn page_open() -> impl IntoResponse {
    html_page()
}

#[derive(Deserialize, Default)]
struct TokenQuery {
    #[serde(default)]
    k: String,
}

fn presented_ok(headers: &HeaderMap, k: &str) -> bool {
    let from_header = headers.get("x-mc-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    let got = if !k.is_empty() { k } else { from_header };
    token_ok(got, &live_token())
}

async fn text_open(
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    State(s): State<Arc<PhoneShared>>,
    Json(body): Json<TextBody>,
) -> impl IntoResponse {
    ingest_text(presented_ok(&headers, &q.k), s, body).await
}

async fn files_open(
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    State(s): State<Arc<PhoneShared>>,
    multipart: Multipart,
) -> impl IntoResponse {
    ingest_files(presented_ok(&headers, &q.k), s, multipart).await
}

fn token_ok(got: &str, want: &str) -> bool {
    if got.len() != want.len() || got.is_empty() {
        return false;
    }
    got.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

async fn page() -> impl IntoResponse {
    html_page()
}

#[derive(Deserialize)]
struct TextBody {
    text: String,
}

#[derive(Serialize)]
struct OkResp {
    ok: bool,
    error: Option<String>,
}

async fn text(
    Path(token): Path<String>,
    State(s): State<Arc<PhoneShared>>,
    Json(body): Json<TextBody>,
) -> impl IntoResponse {
    ingest_text(token_ok(&token, &live_token()), s, body).await
}

async fn files(
    Path(token): Path<String>,
    State(s): State<Arc<PhoneShared>>,
    multipart: Multipart,
) -> impl IntoResponse {
    ingest_files(token_ok(&token, &live_token()), s, multipart).await
}

async fn raw_open(
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    State(s): State<Arc<PhoneShared>>,
    req: Request,
) -> impl IntoResponse {
    let ok = presented_ok(&headers, &q.k);
    ingest_raw(ok, s, headers, req.into_body()).await
}

async fn raw(
    Path(token): Path<String>,
    State(s): State<Arc<PhoneShared>>,
    req: Request,
) -> impl IntoResponse {
    let headers = req.headers().clone();
    ingest_raw(token_ok(&token, &live_token()), s, headers, req.into_body()).await
}

async fn ingest_text(token_ok: bool, s: Arc<PhoneShared>, body: TextBody) -> Response {
    if !token_ok {
        return (StatusCode::NOT_FOUND, Json(OkResp { ok: false, error: Some("token".into()) })).into_response();
    }
    let text = body.text;
    if text.is_empty() || text.len() > 4 * 1024 * 1024 {
        return (
            StatusCode::BAD_REQUEST,
            Json(OkResp { ok: false, error: Some("metin bos veya cok buyuk".into()) }),
        )
            .into_response();
    }
    if s.tx.send(UiEvent::PhoneText(text)).is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(OkResp { ok: false, error: Some("uygulama kapali".into()) }))
            .into_response();
    }
    Json(OkResp { ok: true, error: None }).into_response()
}

async fn ingest_files(token_ok: bool, s: Arc<PhoneShared>, mut multipart: Multipart) -> Response {
    if !token_ok {
        return (StatusCode::NOT_FOUND, Json(OkResp { ok: false, error: Some("token".into()) })).into_response();
    }
    let dir = std::env::temp_dir().join("MouseCross").join("phone");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        warn!("phone dir: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(OkResp { ok: false, error: Some("temp".into()) })).into_response();
    }
    let mut saved: Vec<PathBuf> = Vec::new();
    let mut total = 0u64;
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let name = field.file_name().unwrap_or("file").to_string();
        let safe = sanitize(&name);
        let path = dir.join(format!("{}-{safe}", saved.len()));
        let n = match write_field(&mut field, &path, s.max_bytes.saturating_sub(total)).await {
            Ok(n) => n,
            Err(msg) => {
                let _ = tokio::fs::remove_file(&path).await;
                let code = if msg.contains("limit") { StatusCode::PAYLOAD_TOO_LARGE } else { StatusCode::BAD_REQUEST };
                return (code, Json(OkResp { ok: false, error: Some(msg) })).into_response();
            }
        };
        if n == 0 {
            let _ = tokio::fs::remove_file(&path).await;
            continue;
        }
        total += n;
        saved.push(path);
    }
    if saved.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(OkResp { ok: false, error: Some("dosya yok".into()) })).into_response();
    }
    if s.tx.send(UiEvent::PhoneFiles(saved)).is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(OkResp { ok: false, error: Some("uygulama kapalı".into()) }))
            .into_response();
    }
    Json(OkResp { ok: true, error: None }).into_response()
}

fn body_limit(max_bytes: u64) -> usize {
    max_bytes.clamp(8 * 1024 * 1024, 512 * 1024 * 1024) as usize
}

async fn ingest_raw(token_ok: bool, s: Arc<PhoneShared>, headers: HeaderMap, body: Body) -> Response {
    if !token_ok {
        return (StatusCode::NOT_FOUND, Json(OkResp { ok: false, error: Some("token".into()) })).into_response();
    }
    let dir = std::env::temp_dir().join("MouseCross").join("phone");
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        warn!("phone dir: {e}");
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(OkResp { ok: false, error: Some("temp".into()) })).into_response();
    }
    let name = header_filename(&headers);
    let batch = header_ascii(&headers, "x-batch");
    let last = header_ascii(&headers, "x-batch-last") == "1" || batch.is_empty();
    let path = dir.join(format!("{}-{name}", NEXT_OUT_ID.fetch_add(1, Ordering::Relaxed)));
    match write_body(body, &path, s.max_bytes).await {
        Ok(0) => {
            let _ = tokio::fs::remove_file(&path).await;
            (StatusCode::BAD_REQUEST, Json(OkResp { ok: false, error: Some("dosya yok".into()) })).into_response()
        }
        Ok(_) => {
            remember_phone_file(batch, path, last, &s.tx);
            Json(OkResp { ok: true, error: None }).into_response()
        }
        Err(msg) => {
            let _ = tokio::fs::remove_file(&path).await;
            let code = if msg.contains("limit") { StatusCode::PAYLOAD_TOO_LARGE } else { StatusCode::BAD_REQUEST };
            (code, Json(OkResp { ok: false, error: Some(msg) })).into_response()
        }
    }
}

async fn write_field(field: &mut axum::extract::multipart::Field<'_>, path: &std::path::Path, room: u64) -> Result<u64, String> {
    let mut file = tokio::fs::File::create(path).await.map_err(|e| e.to_string())?;
    let mut total = 0u64;
    loop {
        let next = field.chunk().await.map_err(|e| format!("okunamadı: {e}"))?;
        let Some(chunk) = next else { break };
        total += chunk.len() as u64;
        if total > room {
            return Err("dosya limiti aşıldı".into());
        }
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    Ok(total)
}

async fn write_body(body: Body, path: &std::path::Path, room: u64) -> Result<u64, String> {
    let mut stream = body.into_data_stream();
    let mut file = tokio::fs::File::create(path).await.map_err(|e| e.to_string())?;
    let mut total = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("okunamadı: {e}"))?;
        total += chunk.len() as u64;
        if total > room {
            return Err("dosya limiti aşıldı".into());
        }
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    Ok(total)
}

fn header_ascii(headers: &HeaderMap, name: &str) -> String {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_string()
}

fn header_filename(headers: &HeaderMap) -> String {
    let raw = header_ascii(headers, "x-file-name");
    let decoded = percent_decode(&raw);
    let name = sanitize(if decoded.is_empty() { "photo.jpg" } else { &decoded });
    if name.is_empty() { "photo.jpg".into() } else { name }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct PhoneBatch {
    id: String,
    files: Vec<PathBuf>,
    at: Instant,
}

static PHONE_BATCH: Mutex<Option<PhoneBatch>> = Mutex::new(None);

fn remember_phone_file(batch: String, path: PathBuf, last: bool, tx: &UnboundedSender<UiEvent>) {
    let mut g = PHONE_BATCH.lock().unwrap_or_else(|e| e.into_inner());
    let switch = match g.as_ref() {
        Some(b) => b.id != batch || b.at.elapsed() > Duration::from_secs(120),
        None => false,
    };
    if switch {
        if let Some(old) = g.take() {
            for p in old.files {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let slot = g.get_or_insert_with(|| PhoneBatch { id: batch.clone(), files: Vec::new(), at: Instant::now() });
    slot.id = batch;
    slot.at = Instant::now();
    slot.files.push(path);
    if last {
        let files = std::mem::take(&mut slot.files);
        let _ = tx.send(UiEvent::PhoneFiles(files));
    }
}

struct OutFile {
    id: u64,
    name: String,
    path: PathBuf,
    len: u64,
}

struct Outbox {
    rev: u64,
    text: String,
    files: Vec<OutFile>,
}

static OUTBOX: RwLock<Outbox> = RwLock::new(Outbox { rev: 0, text: String::new(), files: Vec::new() });
static PC_NAME: RwLock<String> = RwLock::new(String::new());
static PHONE_ROSTER: RwLock<PhoneRoster> = RwLock::new(PhoneRoster { name: String::new(), machines: Vec::new() });
static NEXT_OUT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Default)]
struct PhoneRoster {
    name: String,
    machines: Vec<PhoneMachine>,
}

#[derive(Clone, Serialize)]
struct PhoneMachine {
    name: String,
    me: bool,
    connected: bool,
}

/// This PC plus paired machines, so the phone pointer can pick a target.
pub fn set_roster(name: String, machines: Vec<(String, bool)>) {
    if !name.is_empty() {
        if let Ok(mut g) = PC_NAME.write() {
            *g = name.clone();
        }
    }
    let list: Vec<PhoneMachine> = machines
        .into_iter()
        .map(|(n, connected)| PhoneMachine {
            me: n == name,
            name: n,
            connected,
        })
        .collect();
    if let Ok(mut g) = PHONE_ROSTER.write() {
        g.name = name;
        g.machines = list;
    }
}

#[derive(Serialize)]
struct OutFileView {
    id: u64,
    name: String,
    bytes: u64,
    image: bool,
}

#[derive(Serialize)]
struct OutboxView {
    rev: u64,
    text: String,
    files: Vec<OutFileView>,
}

pub struct Staged {
    pub ok: bool,
    pub summary: String,
}

fn outbox_lock_write() -> std::sync::RwLockWriteGuard<'static, Outbox> {
    OUTBOX.write().unwrap_or_else(|e| e.into_inner())
}

fn replace_outbox(text: String, files: Vec<OutFile>) -> u64 {
    let mut g = outbox_lock_write();
    let old = std::mem::take(&mut g.files);
    g.rev = g.rev.wrapping_add(1);
    g.text = text;
    g.files = files;
    let rev = g.rev;
    drop(g);
    for f in old {
        let _ = std::fs::remove_file(f.path);
    }
    rev
}

/// Latest payload the iPhone page polls. Replaces whatever was staged before.
pub fn stage_text(text: String) -> Staged {
    if text.trim().is_empty() {
        return Staged { ok: false, summary: "Gönderilecek metin yok".into() };
    }
    let n = text.chars().count();
    let rev = replace_outbox(text, Vec::new());
    Staged { ok: true, summary: format!("{n} karakter iPhone'a hazır (#{rev}). Telefonda PC'den al.") }
}

/// Copies the PC clipboard (text and Explorer file list) into the iPhone outbox.
pub fn stage_clipboard(max_bytes: u64) -> Staged {
    let text = crate::clipboard::get_text().unwrap_or_default();
    let text = if text.len() > 4 * 1024 * 1024 { String::new() } else { text };
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut skipped = 0u32;
    if let Some(list) = crate::clipboard::get_files() {
        for path in list {
            match copy_out_file(&path, &mut total, max_bytes, files.len()) {
                Ok(Some(f)) => files.push(f),
                Ok(None) => skipped += 1,
                Err(()) => skipped += 1,
            }
        }
    }
    if text.trim().is_empty() && files.is_empty() {
        return Staged { ok: false, summary: "Panoda metin veya dosya yok".into() };
    }
    finish_stage(text, files, skipped)
}

pub fn stage_saved(text: String, saved: Vec<(String, PathBuf, u64)>) -> Staged {
    let files: Vec<OutFile> = saved
        .into_iter()
        .map(|(name, path, len)| OutFile { id: NEXT_OUT_ID.fetch_add(1, Ordering::Relaxed), name, path, len })
        .collect();
    if text.trim().is_empty() && files.is_empty() {
        return Staged { ok: false, summary: "Gönderilecek bir şey yok".into() };
    }
    finish_stage(text, files, 0)
}

fn finish_stage(text: String, files: Vec<OutFile>, skipped: u32) -> Staged {
    let chars = if text.trim().is_empty() { 0 } else { text.chars().count() };
    let nfiles = files.len();
    let rev = replace_outbox(text, files);
    let mut summary = String::new();
    if chars > 0 {
        summary.push_str(&format!("{chars} karakter"));
    }
    if nfiles > 0 {
        if !summary.is_empty() {
            summary.push_str(", ");
        }
        summary.push_str(&format!("{nfiles} dosya"));
    }
    if skipped > 0 {
        summary.push_str(&format!(" ({skipped} atlandı)"));
    }
    summary.push_str(&format!(" iPhone'a hazır (#{rev}). Telefonda PC'den al."));
    Staged { ok: true, summary }
}

fn copy_out_file(path: &std::path::Path, total: &mut u64, max_bytes: u64, count: usize) -> Result<Option<OutFile>, ()> {
    if count >= 20 {
        return Ok(None);
    }
    let meta = std::fs::metadata(path).map_err(|_| ())?;
    if !meta.is_file() {
        return Ok(None);
    }
    let len = meta.len();
    if total.saturating_add(len) > max_bytes {
        return Ok(None);
    }
    let id = NEXT_OUT_ID.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
    let dir = std::env::temp_dir().join("MouseCross").join("phone-out");
    std::fs::create_dir_all(&dir).map_err(|_| ())?;
    let dest = dir.join(format!("{id}-{}", sanitize(&name)));
    std::fs::copy(path, &dest).map_err(|_| ())?;
    *total += len;
    Ok(Some(OutFile { id, name, path: dest, len }))
}

fn outbox_json() -> Response {
    let g = OUTBOX.read().unwrap_or_else(|e| e.into_inner());
    Json(OutboxView {
        rev: g.rev,
        text: g.text.clone(),
        files: g
            .files
            .iter()
            .map(|f| OutFileView { id: f.id, name: f.name.clone(), bytes: f.len, image: is_image_name(&f.name) })
            .collect(),
    })
    .into_response()
}

async fn outbox_view(headers: HeaderMap, Query(q): Query<TokenQuery>) -> Response {
    if !presented_ok(&headers, &q.k) {
        return StatusCode::NOT_FOUND.into_response();
    }
    outbox_json()
}

async fn outbox_view_path(Path(token): Path<String>) -> Response {
    if !token_ok(&token, &live_token()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    outbox_json()
}

async fn outbox_file(headers: HeaderMap, Query(q): Query<TokenQuery>, Path(id): Path<u64>) -> Response {
    if !presented_ok(&headers, &q.k) {
        return StatusCode::NOT_FOUND.into_response();
    }
    outbox_file_body(id).await
}

async fn outbox_file_path(Path((token, id)): Path<(String, u64)>) -> Response {
    if !token_ok(&token, &live_token()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    outbox_file_body(id).await
}

async fn outbox_file_body(id: u64) -> Response {
    let found = {
        let g = OUTBOX.read().unwrap_or_else(|e| e.into_inner());
        g.files.iter().find(|f| f.id == id).map(|f| (f.path.clone(), f.name.clone()))
    };
    let Some((path, name)) = found else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(e) => {
            warn!("outbox read: {e}");
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    let mut res = bytes.into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&content_disposition(&name)) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

fn content_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii() && c != '"' && c != '\\' && (c as u32) >= 32 { c } else { '_' })
        .collect();
    let mut pct = String::new();
    for b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
            pct.push(*b as char);
        } else {
            pct.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{pct}")
}

fn is_image_name(name: &str) -> bool {
    let n = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(n.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
}

fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 32 {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "file".into()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize("..\\x.jpg"), "x.jpg");
    }

    #[test]
    fn decodes_phone_filename() {
        assert_eq!(percent_decode("IMG%5F1.jpg"), "IMG_1.jpg");
        assert_eq!(header_filename(&HeaderMap::new()), "photo.jpg");
    }

    #[test]
    fn stage_text_is_ready_for_phone() {
        let s = stage_text("merhaba".into());
        assert!(s.ok);
        assert!(s.summary.contains("karakter"));
        let empty = stage_text("   ".into());
        assert!(!empty.ok);
    }

    #[test]
    fn qr_svg_is_inline_html() {
        let s = qr_svg("http://192.168.1.15:24951/mc").expect("qr");
        assert!(s.starts_with("<svg"), "xml prolog must be stripped, got {s:.80}");
        assert!(!s.contains("<?xml"));
        assert!(s.contains("viewBox="));
        assert!(s.contains("width=\"100%\""));
        assert!(s.contains("height=\"100%\""));
    }

    #[test]
    fn tls_clienthello_is_detected() {
        assert!(is_tls_record(0x16));
        assert!(is_tls_record(0x80));
        assert!(!is_tls_record(b'G'));
        assert!(!is_tls_record(b'P'));
        assert!(!is_tls_record(b'H'));
    }

    #[test]
    fn phone_icon_is_png() {
        assert!(PHONE_ICON.starts_with(b"\x89PNG"));
        assert!(PHONE_ICON.len() > 200);
    }

    #[test]
    fn advertised_url_keeps_port_and_token() {
        let ip: IpAddr = "192.168.1.15".parse().unwrap();
        assert_eq!(advertised_url(ip, 24951, "abc"), "http://192.168.1.15:24951/mc?k=abc");
    }

    #[test]
    fn token_must_match_exactly() {
        assert!(token_ok("abcd", "abcd"));
        assert!(!token_ok("", "abcd"));
        assert!(!token_ok("abc", "abcd"));
        assert!(!token_ok("abce", "abcd"));
    }
}

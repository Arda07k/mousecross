//! Peer connectivity: one TCP connection per peer, framed postcard messages,
//! optionally sealed with a pre-shared key (see `crypto`).
//!
//! Every side that knows a peer's address dials it; inbound connections are
//! always accepted. If both sides end up connected twice, the connection that
//! was dialed by the lexicographically smaller name wins and the other one is
//! closed, so both machines agree without extra round-trips. A peer with an
//! empty `addr` is simply never dialed (it has to reach us instead).
//!
//! The peer list is read from a `watch` channel, so peers added in the UI are
//! picked up without a restart.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{watch, Notify};
use std::sync::OnceLock;
use tokio::time::{timeout, Instant, MissedTickBehavior};
use tracing::{debug, info, warn};

use crate::config::{self, Config};
use crate::crypto::{self, Link, NONCE_LEN};
use crate::proto::{self, Message, PROTOCOL_VERSION};

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_EVERY: Duration = Duration::from_secs(1);
const READ_TIMEOUT: Duration = Duration::from_secs(4);
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(10);
const PEER_SCAN: Duration = Duration::from_secs(2);

pub type ConnId = u64;

pub enum NetEvent {
    Connected { peer: String, conn: ConnId, tx: UnboundedSender<Message>, encrypted: bool },
    Disconnected { peer: String, conn: ConnId },
    Message { peer: String, msg: Message },
    Alive { peer: String },
    PeerError { peer: Option<String>, reason: String },
}

/// Peer name -> (id, close signal) of the connection currently serving it.
type Active = Arc<Mutex<HashMap<String, (ConnId, Arc<Notify>)>>>;

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

static WAKE: OnceLock<watch::Sender<u64>> = OnceLock::new();

/// Drop live sockets so dial loops open them again. Used after sleep.
pub fn kick_reconnect() {
    if let Some(tx) = WAKE.get() {
        let next = tx.borrow().saturating_add(1);
        let _ = tx.send(next);
    }
}

struct Ctx {
    cfg: watch::Receiver<Arc<Config>>,
    events: UnboundedSender<NetEvent>,
    active: Active,
    wake: watch::Sender<u64>,
}

impl Ctx {
    fn cfg(&self) -> Arc<Config> {
        self.cfg.borrow().clone()
    }
}

pub async fn run(cfg_rx: watch::Receiver<Arc<Config>>, events: UnboundedSender<NetEvent>) -> Result<()> {
    let (wake, _) = watch::channel(0u64);
    let _ = WAKE.set(wake.clone());
    let ctx = Arc::new(Ctx { cfg: cfg_rx, events, active: Arc::new(Mutex::new(HashMap::new())), wake });
    let startup = ctx.cfg();

    // After an in-app restart the previous instance may still hold the port
    // for a moment, so retry briefly before giving up.
    let listener = {
        let mut attempt = 0;
        loop {
            match TcpListener::bind(&startup.listen).await {
                Ok(l) => break l,
                Err(e) if attempt < 10 => {
                    attempt += 1;
                    debug!("bind {} failed ({e}); retry {attempt}/10", startup.listen);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => return Err(e).with_context(|| format!("cannot listen on {}", startup.listen)),
            }
        }
    };
    info!("listening on {}", startup.listen);
    if startup.secret.is_empty() {
        warn!("`secret` is empty: peer links are NOT encrypted");
    }

    tokio::spawn(dial_manager(ctx.clone()));

    loop {
        let (stream, addr) = listener.accept().await.context("accept")?;
        debug!("incoming connection from {addr}");
        let ctx = ctx.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_connection(ctx.clone(), stream, None).await {
                let reason = classify_err(&e);
                if !reason.contains("superseded") {
                    let _ = ctx.events.send(NetEvent::PeerError { peer: None, reason: reason.clone() });
                    warn!("connection from {addr} ended: {e:#}");
                }
            }
        });
    }
}

/// Keeps one dial loop alive per peer that has an address, following config changes.
async fn dial_manager(ctx: Arc<Ctx>) {
    let mut loops: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
    loop {
        let cfg = ctx.cfg();
        for p in cfg.peers.iter().filter(|p| p.enabled && !p.addr.trim().is_empty()) {
            if !loops.contains_key(&p.name) {
                loops.insert(p.name.clone(), tokio::spawn(dial_loop(ctx.clone(), p.name.clone())));
            }
        }
        loops.retain(|name, h| {
            let still_wanted = cfg.peers.iter().any(|p| &p.name == name && p.enabled && !p.addr.trim().is_empty());
            if !still_wanted || h.is_finished() {
                h.abort();
                false
            } else {
                true
            }
        });
        tokio::time::sleep(PEER_SCAN).await;
    }
}

async fn dial_loop(ctx: Arc<Ctx>, peer: String) {
    let mut backoff = RECONNECT_MIN;
    let mut wake = ctx.wake.subscribe();
    loop {
        // Someone (us or them) already holds a live link: nothing to do.
        if ctx.active.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&peer) {
            pause(&mut wake, PEER_SCAN).await;
            continue;
        }
        let Some(addr) = ctx.cfg().peers.iter().find(|p| p.name == peer).map(|p| p.addr.clone()) else {
            return;
        };
        if addr.trim().is_empty() {
            return;
        }
        if ctx.cfg().lan_only {
            if let Ok(sa) = addr.parse::<std::net::SocketAddr>() {
                if !config::is_lan_ip(sa.ip()) {
                    let _ = ctx.events.send(NetEvent::PeerError {
                        peer: Some(peer.clone()),
                        reason: format!("LAN-only: {addr} özel bir adres değil"),
                    });
                    pause(&mut wake, PEER_SCAN).await;
                    continue;
                }
            }
        }
        match TcpStream::connect(&addr).await {
            Ok(stream) => {
                backoff = RECONNECT_MIN;
                let started = Instant::now();
                if let Err(e) = handle_connection(ctx.clone(), stream, Some(&peer)).await {
                    let reason = classify_err(&e);
                    if !reason.contains("superseded") {
                        let _ = ctx.events.send(NetEvent::PeerError {
                            peer: Some(peer.clone()),
                            reason: reason.clone(),
                        });
                        warn!("connection to `{peer}` ended: {e:#}");
                    }
                }
                // Avoid a tight loop if the peer immediately drops us.
                if started.elapsed() < Duration::from_secs(2) {
                    pause(&mut wake, RECONNECT_MIN).await;
                }
            }
            Err(e) => {
                let _ = ctx.events.send(NetEvent::PeerError {
                    peer: Some(peer.clone()),
                    reason: classify_io(&e, &addr),
                });
                debug!("dial `{peer}` ({addr}) failed: {e}; retry in {backoff:?}");
                pause(&mut wake, backoff).await;
                backoff = (backoff * 2).min(RECONNECT_MAX);
            }
        }
    }
}

async fn handle_connection(ctx: Arc<Ctx>, stream: TcpStream, expected: Option<&str>) -> Result<()> {
    let cfg = ctx.cfg();
    if cfg.lan_only {
        let ip = stream.peer_addr().ok().map(|a| a.ip());
        if let Some(ip) = ip {
            if !config::is_lan_ip(ip) {
                bail!("LAN-only: reddedildi {ip}");
            }
        }
    }
    stream.set_nodelay(true)?;
    let (mut rd, mut wr) = stream.into_split();
    let dialer = expected.is_some();

    // Preamble: [encrypted flag][32-byte nonce], in the clear.
    let my_nonce = crypto::random_nonce();
    let encrypted = !cfg.secret.is_empty();
    let mut out = Vec::with_capacity(64);
    let mut preamble = Vec::with_capacity(1 + NONCE_LEN);
    preamble.push(encrypted as u8);
    preamble.extend_from_slice(&my_nonce);
    proto::write_frame(&preamble, &mut out)?;
    wr.write_all(&out).await?;

    let mut buf = Vec::with_capacity(256);
    timeout(HELLO_TIMEOUT, proto::read_frame(&mut rd, &mut buf))
        .await
        .map_err(|_| anyhow!("handshake timeout"))??;
    if buf.len() != 1 + NONCE_LEN {
        bail!("bad preamble ({} bytes); is the peer running MouseCross v{PROTOCOL_VERSION}?", buf.len());
    }
    let their_encrypted = buf[0] != 0;
    if their_encrypted != encrypted {
        bail!(
            "encryption mismatch: we {} a secret, peer {}",
            if encrypted { "have" } else { "have no" },
            if their_encrypted { "has one" } else { "has none" }
        );
    }
    let mut their_nonce = [0u8; NONCE_LEN];
    their_nonce.copy_from_slice(&buf[1..]);
    let mut link = if encrypted {
        Link::derive(&cfg.secret, &my_nonce, &their_nonce, dialer)?
    } else {
        Link::plaintext()
    };

    out.clear();
    let hello = proto::serialize(&Message::Hello { name: cfg.name.clone(), version: PROTOCOL_VERSION })?;
    proto::write_frame(&link.seal(&hello)?, &mut out)?;
    wr.write_all(&out).await?;

    timeout(HELLO_TIMEOUT, proto::read_frame(&mut rd, &mut buf))
        .await
        .map_err(|_| anyhow!("hello timeout"))??;
    let hello = proto::deserialize(&link.open(&buf)?)?;
    let peer = match hello {
        Message::Hello { name, version } => {
            if version != PROTOCOL_VERSION {
                bail!("protocol mismatch: peer `{name}` speaks v{version}, we speak v{PROTOCOL_VERSION}");
            }
            name
        }
        other => bail!("expected Hello, got {other:?}"),
    };
    if let Some(exp) = expected {
        if exp != peer {
            bail!("dialed `{exp}` but `{peer}` answered");
        }
    }
    if !cfg.is_known_peer(&peer) {
        bail!("rejecting unknown peer `{peer}`");
    }

    // Duplicate resolution: the link dialed by the smaller name survives.
    let conn: ConnId = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let closed = Arc::new(Notify::new());
    {
        let mut active = ctx.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, old)) = active.get(&peer) {
            let this_link_dialed_by_smaller = if dialer { cfg.name < peer } else { peer < cfg.name };
            if !this_link_dialed_by_smaller {
                debug!("dropping duplicate link to `{peer}` (keeping the one dialed by the smaller name)");
                return Ok(());
            }
            old.notify_one();
        }
        active.insert(peer.clone(), (conn, closed.clone()));
    }
    info!("connected to `{peer}` ({})", if link.is_encrypted() { "encrypted" } else { "PLAINTEXT" });

    let (tx, rx) = mpsc::unbounded_channel::<Message>();
    let _ = ctx.events.send(NetEvent::Connected { peer: peer.clone(), conn, tx, encrypted: link.is_encrypted() });

    // Split the link into independent directions so reader and writer never contend.
    let (mut send_link, mut recv_link) = link.split();
    let writer = tokio::spawn(async move { write_loop(wr, rx, &mut send_link).await });
    let mut wake = ctx.wake.subscribe();
    let result = tokio::select! {
        r = read_loop(&mut rd, &peer, &ctx.events, &mut recv_link, &mut wake) => r,
        _ = closed.notified() => Err(anyhow!("superseded by a newer link")),
    };
    writer.abort();

    {
        let mut active = ctx.active.lock().unwrap_or_else(|e| e.into_inner());
        if active.get(&peer).map(|(id, _)| *id) == Some(conn) {
            active.remove(&peer);
        }
    }
    let _ = ctx.events.send(NetEvent::Disconnected { peer: peer.clone(), conn });
    info!("disconnected from `{peer}`");
    result
}

async fn pause(wake: &mut watch::Receiver<u64>, dur: Duration) {
    tokio::select! {
        _ = wake.changed() => {}
        _ = tokio::time::sleep(dur) => {}
    }
}

async fn read_loop(
    rd: &mut OwnedReadHalf,
    peer: &str,
    events: &UnboundedSender<NetEvent>,
    link: &mut Link,
    wake: &mut watch::Receiver<u64>,
) -> Result<()> {
    let mut buf = Vec::with_capacity(256);
    loop {
        tokio::select! {
            _ = wake.changed() => return Err(anyhow!("woke from sleep")),
            res = timeout(READ_TIMEOUT, proto::read_frame(rd, &mut buf)) => {
                res.map_err(|_| anyhow!("peer silent for {READ_TIMEOUT:?}"))??;
            }
        }
        let msg = proto::deserialize(&link.open(&buf)?)?;
        if matches!(msg, Message::Heartbeat) {
            let _ = events.send(NetEvent::Alive { peer: peer.to_string() });
            continue;
        }
        if events.send(NetEvent::Message { peer: peer.to_string(), msg }).is_err() {
            bail!("coordinator gone");
        }
    }
}

/// Drains the outgoing queue, merging consecutive `MouseMove`s into one frame so
/// bursts of raw-input deltas never queue up behind the socket.
fn is_bulk(msg: &Message) -> bool {
    matches!(
        msg,
        Message::FileSetBegin { .. }
            | Message::FileBegin { .. }
            | Message::FileChunk { .. }
            | Message::FileEnd { .. }
            | Message::FileSetEnd
    )
}

/// Mouse and keys are written before file chunks. At most one file frame goes
/// out per turn, so a large folder cannot fill the TCP buffer ahead of the cursor.
async fn write_loop(mut wr: OwnedWriteHalf, mut rx: UnboundedReceiver<Message>, link: &mut Link) -> Result<()> {
    let mut tick = tokio::time::interval(HEARTBEAT_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut out = Vec::with_capacity(512);
    let mut held: VecDeque<Message> = VecDeque::new();

    loop {
        out.clear();
        tokio::select! {
            biased;
            first = rx.recv() => {
                let Some(first) = first else { return Ok(()) };
                let mut batch = Vec::new();
                batch.extend(held.drain(..));
                batch.push(first);
                while let Ok(next) = rx.try_recv() {
                    batch.push(next);
                }
                let mut urgent = Vec::new();
                let mut bulk = Vec::new();
                for msg in batch {
                    if is_bulk(&msg) {
                        bulk.push(msg);
                    } else {
                        urgent.push(msg);
                    }
                }
                let mut merged: Vec<Message> = Vec::new();
                for msg in urgent {
                    if let (Some(Message::MouseMove { dx, dy }), Message::MouseMove { dx: ndx, dy: ndy }) =
                        (merged.last_mut(), &msg)
                    {
                        *dx += ndx;
                        *dy += ndy;
                    } else {
                        merged.push(msg);
                    }
                }
                for msg in merged {
                    proto::write_frame(&link.seal(&proto::serialize(&msg)?)?, &mut out)?;
                }
                if let Some(one) = bulk.first() {
                    proto::write_frame(&link.seal(&proto::serialize(one)?)?, &mut out)?;
                    held.extend(bulk.into_iter().skip(1));
                }
                tick.reset();
            }
            _ = tick.tick() => {
                proto::write_frame(&link.seal(&proto::serialize(&Message::Heartbeat)?)?, &mut out)?;
                if let Some(one) = held.pop_front() {
                    proto::write_frame(&link.seal(&proto::serialize(&one)?)?, &mut out)?;
                }
            }
            _ = tokio::task::yield_now(), if !held.is_empty() => {
                if let Some(one) = held.pop_front() {
                    proto::write_frame(&link.seal(&proto::serialize(&one)?)?, &mut out)?;
                }
            }
        }
        if !out.is_empty() {
            wr.write_all(&out).await.context("socket write")?;
        }
    }
}

fn classify_err(e: &anyhow::Error) -> String {
    let s = format!("{e:#}");
    let low = s.to_lowercase();
    if low.contains("superseded") {
        "superseded".into()
    } else if low.contains("authentication failed") || low.contains("secret mismatch") {
        "gizli anahtar uyuşmuyor (secret farklı veya boşluk/kopyala hatası)".into()
    } else if low.contains("encryption mismatch") {
        "şifreleme uyuşmazlığı: bir tarafta secret boş".into()
    } else if low.contains("protocol mismatch") {
        "protokol sürümü uyuşmuyor — her iki makinede de aynı MouseCross sürümü olmalı".into()
    } else if low.contains("unknown peer") {
        "karşı taraf bu makineyi tanımıyor (isim veya [[peers]] eksik)".into()
    } else if low.contains("handshake timeout") || low.contains("hello timeout") {
        "el sıkışma zaman aşımı".into()
    } else if low.contains("silent") {
        "karşı taraf yanıt vermiyor".into()
    } else if low.contains("lan-only") {
        s
    } else {
        s
    }
}

fn classify_io(e: &std::io::Error, addr: &str) -> String {
    let code = e.raw_os_error().unwrap_or(0);
    match code {
        10061 => format!("{addr} bağlantıyı reddetti (MouseCross kapalı veya güvenlik duvarı)"),
        10060 => format!("{addr} zaman aşımı (VPN Local network sharing kapalı olabilir)"),
        10051 | 10065 => format!("{addr} ağa ulaşılamıyor (VPN?)"),
        _ => format!("{addr}: {e}"),
    }
}

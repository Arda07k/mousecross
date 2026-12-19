//! Same-LAN discovery, one-click pairing, DPI exchange and a latency ping.
//!
//! UDP 24901. Beacons carry the machine name and a fingerprint of the secret,
//! never the secret itself. A click on this PC sends the pairing invite to the
//! other MouseCross; that machine answers with its own invite. Both sides
//! then write the peer into config.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::config::{self, Config};
use crate::pairing::Invite;

pub const PORT: u16 = 24901;

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
static CMD: OnceLock<std::sync::mpsc::Sender<LanCmd>> = OnceLock::new();
static DPI_CACHE: AtomicU64 = AtomicU64::new(0);
static FW_OK: AtomicBool = AtomicBool::new(false);
static NONCE: AtomicU64 = AtomicU64::new(1);
static EXPECT_PIN_REPLY: AtomicBool = AtomicBool::new(false);

struct Store {
    found: Vec<(Found, Instant)>,
    dpi: HashMap<String, u32>,
    rtt: HashMap<String, u32>,
    pending: HashMap<u64, (String, Instant)>,
}

#[derive(Clone, Debug)]
pub struct Found {
    pub name: String,
    pub addr: String,
    pub same_secret: bool,
    pub ip: IpAddr,
}

pub enum LanCmd {
    Join { to: SocketAddr, invite: String },
    PinJoin { pin: String },
}

pub enum LanNote {
    Invite(Invite),
    PinReply { inv: Invite, from: SocketAddr },
}

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| {
        Mutex::new(Store {
            found: Vec::new(),
            dpi: HashMap::new(),
            rtt: HashMap::new(),
            pending: HashMap::new(),
        })
    })
}

pub fn system_dpi() -> u32 {
    let packed = DPI_CACHE.load(Ordering::Relaxed);
    let now = Instant::now().elapsed().as_secs();
    // elapsed() since process start is not a clock; cache by a second counter instead.
    let _ = now;
    if packed > 0 {
        let dpi = (packed & 0xffff) as u32;
        let at = packed >> 16;
        let tick = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if tick.saturating_sub(at) < 5 && dpi >= 48 {
            return dpi;
        }
    }
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() };
    let dpi = if dpi < 48 { 96 } else { dpi };
    let tick = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    DPI_CACHE.store(((tick as u64) << 16) | dpi as u64, Ordering::Relaxed);
    dpi
}

pub fn dpi_for(name: &str) -> Option<u32> {
    let g = store().lock().unwrap_or_else(|e| e.into_inner());
    g.dpi.get(name).copied().filter(|d| *d >= 48)
}

pub fn rtt_ms(name: &str) -> Option<u32> {
    let g = store().lock().unwrap_or_else(|e| e.into_inner());
    g.rtt.get(name).copied()
}

pub fn phone_firewall() -> bool {
    FW_OK.load(Ordering::Relaxed)
}

pub fn discovered() -> Vec<Found> {
    let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    g.found.retain(|(_, t)| now.saturating_duration_since(*t) < Duration::from_secs(12));
    g.found.iter().map(|(f, _)| f.clone()).collect()
}

pub fn request_join(to: SocketAddr, invite: String) {
    if let Some(tx) = CMD.get() {
        let _ = tx.send(LanCmd::Join { to, invite });
    }
}

pub fn request_pin_join(pin: String) {
    EXPECT_PIN_REPLY.store(true, Ordering::SeqCst);
    if let Some(tx) = CMD.get() {
        let _ = tx.send(LanCmd::PinJoin { pin });
    }
}

pub fn spawn(cfg_rx: watch::Receiver<std::sync::Arc<Config>>, notes: UnboundedSender<LanNote>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = CMD.set(tx);
    if std::thread::Builder::new()
        .name("mc-lan".into())
        .spawn(move || run(cfg_rx, notes, rx))
        .is_err()
    {
        warn!("discovery thread did not start");
    }
}

fn fingerprint(secret: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in secret.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn run(
    cfg_rx: watch::Receiver<std::sync::Arc<Config>>,
    notes: UnboundedSender<LanNote>,
    rx: std::sync::mpsc::Receiver<LanCmd>,
) {
    let sock = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)) {
        Ok(s) => s,
        Err(e) => {
            warn!("discovery port {PORT} kullanılamıyor: {e}");
            return;
        }
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));
    let mut last_beacon = Instant::now() - Duration::from_secs(30);
    let mut last_ping = Instant::now() - Duration::from_secs(30);
    let mut buf = [0u8; 8192];
    FW_OK.store(firewall_phone_open(), Ordering::Relaxed);
    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                LanCmd::Join { to, invite } => {
                    let msg = format!("MCXJ\t{invite}");
                    let _ = sock.send_to(msg.as_bytes(), to);
                }
                LanCmd::PinJoin { pin } => send_pin_join(&sock, &pin),
            }
        }
        let cfg = cfg_rx.borrow().clone();
        if last_beacon.elapsed() >= Duration::from_secs(2) {
            last_beacon = Instant::now();
            send_beacon(&sock, &cfg);
        }
        if last_ping.elapsed() >= Duration::from_secs(1) {
            last_ping = Instant::now();
            send_pings(&sock, &cfg);
        }
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => handle(&buf[..n], from, &cfg, &sock, &notes),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => {
                debug!("discovery recv: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn send_beacon(sock: &UdpSocket, cfg: &Config) {
    let port = cfg.listen_port();
    let msg = format!(
        "MCXB\t{}\t{port}\t{}\t{}",
        cfg.name,
        fingerprint(&cfg.secret),
        system_dpi()
    );
    let bytes = msg.as_bytes();
    let _ = sock.send_to(bytes, (Ipv4Addr::BROADCAST, PORT));
    for nic in config::home_lan() {
        let IpAddr::V4(ip) = nic.ip else { continue };
        let oct = ip.octets();
        let bcast = Ipv4Addr::new(oct[0], oct[1], oct[2], 255);
        let _ = sock.send_to(bytes, (bcast, PORT));
    }
}

fn send_pings(sock: &UdpSocket, cfg: &Config) {
    let mut seen = HashMap::<IpAddr, String>::new();
    for p in cfg.peers.iter().filter(|p| p.enabled) {
        if let Ok(sa) = p.addr.parse::<SocketAddr>() {
            seen.insert(sa.ip(), p.name.clone());
        }
    }
    for f in discovered() {
        seen.entry(f.ip).or_insert(f.name);
    }
    let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    g.pending.retain(|_, (_, at)| now.saturating_duration_since(*at) < Duration::from_secs(3));
    for (ip, name) in seen {
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        g.pending.insert(nonce, (name, Instant::now()));
        let msg = format!("MCXP\t{nonce}");
        drop_send(sock, msg.as_bytes(), SocketAddr::new(ip, PORT));
    }
}

fn drop_send(sock: &UdpSocket, bytes: &[u8], to: SocketAddr) {
    let _ = sock.send_to(bytes, to);
}

fn send_pin_join(sock: &UdpSocket, pin: &str) {
    let msg = format!("MCXN\t{pin}");
    let bytes = msg.as_bytes();
    let _ = sock.send_to(bytes, (Ipv4Addr::BROADCAST, PORT));
    for nic in config::home_lan() {
        let IpAddr::V4(ip) = nic.ip else { continue };
        let oct = ip.octets();
        let bcast = Ipv4Addr::new(oct[0], oct[1], oct[2], 255);
        let _ = sock.send_to(bytes, (bcast, PORT));
    }
    for f in discovered() {
        drop_send(sock, bytes, SocketAddr::new(f.ip, PORT));
    }
}

fn handle(buf: &[u8], from: SocketAddr, cfg: &Config, sock: &UdpSocket, notes: &UnboundedSender<LanNote>) {
    let Ok(text) = std::str::from_utf8(buf) else { return };
    let text = text.trim();
    let mut parts = text.split('\t');
    let kind = parts.next().unwrap_or("");
    match kind {
        "MCXB" => {
            let name = parts.next().unwrap_or("").trim();
            let port: u16 = parts.next().unwrap_or("").parse().unwrap_or(0);
            let fp = parts.next().unwrap_or("");
            let dpi: u32 = parts.next().unwrap_or("").parse().unwrap_or(96);
            if name.is_empty() || name == cfg.name || port == 0 {
                return;
            }
            if !config::is_lan_ip(from.ip()) {
                return;
            }
            let found = Found {
                name: name.to_string(),
                addr: format!("{}:{port}", from.ip()),
                same_secret: fp == fingerprint(&cfg.secret),
                ip: from.ip(),
            };
            let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
            g.dpi.insert(found.name.clone(), dpi.max(48));
            if let Some(slot) = g.found.iter_mut().find(|(f, _)| f.name == found.name) {
                *slot = (found, Instant::now());
            } else {
                g.found.push((found, Instant::now()));
            }
        }
        "MCXP" => {
            let nonce = parts.next().unwrap_or("");
            if nonce.is_empty() {
                return;
            }
            let msg = format!("MCXR\t{nonce}");
            drop_send(sock, msg.as_bytes(), from);
        }
        "MCXR" => {
            let Ok(nonce) = parts.next().unwrap_or("").parse::<u64>() else { return };
            let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
            if let Some((name, at)) = g.pending.remove(&nonce) {
                let ms = at.elapsed().as_millis().min(9_999) as u32;
                g.rtt.insert(name, ms);
            }
        }
        "MCXN" => {
            if !config::is_lan_ip(from.ip()) {
                return;
            }
            let pin = parts.next().unwrap_or("");
            let Some(edge) = crate::pairing::take_offer(pin) else { return };
            if let Ok(code) = crate::pairing::make_invite(cfg, edge).and_then(|i| i.encode()) {
                let msg = format!("MCXK\t{code}");
                drop_send(sock, msg.as_bytes(), SocketAddr::new(from.ip(), PORT));
            }
        }
        "MCXJ" | "MCXK" => {
            if !config::is_lan_ip(from.ip()) {
                return;
            }
            let code = parts.collect::<Vec<_>>().join("\t");
            let Ok(inv) = Invite::decode(&code) else { return };
            if inv.name == cfg.name {
                return;
            }
            if kind == "MCXJ" {
                if let Ok(reply) = pairing_reply(cfg) {
                    let msg = format!("MCXK\t{reply}");
                    drop_send(sock, msg.as_bytes(), SocketAddr::new(from.ip(), PORT));
                }
                let _ = notes.send(LanNote::Invite(inv));
            } else if EXPECT_PIN_REPLY.swap(false, Ordering::SeqCst) {
                let _ = notes.send(LanNote::PinReply { inv, from });
            } else {
                let _ = notes.send(LanNote::Invite(inv));
            }
        }
        _ => {}
    }
}

fn pairing_reply(cfg: &Config) -> anyhow::Result<String> {
    let edge = first_free_edge(cfg);
    crate::pairing::make_invite(cfg, edge)?.encode()
}

fn first_free_edge(cfg: &Config) -> crate::config::Edge {
    use crate::config::Edge;
    for edge in [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom] {
        if !cfg.peers.iter().any(|p| p.edge == edge) {
            return edge;
        }
    }
    Edge::Right
}

fn firewall_phone_open() -> bool {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", "name=MouseCross iPhone"])
        .creation_flags(0x08000000)
        .output();
    let Ok(out) = out else { return false };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let enabled = text.contains("enabled") || text.contains("etkin");
    let yes = text.contains("yes") || text.contains("evet");
    enabled && yes
}

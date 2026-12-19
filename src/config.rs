use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::hotkey::Hotkey;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn opposite(self) -> Edge {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Top => Edge::Bottom,
            Edge::Bottom => Edge::Top,
        }
    }
}

/// Where the cursor appears on the peer after a button / hotkey / tray switch.
/// Edge-push switches still follow the physical edge.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ButtonLanding {
    #[default]
    Center,
    /// Same relative position as on this screen.
    Same,
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
    Custom,
}

impl ButtonLanding {
    pub fn xy(self, custom_x: f32, custom_y: f32) -> (f32, f32) {
        match self {
            ButtonLanding::Center | ButtonLanding::Same => (0.5, 0.5),
            ButtonLanding::TopLeft => (0.0, 0.0),
            ButtonLanding::Top => (0.5, 0.0),
            ButtonLanding::TopRight => (1.0, 0.0),
            ButtonLanding::Left => (0.0, 0.5),
            ButtonLanding::Right => (1.0, 0.5),
            ButtonLanding::BottomLeft => (0.0, 1.0),
            ButtonLanding::Bottom => (0.5, 1.0),
            ButtonLanding::BottomRight => (1.0, 1.0),
            ButtonLanding::Custom => (custom_x.clamp(0.0, 1.0), custom_y.clamp(0.0, 1.0)),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PeerConfig {
    pub name: String,
    /// `ip:port` of the peer. May be empty: then we only accept its inbound
    /// connection (the peer must know our address).
    #[serde(default)]
    pub addr: String,
    pub edge: Edge,
    /// Order on a shared edge. 0 is the first push; the next push within a
    /// couple of seconds reaches the following slot.
    #[serde(default)]
    pub slot: u32,
    /// Multiplier applied to incoming mouse deltas from this peer (0.25–4.0).
    #[serde(default = "default_sensitivity")]
    pub sensitivity: f32,
    /// If false, this neighbour is listed but not used for edge/hotkey/dial.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HotkeyConfig {
    /// e.g. "ctrl+alt+1", "ctrl+alt+right", "shift+mouse4"
    pub keys: String,
    /// "local" | "next" | "prev" | "toggle-edges" | "switch:<peer name>"
    pub action: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Config {
    pub name: String,
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Pre-shared secret. Empty = unencrypted (a warning is logged).
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
    /// Ctrl+Alt+Shift+Esc always returns control to the local machine.
    #[serde(default = "default_true")]
    pub emergency_hotkey: bool,
    /// Sync text clipboard when control moves between machines.
    #[serde(default = "default_true")]
    pub clipboard: bool,
    /// Also transfer copied files (Explorer copy -> switch -> paste).
    #[serde(default = "default_true")]
    pub clipboard_files: bool,
    /// Upper bound for one file transfer, in megabytes.
    #[serde(default = "default_files_max_mb")]
    pub clipboard_files_max_mb: u32,
    /// Switch screens by moving the cursor against an edge.
    #[serde(default = "default_true")]
    pub edge_switching: bool,
    /// Local web UI port (127.0.0.1 only). 0 disables the UI.
    #[serde(default = "default_ui_port")]
    pub ui_port: u16,
    /// How long the cursor must sit on an edge before switching (0 = instant).
    #[serde(default = "default_dwell")]
    pub edge_dwell_ms: u32,
    /// Ignore this many pixels at each end of an edge (taskbar / close-button corners).
    #[serde(default = "default_corner_px")]
    pub edge_corner_px: u32,
    /// Use only the primary monitor's edges, not the whole virtual desktop.
    #[serde(default)]
    pub edge_primary_only: bool,
    /// Keep volume / media keys on this PC even while controlling a peer.
    #[serde(default = "default_true")]
    pub media_keys_local: bool,
    /// Do not switch away while a window covers the whole monitor (games / fullscreen).
    #[serde(default)]
    pub fullscreen_lock: bool,
    /// Refuse connections from non-private (non-LAN) addresses.
    #[serde(default)]
    pub lan_only: bool,
    /// Sync bitmap images on the clipboard via the existing file channel.
    #[serde(default = "default_true")]
    pub clipboard_images: bool,
    /// Cursor landing after a button / hotkey / tray switch (not edge-push).
    #[serde(default)]
    pub button_landing: ButtonLanding,
    /// Used when `button_landing = "custom"` (0.0 = left/top, 1.0 = right/bottom).
    #[serde(default = "default_half")]
    pub button_landing_x: f32,
    #[serde(default = "default_half")]
    pub button_landing_y: f32,
    /// Accept text/files from a phone on the LAN (Safari page + token).
    #[serde(default = "default_true")]
    pub phone: bool,
    /// 0 disables the phone page. Default 24951.
    #[serde(default = "default_phone_port")]
    pub phone_port: u16,
    /// Bring control back here when the workstation locks (Win+L).
    #[serde(default = "default_true")]
    pub return_on_lock: bool,
    /// While we control a peer, return local after this many idle seconds (0 = off).
    #[serde(default)]
    pub idle_return_s: u32,
    /// Soft chime when control moves between machines.
    #[serde(default)]
    pub switch_beep: bool,
    /// Coloured edge glow on the monitor that just received the cursor.
    #[serde(default = "default_true")]
    pub edge_glow: bool,
    /// How long that glow stays up, in milliseconds.
    #[serde(default = "default_glow_ms")]
    pub edge_glow_ms: u32,
    /// How far the glow reaches inward, in physical pixels.
    #[serde(default = "default_glow_spread")]
    pub edge_glow_spread: u32,
    /// 0..1 brightness of the glow.
    #[serde(default = "default_glow_strength")]
    pub edge_glow_strength: f32,
    /// Palette for the edge glow. `siri` is the original flowing rainbow.
    #[serde(default)]
    pub edge_glow_style: GlowStyle,
    /// Glow band builds while the pointer pushes the edge, then flashes on cross.
    #[serde(default)]
    pub edge_glow_react: bool,
    /// After the dwell, the pointer must keep pushing until pressure reaches 1.
    #[serde(default)]
    pub edge_resistance: bool,
    /// Milliseconds from first eligible push to a crossing (ignored if resistance is off).
    #[serde(default = "default_resistance_ms")]
    pub edge_resistance_ms: u32,
    /// Keep the Windows key on this PC while controlling a peer.
    #[serde(default)]
    pub local_win: bool,
    /// Keep Alt+Tab on this PC while controlling a peer.
    #[serde(default)]
    pub local_alt_tab: bool,
    /// Keep Print Screen on this PC while controlling a peer.
    #[serde(default)]
    pub local_print_screen: bool,
    /// Extra virtual keys that stay here (names like `f13`, `scrolllock`).
    #[serde(default)]
    pub local_extra_keys: Vec<String>,
    /// Mask LAN addresses in the settings window. Copy / QR still use the real ones.
    #[serde(default)]
    pub hide_addresses: bool,
    #[serde(default)]
    pub hotkeys: Vec<HotkeyConfig>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum GlowStyle {
    #[default]
    Siri,
    Colourful,
    Ocean,
    Sunset,
    Mono,
    Aurora,
}

impl GlowStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Siri => "siri",
            Self::Colourful => "colourful",
            Self::Ocean => "ocean",
            Self::Sunset => "sunset",
            Self::Mono => "mono",
            Self::Aurora => "aurora",
        }
    }
}

/// 24900 avoids Barrier/Synergy/Deskflow (24800) and Barrier's daemon (24801).
pub const DEFAULT_PORT: u16 = 24900;
pub const DEFAULT_UI_PORT: u16 = 24950;

fn default_listen() -> String {
    format!("0.0.0.0:{DEFAULT_PORT}")
}

fn default_true() -> bool {
    true
}

fn default_ui_port() -> u16 {
    DEFAULT_UI_PORT
}

fn default_files_max_mb() -> u32 {
    256
}

fn default_sensitivity() -> f32 {
    1.0
}

fn default_corner_px() -> u32 {
    8
}

fn default_half() -> f32 {
    0.5
}

pub const DEFAULT_PHONE_PORT: u16 = 24951;

fn default_phone_port() -> u16 {
    DEFAULT_PHONE_PORT
}

fn default_glow_ms() -> u32 {
    1500
}

fn default_glow_spread() -> u32 {
    110
}

fn default_glow_strength() -> f32 {
    0.78
}

fn default_dwell() -> u32 {
    180
}

fn default_resistance_ms() -> u32 {
    420
}

impl Config {
    pub fn default_path() -> PathBuf {
        Self::data_dir().join("config.toml")
    }

    pub fn data_dir() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("MouseCross")
    }

    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("config could not be read: {}", path.display()))?;
        let cfg: Config = toml::from_str(&text).context("config parse error")?;
        let mut cfg = cfg;
        cfg.secret = cfg.secret.trim().to_string();
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let text = toml::to_string_pretty(self).context("serialize config")?;
        if path.exists() {
            let bak = path.with_extension("toml.bak");
            let _ = std::fs::copy(path, &bak);
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, &text).with_context(|| format!("cannot write {}", tmp.display()))?;
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            std::fs::write(path, &text).with_context(|| format!("cannot write {} ({e})", path.display()))?;
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(())
    }

    pub fn example(name: &str) -> String {
        format!(
            r#"# MouseCross configuration
# This machine's unique name. Must differ from every peer name.
name = "{name}"

# Address to accept peer connections on.
listen = "0.0.0.0:{port}"

# Pre-shared secret; must be identical on every machine. Empty = no encryption.
secret = "{secret}"

# Sync the text clipboard when control moves between machines.
clipboard = true
# Also carry copied files over (Explorer copy -> switch screen -> paste). Limit in MB.
clipboard_files = true
clipboard_files_max_mb = 256

# Switch screens by pushing the cursor against an edge.
edge_switching = true
# Milliseconds the cursor must rest on the edge (0 = instant).
edge_dwell_ms = 180
# Ignore this many pixels at the corners of an edge.
edge_corner_px = 8
# true = only the primary monitor's edges (not the whole virtual desktop).
edge_primary_only = false
# Keep volume / play-pause keys on this PC while controlling a peer.
media_keys_local = true
# Don't leave this screen while a game / video is exclusive-fullscreen (tray: Oyun modu).
fullscreen_lock = false
# Drop connections that are not from a private LAN address.
lan_only = false
# Carry copied images (screenshots) over as a clipboard bitmap.
clipboard_images = true
# iPhone / phone page on the LAN (same Wi-Fi). 0 disables the port.
phone = true
phone_port = 24951
# Where the cursor appears after a button/hotkey switch (not edge-push):
# center | same | top-left | top | top-right | left | right | bottom-left | bottom | bottom-right | custom
button_landing = "center"
button_landing_x = 0.5
button_landing_y = 0.5

# Bring control back here when this PC locks (Win+L).
return_on_lock = true
# Return local after N seconds without input while controlling a peer (0 = off).
idle_return_s = 0
# Soft chime when control moves between machines.
switch_beep = false
# Soft flowing colour along the monitor edge when the cursor arrives here.
edge_glow = true
edge_glow_ms = 1500
edge_glow_spread = 110
edge_glow_strength = 0.78
# siri | colourful | ocean | sunset | mono | aurora
edge_glow_style = "siri"
# Keys that stay on this PC while you control a peer.
local_win = false
local_alt_tab = false
local_print_screen = false
# local_extra_keys = ["f13", "scrolllock"]
# Hide LAN IPs in the settings window. Copy / QR still use the real address.
hide_addresses = false

# Ctrl+Alt+Shift+Esc always returns control to this machine.
emergency_hotkey = true

# Local settings UI: http://127.0.0.1:{ui_port}  (0 disables it)
ui_port = {ui_port}

# One [[peers]] block per neighbouring machine.
# `edge` is the edge of THIS machine's screen that leads to the peer.
# The peer that has the lexicographically smaller name dials the connection;
# the other one only listens, so both sides must list each other.
[[peers]]
name = "laptop"
addr = "192.168.1.20:{port}"
edge = "right"   # left | right | top | bottom

# Keyboard / mouse shortcuts. Actions: local, next, prev, toggle-edges, switch:<peer>
[[hotkeys]]
keys = "ctrl+alt+right"
action = "next"

[[hotkeys]]
keys = "ctrl+alt+left"
action = "prev"

[[hotkeys]]
keys = "ctrl+alt+0"
action = "local"

[[hotkeys]]
keys = "ctrl+alt+l"
action = "toggle-edges"

[[hotkeys]]
keys = "ctrl+alt+p"
action = "toggle-pause"

[[hotkeys]]
keys = "ctrl+alt+u"
action = "unstick"
"#,
            port = DEFAULT_PORT,
            ui_port = DEFAULT_UI_PORT,
            secret = random_secret(),
        )
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("`name` cannot be empty");
        }
        let mut edges = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for p in &self.peers {
            if p.name.trim().is_empty() {
                bail!("a peer has an empty name");
            }
            if p.name == self.name {
                bail!("peer `{}` has the same name as this machine", p.name);
            }
            if !names.insert(p.name.as_str()) {
                bail!("duplicate peer name `{}`", p.name);
            }
            if !edges.insert((p.edge, p.slot)) {
                bail!("edge {:?} slot {} is assigned to more than one peer", p.edge, p.slot);
            }
            if !p.addr.trim().is_empty() {
                p.addr
                    .parse::<std::net::SocketAddr>()
                    .with_context(|| format!("peer `{}` has an invalid addr `{}`", p.name, p.addr))?;
            }
            if !p.sensitivity.is_finite() || p.sensitivity < 0.25 || p.sensitivity > 4.0 {
                bail!("peer `{}` sensitivity must be between 0.25 and 4.0", p.name);
            }
        }
        self.listen
            .parse::<std::net::SocketAddr>()
            .with_context(|| format!("invalid listen address `{}`", self.listen))?;
        if !self.button_landing_x.is_finite() || !(0.0..=1.0).contains(&self.button_landing_x) {
            bail!("`button_landing_x` must be between 0 and 1");
        }
        if !self.button_landing_y.is_finite() || !(0.0..=1.0).contains(&self.button_landing_y) {
            bail!("`button_landing_y` must be between 0 and 1");
        }
        if self.idle_return_s > 86_400 {
            bail!("`idle_return_s` is too large");
        }
        if self.edge_glow_ms > 10_000 {
            bail!("`edge_glow_ms` is too large");
        }
        if self.edge_glow_spread > 400 {
            bail!("`edge_glow_spread` is too large");
        }
        if !self.edge_glow_strength.is_finite() || !(0.0..=1.5).contains(&self.edge_glow_strength) {
            bail!("`edge_glow_strength` must be between 0 and 1.5");
        }
        if self.edge_resistance_ms > 4_000 {
            bail!("`edge_resistance_ms` is too large");
        }
        for name in &self.local_extra_keys {
            crate::hotkey::parse_vk(name)
                .with_context(|| format!("invalid local extra key `{name}`"))?;
        }
        for h in &self.hotkeys {
            Hotkey::parse(&h.keys, &h.action)
                .with_context(|| format!("invalid hotkey `{}` -> `{}`", h.keys, h.action))?;
        }
        Ok(())
    }

    pub fn parsed_hotkeys(&self) -> Vec<Hotkey> {
        self.hotkeys
            .iter()
            .filter_map(|h| Hotkey::parse(&h.keys, &h.action).ok())
            .collect()
    }

    pub fn peer_for_edge(&self, edge: Edge) -> Option<&PeerConfig> {
        self.peers.iter().filter(|p| p.enabled && p.edge == edge).min_by_key(|p| p.slot)
    }

    pub fn peers_on_edge(&self, edge: Edge) -> Vec<&PeerConfig> {
        let mut list: Vec<_> = self.peers.iter().filter(|p| p.enabled && p.edge == edge).collect();
        list.sort_by_key(|p| p.slot);
        list
    }

    pub fn edge_for_peer(&self, name: &str) -> Option<Edge> {
        self.peers.iter().find(|p| p.name == name).map(|p| p.edge)
    }

    pub fn is_known_peer(&self, name: &str) -> bool {
        self.peers.iter().any(|p| p.name == name)
    }

    /// Settings that the running network layer cannot pick up without a restart.
    /// Peers are hot-reloaded, so they are deliberately not part of this.
    pub fn needs_restart(&self, other: &Config) -> bool {
        self.name != other.name
            || self.listen != other.listen
            || self.secret != other.secret
            || self.ui_port != other.ui_port
            || self.phone != other.phone
            || self.phone_port != other.phone_port
    }

    /// Short token for the iPhone page. Changes if `secret` or `name` changes.
    pub fn phone_token(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(b"mousecross-phone-v1\0");
        h.update(self.secret.trim().as_bytes());
        h.update(b"\0");
        h.update(self.name.as_bytes());
        let d = h.finalize();
        d.iter().take(6).map(|b| format!("{b:02x}")).collect()
    }

    pub fn phone_url(&self) -> Option<String> {
        self.phone_url_for(preferred_lan_ip()?)
    }

    pub fn phone_url_for(&self, ip: std::net::IpAddr) -> Option<String> {
        if !self.phone || self.phone_port == 0 {
            return None;
        }
        Some(crate::phone::advertised_url(ip, self.phone_port, &self.phone_token()))
    }

    pub fn phone_urls(&self) -> Vec<(String, String, String)> {
        if !self.phone || self.phone_port == 0 {
            return Vec::new();
        }
        home_lan()
            .into_iter()
            .filter_map(|n| self.phone_url_for(n.ip).map(|url| (n.ip.to_string(), n.label, url)))
            .collect()
    }

    pub fn listen_port(&self) -> u16 {
        self.listen
            .parse::<std::net::SocketAddr>()
            .map(|a| a.port())
            .unwrap_or(DEFAULT_PORT)
    }

    /// Fresh config with sane defaults for a machine called `name`.
    pub fn fresh(name: &str) -> Config {
        toml::from_str::<Config>(&Config::example(name)).expect("example config is valid")
            .with_peers(Vec::new())
    }

    fn with_peers(mut self, peers: Vec<PeerConfig>) -> Config {
        self.peers = peers;
        self
    }

    /// Builds the config another machine needs to join us: same secret and
    /// hotkeys, and this machine as its only peer on the opposite edge.
    pub fn pairing_for(&self, new_name: &str, edge_here: Edge, my_addr: &str) -> Config {
        let mut c = Config::fresh(new_name);
        c.secret = self.secret.clone();
        c.hotkeys = self.hotkeys.clone();
        c.clipboard = self.clipboard;
        c.clipboard_files = self.clipboard_files;
        c.clipboard_images = self.clipboard_images;
        c.peers = vec![PeerConfig {
            name: self.name.clone(),
            addr: my_addr.to_string(),
            edge: edge_here.opposite(),
            slot: 0,
            sensitivity: 1.0,
            enabled: true,
        }];
        c
    }
}

/// Best-effort LAN address of this machine (no packets are sent).
/// Prefers a real home Wi‑Fi/Ethernet address over Mullvad / VPN.
pub fn local_ip() -> Option<std::net::IpAddr> {
    preferred_lan_ip().or_else(udp_probe_any)
}

/// One address the iPhone can actually open. `label` is "Wi-Fi" / "Ethernet".
#[derive(Clone, Debug)]
pub struct LanNic {
    pub ip: std::net::IpAddr,
    pub label: String,
}

/// Home-LAN addresses, best first. The Wi-Fi/Ethernet address that owns the
/// default route comes before VMware, Hyper-V and other virtual adapters —
/// those are unreachable from the phone and used to be what the QR encoded.
pub fn home_lan() -> Vec<LanNic> {
    use std::net::IpAddr;
    let default_src = default_source_v4();
    let mut nics = adapter_nics();
    for dest in ["192.168.1.1:9", "192.168.0.1:9", "10.0.0.1:9", "172.16.0.1:9"] {
        if let Some(IpAddr::V4(v)) = udp_probe(dest) {
            remember_nic(&mut nics, v, "Ağ".into(), false, false);
        }
    }
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        if let Ok(addrs) = (host.as_str(), 0u16).to_socket_addrs() {
            for sa in addrs {
                if let IpAddr::V4(v) = sa.ip() {
                    remember_nic(&mut nics, v, "Ağ".into(), false, false);
                }
            }
        }
    }
    for nic in &mut nics {
        nic.default_src = default_src == Some(nic.ip);
    }
    nics.retain(|n| is_home_lan_v4(&n.ip));
    let any_real = nics.iter().any(|n| !n.virtual_nic);
    if any_real {
        nics.retain(|n| !n.virtual_nic);
    }
    nics.sort_by(|a, b| a.ip.cmp(&b.ip));
    nics.dedup_by(|a, b| a.ip == b.ip);
    nics.sort_by(|a, b| lan_sort_key(a).cmp(&lan_sort_key(b)).then(a.ip.cmp(&b.ip)));
    nics.into_iter()
        .map(|n| LanNic { ip: IpAddr::V4(n.ip), label: n.label })
        .collect()
}

/// Private IPv4s that look like a home LAN. The phone's Wi-Fi comes first.
pub fn home_lan_ips() -> Vec<std::net::IpAddr> {
    home_lan().into_iter().map(|n| n.ip).collect()
}

struct NicIp {
    ip: std::net::Ipv4Addr,
    label: String,
    virtual_nic: bool,
    gateway: bool,
    default_src: bool,
}

fn remember_nic(out: &mut Vec<NicIp>, ip: std::net::Ipv4Addr, label: String, virtual_nic: bool, gateway: bool) {
    if let Some(existing) = out.iter_mut().find(|n| n.ip == ip) {
        if virtual_nic {
            return;
        }
        existing.virtual_nic = false;
        existing.gateway |= gateway;
        if existing.label == "Ağ" && label != "Ağ" {
            existing.label = label;
        }
        return;
    }
    out.push(NicIp { ip, label, virtual_nic, gateway, default_src: false });
}

fn lan_sort_key(n: &NicIp) -> (u8, u8) {
    let rank = if n.virtual_nic {
        3
    } else if n.default_src {
        0
    } else if n.gateway {
        1
    } else {
        2
    };
    let o = n.ip.octets();
    let class = if o[0] == 192 && o[1] == 168 {
        0
    } else if o[0] == 172 && (16..=31).contains(&o[1]) {
        1
    } else {
        2
    };
    (rank, class)
}

pub fn preferred_lan_ip() -> Option<std::net::IpAddr> {
    home_lan_ips().into_iter().next()
}

pub fn is_home_lan_v4(v: &std::net::Ipv4Addr) -> bool {
    if v.is_loopback() || v.is_link_local() || v.is_unspecified() || v.is_multicast() {
        return false;
    }
    if !v.is_private() {
        return false;
    }
    !looks_like_vpn_ip(std::net::IpAddr::V4(*v))
}

fn udp_probe(dest: &str) -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(dest).ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

fn udp_probe_any() -> Option<std::net::IpAddr> {
    udp_probe("192.168.255.255:9").or_else(|| udp_probe("8.8.8.8:9"))
}

fn default_source_v4() -> Option<std::net::Ipv4Addr> {
    match udp_probe("1.1.1.1:9")? {
        std::net::IpAddr::V4(v) => Some(v),
        _ => None,
    }
}

fn is_virtual_nic(desc: &str) -> bool {
    const KEYS: &[&str] = &[
        "vmware",
        "vmnet",
        "virtualbox",
        "vbox",
        "hyper-v",
        "vethernet",
        "wsl",
        "docker",
        "vpn",
        "mullvad",
        "wintun",
        "wireguard",
        "tap-",
        "nordlynx",
        "proton",
        "tailscale",
        "zerotier",
        "bluetooth",
        "loopback",
        "tunnel",
        "isatap",
        "teredo",
        "npcap",
        "host-only",
        "virtual ethernet",
        "pseudo",
    ];
    KEYS.iter().any(|k| desc.contains(k))
}

fn nic_label(desc: &str) -> String {
    if desc.contains("wi-fi") || desc.contains("wifi") || desc.contains("wireless") || desc.contains("802.11") {
        "Wi-Fi".into()
    } else if desc.contains("ethernet") || desc.contains("gbe") {
        "Ethernet".into()
    } else if desc.is_empty() {
        "Ağ".into()
    } else {
        desc.chars().take(28).collect()
    }
}

fn adapter_nics() -> Vec<NicIp> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetAdaptersInfo, IP_ADAPTER_INFO, IP_ADDR_STRING};
    let mut len = 0u32;
    unsafe {
        GetAdaptersInfo(std::ptr::null_mut(), &mut len);
    }
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; len as usize];
    let err = unsafe { GetAdaptersInfo(buf.as_mut_ptr().cast(), &mut len) };
    if err != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut p = buf.as_ptr().cast::<IP_ADAPTER_INFO>();
    while !p.is_null() {
        let adapter = unsafe { &*p };
        let desc = ascii_fixed_i8(&adapter.Description);
        let virtual_nic = is_virtual_nic(&desc);
        let gateway = {
            let g = ascii_fixed_i8(&adapter.GatewayList.IpAddress.String);
            !g.is_empty() && g != "0.0.0.0"
        };
        let label = nic_label(&desc);
        let mut cur = &adapter.IpAddressList as *const IP_ADDR_STRING;
        while !cur.is_null() {
            let row = unsafe { &*cur };
            if let Ok(ip) = ascii_fixed_i8(&row.IpAddress.String).parse::<std::net::Ipv4Addr>() {
                if !ip.is_unspecified() {
                    remember_nic(&mut out, ip, label.clone(), virtual_nic, gateway);
                }
            }
            cur = row.Next;
        }
        p = adapter.Next;
    }
    out
}

fn ascii_fixed(buf: &[u8]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase()
}

fn ascii_fixed_i8(buf: &[i8]) -> String {
    let bytes: Vec<u8> = buf.iter().map(|c| *c as u8).collect();
    ascii_fixed(&bytes)
}

pub fn is_lan_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        std::net::IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

/// Typical VPN / Mullvad / CGNAT ranges — not a home 10.0.0.0/8 LAN.
pub fn looks_like_vpn_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => {
            let o = v.octets();
            (o[0] == 10 && o[1] >= 64 && o[1] < 128)
                || (o[0] == 10 && (o[1] == 7 || o[1] == 8))
                || (o[0] == 100 && o[1] >= 64 && o[1] < 128)
        }
        _ => false,
    }
}

pub fn vpn_lan_hint(cfg: &Config) -> Option<String> {
    if !home_lan_ips().is_empty() {
        return None;
    }
    let ip = local_ip()?;
    if !looks_like_vpn_ip(ip) {
        return None;
    }
    let peer_on_lan = cfg.peers.iter().any(|p| {
        p.addr
            .parse::<std::net::SocketAddr>()
            .map(|a| is_lan_ip(a.ip()) && !looks_like_vpn_ip(a.ip()))
            .unwrap_or(false)
    });
    peer_on_lan.then(|| {
        format!(
            "Bu PC'nin adresi {ip} (VPN aralığı). Mullvad'da Local network sharing açık olsun, yoksa 192.168.x.x makinelere ulaşılamaz."
        )
    })
}

pub fn random_secret() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let bytes: [u8; 24] = rand::random();
    bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_token_stable() {
        let a = Config::fresh("pc");
        let mut b = a.clone();
        assert_eq!(a.phone_token(), b.phone_token());
        assert_eq!(a.phone_token().len(), 12);
        b.secret = "other".into();
        assert_ne!(a.phone_token(), b.phone_token());
    }

    #[test]
    fn old_toml_gets_new_defaults() {
        let t = r#"
name = "pc"
listen = "0.0.0.0:24900"
secret = "x"
"#;
        let c: Config = toml::from_str(t).unwrap();
        assert!(c.return_on_lock);
        assert_eq!(c.idle_return_s, 0);
        assert!(!c.switch_beep);
        assert!(c.edge_glow);
        assert_eq!(c.edge_dwell_ms, 180);
        assert_eq!(c.edge_glow_ms, 1500);
        assert_eq!(c.edge_glow_spread, 110);
        assert_eq!(c.edge_glow_style, GlowStyle::Siri);
        assert_eq!(c.edge_glow_style.as_str(), "siri");
        assert!(!c.edge_glow_react);
        assert!(!c.edge_resistance);
        assert_eq!(c.edge_resistance_ms, 420);
        assert!(!c.hide_addresses);
        assert!(c.peers.is_empty());
    }

    #[test]
    fn save_writes_backup() {
        let dir = std::env::temp_dir().join(format!("mc-cfg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.toml");
        let c = Config::fresh("savetest");
        c.save(&path).unwrap();
        let mut c2 = c.clone();
        c2.switch_beep = true;
        c2.save(&path).unwrap();
        assert!(path.with_extension("toml.bak").exists(), "bak missing");
        let loaded = Config::load(&path).unwrap();
        assert!(loaded.switch_beep);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vmware_ranks_behind_wifi() {
        use std::net::Ipv4Addr;
        assert!(is_virtual_nic("vmware virtual ethernet adapter for vmnet1"));
        assert!(!is_virtual_nic("intel(r) wi-fi 6 ax201 160mhz"));
        let wifi = NicIp {
            ip: Ipv4Addr::new(192, 168, 1, 15),
            label: "Wi-Fi".into(),
            virtual_nic: false,
            gateway: true,
            default_src: true,
        };
        let vm = NicIp {
            ip: Ipv4Addr::new(192, 168, 64, 1),
            label: "VMware".into(),
            virtual_nic: true,
            gateway: false,
            default_src: false,
        };
        assert!(lan_sort_key(&wifi) < lan_sort_key(&vm));
    }

    fn home_lan_filter() {
        use std::net::Ipv4Addr;
        assert!(is_home_lan_v4(&Ipv4Addr::new(192, 168, 1, 15)));
        assert!(is_home_lan_v4(&Ipv4Addr::new(10, 0, 0, 5)));
        assert!(!is_home_lan_v4(&Ipv4Addr::new(10, 64, 0, 1)));
        assert!(!is_home_lan_v4(&Ipv4Addr::new(10, 8, 0, 2)));
        assert!(!is_home_lan_v4(&Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_home_lan_v4(&Ipv4Addr::new(8, 8, 8, 8)));
    }
}

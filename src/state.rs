//! The coordinator: owns the control state machine and glues capture,
//! network, injection, clipboard, tray and the web UI together.
//!
//! ```text
//!            EdgeHit / hotkey                   EnterScreen from peer
//!   Local  ───────────────────────► Remote      Local ──────────────────► Controlled
//!     ▲                               │           ▲                          │
//!     │  LeaveScreen / Emergency /    │           │  cursor crossed return   │
//!     └── hotkey / peer disconnected ─┘           └─ edge / Release / drop ──┘
//! ```

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::mpsc::{self, UnboundedSender};
use tracing::{debug, info, warn};

use crate::capture::{self, CaptureEvent, CaptureOptions};
use crate::clipboard;
use crate::config::{self, Config, Edge, ButtonLanding};
use crate::cursor;
use crate::hotkey::Action;
use crate::inject;
use crate::net::{self, ConnId, NetEvent};
use crate::proto::{self, Message, MouseButton};
use crate::screen::{self, Desktop, ScreenRect};
use crate::transfer;
use crate::tray::{self, TrayEvent, TrayInit, TrayState};
use crate::ui::{self, PeerStatus, Snapshot, UiEvent, UiShared};

/// After control returns, ignore edge hits briefly so the cursor placed near
/// the edge does not bounce straight back to the peer.
const RETURN_GRACE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, PartialEq)]
enum Control {
    /// Our own input drives our own screen.
    Local,
    /// Our physical input is forwarded to `peer`, which we entered through `edge`.
    Remote { peer: String, edge: Option<Edge> },
    /// A peer drives our screen. `x`/`y` track the injected cursor.
    Controlled { by: String, return_edge: Option<Edge>, x: i32, y: i32, fx: f32, fy: f32 },
}

struct PeerLink {
    conn: ConnId,
    tx: UnboundedSender<Message>,
    encrypted: bool,
}

pub struct Coordinator {
    cfg: Arc<Config>,
    startup_cfg: Config,
    config_path: PathBuf,
    control: Control,
    peers: HashMap<String, PeerLink>,
    last_return: Instant,
    edges_enabled: bool,
    clip_last: u64,
    /// Keys/buttons we injected while Controlled; released if control is lost.
    pressed_keys: HashSet<(u16, bool)>,
    pressed_buttons: HashSet<MouseButton>,
    ui: Option<Arc<UiShared>>,
    restart_required: bool,
    elevated: bool,
    inbox: transfer::Inbox,
    cfg_tx: tokio::sync::watch::Sender<Arc<Config>>,
    last_error: HashMap<String, String>,
    last_seen: HashMap<String, Instant>,
    paused: bool,
    events: VecDeque<String>,
    last_input: Instant,
    glow: crate::glow::Glow,
    /// Last peer index chosen on an edge, and when, so a second push reaches the next machine.
    edge_arm: HashMap<Edge, (usize, Instant)>,
    restart_after: Option<Instant>,
}

pub enum Exit {
    Quit,
    Restart,
}

pub async fn run(cfg: Config, config_path: PathBuf, elevated: bool, open_settings: bool) -> Result<Exit> {
    let cfg = Arc::new(cfg);

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiEvent>();
    let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayEvent>();

    let ui_url = (cfg.ui_port != 0).then(|| format!("http://127.0.0.1:{}", cfg.ui_port));
    let ui_shared = ui_url.as_ref().map(|_| {
        Arc::new(UiShared {
            config_path: config_path.clone(),
            snapshot: Mutex::new(Snapshot::default()),
            tx: ui_tx.clone(),
        })
    });
    if let Some(shared) = &ui_shared {
        let (port, shared) = (cfg.ui_port, shared.clone());
        tokio::spawn(async move {
            if let Err(e) = ui::serve(port, shared).await {
                warn!("settings UI unavailable: {e:#}");
            }
        });
    }
    if cfg.phone && cfg.phone_port != 0 {
        let (phone_cfg, phone_tx) = (cfg.clone(), ui_tx.clone());
        tokio::spawn(async move {
            if let Err(e) = crate::phone::serve(phone_cfg, phone_tx).await {
                warn!("iPhone page unavailable: {e:#}");
            }
        });
    }

    let (cap_tx, mut cap_rx) = mpsc::unbounded_channel::<CaptureEvent>();
    capture::spawn(
        cap_tx,
        CaptureOptions {
            emergency_hotkey: cfg.emergency_hotkey,
            hotkeys: cfg.parsed_hotkeys(),
            tray: Some(TrayInit {
                peers: cfg.peers.iter().map(|p| p.name.clone()).collect(),
                settings_url: ui_url.clone(),
                events: tray_tx,
            }),
        },
    )?;
    capture::apply_runtime(&cfg);
    info!("input hooks installed");

    let (net_tx, mut net_rx) = mpsc::unbounded_channel::<NetEvent>();
    let (cfg_tx, cfg_rx) = tokio::sync::watch::channel(cfg.clone());
    let mut net_task = tokio::spawn(net::run(cfg_rx.clone(), net_tx));
    let (lan_tx, mut lan_rx) = mpsc::unbounded_channel();
    crate::lan::spawn(cfg_rx, lan_tx);

    let glow = crate::glow::Glow::start();
    let mut co = Coordinator {
        startup_cfg: (*cfg).clone(),
        edges_enabled: cfg.edge_switching,
        cfg,
        config_path,
        control: Control::Local,
        peers: HashMap::new(),
        last_return: Instant::now() - RETURN_GRACE,
        clip_last: 0,
        pressed_keys: HashSet::new(),
        pressed_buttons: HashSet::new(),
        ui: ui_shared,
        restart_required: false,
        elevated,
        inbox: transfer::Inbox::default(),
        cfg_tx,
        last_error: HashMap::new(),
        last_seen: HashMap::new(),
        paused: false,
        events: VecDeque::new(),
        last_input: Instant::now(),
        glow,
        edge_arm: HashMap::new(),
        restart_after: None,
    };
    co.note(format!("MouseCross v{} başladı", env!("CARGO_PKG_VERSION")));
    co.publish();

    crate::window::set_port(co.cfg.ui_port);
    if open_settings && ui_url.is_some() {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            crate::window::open();
        });
    }

    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut clip_tick = tokio::time::interval(Duration::from_millis(100));
    clip_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut clip_seq = 0u32;
    let result = loop {
        tokio::select! {
            // Check the network task first so its real error wins over the
            // "channel closed" symptom when it dies.
            biased;
            res = &mut net_task => {
                break match res {
                    Ok(Ok(())) => Err(anyhow::anyhow!("network task exited")),
                    Ok(Err(e)) => Err(e.context("network error")),
                    Err(e) => Err(anyhow::anyhow!("network task panicked: {e}")),
                };
            }
            ev = cap_rx.recv() => match ev {
                Some(ev) => co.on_capture(ev),
                None => break Err(anyhow::anyhow!("capture channel closed")),
            },
            ev = net_rx.recv() => match ev {
                Some(ev) => co.on_net(ev),
                None => break Err(anyhow::anyhow!("network channel closed")),
            },
            ev = tray_rx.recv() => if let Some(ev) = ev {
                if let Some(exit) = co.on_tray(ev) { break Ok(exit); }
            },
            ev = ui_rx.recv() => if let Some(ev) = ev {
                if let Some(exit) = co.on_ui(ev) { break Ok(exit); }
            },
            _ = tokio::signal::ctrl_c() => {
                info!("shutting down");
                break Ok(Exit::Quit);
            }
            note = lan_rx.recv() => match note {
                Some(crate::lan::LanNote::Invite(inv)) => co.apply_remote_invite(inv),
                Some(crate::lan::LanNote::PinReply { inv, from }) => co.apply_pin_reply(inv, from),
                None => {}
            },
            _ = tick.tick() => {
                co.on_tick();
                if co.due_restart() {
                    break Ok(Exit::Restart);
                }
            }
            _ = clip_tick.tick() => {
                let seq = clipboard::sequence();
                if seq != clip_seq {
                    clip_seq = seq;
                    let targets = co.clipboard_targets();
                    co.sync_clipboard(&targets, false);
                }
            }
        }
    };

    co.release_local();
    net_task.abort();
    result
}

impl Coordinator {
    fn send(&self, peer: &str, msg: Message) {
        if let Some(link) = self.peers.get(peer) {
            let _ = link.tx.send(msg);
        }
    }

    // ---------------------------------------------------------------- status

    fn status_text(&self) -> String {
        if self.paused {
            return "DURDURULDU".to_string();
        }
        match &self.control {
            Control::Local => "Yerel kontrol".to_string(),
            Control::Remote { peer, .. } => format!("Uzak: {peer}"),
            Control::Controlled { by, .. } => format!("{by} kontrol ediyor"),
        }
    }

    fn publish(&self) {
        let connected = self.peers.len();
        let status = self.status_text();
        let mut tooltip = if self.paused {
            format!("MouseCross - DURDURULDU ({connected}/{} bağlı)", self.cfg.peers.len())
        } else {
            format!("MouseCross - {status} ({connected}/{} bağlı)", self.cfg.peers.len())
        };
        let rtt_peer = match &self.control {
            Control::Remote { peer, .. } | Control::Controlled { by: peer, .. } => Some(peer.clone()),
            Control::Local => self.peers.keys().next().cloned(),
        };
        if let Some(ms) = rtt_peer.as_deref().and_then(crate::lan::rtt_ms) {
            tooltip.push_str(&format!(" · {ms} ms"));
        }
        tray::update(TrayState {
            tooltip,
            status,
            edges_enabled: self.edges_enabled,
            paused: self.paused,
            game_mode: self.cfg.fullscreen_lock,
        });
        crate::phone::set_roster(
            self.cfg.name.clone(),
            std::iter::once((self.cfg.name.clone(), true))
                .chain(
                    self.cfg
                        .peers
                        .iter()
                        .filter(|p| p.enabled)
                        .map(|p| (p.name.clone(), self.peers.contains_key(&p.name))),
                )
                .collect(),
        );
        if let Some(ui) = &self.ui {
            let (control, control_peer) = match &self.control {
                Control::Local => ("local", None),
                Control::Remote { peer, .. } => ("remote", Some(peer.clone())),
                Control::Controlled { by, .. } => ("controlled", Some(by.clone())),
            };
            let screen = ScreenRect::query();
            let now = Instant::now();
            ui.set_snapshot(Snapshot {
                name: self.cfg.name.clone(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                control: control.to_string(),
                control_peer,
                peers: self
                    .cfg
                    .peers
                    .iter()
                    .map(|p| PeerStatus {
                        name: p.name.clone(),
                        addr: p.addr.clone(),
                        edge: p.edge,
                        connected: self.peers.contains_key(&p.name),
                        encrypted: self.peers.get(&p.name).map(|l| l.encrypted).unwrap_or(false),
                        last_error: self.last_error.get(&p.name).cloned(),
                        last_seen_ms: self.last_seen.get(&p.name).map(|t| now.saturating_duration_since(*t).as_millis() as u64),
                        enabled: p.enabled,
                        rtt_ms: crate::lan::rtt_ms(&p.name),
                        slot: p.slot,
                    })
                    .collect(),
                edges_enabled: self.edges_enabled,
                paused: self.paused,
                game_mode: self.cfg.fullscreen_lock,
                encrypted: !self.cfg.secret.is_empty(),
                restart_required: self.restart_required,
                config: Some((*self.cfg).clone()),
                config_path: self.config_path.display().to_string(),
                screen: Some((screen.left, screen.top, screen.width(), screen.height())),
                elevated: self.elevated,
                local_ip: config::local_ip().map(|ip| ip.to_string()),
                hints: config::vpn_lan_hint(&self.cfg).into_iter().collect(),
                phone_url: self.cfg.phone_url(),
                phone_qr: self.cfg.phone_url().and_then(|u| crate::phone::qr_svg(&u)),
                phone_links: self
                    .cfg
                    .phone_urls()
                    .into_iter()
                    .map(|(ip, label, url)| ui::PhoneLink {
                        qr: crate::phone::qr_svg(&url).unwrap_or_default(),
                        label,
                        ip,
                        url,
                    })
                    .collect(),
                phone_listening: crate::phone::is_listening(),
                phone_firewall: crate::lan::phone_firewall(),
                monitors: screen::describe_monitors()
                    .into_iter()
                    .map(|m| crate::ui::MonitorView {
                        x: m.rect.left,
                        y: m.rect.top,
                        w: m.rect.width(),
                        h: m.rect.height(),
                        internal: m.internal,
                        primary: m.primary,
                    })
                    .collect(),
                discovered: crate::lan::discovered()
                    .into_iter()
                    .filter(|f| !self.cfg.peers.iter().any(|p| p.name == f.name))
                    .map(|f| crate::ui::FoundView { name: f.name, addr: f.addr, same_secret: f.same_secret })
                    .collect(),
                transfer: transfer::xfer_status().map(|x| crate::ui::TransferView {
                    sent: x.sent,
                    total: x.total,
                    label: x.label,
                }),
                events: self.events.iter().cloned().collect(),
                update_url: crate::update::RELEASES_URL.into(),
                update_status: crate::update::status(),
                pair_pin: {
                    let pin = crate::pairing::offer_status();
                    pin.as_ref().map(|(p, _)| p.clone())
                },
                pair_pin_left: crate::pairing::offer_status().map(|(_, s)| s).unwrap_or(0),
            });
        }
    }

    // --------------------------------------------------------------- capture

    fn on_capture(&mut self, ev: CaptureEvent) {
        if matches!(&self.control, Control::Remote { .. }) {
            self.last_input = Instant::now();
        }
        match ev {
            CaptureEvent::EdgeHit { edge, ratio } => self.on_edge_hit(edge, ratio),
            CaptureEvent::Emergency => {
                if matches!(self.control, Control::Remote { .. }) {
                    info!("emergency hotkey: control returned to local");
                    self.return_local(None, true, false);
                }
            }
            CaptureEvent::Hotkey(idx) => {
                if matches!(self.control, Control::Local) {
                    // Drop Ctrl/Alt before the focused window can turn the
                    // leftover Alt key-up into a right-click menu.
                    inject::force_release_modifiers();
                }
                let action = self.cfg.parsed_hotkeys().get(idx).map(|h| h.action.clone());
                if let Some(a) = action {
                    self.run_action(a);
                }
            }
            CaptureEvent::DropFiles { edge, paths } => self.on_drop_files(edge, paths),
            CaptureEvent::Resume => {
                info!("resumed from sleep; reconnecting peers");
                net::kick_reconnect();
                self.note("uykudan uyanıldı, bağlantı yenileniyor");
                self.publish();
            }
            other => {
                let Control::Remote { peer, .. } = &self.control else { return };
                let msg = match other {
                    CaptureEvent::MouseMove { dx, dy } => Message::MouseMove { dx, dy },
                    CaptureEvent::MouseButton { button, down } => Message::MouseButton { button, down },
                    CaptureEvent::MouseWheel { delta, horizontal } => Message::MouseWheel { delta, horizontal },
                    CaptureEvent::Key { scancode, extended, down } => Message::Key { scancode, extended, down },
                    CaptureEvent::EdgeHit { .. }
                    | CaptureEvent::Emergency
                    | CaptureEvent::Hotkey(_)
                    | CaptureEvent::DropFiles { .. }
                    | CaptureEvent::Resume => unreachable!(),
                };
                self.send(&peer.clone(), msg);
            }
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::Local => {
                if matches!(self.control, Control::Remote { .. }) {
                    info!("hotkey: control returned to local");
                    self.return_local(None, true, false);
                }
            }
            Action::Switch(name) => {
                if self.paused {
                    debug!("switch ignored: paused");
                    return;
                }
                self.go_remote_button(name);
            }
            Action::Next | Action::Prev => {
                if self.paused {
                    debug!("next/prev ignored: paused");
                    return;
                }
                let mut order: Vec<Option<String>> = vec![None];
                order.extend(
                    self.cfg.peers.iter().filter(|p| self.peers.contains_key(&p.name)).map(|p| Some(p.name.clone())),
                );
                if order.len() < 2 {
                    return;
                }
                let current = match &self.control {
                    Control::Remote { peer, .. } => order.iter().position(|o| o.as_deref() == Some(peer)).unwrap_or(0),
                    _ => 0,
                };
                let next = if action == Action::Next {
                    (current + 1) % order.len()
                } else {
                    (current + order.len() - 1) % order.len()
                };
                match order[next].clone() {
                    None => self.run_action(Action::Local),
                    Some(p) => self.go_remote_button(p),
                }
            }
            Action::ToggleEdges => {
                self.edges_enabled = !self.edges_enabled;
                info!("edge switching {}", if self.edges_enabled { "enabled" } else { "disabled" });
                self.publish();
            }
            Action::TogglePause => self.set_paused(!self.paused),
            Action::ToggleGameMode => self.toggle_game_mode(),
            Action::Unstick => self.unstick_now(),
        }
    }

    fn set_paused(&mut self, on: bool) {
        if self.paused == on {
            return;
        }
        self.paused = on;
        info!("switching {}", if on { "paused" } else { "resumed" });
        if on {
            match &self.control {
                Control::Remote { .. } => self.return_local(None, true, false),
                Control::Controlled { by, .. } => {
                    let by = by.clone();
                    self.send(&by, Message::LeaveScreen { edge: Edge::Left, ratio: 0.5 });
                    self.drop_controlled();
                }
                Control::Local => {}
            }
        }
        self.publish();
    }

    fn toggle_game_mode(&mut self) {
        let mut cfg = (*self.cfg).clone();
        cfg.fullscreen_lock = !cfg.fullscreen_lock;
        if let Err(e) = cfg.save(&self.config_path) {
            warn!("could not save game mode: {e:#}");
        }
        capture::apply_runtime(&cfg);
        info!("game mode {}", if cfg.fullscreen_lock { "on" } else { "off" });
        self.cfg = Arc::new(cfg);
        let _ = self.cfg_tx.send(self.cfg.clone());
        self.publish();
    }

    fn on_edge_hit(&mut self, edge: Edge, ratio: f32) {
        if self.paused || !self.edges_enabled || self.control != Control::Local || self.last_return.elapsed() < RETURN_GRACE {
            return;
        }
        let Some(name) = self.pick_edge_peer(edge) else { return };
        if !self.peers.contains_key(&name) {
            debug!("edge {edge:?} leads to `{name}` but it is not connected");
            return;
        }
        info!("cursor left through {edge:?} -> controlling `{name}`");
        self.go_remote(name, Some(edge), ratio);
    }

    fn button_landing_xy(&self) -> (f32, f32) {
        if self.cfg.button_landing == ButtonLanding::Same {
            let screen = ScreenRect::query();
            return cursor::position().map(|(x, y)| screen.frac_of(x, y)).unwrap_or((0.5, 0.5));
        }
        self.cfg.button_landing.xy(self.cfg.button_landing_x, self.cfg.button_landing_y)
    }

    fn go_remote_button(&mut self, name: String) {
        let (fx, fy) = self.button_landing_xy();
        self.go_remote(name, None, proto::encode_landing(fx, fy));
    }

    /// Hand our physical input to `name`. `edge` is the local edge the cursor
    /// left through (None = hotkey/menu switch).
    fn go_remote(&mut self, name: String, edge: Option<Edge>, ratio: f32) {
        if self.paused {
            debug!("switch to `{name}` ignored: paused");
            return;
        }
        if !self.peers.contains_key(&name) {
            warn!("cannot switch to `{name}`: not connected");
            return;
        }
        if !self.cfg.peers.iter().any(|p| p.name == name && p.enabled) {
            warn!("cannot switch to `{name}`: disabled");
            return;
        }
        // Release Ctrl/Alt/… locally *after* the hook swallows input. Otherwise
        // the physical key-up never reaches Windows (hotkey or edge switch) and
        // the keys stay stuck. Do not replay them on the peer — that would fire
        // Alt menus / remote hotkeys from the same combo that switched screens.
        match &self.control {
            Control::Controlled { .. } => return,
            Control::Remote { peer, .. } if *peer == name => return,
            Control::Remote { peer, .. } => {
                let old = peer.clone();
                self.send(&old, Message::ReleaseControl);
            }
            Control::Local => {
                // Flip the hook first so no further local movement leaks through,
                // then park the (hidden) cursor mid-screen.
                capture::set_remote(true);
                inject::unstick();
                cursor::hide();
                let desktop = Desktop::query();
                let bounds = desktop.bounds();
                let (cx, cy) = desktop.clamp_into(bounds.center().0, bounds.center().1);
                cursor::set_position(cx, cy, &ScreenRect::query());
            }
        }
        self.maybe_send_clipboard(&name);
        self.send(&name, Message::EnterScreen { edge, ratio });
        self.control = Control::Remote { peer: name.clone(), edge };
        self.last_input = Instant::now();
        self.beep();
        self.note(format!("kontrol → {name}"));
        self.publish();
    }

    /// Leave `Remote`, restoring the local cursor. `at` = (edge, ratio) to
    /// place the cursor on; `None` parks it in the centre.
    fn return_local(&mut self, at: Option<(Edge, f32)>, notify_peer: bool, resync_modifiers: bool) {
        let home = self.home_monitor(match &self.control {
            Control::Remote { peer, .. } => Some(peer.as_str()),
            _ => None,
        });
        if notify_peer {
            if let Control::Remote { peer, .. } = &self.control {
                let p = peer.clone();
                self.send(&p, Message::ReleaseControl);
            }
        }
        capture::set_remote(false);
        if resync_modifiers {
            inject::sync_modifiers_to_hardware();
        } else {
            inject::force_release_modifiers();
        }
        cursor::show();
        let desktop = Desktop::query();
        let (x, y) = match at {
            Some((edge, ratio)) => desktop.point_on_outer(edge, ratio, 2),
            None => {
                let (cx, cy) = home.center();
                desktop.clamp_into(cx, cy)
            }
        };
        cursor::set_position(x, y, &ScreenRect::query());
        self.glow_at(x, y);
        self.last_return = Instant::now();
        self.control = Control::Local;
        self.beep();
        self.note("kontrol → yerel");
        self.publish();
    }

    /// Monitor a hotkey switch lands on: the one beside `peer`'s edge, so with
    /// [laptop][monitor] -> peer on the right it is the monitor, never the seam.
    fn home_monitor(&self, peer: Option<&str>) -> ScreenRect {
        let desktop = Desktop::query();
        peer.and_then(|p| self.cfg.edge_for_peer(p))
            .and_then(|e| desktop.monitor_facing(e))
            .or_else(|| {
                let p = ScreenRect::primary();
                desktop.monitor_at(p.left, p.top)
            })
            .unwrap_or_else(|| desktop.bounds())
    }

    /// Best-effort cleanup on shutdown.
    fn release_local(&mut self) {
        match &self.control {
            Control::Remote { .. } => self.return_local(None, true, true),
            Control::Controlled { .. } => self.drop_controlled(),
            Control::Local => {
                capture::set_remote(false);
                cursor::show();
            }
        }
    }

    // ------------------------------------------------------------- clipboard

    fn apply_phone_text(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        info!("iPhone text ({} bytes) -> clipboard + {} peer(s)", text.len(), self.peers.len());
        self.clip_last = clipboard::fingerprint(&text);
        if !clipboard::set_text(&text) {
            warn!("could not set clipboard from iPhone text");
        }
        if self.cfg.clipboard {
            for name in self.peers.keys().cloned().collect::<Vec<_>>() {
                self.send(&name, Message::Clipboard { text: text.clone() });
            }
        }
    }

    fn apply_phone_files(&mut self, files: Vec<std::path::PathBuf>) {
        if files.is_empty() {
            return;
        }
        info!("iPhone {} file(s) -> clipboard + {} peer(s)", files.len(), self.peers.len());
        self.clip_last = clipboard::fingerprint(&files);
        if !clipboard::set_files(&files) {
            warn!("could not set clipboard from iPhone files");
        }
        if self.cfg.clipboard && self.cfg.clipboard_files {
            let max = self.cfg.clipboard_files_max_mb as u64 * 1024 * 1024;
            for link in self.peers.values() {
                tokio::spawn(transfer::send_files(files.clone(), max, link.tx.clone()));
            }
        }
    }

    fn maybe_send_clipboard(&mut self, peer: &str) {
        self.sync_clipboard(&[peer.to_string()], false);
    }

    /// Push the local clipboard to `peers` as soon as it changes. `force` resends
    /// the current contents (tray "send now").
    fn sync_clipboard(&mut self, peers: &[String], force: bool) {
        if !self.cfg.clipboard || peers.is_empty() {
            return;
        }
        if let Some(text) = clipboard::get_text() {
            if !text.is_empty() && text.len() <= clipboard::MAX_TEXT_BYTES {
                let fp = clipboard::fingerprint(&text);
                if fp != self.clip_last || force {
                    self.clip_last = fp;
                    debug!("sending clipboard ({} bytes)", text.len());
                    for peer in peers {
                        self.send(peer, Message::Clipboard { text: text.clone() });
                    }
                    return;
                }
            }
        }
        if self.cfg.clipboard_files {
            if let Some(files) = clipboard::get_files() {
                let fp = clipboard::fingerprint(&files);
                if fp != self.clip_last || force {
                    if files.iter().any(|f| f.starts_with(clipboard::inbox_dir())) {
                        return;
                    }
                    self.clip_last = fp;
                    let max = self.cfg.clipboard_files_max_mb as u64 * 1024 * 1024;
                    for peer in peers {
                        if let Some(link) = self.peers.get(peer) {
                            tokio::spawn(transfer::send_files(files.clone(), max, link.tx.clone()));
                        }
                    }
                    return;
                }
            }
        }
        if self.cfg.clipboard_images {
            if let Some(dib) = clipboard::get_dib() {
                let fp = clipboard::fingerprint(&dib);
                if fp == self.clip_last && !force {
                    return;
                }
                if let Some(path) = clipboard::write_temp_bmp(&dib) {
                    self.clip_last = fp;
                    let max = self.cfg.clipboard_files_max_mb as u64 * 1024 * 1024;
                    for peer in peers {
                        if let Some(link) = self.peers.get(peer) {
                            tokio::spawn(transfer::send_files(vec![path.clone()], max, link.tx.clone()));
                        }
                    }
                }
            }
        }
    }

    fn clipboard_targets(&self) -> Vec<String> {
        match &self.control {
            Control::Controlled { by, .. } => vec![by.clone()],
            Control::Remote { peer, .. } => vec![peer.clone()],
            Control::Local => self.peers.keys().cloned().collect(),
        }
    }

    fn on_clipboard(&mut self, text: String) {
        if !self.cfg.clipboard {
            return;
        }
        let fp = clipboard::fingerprint(&text);
        if fp == self.clip_last {
            return;
        }
        self.clip_last = fp;
        if !clipboard::set_text(&text) {
            warn!("could not set clipboard");
        }
    }

    // ------------------------------------------------------------------- net

    fn on_net(&mut self, ev: NetEvent) {
        match ev {
            NetEvent::Connected { peer, conn, tx, encrypted } => {
                self.last_error.remove(&peer);
                self.last_seen.insert(peer.clone(), Instant::now());
                self.note(format!("{peer} bağlandı{}", if encrypted { " (şifreli)" } else { "" }));
                self.peers.insert(peer, PeerLink { conn, tx, encrypted });
                self.publish();
            }
            NetEvent::Disconnected { peer, conn } => {
                // A superseded duplicate link may report after its replacement connected.
                if self.peers.get(&peer).map(|l| l.conn) != Some(conn) {
                    return;
                }
                self.peers.remove(&peer);
                self.note(format!("{peer} koptu"));
                match &self.control {
                    Control::Remote { peer: p, .. } if *p == peer => {
                        warn!("`{peer}` disconnected while being controlled; control returned to local");
                        self.return_local(None, false, true);
                    }
                    Control::Controlled { by, .. } if *by == peer => {
                        warn!("controller `{peer}` disconnected");
                        self.drop_controlled();
                    }
                    _ => {}
                }
                self.publish();
            }
            NetEvent::Message { peer, msg } => {
                self.last_seen.insert(peer.clone(), Instant::now());
                self.on_message(peer, msg);
            }
            NetEvent::Alive { peer } => {
                self.last_seen.insert(peer, Instant::now());
            }
            NetEvent::PeerError { peer, reason } => {
                if let Some(p) = peer {
                    self.note(format!("{p}: {reason}"));
                    self.last_error.insert(p, reason);
                    self.publish();
                } else if !reason.contains("superseded") {
                    debug!("incoming link error: {reason}");
                }
            }
        }
    }

    fn on_message(&mut self, from: String, msg: Message) {
        match msg {
            Message::EnterScreen { edge, ratio } => self.on_enter(from, edge, ratio),
            Message::LeaveScreen { edge: _, ratio } => {
                let Control::Remote { peer, edge: my_edge } = &self.control else {
                    debug!("LeaveScreen from `{from}` while not controlling it; ignored");
                    return;
                };
                if *peer != from {
                    return;
                }
                let my_edge = *my_edge;
                info!("cursor came back from `{from}`");
                self.return_local(my_edge.map(|e| (e, ratio)), false, true);
            }
            Message::ReleaseControl => {
                if self.controlled_by(&from) {
                    info!("`{from}` released control");
                    self.drop_controlled();
                }
            }
            Message::MouseMove { dx, dy } => self.on_remote_move(&from, dx, dy),
            Message::MouseButton { button, down } => {
                if self.controlled_by(&from) {
                    if down {
                        self.pressed_buttons.insert(button);
                    } else {
                        self.pressed_buttons.remove(&button);
                    }
                    inject::mouse_button(button, down);
                }
            }
            Message::MouseWheel { delta, horizontal } => {
                if self.controlled_by(&from) {
                    inject::mouse_wheel(delta, horizontal);
                }
            }
            Message::Key { scancode, extended, down } => {
                if self.controlled_by(&from) {
                    if down {
                        self.pressed_keys.insert((scancode, extended));
                    } else {
                        self.pressed_keys.remove(&(scancode, extended));
                    }
                    inject::key(scancode, extended, down);
                }
            }
            Message::Clipboard { text } => self.on_clipboard(text),
            m @ (Message::FileSetBegin { .. }
            | Message::FileBegin { .. }
            | Message::FileChunk { .. }
            | Message::FileEnd { .. }
            | Message::FileSetEnd) => {
                if self.cfg.clipboard && (self.cfg.clipboard_files || self.cfg.clipboard_images) {
                    let max = self.cfg.clipboard_files_max_mb as u64 * 1024 * 1024;
                    let end = matches!(m, Message::FileSetEnd);
                    self.inbox.handle(m, max);
                    if end {
                        if let Some(dib) = clipboard::get_dib() {
                            self.clip_last = clipboard::fingerprint(&dib);
                        } else if let Some(files) = clipboard::get_files() {
                            self.clip_last = clipboard::fingerprint(&files);
                        }
                    }
                }
            }
            Message::Hello { .. } | Message::Heartbeat => {}
        }
    }

    fn controlled_by(&self, peer: &str) -> bool {
        matches!(&self.control, Control::Controlled { by, .. } if by == peer)
    }

    /// Leave `Controlled`, releasing anything the controller left pressed.
    fn drop_controlled(&mut self) {
        for (sc, ext) in self.pressed_keys.drain() {
            inject::key(sc, ext, false);
        }
        for b in self.pressed_buttons.drain() {
            inject::mouse_button(b, false);
        }
        self.control = Control::Local;
        self.publish();
    }

    fn on_enter(&mut self, from: String, their_edge: Option<Edge>, ratio: f32) {
        if self.paused {
            info!("EnterScreen from `{from}` rejected: paused");
            self.send(&from, Message::LeaveScreen { edge: their_edge.unwrap_or(Edge::Left), ratio });
            return;
        }
        match &self.control {
            Control::Local => {}
            Control::Controlled { by, .. } if *by == from => {}
            other => {
                warn!("EnterScreen from `{from}` ignored, current state: {other:?}");
                return;
            }
        }
        // Prefer our own layout; fall back to mirroring the sender's edge.
        let return_edge = self.cfg.edge_for_peer(&from).or_else(|| their_edge.map(|e| e.opposite()));
        let desktop = Desktop::query();
        let screen = self.home_monitor(Some(&from));
        let (x, y) = match (their_edge, return_edge) {
            (Some(_), Some(edge)) => desktop.point_on_outer(edge, ratio, 1),
            (None, _) => {
                let (fx, fy) = proto::decode_landing(ratio);
                let (px, py) = screen.point_from_frac(fx, fy, 8);
                desktop.clamp_into(px, py)
            }
            _ => {
                let (cx, cy) = screen.center();
                desktop.clamp_into(cx, cy)
            }
        };
        info!("`{from}` took control, cursor enters at ({x},{y})");
        inject::mouse_move_abs(x, y, &ScreenRect::query());
        self.glow_at(x, y);
        self.control = Control::Controlled { by: from, return_edge, x, y, fx: 0.0, fy: 0.0 };
        self.publish();
    }

    fn on_remote_move(&mut self, from: &str, dx: i32, dy: i32) {
        let sensitivity = self
            .cfg
            .peers
            .iter()
            .find(|p| p.name == from)
            .map(|p| p.sensitivity)
            .unwrap_or(1.0)
            .clamp(0.25, 4.0);
        let mine = crate::lan::system_dpi().max(1) as f32;
        let theirs = crate::lan::dpi_for(from).unwrap_or(mine as u32).max(1) as f32;
        let scale = (sensitivity * (mine / theirs)).clamp(0.25, 4.0);
        let (return_edge, x0, y0, idx, idy) = {
            let Control::Controlled { by, return_edge, x, y, fx, fy } = &mut self.control else { return };
            if by != from {
                return;
            }
            let acc_x = *fx + dx as f32 * scale;
            let acc_y = *fy + dy as f32 * scale;
            let idx = acc_x.trunc() as i32;
            let idy = acc_y.trunc() as i32;
            *fx = acc_x - idx as f32;
            *fy = acc_y - idy as f32;
            (*return_edge, *x, *y, idx, idy)
        };
        let relative = self.cfg.fullscreen_lock;
        if relative {
            if idx != 0 || idy != 0 {
                inject::mouse_move_rel(idx, idy);
            }
            if let Control::Controlled { x, y, .. } = &mut self.control {
                *x = x.saturating_add(idx);
                *y = y.saturating_add(idy);
            }
            return;
        }

        let desktop = Desktop::query();
        let (nx, ny) = (x0 + idx, y0 + idy);

        match desktop.step(x0, y0, nx, ny, return_edge) {
            screen::CursorStep::Leave { edge, ratio } => {
                info!("cursor reached {edge:?}; returning control to `{from}`");
                self.maybe_send_clipboard(from);
                self.send(from, Message::LeaveScreen { edge, ratio });
                self.drop_controlled();
            }
            screen::CursorStep::Stay(cx, cy) => {
                inject::mouse_move_abs(cx, cy, &ScreenRect::query());
                // Re-sync with reality in case an application warped the cursor.
                let (rx, ry) = cursor::position().unwrap_or((cx, cy));
                let (rx, ry) = if desktop.contains(rx, ry) { (rx, ry) } else { (cx, cy) };
                if let Control::Controlled { x, y, .. } = &mut self.control {
                    *x = rx;
                    *y = ry;
                }
            }
        }
    }

    // ------------------------------------------------------------- tray / ui

    fn on_tray(&mut self, ev: TrayEvent) -> Option<Exit> {
        match ev {
            TrayEvent::OpenSettings => {
                if self.cfg.ui_port != 0 {
                    crate::window::open();
                }
            }
            TrayEvent::ReturnLocal => self.run_action(Action::Local),
            TrayEvent::Switch(p) => self.run_action(Action::Switch(p)),
            TrayEvent::ToggleEdges => self.run_action(Action::ToggleEdges),
            TrayEvent::TogglePause => self.run_action(Action::TogglePause),
            TrayEvent::ToggleGameMode => self.run_action(Action::ToggleGameMode),
            TrayEvent::Unstick => self.unstick_now(),
            TrayEvent::PushPhone => {
                let max = self.cfg.clipboard_files_max_mb as u64 * 1024 * 1024;
                let staged = crate::phone::stage_clipboard(max);
                info!("{}", staged.summary);
                self.note(staged.summary);
            }
            TrayEvent::PushClipboard => {
                let targets = self.clipboard_targets();
                if targets.is_empty() {
                    let all: Vec<String> = self.peers.keys().cloned().collect();
                    if all.is_empty() {
                        self.note("bağlı komşu yok");
                    } else {
                        self.sync_clipboard(&all, true);
                        self.note("pano komşuya gönderildi");
                    }
                } else {
                    self.sync_clipboard(&targets, true);
                    self.note("pano komşuya gönderildi");
                }
                self.publish();
            }
            TrayEvent::OpenLogs => self.open_logs(),
            TrayEvent::OpenUpdate => crate::update::start_install(),
            TrayEvent::Quit => return Some(Exit::Quit),
        }
        None
    }

    fn on_ui(&mut self, ev: UiEvent) -> Option<Exit> {
        match ev {
            UiEvent::ConfigSaved(new_cfg) => {
                info!("config saved; applying live settings");
                self.restart_required = self.startup_cfg.needs_restart(&new_cfg);
                capture::set_hotkeys(new_cfg.parsed_hotkeys());
                capture::apply_runtime(&new_cfg);
                self.edges_enabled = new_cfg.edge_switching;
                crate::phone::set_token(new_cfg.phone_token());
                self.cfg = Arc::new(new_cfg);
                let _ = self.cfg_tx.send(self.cfg.clone());
                self.publish();
            }
            UiEvent::ReturnLocal => self.run_action(Action::Local),
            UiEvent::Switch(p) => self.run_action(Action::Switch(p)),
            UiEvent::ToggleEdges => self.run_action(Action::ToggleEdges),
            UiEvent::TogglePause => self.run_action(Action::TogglePause),
            UiEvent::ToggleGameMode => self.run_action(Action::ToggleGameMode),
            UiEvent::PhoneText(text) => self.apply_phone_text(text),
            UiEvent::PhoneFiles(files) => self.apply_phone_files(files),
            UiEvent::Restart => return Some(Exit::Restart),
            UiEvent::Quit => return Some(Exit::Quit),
            UiEvent::Unstick => self.unstick_now(),
            UiEvent::OpenLogs => self.open_logs(),
            UiEvent::OpenUpdate => crate::update::start_install(),
            UiEvent::TestSound => crate::sound::play_switch(),
            UiEvent::TestGlow => self.preview_glow(),
            UiEvent::CancelXfer => {
                transfer::cancel_xfer();
                self.note("dosya aktarımı iptal edildi");
                self.publish();
            }
            UiEvent::JoinLan(name) => self.join_lan(&name),
            UiEvent::PhonePtr { dx, dy, down, wheel, horizontal, target } => {
                self.on_phone_ptr(dx, dy, down, wheel, horizontal, target);
            }
        }
        None
    }

    fn note(&mut self, msg: impl Into<String>) {
        let line = format!("{}  {}", clock_hm(), msg.into());
        info!("{line}");
        self.events.push_front(line);
        while self.events.len() > 24 {
            self.events.pop_back();
        }
    }

    fn beep(&self) {
        if !self.cfg.switch_beep {
            return;
        }
        crate::sound::play_switch();
    }

    /// Glow the monitor that just received the cursor. The machine being left
    /// does not glow; its peer paints this when `EnterScreen` arrives.
    fn glow_at(&self, x: i32, y: i32) {
        if !self.cfg.edge_glow {
            return;
        }
        self.pulse_glow_at(x, y);
    }

    fn preview_glow(&self) {
        let (x, y) = cursor::position().unwrap_or((0, 0));
        self.pulse_glow_at(x, y);
    }

    fn glow_opts(&self) -> crate::glow::GlowOpts {
        crate::glow::GlowOpts::from_config(
            self.cfg.edge_glow_ms,
            self.cfg.edge_glow_spread,
            self.cfg.edge_glow_strength,
            self.cfg.edge_glow_style,
            false,
        )
    }

    fn pulse_glow_at(&self, x: i32, y: i32) {
        let desktop = Desktop::query();
        let mon = desktop.monitor_at(x, y).unwrap_or_else(|| desktop.bounds());
        self.glow.pulse(mon, self.glow_opts());
    }

    fn unstick_now(&mut self) {
        inject::unstick();
        self.note("takılı tuş / düğmeler bırakıldı");
        self.publish();
    }

    fn open_logs(&self) {
        let dir = Config::data_dir().join("logs");
        let _ = std::fs::create_dir_all(&dir);
        tray::open_folder(&dir);
    }

    fn on_tick(&mut self) {
        if self.cfg.return_on_lock
            && matches!(self.control, Control::Remote { .. })
            && screen::workstation_locked()
        {
            info!("workstation locked; returning control");
            self.return_local(None, true, true);
            return;
        }
        let idle = self.cfg.idle_return_s;
        if idle > 0
            && matches!(self.control, Control::Remote { .. })
            && self.last_input.elapsed() >= Duration::from_secs(idle as u64)
        {
            info!("idle {idle}s; returning control");
            self.return_local(None, true, true);
            return;
        }
        let targets = self.clipboard_targets();
        self.sync_clipboard(&targets, false);
        if transfer::xfer_status().is_some() || self.peers.values().next().is_some() {
            self.publish();
        }
    }

    fn pick_edge_peer(&mut self, edge: Edge) -> Option<String> {
        let list = self.cfg.peers_on_edge(edge);
        if list.is_empty() {
            return None;
        }
        let now = Instant::now();
        let (prev, when) = self
            .edge_arm
            .get(&edge)
            .copied()
            .unwrap_or((0, now - Duration::from_secs(30)));
        let i = if list.len() > 1 && now.saturating_duration_since(when) < Duration::from_millis(2500) {
            (prev + 1) % list.len()
        } else {
            0
        };
        self.edge_arm.insert(edge, (i, now));
        Some(list[i].name.clone())
    }

    fn on_drop_files(&mut self, edge: Edge, paths: Vec<PathBuf>) {
        let Some(name) = self.pick_edge_peer(edge) else {
            self.note("bu kenarda komşu yok");
            self.publish();
            return;
        };
        let Some(tx) = self.peers.get(&name).map(|l| l.tx.clone()) else {
            self.note(format!("`{name}` bağlı değil, dosya gitmedi"));
            self.publish();
            return;
        };
        let max = self.cfg.clipboard_files_max_mb as u64 * 1024 * 1024;
        tokio::spawn(transfer::send_files(paths, max, tx));
        self.note(format!("dosya → {name}"));
        self.go_remote(name, Some(edge), 0.5);
    }

    fn apply_remote_invite(&mut self, inv: crate::pairing::Invite) {
        let mut cfg = (*self.cfg).clone();
        let who = inv.name.clone();
        if let Err(e) = crate::pairing::apply_invite(&mut cfg, inv) {
            self.note(format!("eşleşme uygulanamadı: {e:#}"));
            self.publish();
            return;
        }
        if let Err(e) = cfg.save(&self.config_path) {
            self.note(format!("eşleşme kaydedilemedi: {e:#}"));
            self.publish();
            return;
        }
        self.restart_required = self.startup_cfg.needs_restart(&cfg);
        capture::set_hotkeys(cfg.parsed_hotkeys());
        capture::apply_runtime(&cfg);
        self.cfg = Arc::new(cfg);
        let _ = self.cfg_tx.send(self.cfg.clone());
        crate::pairing::clear_offer();
        self.note(format!("Wi-Fi’de eşleşildi: {who}"));
        self.publish();
        if self.restart_required {
            self.restart_after = Some(Instant::now() + Duration::from_millis(900));
        }
    }

    fn due_restart(&self) -> bool {
        self.restart_after
            .map(|at| Instant::now() >= at)
            .unwrap_or(false)
    }

    fn apply_pin_reply(&mut self, inv: crate::pairing::Invite, from: std::net::SocketAddr) {
        self.apply_remote_invite(inv);
        let edge = [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom]
            .into_iter()
            .find(|e| !self.cfg.peers.iter().any(|p| p.edge == *e))
            .unwrap_or(Edge::Right);
        match crate::pairing::make_invite(&self.cfg, edge).and_then(|i| i.encode()) {
            Ok(code) => crate::lan::request_join(from, code),
            Err(e) => self.note(format!("PIN yanıtı gönderilemedi: {e:#}")),
        }
        self.publish();
    }

    fn join_lan(&mut self, name: &str) {
        let Some(found) = crate::lan::discovered().into_iter().find(|f| f.name == name) else {
            self.note("makine artık ağda görünmüyor");
            self.publish();
            return;
        };
        let edge = [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom]
            .into_iter()
            .find(|e| !self.cfg.peers.iter().any(|p| p.edge == *e))
            .unwrap_or(Edge::Right);
        let inv = match crate::pairing::make_invite(&self.cfg, edge).and_then(|i| i.encode()) {
            Ok(code) => code,
            Err(e) => {
                self.note(format!("eşleşme kodu üretilemedi: {e:#}"));
                self.publish();
                return;
            }
        };
        let to = std::net::SocketAddr::new(found.ip, crate::lan::PORT);
        crate::lan::request_join(to, inv);
        self.note(format!("eşleşme istendi: {name}"));
        self.publish();
    }

    fn on_phone_ptr(
        &mut self,
        dx: i32,
        dy: i32,
        down: Option<bool>,
        wheel: i16,
        horizontal: bool,
        target: Option<String>,
    ) {
        if matches!(self.control, Control::Controlled { .. }) {
            return;
        }
        if let Some(name) = target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if name != self.cfg.name {
                let already = matches!(&self.control, Control::Remote { peer, .. } if peer == name);
                if !already {
                    let ratio = crate::proto::encode_landing(self.cfg.button_landing_x, self.cfg.button_landing_y);
                    self.go_remote(name.to_string(), None, ratio);
                }
                if matches!(&self.control, Control::Remote { peer, .. } if peer == name) {
                    self.phone_ptr_to_peer(name, dx, dy, down, wheel, horizontal);
                }
                return;
            }
            if matches!(self.control, Control::Remote { .. }) {
                self.return_local(None, true, true);
            }
        } else if let Control::Remote { peer, .. } = &self.control {
            let peer = peer.clone();
            self.phone_ptr_to_peer(&peer, dx, dy, down, wheel, horizontal);
            return;
        }
        self.phone_ptr_local(dx, dy, down, wheel, horizontal);
    }

    fn phone_ptr_to_peer(&mut self, peer: &str, dx: i32, dy: i32, down: Option<bool>, wheel: i16, horizontal: bool) {
        if dx != 0 || dy != 0 {
            self.send(peer, Message::MouseMove { dx, dy });
        }
        if let Some(is_down) = down {
            self.send(peer, Message::MouseButton { button: MouseButton::Left, down: is_down });
        }
        if wheel != 0 {
            self.send(peer, Message::MouseWheel { delta: wheel, horizontal });
        }
    }

    fn phone_ptr_local(&self, dx: i32, dy: i32, down: Option<bool>, wheel: i16, horizontal: bool) {
        if dx != 0 || dy != 0 {
            inject::mouse_move_rel(dx, dy);
        }
        if let Some(is_down) = down {
            inject::mouse_button(MouseButton::Left, is_down);
        }
        if wheel != 0 {
            inject::mouse_wheel(wheel, horizontal);
        }
    }
}

fn clock_hm() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}

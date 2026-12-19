//! Compact pairing invites so two machines share secret + address without typos.
//! Format: `MC1.` + url-safe base64 of JSON.
//! Same-Wi-Fi alternative: an 8-digit PIN (UDP 24901), never a protocol bump.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{local_ip, Config, Edge, PeerConfig};

const PREFIX: &str = "MC1.";
const PIN_LEN: usize = 8;
const PIN_TTL: Duration = Duration::from_secs(300);

struct PinOffer {
    pin: String,
    edge: Edge,
    until: Instant,
}

static PIN_OFFER: Mutex<Option<PinOffer>> = Mutex::new(None);

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Invite {
    pub name: String,
    pub addr: String,
    pub secret: String,
    /// Edge the *receiver* should assign to this machine.
    pub edge: Edge,
}

impl Invite {
    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_vec(self).context("invite json")?;
        Ok(format!("{PREFIX}{}", b64url_encode(&json)))
    }

    pub fn decode(code: &str) -> Result<Invite> {
        let code = code.trim();
        let rest = code.strip_prefix(PREFIX).unwrap_or(code);
        let rest: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = b64url_decode(&rest).context("invite kodu bozuk")?;
        let inv: Invite = serde_json::from_slice(&bytes).context("invite json")?;
        if inv.name.trim().is_empty() || inv.secret.trim().is_empty() {
            bail!("invite eksik alan içeriyor");
        }
        Ok(inv)
    }
}

/// `edge_here` is the edge of THIS machine that leads to the new peer.
pub fn make_invite(cfg: &Config, edge_here: Edge) -> Result<Invite> {
    let ip = local_ip().context("yerel IP alınamadı (VPN LAN sharing kapalı olabilir)")?;
    let addr = format!("{ip}:{}", cfg.listen_port());
    Ok(Invite {
        name: cfg.name.clone(),
        addr,
        secret: cfg.secret.clone(),
        edge: edge_here.opposite(),
    })
}

/// Applies an invite from another machine: same secret, that machine as a peer.
pub fn apply_invite(cfg: &mut Config, inv: Invite) -> Result<()> {
    if inv.name == cfg.name {
        bail!("invite bu makinenin kendisine ait");
    }
    cfg.secret = inv.secret.trim().to_string();
    if let Some(existing) = cfg.peers.iter_mut().find(|p| p.name == inv.name) {
        existing.addr = inv.addr;
        existing.edge = inv.edge;
    } else {
        let slot = cfg
            .peers
            .iter()
            .filter(|p| p.edge == inv.edge)
            .map(|p| p.slot)
            .max()
            .map(|s| s.saturating_add(1))
            .unwrap_or(0);
        cfg.peers.push(PeerConfig {
            name: inv.name,
            addr: inv.addr,
            edge: inv.edge,
            slot,
            sensitivity: 1.0,
            enabled: true,
        });
    }
    cfg.validate()?;
    Ok(())
}

pub fn looks_like_pin(code: &str) -> bool {
    let d = digits_only(code);
    d.len() == 6 || d.len() == PIN_LEN
}

pub fn digits_only(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// New 8-digit PIN the other PC types on the same LAN. Replaces any previous offer.
pub fn offer_pin(edge: Edge) -> String {
    let n: u32 = rand::random::<u32>() % 100_000_000;
    let pin = format!("{n:08}");
    let offer = PinOffer {
        pin: pin.clone(),
        edge,
        until: Instant::now() + PIN_TTL,
    };
    *PIN_OFFER.lock().unwrap_or_else(|e| e.into_inner()) = Some(offer);
    pin
}

/// Live PIN and seconds left — for the local countdown. Does not consume.
pub fn offer_status() -> Option<(String, u32)> {
    let mut g = PIN_OFFER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(offer) = g.as_ref() else { return None };
    if Instant::now() > offer.until {
        *g = None;
        return None;
    }
    let left = offer.until.saturating_duration_since(Instant::now()).as_secs() as u32;
    Some((offer.pin.clone(), left.max(1)))
}

/// If `pin` matches the live offer, return the host edge. PIN stays valid until `clear_offer`.
pub fn match_offer(pin: &str) -> Option<Edge> {
    let got = digits_only(pin);
    if got.len() != PIN_LEN && got.len() != 6 {
        return None;
    }
    let mut g = PIN_OFFER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(offer) = g.as_ref() else { return None };
    if Instant::now() > offer.until {
        *g = None;
        return None;
    }
    if offer.pin != got {
        return None;
    }
    Some(offer.edge)
}

pub fn clear_offer() {
    *PIN_OFFER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn format_pin(pin: &str) -> String {
    let d = digits_only(pin);
    if d.len() == PIN_LEN {
        format!("{} {}", &d[..4], &d[4..])
    } else {
        d
    }
}

fn b64url_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0;
    while i < data.len() {
        let b0 = data[i];
        let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | b2 as u32;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if i + 1 < data.len() {
            out.push(T[((n >> 6) & 63) as usize] as char);
        }
        if i + 2 < data.len() {
            out.push(T[(n & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

fn b64url_decode(s: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Result<u8> {
        Ok(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => bail!("geçersiz karakter"),
        })
    }
    let raw = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let v0 = val(raw[i])?;
        let v1 = if i + 1 < raw.len() { val(raw[i + 1])? } else { 0 };
        let v2 = if i + 2 < raw.len() { val(raw[i + 2])? } else { 0 };
        let v3 = if i + 3 < raw.len() { val(raw[i + 3])? } else { 0 };
        let n = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | v3 as u32;
        out.push((n >> 16) as u8);
        if i + 2 < raw.len() {
            out.push((n >> 8) as u8);
        }
        if i + 3 < raw.len() {
            out.push(n as u8);
        }
        i += 4;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_invite() {
        let inv = Invite {
            name: "arda-pc".into(),
            addr: "192.168.1.15:24900".into(),
            secret: "s3cret".into(),
            edge: Edge::Right,
        };
        let code = inv.encode().unwrap();
        assert!(code.starts_with("MC1."));
        let got = Invite::decode(&code).unwrap();
        let grouped = format!("MC1. {}", &code[4..].chars().collect::<Vec<_>>().chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" "));
        assert_eq!(Invite::decode(&grouped).unwrap().name, inv.name);
        assert_eq!(got.name, inv.name);
        assert_eq!(got.secret, inv.secret);
        assert_eq!(got.edge, Edge::Right);
    }

    #[test]
    fn apply_sets_peer_and_secret() {
        let mut cfg = Config::fresh("here");
        cfg.secret = "old".into();
        let inv = Invite {
            name: "there".into(),
            addr: "192.168.1.21:24900".into(),
            secret: "newsecret".into(),
            edge: Edge::Left,
        };
        apply_invite(&mut cfg, inv).unwrap();
        assert_eq!(cfg.secret, "newsecret");
        assert_eq!(cfg.peers.len(), 1);
        assert_eq!(cfg.peers[0].name, "there");
        assert_eq!(cfg.peers[0].edge, Edge::Left);
        assert_eq!(cfg.peers[0].sensitivity, 1.0);
    }

    #[test]
    fn pin_offer_matches_once() {
        let pin = offer_pin(Edge::Left);
        assert_eq!(pin.len(), 8);
        assert_eq!(format_pin(&pin).chars().filter(|c| c.is_ascii_digit()).count(), 8);
        assert!(looks_like_pin(&format!("{} {}", &pin[..4], &pin[4..])));
        assert_eq!(match_offer(&pin), Some(Edge::Left));
        assert_eq!(match_offer(&pin), Some(Edge::Left));
        clear_offer();
        assert_eq!(match_offer(&pin), None);
    }

    #[test]
    fn pin_wrong_rejected() {
        let _ = offer_pin(Edge::Right);
        assert_eq!(match_offer("00000000"), None);
    }
}

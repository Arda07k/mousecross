//! Pre-shared-key encryption for peer links.
//!
//! Handshake: each side sends a 32-byte random nonce in the clear. Both derive
//! two directional keys with HKDF-SHA256(secret, salt = dialer_nonce ||
//! acceptor_nonce). Every frame is then sealed with ChaCha20-Poly1305 using a
//! monotonically increasing per-direction counter as the nonce, which also
//! gives replay and reordering protection. A wrong secret simply fails to
//! authenticate the first frame (the `Hello`).

use anyhow::{anyhow, bail, Result};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;

pub const NONCE_LEN: usize = 32;
const TAG_LEN: usize = 16;

pub fn random_nonce() -> [u8; NONCE_LEN] {
    rand::random()
}

pub struct Link {
    enc: Option<ChaCha20Poly1305>,
    dec: Option<ChaCha20Poly1305>,
    send_ctr: u64,
    recv_ctr: u64,
}

impl Link {
    pub fn plaintext() -> Link {
        Link { enc: None, dec: None, send_ctr: 0, recv_ctr: 0 }
    }

    pub fn is_encrypted(&self) -> bool {
        self.enc.is_some()
    }

    pub fn derive(secret: &str, my_nonce: &[u8; NONCE_LEN], their_nonce: &[u8; NONCE_LEN], dialer: bool) -> Result<Link> {
        let secret = secret.trim();
        if secret.is_empty() {
            bail!("empty secret");
        }
        let (dialer_nonce, acceptor_nonce) = if dialer { (my_nonce, their_nonce) } else { (their_nonce, my_nonce) };
        let mut salt = [0u8; NONCE_LEN * 2];
        salt[..NONCE_LEN].copy_from_slice(dialer_nonce);
        salt[NONCE_LEN..].copy_from_slice(acceptor_nonce);

        let hk = Hkdf::<Sha256>::new(Some(&salt), secret.as_bytes());
        let mut d2a = [0u8; 32];
        let mut a2d = [0u8; 32];
        hk.expand(b"mousecross v2 dialer->acceptor", &mut d2a).map_err(|_| anyhow!("hkdf"))?;
        hk.expand(b"mousecross v2 acceptor->dialer", &mut a2d).map_err(|_| anyhow!("hkdf"))?;

        let (send_key, recv_key) = if dialer { (d2a, a2d) } else { (a2d, d2a) };
        Ok(Link {
            enc: Some(ChaCha20Poly1305::new_from_slice(&send_key).map_err(|_| anyhow!("key"))?),
            dec: Some(ChaCha20Poly1305::new_from_slice(&recv_key).map_err(|_| anyhow!("key"))?),
            send_ctr: 0,
            recv_ctr: 0,
        })
    }

    /// Splits into a send-only and a receive-only half so the writer and
    /// reader tasks each own their own counter.
    pub fn split(self) -> (Link, Link) {
        let send = Link { enc: self.enc, dec: None, send_ctr: self.send_ctr, recv_ctr: 0 };
        let recv = Link { enc: None, dec: self.dec, send_ctr: 0, recv_ctr: self.recv_ctr };
        (send, recv)
    }

    fn nonce(ctr: u64) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&ctr.to_be_bytes());
        Nonce::from(n)
    }

    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>> {
        match &self.enc {
            None => Ok(plain.to_vec()),
            Some(c) => {
                let out = c
                    .encrypt(&Self::nonce(self.send_ctr), plain)
                    .map_err(|_| anyhow!("encrypt failed"))?;
                self.send_ctr = self.send_ctr.checked_add(1).ok_or_else(|| anyhow!("nonce exhausted"))?;
                Ok(out)
            }
        }
    }

    pub fn open(&mut self, sealed: &[u8]) -> Result<Vec<u8>> {
        match &self.dec {
            None => Ok(sealed.to_vec()),
            Some(c) => {
                if sealed.len() < TAG_LEN {
                    bail!("frame shorter than auth tag");
                }
                let out = c
                    .decrypt(&Self::nonce(self.recv_ctr), sealed)
                    .map_err(|_| anyhow!("authentication failed (secret mismatch or tampering)"))?;
                self.recv_ctr = self.recv_ctr.checked_add(1).ok_or_else(|| anyhow!("nonce exhausted"))?;
                Ok(out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_ordering() {
        let a = random_nonce();
        let b = random_nonce();
        let mut dialer = Link::derive("s3cret", &a, &b, true).unwrap();
        let mut acceptor = Link::derive("s3cret", &b, &a, false).unwrap();

        let c1 = dialer.seal(b"one").unwrap();
        let c2 = dialer.seal(b"two").unwrap();
        assert_eq!(acceptor.open(&c1).unwrap(), b"one");
        assert_eq!(acceptor.open(&c2).unwrap(), b"two");
        // Replaying c2 must fail because the counter moved on.
        assert!(acceptor.open(&c2).is_err());

        let back = acceptor.seal(b"reply").unwrap();
        assert_eq!(dialer.open(&back).unwrap(), b"reply");
    }

    #[test]
    fn wrong_secret_fails() {
        let a = random_nonce();
        let b = random_nonce();
        let mut dialer = Link::derive("right", &a, &b, true).unwrap();
        let mut acceptor = Link::derive("wrong", &b, &a, false).unwrap();
        let c = dialer.seal(b"hello").unwrap();
        assert!(acceptor.open(&c).is_err());
    }
}

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::config::Edge;

pub const PROTOCOL_VERSION: u16 = 2;
/// Large enough for clipboard payloads, small enough to bound memory.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Message {
    Hello { name: String, version: u16 },
    Heartbeat,
    /// Sender's cursor left through `edge` (None = hotkey/button switch);
    /// receiver should take control. `ratio` is the position along the edge in 0.0..=1.0,
    /// or a packed 2D landing when `edge` is None (see `encode_landing`).
    EnterScreen { edge: Option<Edge>, ratio: f32 },
    /// Receiver's injected cursor reached `edge`; control goes back to the sender.
    LeaveScreen { edge: Edge, ratio: f32 },
    /// Controller moved on to another machine; receiver should drop to Local.
    ReleaseControl,
    MouseMove { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, down: bool },
    MouseWheel { delta: i16, horizontal: bool },
    Key { scancode: u16, extended: bool, down: bool },
    /// Text clipboard contents of the sender.
    Clipboard { text: String },
    /// A set of clipboard files follows (`count` files, `total` bytes).
    FileSetBegin { count: u32, total: u64 },
    FileBegin { id: u32, name: String, size: u64 },
    FileChunk { id: u32, data: Vec<u8> },
    FileEnd { id: u32 },
    /// All files of the set arrived; receiver puts them on its clipboard.
    FileSetEnd,
}

/// Appends one frame (u32 big-endian length + body) to `out`.
pub fn write_frame(body: &[u8], out: &mut Vec<u8>) -> Result<()> {
    if body.len() > MAX_FRAME {
        bail!("frame too large: {} bytes", body.len());
    }
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(body);
    Ok(())
}

pub fn serialize(msg: &Message) -> Result<Vec<u8>> {
    postcard::to_stdvec(msg).context("encode")
}

pub fn deserialize(body: &[u8]) -> Result<Message> {
    postcard::from_bytes(body).context("decode frame")
}

/// Reads one raw frame body into `buf`.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R, buf: &mut Vec<u8>) -> Result<()> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).await.context("read frame length")?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        bail!("peer sent oversized frame ({len} bytes)");
    }
    buf.clear();
    buf.resize(len, 0);
    reader.read_exact(buf).await.context("read frame body")?;
    Ok(())
}

/// Packs a 0..=1 (x, y) landing into `EnterScreen.ratio` when `edge` is None.
/// `0.5` stays "centre" so older peers keep working.
pub fn encode_landing(x: f32, y: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    if (x - 0.5).abs() < 0.0005 && (y - 0.5).abs() < 0.0005 {
        return 0.5;
    }
    let qx = (x * 1000.0).round().clamp(0.0, 1000.0);
    let qy = (y * 1000.0).round().clamp(0.0, 1000.0);
    2.0 + qx + qy / 1001.0
}

/// Inverse of `encode_landing`. Unknown / legacy values become the centre.
pub fn decode_landing(ratio: f32) -> (f32, f32) {
    if !ratio.is_finite() || ratio < 1.75 {
        return (0.5, 0.5);
    }
    let shifted = (ratio - 2.0).clamp(0.0, 1000.999);
    let qx = shifted.floor();
    let qy = ((shifted - qx) * 1001.0).round().clamp(0.0, 1000.0);
    ((qx / 1000.0).clamp(0.0, 1.0), (qy / 1000.0).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip() {
        let msgs = vec![
            Message::Hello { name: "a".into(), version: PROTOCOL_VERSION },
            Message::MouseMove { dx: -5, dy: 12 },
            Message::Key { scancode: 0x1E, extended: false, down: true },
            Message::EnterScreen { edge: Some(Edge::Right), ratio: 0.42 },
            Message::EnterScreen { edge: None, ratio: encode_landing(0.0, 1.0) },
            Message::Clipboard { text: "merhaba".into() },
        ];
        let mut wire = Vec::new();
        for m in &msgs {
            write_frame(&serialize(m).unwrap(), &mut wire).unwrap();
        }
        let mut cursor = std::io::Cursor::new(wire);
        let mut buf = Vec::new();
        for m in &msgs {
            read_frame(&mut cursor, &mut buf).await.unwrap();
            assert_eq!(&deserialize(&buf).unwrap(), m);
        }
    }

    #[test]
    fn landing_roundtrip() {
        assert_eq!(encode_landing(0.5, 0.5), 0.5);
        assert_eq!(decode_landing(0.5), (0.5, 0.5));
        assert_eq!(decode_landing(0.42), (0.5, 0.5));
        let spots = [
            (0.0, 0.0),
            (1.0, 0.0),
            (0.0, 1.0),
            (1.0, 1.0),
            (0.0, 0.5),
            (1.0, 0.5),
            (0.5, 0.0),
            (0.5, 1.0),
            (0.25, 0.75),
            (0.333, 0.667),
        ];
        for (x, y) in spots {
            let (gx, gy) = decode_landing(encode_landing(x, y));
            assert!((gx - x).abs() < 0.002, "{x},{y} -> {gx},{gy}");
            assert!((gy - y).abs() < 0.002, "{x},{y} -> {gx},{gy}");
        }
    }
}

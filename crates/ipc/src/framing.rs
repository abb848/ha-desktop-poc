use std::io;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// Upper bound for one message. Protects both sides from unbounded allocation.
pub const MAX_FRAME_BYTES: u64 = 1024 * 1024;

pub struct FrameReader<R> {
    inner: BufReader<R>,
    buf: String,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner: BufReader::new(inner), buf: String::new() }
    }

    /// Reads the next message. `Ok(None)` means the peer closed the connection.
    pub async fn recv<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        loop {
            self.buf.clear();
            let n = (&mut self.inner).take(MAX_FRAME_BYTES + 1).read_line(&mut self.buf).await?;
            if n == 0 {
                return Ok(None);
            }
            if !self.buf.ends_with('\n') {
                if n as u64 > MAX_FRAME_BYTES {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "ipc frame too large"));
                }
                // EOF in the middle of a frame.
                return Ok(None);
            }
            let line = self.buf.trim();
            if line.is_empty() {
                continue;
            }
            return serde_json::from_str(line)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        }
    }
}

pub struct FrameWriter<W> {
    inner: W,
}

impl<W: AsyncWrite + Unpin> FrameWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner }
    }

    pub async fn send<T: Serialize>(&mut self, msg: &T) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(msg).map_err(io::Error::other)?;
        bytes.push(b'\n');
        self.inner.write_all(&bytes).await?;
        self.inner.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineToUi, UiToEngine};

    #[tokio::test]
    async fn round_trip_and_eof() {
        let (a, b) = tokio::io::duplex(4096);
        let mut w = FrameWriter::new(a);
        let mut r = FrameReader::new(b);
        w.send(&UiToEngine::GetState).await.unwrap();
        w.send(&EngineToUi::ShowMainWindow).await.unwrap();
        drop(w);
        assert!(matches!(r.recv::<UiToEngine>().await.unwrap(), Some(UiToEngine::GetState)));
        assert!(matches!(r.recv::<EngineToUi>().await.unwrap(), Some(EngineToUi::ShowMainWindow)));
        assert!(r.recv::<UiToEngine>().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let (mut a, b) = tokio::io::duplex(64 * 1024);
        let mut r = FrameReader::new(b);
        tokio::spawn(async move {
            let junk = vec![b'a'; (MAX_FRAME_BYTES + 10) as usize];
            let _ = a.write_all(&junk).await;
        });
        let err = r.recv::<UiToEngine>().await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}

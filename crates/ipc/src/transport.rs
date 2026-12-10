//! Local, per-user transport. Platform code lives in the `windows` and `unix` submodules.

use std::io;

use tokio::io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf};

use crate::{FrameReader, FrameWriter};

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

pub type BoxStream = Box<dyn Stream>;

/// Another engine already owns the endpoint for this user and profile.
#[derive(Debug)]
pub struct AlreadyRunning;

#[derive(Debug)]
pub enum BindError {
    AlreadyRunning(AlreadyRunning),
    Io(io::Error),
}

impl From<io::Error> for BindError {
    fn from(e: io::Error) -> Self {
        BindError::Io(e)
    }
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::AlreadyRunning(_) => write!(f, "another engine is already running"),
            BindError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BindError {}

pub fn split(
    stream: BoxStream,
) -> (FrameReader<ReadHalf<BoxStream>>, FrameWriter<WriteHalf<BoxStream>>) {
    let (r, w) = tokio::io::split(stream);
    (FrameReader::new(r), FrameWriter::new(w))
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::{Listener, connect, endpoint_name};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use self::unix::{Listener, connect, endpoint_name};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PROFILE_ENV, Role, UiToEngine};

    #[tokio::test(flavor = "multi_thread")]
    async fn single_listener_and_round_trip() {
        // SAFETY: tests in this crate don't read the environment concurrently.
        unsafe { std::env::set_var(PROFILE_ENV, format!("test{}", std::process::id())) };

        let mut listener = Listener::bind().expect("first bind");
        assert!(matches!(Listener::bind(), Err(BindError::AlreadyRunning(_))));

        let server = tokio::spawn(async move {
            let s = listener.accept().await.unwrap();
            let (mut r, _w) = split(s);
            r.recv::<UiToEngine>().await.unwrap()
        });
        let (_r, mut w) = split(connect().await.unwrap());
        w.send(&UiToEngine::Hello { role: Role::Launcher, protocol_version: 1, pid: 1 })
            .await
            .unwrap();
        let got = server.await.unwrap();
        assert!(matches!(got, Some(UiToEngine::Hello { role: Role::Launcher, .. })));
    }
}

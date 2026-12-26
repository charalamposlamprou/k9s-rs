//! An interactive process in a container: bytes in, bytes out, and the
//! terminal size passed on.

use std::pin::Pin;

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc::UnboundedSender;

pub struct Session {
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    pub output: Pin<Box<dyn AsyncRead + Send>>,
    /// The terminal's size as (columns, rows).
    pub resize: UnboundedSender<(u16, u16)>,
    /// Resolves when the process has ended.
    pub done: BoxFuture<'static, anyhow::Result<()>>,
}

/// A two-way byte stream: one forwarded connection.
pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

/// What a shell runs: bash where the image has it, else sh.
pub const SHELL: [&str; 3] =
    ["sh", "-c", "command -v bash >/dev/null 2>&1 && exec bash || exec sh"];

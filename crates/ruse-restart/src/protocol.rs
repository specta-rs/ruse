use std::{io, time::Duration};

use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};

use crate::WebSocketDrain;

pub(crate) const PROTOCOL_VERSION: u32 = 1;
const MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// Wire form of [`WebSocketDrain`] sent by a worker to the supervisor.
#[derive(Debug, Clone, Copy, Serialize, serde::Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub(crate) enum WorkerWebSocketDrain {
    Immediate,
    Timeout { millis: u64 },
    UntilClosed,
}

impl From<WebSocketDrain> for WorkerWebSocketDrain {
    fn from(drain: WebSocketDrain) -> Self {
        match drain {
            WebSocketDrain::Immediate => Self::Immediate,
            WebSocketDrain::Timeout(timeout) => Self::Timeout {
                millis: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            },
            WebSocketDrain::UntilClosed => Self::UntilClosed,
        }
    }
}

impl WorkerWebSocketDrain {
    /// How long the supervisor waits before force-closing connections to this
    /// worker. `None` keeps the worker alive until connections close on their
    /// own.
    pub(crate) fn force_drain_timeout(self, supervisor_timeout: Duration) -> Option<Duration> {
        match self {
            Self::Immediate => Some(supervisor_timeout),
            Self::Timeout { millis } => Some(supervisor_timeout.max(Duration::from_millis(millis))),
            Self::UntilClosed => None,
        }
    }
}

/// Sent by a worker after it has bound its loopback listener.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct WorkerHello {
    pub(crate) protocol: u32,
    pub(crate) token: String,
    pub(crate) worker: std::net::SocketAddr,
    pub(crate) pid: u32,
    pub(crate) websocket_drain: Option<WorkerWebSocketDrain>,
}

/// Messages the supervisor sends to a worker's control connection.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SupervisorMessage {
    Accepted,
    Drain,
    Shutdown,
}

/// Messages a worker sends to the supervisor's control connection.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum WorkerMessage {
    Ready,
}

pub(crate) async fn write_message<W, T>(writer: &mut W, message: &T) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut bytes = serde_json::to_vec(message)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

pub(crate) async fn read_message<R, T>(reader: &mut R) -> io::Result<Option<T>>
where
    R: AsyncBufRead + Unpin,
    T: DeserializeOwned,
{
    let mut line = String::new();
    let read = reader.read_line(&mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    if line.len() > MAX_MESSAGE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control message is too large",
        ));
    }
    serde_json::from_str(&line)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(crate) fn control_reader(stream: TcpStream) -> BufReader<TcpStream> {
    BufReader::new(stream)
}

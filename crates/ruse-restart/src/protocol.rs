use std::io;

use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};

pub(crate) const PROTOCOL_VERSION: u32 = 1;
const MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// Sent by a worker after it has bound its loopback listener.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct WorkerHello {
    pub(crate) protocol: u32,
    pub(crate) token: String,
    pub(crate) worker: std::net::SocketAddr,
    pub(crate) pid: u32,
}

/// Messages the supervisor sends to a worker's control connection.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SupervisorMessage {
    Accepted,
    Drain,
    Shutdown,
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

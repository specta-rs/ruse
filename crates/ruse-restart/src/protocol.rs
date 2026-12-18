use std::{
    io::{self, Read, Write},
    time::{Duration, Instant},
};

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _};

#[cfg(windows)]
pub(crate) use crate::state::{hex_decode, hex_encode};

pub(crate) const PROTOCOL_VERSION: u32 = 5;
const MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// First message from a new process to the active process.
#[derive(Debug, Serialize, serde::Deserialize)]
pub(crate) struct Hello {
    pub(crate) protocol: u32,
    pub(crate) token: String,
    pub(crate) epoch: u64,
    pub(crate) pid: u32,
    pub(crate) new_control: crate::state::ControlEndpoint,
    pub(crate) new_token: String,
    pub(crate) probe: bool,
}

/// Messages from the active process to a replacement.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum OldMessage {
    Listener {
        info: Option<String>,
        handoff_delay_ms: u64,
    },
    Commit {
        epoch: u64,
    },
    Rejected {
        reason: String,
    },
    Alive {
        token: String,
        epoch: u64,
    },
}

/// Messages from a replacement to the active process.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum NewMessage {
    Ready,
    Committed,
}

pub(crate) fn encode_message<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(message)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "control message is too large")
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub(crate) async fn write_message<W, T>(writer: &mut W, message: &T) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_message(message)?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

pub(crate) async fn read_message<R, T>(reader: &mut R) -> io::Result<Option<T>>
where
    R: AsyncBufRead + Unpin,
    T: DeserializeOwned,
{
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete control message",
            ));
        }
        if let Some(newline) = available.iter().position(|&byte| byte == b'\n') {
            if bytes.len() + newline > MAX_MESSAGE_SIZE {
                return Err(too_large());
            }
            bytes.extend_from_slice(&available[..newline]);
            reader.consume(newline + 1);
            break;
        }
        if bytes.len() + available.len() > MAX_MESSAGE_SIZE {
            return Err(too_large());
        }
        let length = available.len();
        bytes.extend_from_slice(available);
        reader.consume(length);
    }
    decode(&bytes).map(Some)
}

pub(crate) fn write_message_blocking<W, T>(writer: &mut W, message: &T) -> io::Result<()>
where
    W: Write,
    T: Serialize,
{
    let bytes = encode_message(message)?;
    writer.write_all(&bytes)?;
    writer.flush()
}

#[allow(dead_code)]
pub(crate) fn read_message_blocking<R, T>(reader: &mut R) -> io::Result<Option<T>>
where
    R: Read,
    T: DeserializeOwned,
{
    read_message_blocking_inner(reader, None)
}

pub(crate) trait TimedRead: Read {
    fn set_read_timeout_remaining(&self, duration: Duration) -> io::Result<()>;
}

#[cfg(unix)]
impl TimedRead for std::os::unix::net::UnixStream {
    fn set_read_timeout_remaining(&self, duration: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(duration))
    }
}

#[cfg(windows)]
impl TimedRead for std::net::TcpStream {
    fn set_read_timeout_remaining(&self, duration: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(duration))
    }
}

pub(crate) fn read_message_blocking_with_timeout<R, T>(
    reader: &mut R,
    deadline: Instant,
) -> io::Result<Option<T>>
where
    R: Read + TimedRead,
    T: DeserializeOwned,
{
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "control handshake timed out",
            ));
        }
        let remaining = deadline.saturating_duration_since(now);
        let millis = u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX);
        if let Err(error) = reader.set_read_timeout_remaining(Duration::from_millis(millis.max(1)))
            && error.kind() != io::ErrorKind::InvalidInput
        {
            return Err(error);
        }
        match reader.read(&mut byte) {
            Ok(0) => {
                if bytes.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete control message",
                ));
            }
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                bytes.push(byte[0]);
                if bytes.len() > MAX_MESSAGE_SIZE {
                    return Err(too_large());
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "control handshake timed out",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
    decode(&bytes).map(Some)
}

#[allow(dead_code)]
pub(crate) fn read_message_blocking_until<R, T>(
    reader: &mut R,
    deadline: Instant,
) -> io::Result<Option<T>>
where
    R: Read,
    T: DeserializeOwned,
{
    read_message_blocking_inner(reader, Some(deadline))
}

fn read_message_blocking_inner<R, T>(
    reader: &mut R,
    deadline: Option<Instant>,
) -> io::Result<Option<T>>
where
    R: Read,
    T: DeserializeOwned,
{
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "control handshake timed out",
            ));
        }
        match reader.read(&mut byte) {
            Ok(0) => {
                if bytes.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete control message",
                ));
            }
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                bytes.push(byte[0]);
                if bytes.len() > MAX_MESSAGE_SIZE {
                    return Err(too_large());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    decode(&bytes).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_oversized_async_messages() {
        let data = vec![b'a'; MAX_MESSAGE_SIZE + 64];
        let mut reader = tokio::io::BufReader::new(data.as_slice());
        let error = read_message::<_, serde_json::Value>(&mut reader)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_oversized_blocking_messages() {
        let data = vec![b'a'; MAX_MESSAGE_SIZE + 64];
        let mut reader = io::Cursor::new(data);
        let error = read_message_blocking::<_, serde_json::Value>(&mut reader).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn round_trips_messages() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &NewMessage::Ready).await.unwrap();
        let mut reader = tokio::io::BufReader::new(bytes.as_slice());
        let message = read_message::<_, NewMessage>(&mut reader)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(message, NewMessage::Ready));
    }
}

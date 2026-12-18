//! Platform-specific control transport and listening-socket handoff.
//!
//! On Unix the control channel is a Unix domain socket and the listening
//! socket is passed with `SCM_RIGHTS`. On Windows control is loopback TCP and
//! the socket is duplicated with `WSADuplicateSocket` into the new process.

use std::time::Duration;

use crate::state::ControlEndpoint;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(unix)]
mod imp {
    use std::{
        fs,
        io::{self, IoSlice, IoSliceMut, Read},
        mem::MaybeUninit,
        net::TcpListener,
        os::unix::{
            fs::PermissionsExt as _,
            io::{AsFd as _, AsRawFd as _},
        },
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use rustix::net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
    };
    use tokio::net::{UnixListener as TokioUnixListener, UnixStream as TokioUnixStream};

    use super::CONNECT_TIMEOUT;
    use crate::{
        protocol::{OldMessage, encode_message},
        state::ControlEndpoint,
    };

    pub(crate) type ControlStream = TokioUnixStream;
    pub(crate) type StdControlStream = std::os::unix::net::UnixStream;

    pub(crate) struct ControlListener {
        inner: TokioUnixListener,
        path: PathBuf,
    }

    impl ControlListener {
        #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
        pub(crate) async fn bind(
            state_dir: &Path,
            token: &str,
        ) -> io::Result<(Self, ControlEndpoint)> {
            let suffix = &token[..token.len().min(16)];
            let path = state_dir.join(format!("s-{suffix}.sock"));
            let listener = TokioUnixListener::bind(&path)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            Ok((
                Self {
                    inner: listener,
                    path: path.clone(),
                },
                ControlEndpoint::Unix { path },
            ))
        }

        pub(crate) async fn accept(&self) -> io::Result<ControlStream> {
            self.inner.accept().await.map(|(stream, _)| stream)
        }
    }

    impl Drop for ControlListener {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    pub(crate) async fn connect(endpoint: &ControlEndpoint) -> io::Result<ControlStream> {
        let ControlEndpoint::Unix { path } = endpoint;
        match tokio::time::timeout(CONNECT_TIMEOUT, TokioUnixStream::connect(path)).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out connecting to the active process",
            )),
        }
    }

    pub(crate) fn into_std(stream: ControlStream) -> io::Result<StdControlStream> {
        let stream = stream.into_std()?;
        stream.set_nonblocking(false)?;
        Ok(stream)
    }

    pub(crate) fn from_std(stream: StdControlStream) -> io::Result<ControlStream> {
        stream.set_nonblocking(true)?;
        TokioUnixStream::from_std(stream)
    }

    pub(crate) fn set_stream_timeouts(
        stream: &StdControlStream,
        timeout: Duration,
    ) -> io::Result<()> {
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))
    }

    /// Waits for `duration`, returning true if the peer stayed connected.
    pub(crate) fn wait_for_peer(stream: &mut StdControlStream, duration: Duration) -> bool {
        if duration.is_zero() {
            return true;
        }
        let start = Instant::now();
        loop {
            let _ = stream.set_read_timeout(Some(duration));
            let mut byte = [0u8; 1];
            let Err(error) = stream.read(&mut byte) else {
                return false;
            };
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) {
                return true;
            }
            if error.kind() == io::ErrorKind::Interrupted {
                if start.elapsed() >= duration {
                    return true;
                }
                continue;
            }
            return false;
        }
    }

    pub(crate) fn send_listener(
        stream: &mut StdControlStream,
        listener: &TcpListener,
        _peer_pid: u32,
    ) -> io::Result<()> {
        let bytes = encode_message(&OldMessage::Listener { info: None })?;
        let fds = [listener.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
            return Err(io::Error::other("could not attach listener descriptor"));
        }
        let mut offset = 0;
        let mut first = true;
        while offset < bytes.len() {
            let remaining = &bytes[offset..];
            let written = if first {
                first = false;
                sendmsg(
                    stream.as_fd(),
                    &[IoSlice::new(remaining)],
                    &mut control,
                    SendFlags::empty(),
                )
                .map_err(io::Error::from)?
            } else {
                let mut empty = SendAncillaryBuffer::default();
                sendmsg(
                    stream.as_fd(),
                    &[IoSlice::new(remaining)],
                    &mut empty,
                    SendFlags::empty(),
                )
                .map_err(io::Error::from)?
            };
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            offset += written;
        }
        Ok(())
    }

    pub(crate) fn recv_listener(stream: &mut StdControlStream) -> io::Result<TcpListener> {
        let mut data = Vec::new();
        let mut received = None;
        loop {
            let mut buffer = [0u8; 512];
            let mut io_slices = [IoSliceMut::new(&mut buffer)];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let message = recvmsg(
                stream.as_fd(),
                &mut io_slices,
                &mut control,
                RecvFlags::empty(),
            )
            .map_err(io::Error::from)?;
            if message.bytes == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the active process closed the control connection",
                ));
            }
            data.extend_from_slice(&buffer[..message.bytes]);
            for message in control.drain() {
                if let RecvAncillaryMessage::ScmRights(mut fds) = message
                    && let Some(fd) = fds.next()
                {
                    received = Some(fd);
                }
            }
            if data.len() > 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "listener handoff message is too large",
                ));
            }
            if data.contains(&b'\n') {
                break;
            }
        }
        let newline = data
            .iter()
            .position(|&byte| byte == b'\n')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing newline"))?;
        let message: OldMessage = serde_json::from_slice(&data[..newline])
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        match message {
            OldMessage::Listener { info: None } => {}
            OldMessage::Rejected { reason } => {
                return Err(io::Error::new(io::ErrorKind::ConnectionRefused, reason));
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected a listener handoff message",
                ));
            }
        }
        let fd = received.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "listener handoff did not include a descriptor",
            )
        })?;
        Ok(TcpListener::from(fd))
    }

    pub(crate) fn validate_endpoint(endpoint: &ControlEndpoint, state_dir: &Path) -> bool {
        let ControlEndpoint::Unix { path } = endpoint;
        path.parent() == Some(state_dir)
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("s-")
                        && Path::new(name)
                            .extension()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("sock"))
                })
    }

    // Keep the raw-fd import exercised for platforms where AsFd and AsRawFd
    // differ; the transport uses `as_fd` for ancillary data.
    #[allow(dead_code)]
    fn _raw_fd(stream: &StdControlStream) -> i32 {
        stream.as_raw_fd()
    }
}

#[cfg(windows)]
mod imp {
    #![allow(unsafe_code)]

    use std::{
        io,
        mem::{MaybeUninit, size_of},
        net::{Ipv4Addr, TcpListener},
        os::windows::io::{AsRawSocket as _, FromRawSocket as _, OwnedSocket, RawSocket},
        path::Path,
        ptr,
        time::Duration,
    };

    use tokio::net::TcpListener as TokioTcpListener;
    use windows_sys::Win32::Networking::WinSock::{
        INVALID_SOCKET, SOCKET, WSA_FLAG_OVERLAPPED, WSADuplicateSocketW, WSAPROTOCOL_INFOW,
        WSASocketW,
    };

    use super::CONNECT_TIMEOUT;
    use crate::{
        protocol::{
            OldMessage, hex_decode, hex_encode, read_message_blocking, write_message_blocking,
        },
        state::ControlEndpoint,
    };

    pub(crate) type ControlStream = tokio::net::TcpStream;
    pub(crate) type StdControlStream = std::net::TcpStream;

    pub(crate) struct ControlListener {
        inner: TokioTcpListener,
    }

    impl ControlListener {
        pub(crate) async fn bind(
            _state_dir: &Path,
            _token: &str,
        ) -> io::Result<(Self, ControlEndpoint)> {
            let inner = TokioTcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let address = inner.local_addr()?;
            Ok((Self { inner }, ControlEndpoint::Tcp { address }))
        }

        pub(crate) async fn accept(&self) -> io::Result<ControlStream> {
            self.inner.accept().await.map(|(stream, _)| stream)
        }
    }

    pub(crate) async fn connect(endpoint: &ControlEndpoint) -> io::Result<ControlStream> {
        let ControlEndpoint::Tcp { address } = endpoint;
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(address)).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out connecting to the active process",
            )),
        }
    }

    pub(crate) fn into_std(stream: ControlStream) -> io::Result<StdControlStream> {
        let stream = stream.into_std()?;
        stream.set_nonblocking(false)?;
        Ok(stream)
    }

    pub(crate) fn from_std(stream: StdControlStream) -> io::Result<ControlStream> {
        stream.set_nonblocking(true)?;
        tokio::net::TcpStream::from_std(stream)
    }

    pub(crate) fn set_stream_timeouts(
        stream: &StdControlStream,
        timeout: Duration,
    ) -> io::Result<()> {
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))
    }

    pub(crate) fn wait_for_peer(stream: &mut StdControlStream, duration: Duration) -> bool {
        if duration.is_zero() {
            return true;
        }
        let _ = stream.set_read_timeout(Some(duration));
        let mut byte = [0u8; 1];
        match io::Read::read(stream, &mut byte) {
            Ok(_) => false,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                true
            }
            Err(_) => false,
        }
    }

    fn duplicate_socket(listener: &TcpListener, peer_pid: u32) -> io::Result<Vec<u8>> {
        let mut info = MaybeUninit::<WSAPROTOCOL_INFOW>::zeroed();
        let result = unsafe {
            WSADuplicateSocketW(
                listener.as_raw_socket() as SOCKET,
                peer_pid,
                info.as_mut_ptr(),
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        let info = unsafe { info.assume_init() };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                ptr::from_ref(&info).cast::<u8>(),
                size_of::<WSAPROTOCOL_INFOW>(),
            )
        };
        Ok(bytes.to_vec())
    }

    fn adopt_socket(bytes: &[u8]) -> io::Result<TcpListener> {
        if bytes.len() != size_of::<WSAPROTOCOL_INFOW>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid duplicated socket information",
            ));
        }
        let mut info = MaybeUninit::<WSAPROTOCOL_INFOW>::zeroed();
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), info.as_mut_ptr().cast::<u8>(), bytes.len());
        }
        let info = unsafe { info.assume_init() };
        let socket = unsafe {
            WSASocketW(
                info.iAddressFamily,
                info.iSocketType,
                info.iProtocol,
                &info,
                0,
                WSA_FLAG_OVERLAPPED,
            )
        };
        if socket == INVALID_SOCKET {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { OwnedSocket::from_raw_socket(socket as RawSocket) };
        Ok(TcpListener::from(owned))
    }

    pub(crate) fn send_listener(
        stream: &mut StdControlStream,
        listener: &TcpListener,
        peer_pid: u32,
    ) -> io::Result<()> {
        let info = duplicate_socket(listener, peer_pid)?;
        write_message_blocking(
            stream,
            &OldMessage::Listener {
                info: Some(hex_encode(&info)),
            },
        )
    }

    pub(crate) fn recv_listener(stream: &mut StdControlStream) -> io::Result<TcpListener> {
        match read_message_blocking::<_, OldMessage>(stream)? {
            Some(OldMessage::Listener { info: Some(info) }) => {
                let bytes = hex_decode(&info)?;
                adopt_socket(&bytes)
            }
            Some(OldMessage::Rejected { reason }) => {
                Err(io::Error::new(io::ErrorKind::ConnectionRefused, reason))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a listener handoff message",
            )),
        }
    }

    pub(crate) fn validate_endpoint(endpoint: &ControlEndpoint, _state_dir: &Path) -> bool {
        let ControlEndpoint::Tcp { address } = endpoint;
        address.ip().is_loopback() && address.port() != 0
    }
}

#[cfg(not(any(unix, windows)))]
compile_error!("ruse-restart supports Unix and Windows targets");

pub(crate) use imp::*;
// Convenience alias for code that only needs to name the endpoint type.
#[allow(dead_code)]
pub(crate) type Endpoint = ControlEndpoint;

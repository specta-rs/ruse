//! Platform-specific control transport and listening-socket handoff.
//!
//! On Unix the control channel is a Unix domain socket and the listening
//! socket is passed with `SCM_RIGHTS`. On Windows control is loopback TCP and
//! the socket is duplicated with `WSADuplicateSocket` into the new process.

use std::time::Duration;

use crate::state::ControlEndpoint;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    Alive,
    Dead,
    Unknown,
}

#[cfg(unix)]
mod imp {
    use std::{
        fs::{self, File, OpenOptions},
        io::{self, IoSlice, IoSliceMut, Read},
        mem::MaybeUninit,
        net::{SocketAddr, TcpListener},
        os::unix::{
            fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
            io::{AsFd as _, AsRawFd as _},
        },
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use rustix::{
        fs::FlockOperation,
        io::{FdFlags, fcntl_setfd},
        net::{
            RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
            SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
        },
    };
    use socket2::{Domain, Protocol, Socket, Type};
    use tokio::net::{UnixListener as TokioUnixListener, UnixStream as TokioUnixStream};

    use super::{CONNECT_TIMEOUT, Probe};
    use crate::{
        protocol::{
            Hello, OldMessage, PROTOCOL_VERSION, encode_message,
            read_message_blocking_with_timeout, write_message_blocking,
        },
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
            if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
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

    pub(crate) fn state_dir_user_suffix() -> String {
        rustix::process::geteuid().as_raw().to_string()
    }

    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn authenticated_peer_pid(_stream: &ControlStream) -> Option<u32> {
        Some(0)
    }

    pub(crate) fn validate_peer_pid(_authenticated: u32, _claimed: u32) -> bool {
        true
    }

    /// Waits for `duration`, returning true if the peer stayed connected.
    pub(crate) fn wait_for_peer(stream: &mut StdControlStream, duration: Duration) -> bool {
        if duration.is_zero() {
            return true;
        }
        let start = Instant::now();
        loop {
            let remaining = duration.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return true;
            }
            if stream.set_read_timeout(Some(remaining)).is_err() {
                return false;
            }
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
                continue;
            }
            return false;
        }
    }

    pub(crate) fn send_listener(
        stream: &mut StdControlStream,
        listener: &TcpListener,
        _peer_pid: u32,
        handoff_delay: Duration,
    ) -> io::Result<()> {
        let handoff_delay_ms = u64::try_from(handoff_delay.as_millis()).unwrap_or(u64::MAX);
        let bytes = encode_message(&OldMessage::Listener {
            info: None,
            handoff_delay_ms,
        })?;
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
            let result = if first {
                sendmsg(
                    stream.as_fd(),
                    &[IoSlice::new(remaining)],
                    &mut control,
                    SendFlags::empty(),
                )
            } else {
                let mut empty = SendAncillaryBuffer::default();
                sendmsg(
                    stream.as_fd(),
                    &[IoSlice::new(remaining)],
                    &mut empty,
                    SendFlags::empty(),
                )
            };
            let written = match result {
                Ok(written) => written,
                Err(error) if io::Error::from(error).kind() == io::ErrorKind::Interrupted => {
                    continue;
                }
                Err(error) => return Err(io::Error::from(error)),
            };
            if first {
                first = false;
            }
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            offset += written;
        }
        Ok(())
    }

    pub(crate) fn recv_listener(
        stream: &mut StdControlStream,
        deadline: Instant,
    ) -> io::Result<(TcpListener, Duration)> {
        let mut data = Vec::new();
        let mut received = None;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "listener handoff timed out",
                ));
            }
            stream.set_read_timeout(Some(deadline.saturating_duration_since(now)))?;
            let mut buffer = [0u8; 512];
            let mut io_slices = [IoSliceMut::new(&mut buffer)];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let flags = RecvFlags::CMSG_CLOEXEC;
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            let flags = RecvFlags::empty();
            let message = match recvmsg(stream.as_fd(), &mut io_slices, &mut control, flags) {
                Ok(message) => message,
                Err(error) if io::Error::from(error).kind() == io::ErrorKind::Interrupted => {
                    continue;
                }
                Err(error) => return Err(io::Error::from(error)),
            };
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
                    fcntl_setfd(&fd, FdFlags::CLOEXEC).map_err(io::Error::from)?;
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
        let handoff_delay = match message {
            OldMessage::Listener {
                info: None,
                handoff_delay_ms,
            } => Duration::from_millis(handoff_delay_ms),
            OldMessage::Rejected { reason } => {
                return Err(io::Error::new(io::ErrorKind::ConnectionRefused, reason));
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected a listener handoff message",
                ));
            }
        };
        let fd = received.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "listener handoff did not include a descriptor",
            )
        })?;
        Ok((TcpListener::from(fd), handoff_delay))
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

    pub(crate) fn probe_control(
        endpoint: &ControlEndpoint,
        token: &str,
        epoch: u64,
        _expected_pid: u32,
        timeout: Duration,
    ) -> Probe {
        let ControlEndpoint::Unix { path } = endpoint;
        let Ok(socket) = Socket::new(Domain::UNIX, Type::STREAM, None) else {
            return Probe::Unknown;
        };
        let address = match socket2::SockAddr::unix(path) {
            Ok(address) => address,
            Err(error) => {
                return if error.kind() == io::ErrorKind::NotFound {
                    Probe::Dead
                } else {
                    Probe::Unknown
                };
            }
        };
        if let Err(error) = socket.connect_timeout(&address, timeout) {
            return if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ) {
                Probe::Dead
            } else {
                Probe::Unknown
            };
        }
        let mut stream: std::os::unix::net::UnixStream = socket.into();
        if stream.set_read_timeout(Some(CONNECT_TIMEOUT)).is_err()
            || stream.set_write_timeout(Some(CONNECT_TIMEOUT)).is_err()
        {
            return Probe::Unknown;
        }
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            token: token.to_owned(),
            epoch,
            pid: std::process::id(),
            new_control: endpoint.clone(),
            new_token: "0".repeat(64),
            probe: true,
        };
        if write_message_blocking(&mut stream, &hello).is_err() {
            return Probe::Unknown;
        }
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        match read_message_blocking_with_timeout::<_, OldMessage>(&mut stream, deadline) {
            Ok(Some(OldMessage::Alive {
                token: actual_token,
                epoch: actual_epoch,
            })) if actual_token == token && actual_epoch == epoch => Probe::Alive,
            _ => Probe::Unknown,
        }
    }

    pub(crate) fn connection_matches_pid(_stream: &ControlStream, _pid: u32) -> bool {
        true
    }

    pub(crate) fn process_is_alive(pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        if pid == 0 {
            return false;
        }
        let Some(pid) = rustix::process::Pid::from_raw(pid) else {
            return false;
        };
        match rustix::process::test_kill_process(pid) {
            Ok(()) | Err(rustix::io::Errno::PERM) => true,
            Err(_) => false,
        }
    }

    pub(crate) fn try_clone_stream(stream: &StdControlStream) -> io::Result<StdControlStream> {
        stream.try_clone()
    }

    pub(crate) fn shutdown_stream(stream: &StdControlStream) {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    pub(crate) fn bind_public_listener(address: SocketAddr) -> io::Result<TcpListener> {
        let socket = Socket::new(
            Domain::for_address(address),
            Type::STREAM,
            Some(Protocol::TCP),
        )?;
        socket.set_reuse_address(true)?;
        let address: socket2::SockAddr = address.into();
        socket.bind(&address)?;
        socket.listen(1024)?;
        Ok(socket.into())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn cleanup_stale_control_files(state_dir: &Path, candidates: &[SocketAddr]) {
        use std::collections::HashSet;

        let uid = rustix::process::geteuid().as_raw();
        let Ok(entries) = fs::read_dir(state_dir) else {
            return;
        };
        let entries: Vec<_> = entries.flatten().collect();
        for entry in &entries {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(state) = serde_json::from_slice::<crate::state::StateFile>(&bytes) else {
                continue;
            };
            if candidates.contains(&state.public)
                || probe_control(
                    &state.control,
                    &state.token,
                    state.epoch,
                    state.pid,
                    CONNECT_TIMEOUT,
                ) != Probe::Dead
            {
                continue;
            }
            if crate::state::remove_stale_if_matches(&path, &state.token, state.epoch)
                .unwrap_or(false)
            {
                remove_stale_endpoint(&state.control, state_dir, &state.token);
            }
        }
        let mut referenced = HashSet::new();
        for entry in &entries {
            if entry.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            if let Ok(bytes) = fs::read(entry.path())
                && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(token) = value.get("token").and_then(|token| token.as_str())
                && token.is_ascii()
                && token.len() >= 16
            {
                referenced.insert(token[..16].to_owned());
            }
        }
        for entry in entries {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.uid() != uid {
                continue;
            }
            if name.len() >= 7
                && name.starts_with("s-")
                && Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("sock"))
            {
                if referenced.contains(&name[2..name.len().saturating_sub(5)]) {
                    continue;
                }
                let old = metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(300));
                if old
                    && metadata.file_type().is_socket()
                    && matches!(
                        std::os::unix::net::UnixStream::connect(&path),
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::NotFound
                                    | io::ErrorKind::ConnectionRefused
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::ConnectionAborted
                            )
                    )
                {
                    let _ = fs::remove_file(&path);
                }
            } else if name.starts_with(".tmp-")
                && metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(3600))
            {
                let _ = fs::remove_file(&path);
            }
        }
    }

    pub(crate) fn remove_stale_endpoint(endpoint: &ControlEndpoint, state_dir: &Path, token: &str) {
        let ControlEndpoint::Unix { path } = endpoint;
        let Some(suffix) = token.get(..16) else {
            return;
        };
        let expected = format!("s-{suffix}.sock");
        if path.parent() == Some(state_dir)
            && path.file_name().and_then(|name| name.to_str()) == Some(expected.as_str())
        {
            let _ = fs::remove_file(path);
        }
    }

    pub(crate) struct StateLock {
        file: File,
    }

    impl Drop for StateLock {
        fn drop(&mut self) {
            let _ = rustix::fs::flock(&self.file, FlockOperation::Unlock);
        }
    }

    pub(crate) fn lock_state_file(path: &Path) -> io::Result<StateLock> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        options.mode(0o600);
        let file = options.open(path)?;
        rustix::fs::flock(&file, FlockOperation::LockExclusive).map_err(io::Error::from)?;
        Ok(StateLock { file })
    }

    pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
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
        fs::{File, OpenOptions},
        io,
        mem::{MaybeUninit, size_of, zeroed},
        net::{Ipv4Addr, SocketAddr, TcpListener},
        os::windows::{
            ffi::OsStrExt as _,
            io::{AsRawHandle as _, AsRawSocket as _, FromRawSocket as _, OwnedSocket, RawSocket},
        },
        path::Path,
        ptr,
        time::{Duration, Instant},
    };

    use socket2::{Domain, Protocol, Socket, Type};
    use tokio::net::TcpListener as TokioTcpListener;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, HLOCAL, LocalFree},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
        },
        Networking::WinSock::{
            AF_INET, INVALID_SOCKET, SO_EXCLUSIVEADDRUSE, SOCKET, SOL_SOCKET,
            WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADuplicateSocketW,
            WSAPROTOCOL_INFOW, WSASocketW, setsockopt,
        },
        Security::Authorization::{
            EXPLICIT_ACCESS_W, GetNamedSecurityInfoW, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW,
            SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetLengthSid,
            GetTokenInformation, OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_OWNER,
            TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
        },
        Storage::FileSystem::{
            LOCKFILE_EXCLUSIVE_LOCK, LockFileEx, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            MoveFileExW, UnlockFileEx,
        },
        System::IO::OVERLAPPED,
        System::Threading::{
            GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };

    use super::{CONNECT_TIMEOUT, Probe};
    use crate::{
        protocol::{
            Hello, OldMessage, PROTOCOL_VERSION, hex_decode, hex_encode,
            read_message_blocking_with_timeout, write_message_blocking,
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
            let listener = bind_public_listener(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
            let address = listener.local_addr()?;
            listener.set_nonblocking(true)?;
            let inner = TokioTcpListener::from_std(listener)?;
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
        if stream.set_read_timeout(Some(duration)).is_err() {
            return false;
        }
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
                WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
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
        handoff_delay: Duration,
    ) -> io::Result<()> {
        let info = duplicate_socket(listener, peer_pid)?;
        let handoff_delay_ms = u64::try_from(handoff_delay.as_millis()).unwrap_or(u64::MAX);
        write_message_blocking(
            stream,
            &OldMessage::Listener {
                info: Some(hex_encode(&info)),
                handoff_delay_ms,
            },
        )
    }

    pub(crate) fn recv_listener(
        stream: &mut StdControlStream,
        deadline: Instant,
    ) -> io::Result<(TcpListener, Duration)> {
        match read_message_blocking_with_timeout::<_, OldMessage>(stream, deadline)? {
            Some(OldMessage::Listener {
                info: Some(info),
                handoff_delay_ms,
            }) => {
                let bytes = hex_decode(&info)?;
                Ok((
                    adopt_socket(&bytes)?,
                    Duration::from_millis(handoff_delay_ms),
                ))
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

    pub(crate) fn probe_control(
        endpoint: &ControlEndpoint,
        token: &str,
        epoch: u64,
        expected_pid: u32,
        timeout: Duration,
    ) -> Probe {
        let ControlEndpoint::Tcp { address } = endpoint;
        let mut stream = match std::net::TcpStream::connect_timeout(address, timeout) {
            Ok(stream) => stream,
            Err(error) => {
                return if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) || matches!(error.raw_os_error(), Some(10061 | 10054 | 10053))
                {
                    Probe::Dead
                } else {
                    Probe::Unknown
                };
            }
        };
        if stream.set_read_timeout(Some(CONNECT_TIMEOUT)).is_err()
            || stream.set_write_timeout(Some(CONNECT_TIMEOUT)).is_err()
        {
            return Probe::Unknown;
        }
        if !stream_matches_pid(&stream, expected_pid) {
            return Probe::Unknown;
        }
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            token: token.to_owned(),
            epoch,
            pid: std::process::id(),
            new_control: endpoint.clone(),
            new_token: "0".repeat(64),
            probe: true,
        };
        if write_message_blocking(&mut stream, &hello).is_err() {
            return Probe::Unknown;
        }
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        match read_message_blocking_with_timeout::<_, OldMessage>(&mut stream, deadline) {
            Ok(Some(OldMessage::Alive {
                token: actual_token,
                epoch: actual_epoch,
            })) if actual_token == token && actual_epoch == epoch => Probe::Alive,
            _ => Probe::Unknown,
        }
    }

    fn stream_matches_pid(stream: &std::net::TcpStream, expected_pid: u32) -> bool {
        let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) else {
            return false;
        };
        let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (local, peer) else {
            return false;
        };
        let Some(server_pid) = tcp_owner_pid(
            peer.ip().octets(),
            peer.port(),
            local.ip().octets(),
            local.port(),
        ) else {
            return false;
        };
        if server_pid != expected_pid {
            return false;
        }
        let Ok(current) = current_user_sid() else {
            return false;
        };
        process_user_sid(server_pid).is_ok_and(|sid| sid == current)
    }

    pub(crate) fn connection_matches_pid(stream: &ControlStream, pid: u32) -> bool {
        let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) else {
            return false;
        };
        let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (local, peer) else {
            return false;
        };
        let Some(server_pid) = tcp_owner_pid(
            peer.ip().octets(),
            peer.port(),
            local.ip().octets(),
            local.port(),
        ) else {
            return false;
        };
        if server_pid != pid {
            return false;
        }
        let Ok(current) = current_user_sid() else {
            return false;
        };
        process_user_sid(server_pid).is_ok_and(|sid| sid == current)
    }

    pub(crate) fn process_is_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return !matches!(io::Error::last_os_error().raw_os_error(), Some(87));
        }
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe {
            CloseHandle(handle);
        }
        ok == 0 || code == 259
    }

    fn token_user_sid(token: HANDLE) -> io::Result<Vec<u8>> {
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
        let sid = user.User.Sid;
        let length = unsafe { GetLengthSid(sid) } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.to_vec())
    }

    fn token_owner_sid(token: HANDLE) -> io::Result<Vec<u8>> {
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token, TokenOwner, ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenOwner,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let owner = unsafe { &*(buffer.as_ptr().cast::<TOKEN_OWNER>()) };
        let sid = owner.Owner;
        let length = unsafe { GetLengthSid(sid) } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.to_vec())
    }

    fn current_owner_sid() -> io::Result<Vec<u8>> {
        let mut token: HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = token_owner_sid(token);
        unsafe {
            CloseHandle(token);
        }
        result
    }

    fn process_user_sid(pid: u32) -> io::Result<Vec<u8>> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut token: HANDLE = ptr::null_mut();
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        let error = io::Error::last_os_error();
        unsafe {
            CloseHandle(process);
        }
        if ok == 0 {
            return Err(error);
        }
        let result = token_user_sid(token);
        unsafe {
            CloseHandle(token);
        }
        result
    }

    fn tcp_owner_pid(
        local_addr: [u8; 4],
        local_port: u16,
        remote_addr: [u8; 4],
        remote_port: u16,
    ) -> Option<u32> {
        let mut size = 0u32;
        let status = unsafe {
            GetExtendedTcpTable(
                ptr::null_mut(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        loop {
            let status = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    0,
                    u32::from(AF_INET),
                    TCP_TABLE_OWNER_PID_ALL,
                    0,
                )
            };
            if status == 0 {
                break;
            }
            if status == ERROR_INSUFFICIENT_BUFFER && size as usize > buffer.len() {
                buffer.resize(size as usize, 0);
                continue;
            }
            return None;
        }
        let count = unsafe { ptr::read_unaligned(buffer.as_ptr().cast::<u32>()) } as usize;
        let row_size = size_of::<MIB_TCPROW_OWNER_PID>();
        let base = size_of::<u32>();
        let local_addr = u32::from_ne_bytes(local_addr);
        let remote_addr = u32::from_ne_bytes(remote_addr);
        let local_port = local_port.to_be();
        let remote_port = remote_port.to_be();
        for index in 0..count {
            let offset = base.checked_add(index.checked_mul(row_size)?)?;
            if offset.checked_add(row_size)? > buffer.len() {
                break;
            }
            let row = unsafe {
                ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<MIB_TCPROW_OWNER_PID>())
            };
            if row.dwOwningPid != 0
                && row.dwState == MIB_TCP_STATE_ESTAB as u32
                && row.dwLocalAddr == local_addr
                && (row.dwLocalPort & 0xFFFF) as u16 == local_port
                && row.dwRemoteAddr == remote_addr
                && (row.dwRemotePort & 0xFFFF) as u16 == remote_port
            {
                return Some(row.dwOwningPid);
            }
        }
        None
    }

    pub(crate) fn state_dir_user_suffix() -> String {
        current_user_sid()
            .map(|sid| hex_encode(&sid))
            .unwrap_or_else(|_| "unknown".to_owned())
    }

    pub(crate) fn authenticated_peer_pid(stream: &ControlStream) -> Option<u32> {
        let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) else {
            return None;
        };
        let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (local, peer) else {
            return None;
        };
        let pid = tcp_owner_pid(
            peer.ip().octets(),
            peer.port(),
            local.ip().octets(),
            local.port(),
        )?;
        let current = current_user_sid().ok()?;
        let sid = process_user_sid(pid).ok()?;
        (sid == current).then_some(pid)
    }

    pub(crate) fn validate_peer_pid(authenticated: u32, claimed: u32) -> bool {
        authenticated != 0 && claimed != 0 && authenticated == claimed
    }

    pub(crate) fn try_clone_stream(stream: &StdControlStream) -> io::Result<StdControlStream> {
        stream.try_clone()
    }

    pub(crate) fn shutdown_stream(stream: &StdControlStream) {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    pub(crate) fn bind_public_listener(address: SocketAddr) -> io::Result<TcpListener> {
        let socket = Socket::new(
            Domain::for_address(address),
            Type::STREAM,
            Some(Protocol::TCP),
        )?;
        let exclusive: i32 = 1;
        let result = unsafe {
            setsockopt(
                socket.as_raw_socket() as SOCKET,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                ptr::from_ref(&exclusive).cast(),
                size_of::<i32>() as i32,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        let address: socket2::SockAddr = address.into();
        socket.bind(&address)?;
        socket.listen(1024)?;
        Ok(socket.into())
    }

    pub(crate) fn cleanup_stale_control_files(state_dir: &Path, candidates: &[SocketAddr]) {
        let Ok(entries) = std::fs::read_dir(state_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(Some(state)) = crate::state::read_state(&path) else {
                continue;
            };
            if candidates.contains(&state.public)
                || probe_control(
                    &state.control,
                    &state.token,
                    state.epoch,
                    state.pid,
                    CONNECT_TIMEOUT,
                ) != Probe::Dead
            {
                continue;
            }
            let _ = crate::state::remove_stale_if_matches(&path, &state.token, state.epoch);
        }
    }

    pub(crate) fn remove_stale_endpoint(
        _endpoint: &ControlEndpoint,
        _state_dir: &Path,
        _token: &str,
    ) {
    }

    pub(crate) fn secure_state_dir_children(dir: &Path) -> io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.file_type().is_file() {
                secure_private_path(&path)?;
            }
        }
        Ok(())
    }

    pub(crate) struct StateLock {
        file: File,
        overlapped: OVERLAPPED,
    }

    impl Drop for StateLock {
        fn drop(&mut self) {
            unsafe {
                UnlockFileEx(
                    self.file.as_raw_handle() as HANDLE,
                    0,
                    1,
                    0,
                    &mut self.overlapped,
                );
            }
        }
    }

    pub(crate) fn lock_state_file(path: &Path) -> io::Result<StateLock> {
        if path.exists() {
            secure_private_path(path)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;
        secure_private_path(path)?;
        let mut overlapped: OVERLAPPED = unsafe { zeroed() };
        let result = unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(StateLock { file, overlapped })
    }

    pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
        let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        let result = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    fn current_user_sid() -> io::Result<Vec<u8>> {
        let mut token: HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = token_user_sid(token);
        unsafe {
            CloseHandle(token);
        }
        result
    }

    fn is_reparse_point(path: &Path) -> bool {
        use std::os::windows::fs::MetadataExt as _;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        std::fs::symlink_metadata(path)
            .map(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
            .unwrap_or(true)
    }

    pub(crate) fn secure_private_path(path: &Path) -> io::Result<()> {
        if is_reparse_point(path) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "state path must not be a symlink or reparse point",
            ));
        }
        let sid = current_user_sid()?;
        let mut access: EXPLICIT_ACCESS_W = unsafe { zeroed() };
        access.grfAccessPermissions = 0x001F_01FF;
        access.grfAccessMode = SET_ACCESS;
        access.grfInheritance = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
        access.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        access.Trustee.TrusteeType = TRUSTEE_IS_USER;
        access.Trustee.ptstrName = sid.as_ptr().cast_mut().cast();
        let mut acl: *mut ACL = ptr::null_mut();
        let error = unsafe { SetEntriesInAclW(1, &access, ptr::null(), &mut acl) };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let path = wide(path);
        let error = unsafe {
            SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                acl,
                ptr::null(),
            )
        };
        if !acl.is_null() {
            unsafe {
                LocalFree(acl.cast::<std::ffi::c_void>() as HLOCAL);
            }
        }
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        Ok(())
    }

    pub(crate) fn validate_private_path(path: &Path) -> io::Result<()> {
        if is_reparse_point(path) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "state path must not be a symlink or reparse point",
            ));
        }
        let user_sid = current_user_sid()?;
        let owner_sid = current_owner_sid()?;
        let wide_path = wide(path);
        let mut owner: *mut std::ffi::c_void = ptr::null_mut();
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor: *mut std::ffi::c_void = ptr::null_mut();
        let info: OBJECT_SECURITY_INFORMATION =
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let error = unsafe {
            GetNamedSecurityInfoW(
                wide_path.as_ptr(),
                SE_FILE_OBJECT,
                info,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let result = (|| {
            if owner.is_null()
                || (unsafe { EqualSid(owner, user_sid.as_ptr().cast_mut().cast()) } == 0
                    && unsafe { EqualSid(owner, owner_sid.as_ptr().cast_mut().cast()) } == 0)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "state path is owned by another user",
                ));
            }
            if dacl.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "state path has no DACL",
                ));
            }
            let mut size: ACL_SIZE_INFORMATION = unsafe { zeroed() };
            if unsafe {
                GetAclInformation(
                    dacl,
                    (&mut size as *mut ACL_SIZE_INFORMATION).cast(),
                    size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            for index in 0..size.AceCount {
                let mut ace: *mut std::ffi::c_void = ptr::null_mut();
                if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                let header = unsafe { &*(ace.cast::<ACE_HEADER>()) };
                // ACCESS_ALLOWED_ACE_TYPE is 0.
                if header.AceType != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "state path DACL has an unexpected entry",
                    ));
                }
                let allowed = unsafe { &*(ace.cast::<ACCESS_ALLOWED_ACE>()) };
                let sid = (&allowed.SidStart as *const u32).cast_mut().cast();
                if unsafe { EqualSid(sid, user_sid.as_ptr().cast_mut().cast()) } == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "state path grants access to another user",
                    ));
                }
            }
            Ok(())
        })();
        if !descriptor.is_null() {
            unsafe {
                LocalFree(descriptor.cast::<std::ffi::c_void>() as HLOCAL);
            }
        }
        result
    }
}

#[cfg(not(any(unix, windows)))]
compile_error!("ruse-restart supports Unix and Windows targets");

pub(crate) use imp::*;
// Convenience alias for code that only needs to name the endpoint type.
#[allow(dead_code)]
pub(crate) type Endpoint = ControlEndpoint;

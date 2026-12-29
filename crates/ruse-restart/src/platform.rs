use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    Alive,
    Dead,
    Unknown,
}

pub(crate) fn is_stale_connection_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
    )
}

fn lock_file(file: &std::fs::File) -> std::io::Result<()> {
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "timed out waiting for the state lock",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

#[cfg(unix)]
pub(crate) fn cleanup_stale_control_files(state_dir: &Path) {
    cleanup_orphan_files(state_dir);
}

#[cfg(windows)]
pub(crate) fn cleanup_stale_control_files(_state_dir: &Path) {}

#[cfg(unix)]
mod imp {
    use std::{
        fs::{self, File, OpenOptions},
        io::{self, IoSlice, IoSliceMut, Read},
        mem::MaybeUninit,
        net::{SocketAddr, TcpListener},
        os::unix::{
            ffi::OsStrExt as _,
            fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
            io::AsFd as _,
            net::{UnixListener, UnixStream},
        },
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use rustix::{
        io::{FdFlags, fcntl_setfd},
        net::{
            RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
            SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
        },
    };
    use sha2::{Digest as _, Sha256};
    use socket2::{Domain, Protocol, Socket, Type};

    use super::{CONNECT_TIMEOUT, Probe};
    use crate::{
        protocol::{
            Hello, OldMessage, PROTOCOL_VERSION, encode_message, read_message, write_message,
        },
        state::{ControlEndpoint, hex_encode},
    };

    const CONTROL_SOCKET_PLACEHOLDER: &str = "s-0000000000000000.sock";

    fn control_socket_max_path() -> usize {
        if cfg!(target_os = "linux") { 107 } else { 103 }
    }

    fn control_socket_fits(state_dir: &Path) -> bool {
        state_dir
            .join(CONTROL_SOCKET_PLACEHOLDER)
            .as_os_str()
            .as_bytes()
            .len()
            <= control_socket_max_path()
    }

    fn state_dir_too_long(state_dir: &Path) -> io::Error {
        let socket = state_dir.join(CONTROL_SOCKET_PLACEHOLDER);
        let length = socket.as_os_str().as_bytes().len();
        let limit = control_socket_max_path();
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the state directory `{}` is too long for a Unix control socket path: `{}` is {length} bytes, over the {limit}-byte limit; set `.state_dir(...)` to a shorter path such as `/run/my-app`",
                state_dir.display(),
                socket.display(),
            ),
        )
    }

    pub(crate) fn validate_state_dir(state_dir: &Path) -> io::Result<()> {
        if control_socket_fits(state_dir) {
            Ok(())
        } else {
            Err(state_dir_too_long(state_dir))
        }
    }

    pub(crate) fn shorten_default_state_dir(candidate: PathBuf) -> PathBuf {
        short_state_dir_fallback(candidate, &std::env::temp_dir())
    }

    fn short_state_dir_fallback(candidate: PathBuf, temp_dir: &Path) -> PathBuf {
        if control_socket_fits(&candidate) {
            return candidate;
        }
        let digest = Sha256::digest(candidate.as_os_str().as_bytes());
        let suffix = hex_encode(&digest[..8]);
        let uid = rustix::process::geteuid().as_raw();
        let fallback = temp_dir.join(format!("ruse-{uid}-{suffix}"));
        if control_socket_fits(&fallback) {
            fallback
        } else {
            candidate
        }
    }

    pub(crate) type ControlStream = UnixStream;

    pub(crate) struct ControlListener {
        inner: UnixListener,
        path: PathBuf,
    }

    impl ControlListener {
        pub(crate) fn bind(state_dir: &Path, token: &str) -> io::Result<(Self, ControlEndpoint)> {
            validate_state_dir(state_dir)?;
            let suffix = &token[..token.len().min(16)];
            let path = state_dir.join(format!("s-{suffix}.sock"));
            let listener = UnixListener::bind(&path)?;
            if let Err(error) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .and_then(|()| listener.set_nonblocking(true))
            {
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

        pub(crate) fn accept(&self) -> io::Result<ControlStream> {
            let (stream, _) = self.inner.accept()?;
            stream.set_nonblocking(false)?;
            Ok(stream)
        }
    }

    impl Drop for ControlListener {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn connect_unix(path: &Path, timeout: Duration) -> io::Result<ControlStream> {
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        let address = socket2::SockAddr::unix(path)?;
        socket.connect_timeout(&address, timeout)?;
        Ok(socket.into())
    }

    pub(crate) fn connect(endpoint: &ControlEndpoint) -> io::Result<ControlStream> {
        let ControlEndpoint::Unix { path } = endpoint;
        connect_unix(path, CONNECT_TIMEOUT)
    }

    pub(crate) fn set_stream_timeouts(stream: &ControlStream, timeout: Duration) -> io::Result<()> {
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
    pub(crate) fn wait_for_peer(stream: &mut ControlStream, duration: Duration) -> bool {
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
        stream: &mut ControlStream,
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
        stream: &mut ControlStream,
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
    ) -> (Probe, Option<ControlStream>) {
        let ControlEndpoint::Unix { path } = endpoint;
        let mut stream = match connect_unix(path, timeout) {
            Ok(stream) => stream,
            Err(error) => {
                return if super::is_stale_connection_error(&error) {
                    (Probe::Dead, None)
                } else {
                    (Probe::Unknown, None)
                };
            }
        };
        if set_stream_timeouts(&stream, CONNECT_TIMEOUT).is_err() {
            return (Probe::Unknown, None);
        }
        let hello = Hello::Probe {
            protocol: PROTOCOL_VERSION,
            token: token.to_owned(),
            epoch,
            pid: std::process::id(),
        };
        if write_message(&mut stream, &hello).is_err() {
            return (Probe::Unknown, None);
        }
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        match read_message::<_, OldMessage>(&mut stream, deadline) {
            Ok(Some(OldMessage::Alive {
                token: actual_token,
                epoch: actual_epoch,
            })) if actual_token == token && actual_epoch == epoch => (Probe::Alive, Some(stream)),
            _ => (Probe::Unknown, None),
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

    pub(crate) fn try_clone_stream(stream: &ControlStream) -> io::Result<ControlStream> {
        stream.try_clone()
    }

    pub(crate) fn shutdown_stream(stream: &ControlStream) {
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

    pub(crate) fn cleanup_orphan_files(state_dir: &Path) {
        let uid = rustix::process::geteuid().as_raw();
        let Ok(entries) = fs::read_dir(state_dir) else {
            return;
        };
        for entry in entries.flatten() {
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
            let old = |seconds| {
                metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(seconds))
            };
            if name.len() >= 7
                && name.starts_with("s-")
                && Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("sock"))
            {
                if old(300)
                    && metadata.file_type().is_socket()
                    && matches!(
                        UnixStream::connect(&path),
                        Err(error) if super::is_stale_connection_error(&error)
                    )
                {
                    let _ = fs::remove_file(&path);
                }
            } else if name.starts_with(".tmp-") && old(3600) {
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

    pub(crate) fn lock_state_file(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        options.mode(0o600);
        let file = options.open(path)?;
        super::lock_file(&file)?;
        Ok(file)
    }

    pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn state_dir_of_length(len: usize) -> PathBuf {
            PathBuf::from("a".repeat(len))
        }

        #[test]
        fn socket_length_check_is_exact() {
            let max_dir = control_socket_max_path() - 1 - CONTROL_SOCKET_PLACEHOLDER.len();
            assert!(control_socket_fits(&state_dir_of_length(max_dir)));
            assert!(validate_state_dir(&state_dir_of_length(max_dir)).is_ok());
            let too_long = state_dir_of_length(max_dir + 1);
            assert!(!control_socket_fits(&too_long));
            let error = validate_state_dir(&too_long).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            let message = error.to_string();
            assert!(message.contains("too long"), "{message}");
            assert!(message.contains(".state_dir(...)"), "{message}");
            assert!(
                message.contains(&control_socket_max_path().to_string()),
                "{message}"
            );
        }

        #[test]
        fn short_default_is_preserved() {
            assert!(control_socket_fits(Path::new(
                "/run/user/1000/ruse-restart"
            )));
            assert_eq!(
                short_state_dir_fallback(
                    PathBuf::from("/run/user/1000/ruse-restart"),
                    Path::new("/tmp")
                ),
                PathBuf::from("/run/user/1000/ruse-restart")
            );
        }

        #[test]
        fn long_default_falls_back_to_deterministic_short_temp_dir() {
            let candidate = PathBuf::from("/very/long").join("a".repeat(200));
            let temp_dir = Path::new("/tmp");
            let fallback = short_state_dir_fallback(candidate.clone(), temp_dir);
            assert!(fallback.starts_with(temp_dir));
            assert!(control_socket_fits(&fallback));
            assert_eq!(fallback, short_state_dir_fallback(candidate, temp_dir));
            assert!(
                fallback
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name
                        .starts_with(&format!("ruse-{}-", rustix::process::geteuid().as_raw())))
            );
            let other = short_state_dir_fallback(
                PathBuf::from("/very/long").join("b".repeat(200)),
                temp_dir,
            );
            assert_ne!(fallback, other);
        }

        #[test]
        fn long_default_stays_put_when_temp_dir_is_also_too_long() {
            let candidate = PathBuf::from("/very/long").join("a".repeat(200));
            let fallback = short_state_dir_fallback(
                candidate.clone(),
                &PathBuf::from("/very/long").join("t".repeat(200)),
            );
            assert_eq!(fallback, candidate);
        }
    }
}
#[cfg(windows)]
mod imp {
    #![allow(unsafe_code)]

    use std::{
        fs::{File, OpenOptions},
        io,
        mem::{MaybeUninit, size_of, zeroed},
        net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
        os::windows::{
            ffi::OsStrExt as _,
            io::{AsRawSocket as _, FromRawSocket as _, OwnedSocket, RawSocket},
        },
        path::{Path, PathBuf},
        ptr,
        time::{Duration, Instant},
    };

    use socket2::{Domain, Protocol, Socket, Type};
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
            PROTECTED_DACL_SECURITY_INFORMATION, SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_QUERY,
            TokenOwner, TokenUser,
        },
        Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
        System::Threading::{
            GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };

    use super::{CONNECT_TIMEOUT, Probe};
    use crate::{
        protocol::{
            Hello, OldMessage, PROTOCOL_VERSION, hex_decode, hex_encode, read_message,
            write_message,
        },
        state::ControlEndpoint,
    };

    pub(crate) type ControlStream = TcpStream;

    pub(crate) struct ControlListener {
        inner: TcpListener,
    }

    impl ControlListener {
        pub(crate) fn bind(_state_dir: &Path, _token: &str) -> io::Result<(Self, ControlEndpoint)> {
            let listener = bind_public_listener(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
            let address = listener.local_addr()?;
            listener.set_nonblocking(true)?;
            Ok((Self { inner: listener }, ControlEndpoint::Tcp { address }))
        }

        pub(crate) fn accept(&self) -> io::Result<ControlStream> {
            let (stream, _) = self.inner.accept()?;
            stream.set_nonblocking(false)?;
            Ok(stream)
        }
    }

    pub(crate) fn connect(endpoint: &ControlEndpoint) -> io::Result<ControlStream> {
        let ControlEndpoint::Tcp { address } = endpoint;
        TcpStream::connect_timeout(address, CONNECT_TIMEOUT).map_err(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out connecting to the active process",
                )
            } else {
                error
            }
        })
    }

    pub(crate) fn set_stream_timeouts(stream: &ControlStream, timeout: Duration) -> io::Result<()> {
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))
    }

    pub(crate) fn wait_for_peer(stream: &mut ControlStream, duration: Duration) -> bool {
        if duration.is_zero() {
            return true;
        }
        if stream.set_read_timeout(Some(duration)).is_err() {
            return false;
        }
        let mut byte = [0u8; 1];
        matches!(
            io::Read::read(stream, &mut byte),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                )
        )
    }

    fn socket_handle(raw: RawSocket) -> io::Result<SOCKET> {
        SOCKET::try_from(raw).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket handle does not fit in SOCKET",
            )
        })
    }

    fn duplicate_socket(listener: &TcpListener, peer_pid: u32) -> io::Result<Vec<u8>> {
        let mut info = MaybeUninit::<WSAPROTOCOL_INFOW>::zeroed();
        let result = unsafe {
            WSADuplicateSocketW(
                socket_handle(listener.as_raw_socket())?,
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
                &raw const info,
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
        stream: &mut ControlStream,
        listener: &TcpListener,
        peer_pid: u32,
        handoff_delay: Duration,
    ) -> io::Result<()> {
        let info = duplicate_socket(listener, peer_pid)?;
        let handoff_delay_ms = u64::try_from(handoff_delay.as_millis()).unwrap_or(u64::MAX);
        write_message(
            stream,
            &OldMessage::Listener {
                info: Some(hex_encode(&info)),
                handoff_delay_ms,
            },
        )
    }

    pub(crate) fn recv_listener(
        stream: &mut ControlStream,
        deadline: Instant,
    ) -> io::Result<(TcpListener, Duration)> {
        match read_message::<_, OldMessage>(stream, deadline)? {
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
    ) -> (Probe, Option<ControlStream>) {
        let ControlEndpoint::Tcp { address } = endpoint;
        let mut stream = match TcpStream::connect_timeout(address, timeout) {
            Ok(stream) => stream,
            Err(error) => {
                return if super::is_stale_connection_error(&error)
                    || matches!(error.raw_os_error(), Some(10061 | 10054 | 10053))
                {
                    (Probe::Dead, None)
                } else {
                    (Probe::Unknown, None)
                };
            }
        };
        if set_stream_timeouts(&stream, CONNECT_TIMEOUT).is_err() {
            return (Probe::Unknown, None);
        }
        if connection_owner(&stream) != Some(expected_pid) {
            return (Probe::Unknown, None);
        }
        let hello = Hello::Probe {
            protocol: PROTOCOL_VERSION,
            token: token.to_owned(),
            epoch,
            pid: std::process::id(),
        };
        if write_message(&mut stream, &hello).is_err() {
            return (Probe::Unknown, None);
        }
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        match read_message::<_, OldMessage>(&mut stream, deadline) {
            Ok(Some(OldMessage::Alive {
                token: actual_token,
                epoch: actual_epoch,
            })) if actual_token == token && actual_epoch == epoch => (Probe::Alive, Some(stream)),
            _ => (Probe::Unknown, None),
        }
    }

    fn connection_owner(stream: &ControlStream) -> Option<u32> {
        let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr()) else {
            return None;
        };
        let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (local, peer) else {
            return None;
        };
        let remote_pid = tcp_owner_pid(
            peer.ip().octets(),
            peer.port(),
            local.ip().octets(),
            local.port(),
        )?;
        let current = current_user_sid().ok()?;
        (process_user_sid(remote_pid).ok()? == current).then_some(remote_pid)
    }

    pub(crate) fn connection_matches_pid(stream: &ControlStream, pid: u32) -> bool {
        connection_owner(stream) == Some(pid)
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
        let ok = unsafe { GetExitCodeProcess(handle, &raw mut code) };
        unsafe {
            CloseHandle(handle);
        }
        ok == 0 || code == 259
    }

    fn token_sid(token: HANDLE, owner: bool) -> io::Result<Vec<u8>> {
        let class = if owner { TokenOwner } else { TokenUser };
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token, class, ptr::null_mut(), 0, &raw mut needed);
        }
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = unsafe {
            GetTokenInformation(
                token,
                class,
                buffer.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // Both TOKEN_USER and TOKEN_OWNER start with the SID pointer.
        let sid = unsafe { ptr::read_unaligned(buffer.as_ptr().cast::<*mut std::ffi::c_void>()) };
        let length = unsafe { GetLengthSid(sid) } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), length) }.to_vec())
    }

    fn process_user_sid(pid: u32) -> io::Result<Vec<u8>> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut token: HANDLE = ptr::null_mut();
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) };
        let error = io::Error::last_os_error();
        unsafe {
            CloseHandle(process);
        }
        if ok == 0 {
            return Err(error);
        }
        let result = token_sid(token, false);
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
                &raw mut size,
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
                    &raw mut size,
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
        current_user_sid().map_or_else(|_| "unknown".to_owned(), |sid| hex_encode(&sid))
    }

    pub(crate) fn validate_state_dir(_state_dir: &Path) -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn shorten_default_state_dir(candidate: PathBuf) -> PathBuf {
        candidate
    }

    pub(crate) fn authenticated_peer_pid(stream: &ControlStream) -> Option<u32> {
        connection_owner(stream)
    }

    pub(crate) fn validate_peer_pid(authenticated: u32, claimed: u32) -> bool {
        authenticated != 0 && claimed != 0 && authenticated == claimed
    }

    pub(crate) fn try_clone_stream(stream: &ControlStream) -> io::Result<ControlStream> {
        stream.try_clone()
    }

    pub(crate) fn shutdown_stream(stream: &ControlStream) {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    pub(crate) fn bind_public_listener(address: SocketAddr) -> io::Result<TcpListener> {
        let socket = Socket::new(
            Domain::for_address(address),
            Type::STREAM,
            Some(Protocol::TCP),
        )?;
        let exclusive: i32 = 1;
        let handle = socket_handle(socket.as_raw_socket())?;
        let length = i32::try_from(size_of::<i32>()).expect("i32 size fits in i32");
        let result = unsafe {
            setsockopt(
                handle,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                ptr::from_ref(&exclusive).cast(),
                length,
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

    pub(crate) fn remove_stale_endpoint(
        _endpoint: &ControlEndpoint,
        _state_dir: &Path,
        _token: &str,
    ) {
    }

    pub(crate) fn ensure_private_path(path: &Path) -> io::Result<()> {
        if validate_private_path(path).is_ok() {
            return Ok(());
        }
        secure_private_path(path)?;
        validate_private_path(path)
    }

    pub(crate) fn lock_state_file(path: &Path) -> io::Result<File> {
        if path.exists() {
            ensure_private_path(path)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        ensure_private_path(path)?;
        super::lock_file(&file)?;
        Ok(file)
    }

    pub(crate) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (wide(from), wide(to));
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

    fn current_sid(owner: bool) -> io::Result<Vec<u8>> {
        let mut token: HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = token_sid(token, owner);
        unsafe {
            CloseHandle(token);
        }
        result
    }

    fn current_user_sid() -> io::Result<Vec<u8>> {
        current_sid(false)
    }

    fn current_owner_sid() -> io::Result<Vec<u8>> {
        current_sid(true)
    }

    fn is_reparse_point(path: &Path) -> bool {
        use std::os::windows::fs::MetadataExt as _;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        std::fs::symlink_metadata(path).map_or(true, |metadata| {
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        })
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
        let error = unsafe { SetEntriesInAclW(1, &raw const access, ptr::null(), &raw mut acl) };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error.cast_signed()));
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
            return Err(io::Error::from_raw_os_error(error.cast_signed()));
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
                &raw mut owner,
                ptr::null_mut(),
                &raw mut dacl,
                ptr::null_mut(),
                &raw mut descriptor,
            )
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error.cast_signed()));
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
                    (&raw mut size).cast(),
                    u32::try_from(size_of::<ACL_SIZE_INFORMATION>()).expect("ACL size fits in u32"),
                    AclSizeInformation,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            for index in 0..size.AceCount {
                let mut ace: *mut std::ffi::c_void = ptr::null_mut();
                if unsafe { GetAce(dacl, index, &raw mut ace) } == 0 {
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
                let sid = (&raw const allowed.SidStart).cast_mut().cast();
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

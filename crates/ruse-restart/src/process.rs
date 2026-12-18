use std::{
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, TryLockError},
    time::Duration,
};

use ruse::Router;
use ruse_hyper::{DrainOptions, ServeError, UpgradeDrain};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{
    io::BufReader,
    net::{TcpListener, ToSocketAddrs, lookup_host},
    sync::watch,
    task::JoinHandle,
    time::{Instant, sleep, sleep_until},
};

use crate::{
    Config, RestartError, WebSocketDrain,
    platform::{self, ControlListener, ControlStream, StdControlStream},
    protocol::{
        Hello, NewMessage, OldMessage, PROTOCOL_VERSION, read_message, write_message,
        write_message_blocking,
    },
    state::{self, StateFile, StateGuard},
};

const HANDOFF_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Registers this Ruse app with the active build for `address`, or becomes the
/// active build if none is running.
///
/// `address` is the public listen address. The active process owns the public
/// listener and leaves a discovery file for replacements; a new process that
/// finds it receives a duplicate of the listening socket directly from the
/// active process. No supervisor process is needed.
///
/// The router is validated before anything else. If a replacement fails before
/// it is ready, the active process keeps serving. Once ready, both processes
/// serve from the same listening socket during the handoff delay; if the new
/// process crashes in that window, the old process remains active and keeps
/// serving. After the delay the old process drains and exits when its
/// connections finish.
///
/// ```no_run
/// # use ruse::Router;
/// # async fn router() -> Router { Router::new() }
/// # async fn run() {
/// ruse_restart::serve("0.0.0.0:3000", router().await).await.unwrap();
/// # }
/// ```
///
/// # Errors
///
/// Returns [`RestartError::Validation`] if the router is invalid,
/// [`RestartError::Io`] if binding or connecting fails,
/// [`RestartError::State`] if the discovery file is unsafe or invalid, and
/// [`RestartError::Protocol`] if a handoff fails.
pub async fn serve<A>(address: A, router: Router) -> Result<(), RestartError>
where
    A: ToSocketAddrs,
{
    serve_with(address, router, Config::default()).await
}

/// Like [`serve`], with a custom [`Config`].
///
/// # Errors
///
/// Same as [`serve`].
pub async fn serve_with<A>(address: A, router: Router, config: Config) -> Result<(), RestartError>
where
    A: ToSocketAddrs,
{
    router.validate()?;
    let candidates: Vec<SocketAddr> = lookup_host(address).await?.collect();
    if candidates.is_empty() {
        return Err(RestartError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "address did not resolve",
        )));
    }
    let state_dir = config.state_dir_path();
    state::prepare_state_dir(&state_dir)?;
    let mut router = Some(router);

    for attempt in 0..3 {
        if let Some(active) = find_active(&state_dir, &candidates).await? {
            let router = router.take().expect("router is only used once");
            return take_over(active, router, config, state_dir).await;
        }
        match bind_public(&candidates) {
            Ok((listener, clone, public)) => {
                let router = router.take().expect("router is only used once");
                return start_fresh(listener, clone, public, router, config, state_dir).await;
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse && attempt < 2 => {
                sleep(Duration::from_millis(25)).await;
            }
            Err(error) => return Err(RestartError::Io(error)),
        }
    }
    Err(RestartError::Io(io::Error::new(
        io::ErrorKind::AddrInUse,
        "the public address remained in use",
    )))
}

struct ActiveProcess {
    state: StateFile,
    path: PathBuf,
    stream: ControlStream,
}

async fn find_active(
    state_dir: &Path,
    candidates: &[SocketAddr],
) -> Result<Option<ActiveProcess>, RestartError> {
    for &address in candidates {
        let path = state::state_path(state_dir, address);
        let state = match state::read_state(&path) {
            Ok(Some(state)) => state,
            Ok(None) => continue,
            Err(error) => {
                return Err(RestartError::State(format!(
                    "could not read discovery file {}: {error}",
                    path.display()
                )));
            }
        };
        validate_state(&state, address, state_dir)?;
        match platform::connect(&state.control).await {
            Ok(stream) => {
                return Ok(Some(ActiveProcess {
                    state,
                    path,
                    stream,
                }));
            }
            Err(error) if is_stale_connection_error(&error) => {
                state::remove_if_token(&path, &state.token);
            }
            Err(error) => return Err(RestartError::Io(error)),
        }
    }
    Ok(None)
}

fn validate_state(
    state: &StateFile,
    address: SocketAddr,
    state_dir: &Path,
) -> Result<(), RestartError> {
    if state.protocol != PROTOCOL_VERSION {
        return Err(RestartError::Protocol(format!(
            "the active process speaks protocol {}, expected {PROTOCOL_VERSION}",
            state.protocol
        )));
    }
    if state.public != address {
        return Err(RestartError::State(
            "discovery file public address does not match".into(),
        ));
    }
    if state.token.len() != 64 || !state.token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(RestartError::State(
            "discovery file has an invalid token".into(),
        ));
    }
    if !platform::validate_endpoint(&state.control, state_dir) {
        return Err(RestartError::State(
            "discovery file has an invalid control endpoint".into(),
        ));
    }
    Ok(())
}

fn is_stale_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

fn bind_public(
    candidates: &[SocketAddr],
) -> io::Result<(std::net::TcpListener, std::net::TcpListener, SocketAddr)> {
    let mut last_error = None;
    for &address in candidates {
        match bind_public_address(address) {
            Ok(listener) => {
                let clone = listener.try_clone()?;
                let actual = listener.local_addr()?;
                return Ok((listener, clone, actual));
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "address did not resolve")))
}

fn bind_public_address(address: SocketAddr) -> io::Result<std::net::TcpListener> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    let address: socket2::SockAddr = address.into();
    socket.bind(&address)?;
    socket.listen(1024)?;
    Ok(socket.into())
}

fn to_tokio_listener(listener: std::net::TcpListener) -> io::Result<TcpListener> {
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}

fn drain_options(config: &Config) -> DrainOptions {
    let upgrades = match config.websocket_drain {
        None => UpgradeDrain::Timeout(config.drain_timeout),
        Some(WebSocketDrain::Immediate) => UpgradeDrain::Immediate,
        Some(WebSocketDrain::Timeout(timeout)) => UpgradeDrain::Timeout(timeout),
        Some(WebSocketDrain::UntilClosed) => UpgradeDrain::Wait,
    };
    DrainOptions::new()
        .upgrades(upgrades)
        .connection_timeout(config.drain_timeout)
}

async fn shutdown_signal(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|&shutting_down| shutting_down).await;
}

async fn start_fresh(
    listener: std::net::TcpListener,
    clone: std::net::TcpListener,
    public: SocketAddr,
    router: Router,
    config: Config,
    state_dir: PathBuf,
) -> Result<(), RestartError> {
    let token = state::generate_token()?;
    let (control_listener, control_endpoint) = ControlListener::bind(&state_dir, &token).await?;
    let state = StateFile {
        protocol: PROTOCOL_VERSION,
        public,
        control: control_endpoint,
        token,
    };
    let path = state::state_path(&state_dir, public);
    let state_guard = state::write_state(&path, &state)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let listener = to_tokio_listener(listener)?;
    let server = ruse_hyper::serve_with_graceful_shutdown_options(
        listener,
        router,
        shutdown_signal(shutdown_rx),
        drain_options(&config),
    );
    tokio::pin!(server);
    drive_active(
        server.as_mut(),
        clone,
        control_listener,
        state,
        path,
        state_guard,
        shutdown_tx,
        config,
    )
    .await
}

async fn take_over(
    active: ActiveProcess,
    router: Router,
    config: Config,
    state_dir: PathBuf,
) -> Result<(), RestartError> {
    let new_token = state::generate_token()?;
    let (control_listener, control_endpoint) =
        ControlListener::bind(&state_dir, &new_token).await?;
    let new_state = StateFile {
        protocol: PROTOCOL_VERSION,
        public: active.state.public,
        control: control_endpoint,
        token: new_token,
    };

    let stream = platform::into_std(active.stream)?;
    let hello = Hello {
        protocol: PROTOCOL_VERSION,
        token: active.state.token,
        pid: std::process::id(),
    };
    let (listener, stream) = tokio::task::spawn_blocking(
        move || -> io::Result<(std::net::TcpListener, StdControlStream)> {
            let mut stream = stream;
            platform::set_stream_timeouts(&stream, platform::CONTROL_TIMEOUT)?;
            write_message_blocking(&mut stream, &hello)?;
            let listener = platform::recv_listener(&mut stream)?;
            Ok((listener, stream))
        },
    )
    .await
    .map_err(|error| RestartError::Io(io::Error::other(error)))??;

    let public_clone = listener.try_clone()?;
    let listener = to_tokio_listener(listener)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server = ruse_hyper::serve_with_graceful_shutdown_options(
        listener,
        router,
        shutdown_signal(shutdown_rx),
        drain_options(&config),
    );
    tokio::pin!(server);

    let stream = platform::from_std(stream)?;
    let mut reader = BufReader::new(stream);
    write_message(reader.get_mut(), &NewMessage::Ready)
        .await
        .map_err(RestartError::Io)?;

    let mut deadline = Box::pin(sleep_until(Instant::now() + HANDOFF_WAIT_TIMEOUT));
    tokio::select! {
        result = &mut server => return result.map_err(RestartError::from),
        () = &mut deadline => {
            return Err(RestartError::Protocol(
                "timed out waiting for the handoff commit".into(),
            ));
        }
        message = read_message::<_, OldMessage>(&mut reader) => match message {
            Ok(Some(OldMessage::Commit)) => {}
            Ok(Some(OldMessage::Rejected { reason })) => {
                return Err(RestartError::Protocol(reason));
            }
            Ok(Some(OldMessage::Listener { .. })) => {
                return Err(RestartError::Protocol(
                    "unexpected listener message during handoff".into(),
                ));
            }
            Ok(None) => {
                return Err(RestartError::Protocol(
                    "the active process closed the control connection".into(),
                ));
            }
            Err(error) => return Err(RestartError::Io(error)),
        },
    }

    let state_guard = state::write_state(&active.path, &new_state)?;
    if let Err(error) = write_message(reader.get_mut(), &NewMessage::Committed).await {
        drop(state_guard);
        return Err(RestartError::Io(error));
    }
    drop(reader);

    drive_active(
        server.as_mut(),
        public_clone,
        control_listener,
        new_state,
        active.path,
        state_guard,
        shutdown_tx,
        config,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn drive_active<F>(
    server: Pin<&mut F>,
    public_clone: std::net::TcpListener,
    control_listener: ControlListener,
    state: StateFile,
    state_path: PathBuf,
    state_guard: StateGuard,
    shutdown_tx: watch::Sender<bool>,
    config: Config,
) -> Result<(), RestartError>
where
    F: Future<Output = Result<(), ServeError>>,
{
    let shared = Arc::new(ControlShared {
        public_listener: public_clone,
        state_path,
        state,
        shutdown: shutdown_tx.clone(),
        handoff: Mutex::new(()),
        handoff_delay: config.handoff_delay,
    });
    let control_task = tokio::spawn(control_accept_loop(Arc::clone(&shared), control_listener));
    drop(shared);

    let _abort = AbortOnDrop(control_task);

    let result = server.await;
    let _ = shutdown_tx.send_replace(true);
    result?;
    drop(state_guard);
    Ok(())
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct ControlShared {
    public_listener: std::net::TcpListener,
    state_path: PathBuf,
    state: StateFile,
    shutdown: watch::Sender<bool>,
    handoff: Mutex<()>,
    handoff_delay: Duration,
}

async fn control_accept_loop(shared: Arc<ControlShared>, listener: ControlListener) {
    let mut shutdown = shared.shutdown.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    let shared = Arc::clone(&shared);
                    tokio::task::spawn_blocking(move || handle_handoff(&shared, stream));
                }
                Err(error) if is_connection_error(&error) => {}
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
        }
    }
}

fn handle_handoff(shared: &ControlShared, stream: ControlStream) {
    let Ok(mut stream) = platform::into_std(stream) else {
        return;
    };
    if platform::set_stream_timeouts(&stream, platform::CONTROL_TIMEOUT).is_err() {
        return;
    }
    let _guard = match shared.handoff.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => {
            let _ = write_message_blocking(
                &mut stream,
                &OldMessage::Rejected {
                    reason: "another handoff is already in progress".into(),
                },
            );
            return;
        }
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };

    let Ok(Some(hello)) = crate::protocol::read_message_blocking::<_, Hello>(&mut stream) else {
        return;
    };
    if hello.protocol != PROTOCOL_VERSION || hello.token != shared.state.token {
        return;
    }
    if platform::send_listener(&mut stream, &shared.public_listener, hello.pid).is_err() {
        return;
    }
    match crate::protocol::read_message_blocking::<_, NewMessage>(&mut stream) {
        Ok(Some(NewMessage::Ready)) => {}
        _ => return,
    }
    if !shared.handoff_delay.is_zero() {
        if !platform::wait_for_peer(&mut stream, shared.handoff_delay) {
            return;
        }
        if platform::set_stream_timeouts(&stream, platform::CONTROL_TIMEOUT).is_err() {
            return;
        }
    }
    if write_message_blocking(&mut stream, &OldMessage::Commit).is_err() {
        return;
    }
    match crate::protocol::read_message_blocking::<_, NewMessage>(&mut stream) {
        Ok(Some(NewMessage::Committed)) => {
            let _ = shared.shutdown.send_replace(true);
        }
        _ => {
            // The replacement may have written its discovery file before
            // failing; put the old process's discovery file back.
            let _ = state::write_state_file(&shared.state_path, &shared.state);
        }
    }
}

fn is_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
    )
}

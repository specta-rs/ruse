use std::{
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant as StdInstant},
};

use ruse::Router;
use ruse_hyper::{DrainOptions, ServeError, UpgradeDrain};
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
        Hello, NewMessage, OldMessage, PROTOCOL_VERSION, read_message, read_message_blocking_until,
        write_message, write_message_blocking,
    },
    state::{self, StateFile, StateGuard},
};

const HANDOFF_WAIT_MARGIN: Duration = Duration::from_secs(30);
const MAX_HANDOFF_HANDLERS: usize = 4;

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
    platform::cleanup_stale_control_files(&state_dir);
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
                if state::remove_if_token(&path, &state.token) {
                    let _ = platform::remove_control_endpoint(&state.control, state_dir);
                }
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
        match platform::bind_public_listener(address) {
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

#[allow(clippy::too_many_lines)]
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
    let old_state = active.state.clone();
    let state_path = active.path.clone();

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

    let wait = config.handoff_delay.saturating_add(HANDOFF_WAIT_MARGIN);
    let mut deadline = Box::pin(sleep_until(Instant::now() + wait));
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
            Ok(Some(OldMessage::Listener { .. } | OldMessage::Final)) => {
                return Err(RestartError::Protocol(
                    "unexpected message during handoff".into(),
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

    let state_guard = match state::write_state(&state_path, &new_state) {
        Ok(guard) => guard,
        Err(error) => return Err(RestartError::Io(error)),
    };
    if let Err(error) = write_message(reader.get_mut(), &NewMessage::Committed).await {
        drop(state_guard);
        let _ = state::write_state_file(&state_path, &old_state);
        return Err(RestartError::Io(error));
    }

    let mut finalize = Box::pin(sleep_until(Instant::now() + platform::CONTROL_TIMEOUT));
    let final_result = tokio::select! {
        result = &mut server => match result {
            Err(error) => Err(RestartError::from(error)),
            Ok(()) => Err(RestartError::Protocol(
                "server stopped during handoff".into(),
            )),
        },
        () = &mut finalize => Err(RestartError::Protocol(
            "timed out waiting for handoff finalization".into(),
        )),
        message = read_message::<_, OldMessage>(&mut reader) => match message {
            Ok(Some(OldMessage::Final)) => Ok(()),
            Ok(Some(OldMessage::Rejected { reason })) => {
                Err(RestartError::Protocol(reason))
            }
            Ok(Some(OldMessage::Listener { .. } | OldMessage::Commit)) => {
                Err(RestartError::Protocol(
                    "unexpected message during handoff finalization".into(),
                ))
            }
            Ok(None) => Err(RestartError::Protocol(
                "the active process closed the control connection".into(),
            )),
            Err(error) => Err(RestartError::Io(error)),
        },
    };
    if let Err(error) = final_result {
        drop(state_guard);
        let _ = state::write_state_file(&state_path, &old_state);
        return Err(error);
    }
    drop(reader);

    drive_active(
        server.as_mut(),
        public_clone,
        control_listener,
        new_state,
        state_path,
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
        public_listener: Mutex::new(Some(public_clone)),
        state_path,
        state,
        shutdown: shutdown_tx.clone(),
        handoff: Mutex::new(HandoffState::Idle),
        handoff_delay: config.handoff_delay,
        handlers: AtomicUsize::new(0),
    });
    let control_task = tokio::spawn(control_accept_loop(Arc::clone(&shared), control_listener));
    let _abort = AbortOnDrop(control_task);

    let result = server.await;
    let _ = shutdown_tx.send_replace(true);
    take_public_listener(&shared);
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

struct HandlerGuard {
    shared: Arc<ControlShared>,
}

impl Drop for HandlerGuard {
    fn drop(&mut self) {
        self.shared.handlers.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandoffState {
    Idle,
    InProgress,
    Committed,
}

struct ControlShared {
    public_listener: Mutex<Option<std::net::TcpListener>>,
    state_path: PathBuf,
    state: StateFile,
    shutdown: watch::Sender<bool>,
    handoff: Mutex<HandoffState>,
    handoff_delay: Duration,
    handlers: AtomicUsize,
}

fn lock_public_listener(shared: &ControlShared) -> MutexGuard<'_, Option<std::net::TcpListener>> {
    shared
        .public_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn take_public_listener(shared: &ControlShared) {
    let _ = lock_public_listener(shared).take();
}

async fn control_accept_loop(shared: Arc<ControlShared>, listener: ControlListener) {
    let mut shutdown = shared.shutdown.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => match accepted {
                Ok(stream) => {
                    if *shared.shutdown.borrow() {
                        drop(stream);
                        break;
                    }
                    if shared
                        .handlers
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                            (count < MAX_HANDOFF_HANDLERS).then_some(count + 1)
                        })
                        .is_err()
                    {
                        drop(stream);
                        continue;
                    }
                    let guard = HandlerGuard {
                        shared: Arc::clone(&shared),
                    };
                    let thread_shared = Arc::clone(&shared);
                    let _ = std::thread::Builder::new()
                        .name("ruse-restart-handoff".into())
                        .spawn(move || {
                            let _guard = guard;
                            handle_handoff(&thread_shared, stream);
                        });
                }
                Err(error) if is_connection_error(&error) => {}
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
        }
    }
    take_public_listener(&shared);
}

fn reject_handoff(stream: &mut StdControlStream, reason: &str) {
    let _ = write_message_blocking(
        stream,
        &OldMessage::Rejected {
            reason: reason.into(),
        },
    );
}

fn restore_state(shared: &ControlShared) {
    let _ = state::write_state_file(&shared.state_path, &shared.state);
}

fn handle_handoff(shared: &ControlShared, stream: ControlStream) {
    let Ok(mut stream) = platform::into_std(stream) else {
        return;
    };
    if platform::set_stream_timeouts(&stream, platform::CONTROL_TIMEOUT).is_err() {
        return;
    }
    let hello_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    let Ok(Some(hello)) = read_message_blocking_until::<_, Hello>(&mut stream, hello_deadline)
    else {
        return;
    };
    if hello.protocol != PROTOCOL_VERSION || hello.token != shared.state.token {
        return;
    }
    if *shared.shutdown.borrow() {
        reject_handoff(&mut stream, "the active process is shutting down");
        return;
    }

    let mut state = match shared.handoff.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => {
            reject_handoff(&mut stream, "another handoff is already in progress");
            return;
        }
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    if *state != HandoffState::Idle || *shared.shutdown.borrow() {
        reject_handoff(&mut stream, "another handoff is already in progress");
        return;
    }
    *state = HandoffState::InProgress;
    let committed = perform_handoff(shared, &mut stream, hello.pid).is_ok();
    if committed {
        *state = HandoffState::Committed;
        take_public_listener(shared);
        let _ = shared.shutdown.send_replace(true);
    } else {
        *state = HandoffState::Idle;
    }
}

fn perform_handoff(
    shared: &ControlShared,
    stream: &mut StdControlStream,
    peer_pid: u32,
) -> Result<(), ()> {
    let send_result = {
        let listener = lock_public_listener(shared);
        match listener.as_ref() {
            Some(listener) => platform::send_listener(stream, listener, peer_pid),
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "listener is no longer available",
            )),
        }
    };
    send_result.map_err(|_| ())?;

    let ready_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    match read_message_blocking_until::<_, NewMessage>(stream, ready_deadline) {
        Ok(Some(NewMessage::Ready)) => {}
        _ => return Err(()),
    }
    if *shared.shutdown.borrow() {
        return Err(());
    }
    if !shared.handoff_delay.is_zero() {
        if !platform::wait_for_peer(stream, shared.handoff_delay) {
            return Err(());
        }
        if platform::set_stream_timeouts(stream, platform::CONTROL_TIMEOUT).is_err() {
            return Err(());
        }
    }
    if *shared.shutdown.borrow() {
        return Err(());
    }
    if write_message_blocking(stream, &OldMessage::Commit).is_err() {
        return Err(());
    }
    let committed_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    if !matches!(
        read_message_blocking_until::<_, NewMessage>(stream, committed_deadline),
        Ok(Some(NewMessage::Committed))
    ) {
        restore_state(shared);
        return Err(());
    }
    if *shared.shutdown.borrow() {
        restore_state(shared);
        return Err(());
    }
    if write_message_blocking(stream, &OldMessage::Final).is_err() {
        restore_state(shared);
        return Err(());
    }
    Ok(())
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

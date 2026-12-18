use std::{
    collections::HashMap,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant as StdInstant},
};

use ruse::Router;
use ruse_hyper::{DrainOptions, ServeError, UpgradeDrain};
use tokio::{
    io::BufReader,
    net::{TcpListener, ToSocketAddrs, lookup_host},
    sync::watch,
    time::{Instant, sleep, sleep_until},
};

use crate::{
    Config, RestartError, WebSocketDrain,
    platform::{self, ControlListener, ControlStream, StdControlStream},
    protocol::{
        Hello, NewMessage, OldMessage, PROTOCOL_VERSION, read_message, read_message_blocking_until,
        write_message, write_message_blocking,
    },
    state::{self, StateFile},
};

const HANDOFF_WAIT_MARGIN: Duration = Duration::from_secs(30);
const STARTUP_RETRY_TIMEOUT: Duration = Duration::from_secs(15);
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
/// serving. If the old process dies before the handoff commits, the new process
/// takes ownership of the listener and discovery file. After the delay the old
/// process drains and exits when its connections finish.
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
    let prepare_dir = state_dir.clone();
    state_task(move || {
        state::prepare_state_dir(&prepare_dir)?;
        platform::cleanup_stale_control_files(&prepare_dir);
        Ok(())
    })
    .await?;

    let mut router = Some(router);
    let deadline = Instant::now() + STARTUP_RETRY_TIMEOUT;
    loop {
        if let Some(active) = find_active(&state_dir, &candidates).await? {
            let router = router.take().expect("router is only used once");
            return take_over(active, router, config, state_dir).await;
        }
        match bind_public(&candidates) {
            Ok((listener, clone, public)) => {
                let router = router.take().expect("router is only used once");
                return start_fresh(listener, clone, public, router, config, state_dir).await;
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                if Instant::now() >= deadline {
                    return Err(RestartError::Io(error));
                }
                sleep(Duration::from_millis(25)).await;
            }
            Err(error) => return Err(RestartError::Io(error)),
        }
    }
}

async fn state_task<T, F>(task: F) -> Result<T, RestartError>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| RestartError::Io(io::Error::other(error)))?
        .map_err(RestartError::Io)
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
        let read_path = path.clone();
        let Some(state) = state_task(move || state::read_state(&read_path)).await? else {
            continue;
        };
        validate_state(&state, address, state_dir)?;
        if !state.accepted {
            // An in-flight offer: wait for its owner to claim or restore, or
            // clean it up if the offered control endpoint is gone.
            if platform::connect(&state.control).await.is_err() {
                let remove_path = path.clone();
                let remove_state = state.clone();
                let remove_dir = state_dir.to_path_buf();
                let _ = state_task(move || {
                    if state::remove_if_token(&remove_path, &remove_state.token) {
                        let _ =
                            platform::remove_control_endpoint(&remove_state.control, &remove_dir);
                    }
                    Ok(())
                })
                .await;
            }
            continue;
        }
        match platform::connect(&state.control).await {
            Ok(stream) => {
                return Ok(Some(ActiveProcess {
                    state,
                    path,
                    stream,
                }));
            }
            Err(error) if is_stale_connection_error(&error) => {
                let remove_path = path.clone();
                let remove_state = state.clone();
                let remove_dir = state_dir.to_path_buf();
                state_task(move || {
                    if state::remove_if_token(&remove_path, &remove_state.token) {
                        let _ =
                            platform::remove_control_endpoint(&remove_state.control, &remove_dir);
                    }
                    Ok(())
                })
                .await?;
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
    if !valid_token(&state.token) {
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

fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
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

fn is_timeout_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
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
    let mut options = DrainOptions::new()
        .upgrades(upgrades)
        .connection_timeout(config.drain_timeout);
    if let Some(grace) = config.websocket_close_grace {
        options = options.upgrade_close_grace(grace);
    }
    options
}

async fn shutdown_signal(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|&shutting_down| shutting_down).await;
}

#[derive(Clone)]
struct StateOwner {
    path: PathBuf,
    token: String,
}

async fn cleanup_owner(owner: StateOwner) {
    let _ = tokio::task::spawn_blocking(move || {
        state::remove_if_token(&owner.path, &owner.token);
    })
    .await;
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
        token: token.clone(),
        epoch: 1,
        accepted: true,
    };
    let path = state::state_path(&state_dir, public);
    let write_path = path.clone();
    let write_state = state.clone();
    state_task(move || {
        state::prepare_state_dir(write_path.parent().unwrap_or_else(|| Path::new(".")))?;
        state::write_state(&write_path, &write_state)
    })
    .await?;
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
        path.clone(),
        StateOwner { path, token },
        shutdown_tx,
        config,
        state_dir,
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
    let old_state = active.state.clone();
    let state_path = active.path.clone();
    let new_offered = StateFile {
        protocol: PROTOCOL_VERSION,
        public: old_state.public,
        control: control_endpoint.clone(),
        token: new_token.clone(),
        epoch: old_state.epoch + 1,
        accepted: false,
    };

    let stream = platform::into_std(active.stream)?;
    let hello = Hello {
        protocol: PROTOCOL_VERSION,
        token: old_state.token.clone(),
        epoch: old_state.epoch,
        pid: std::process::id(),
        new_control: control_endpoint,
        new_token: new_token.clone(),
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
    let precommit: Option<u64> = tokio::select! {
        result = &mut server => return result.map_err(RestartError::from),
        () = &mut deadline => None,
        message = read_message::<_, OldMessage>(&mut reader) => match message {
            Ok(Some(OldMessage::Commit { epoch })) => Some(epoch),
            Ok(Some(OldMessage::Rejected { reason })) => {
                return Err(RestartError::Protocol(reason));
            }
            Ok(Some(OldMessage::Listener { .. }) | None) | Err(_) => None,
        },
    };

    let claim_epoch = precommit.unwrap_or(new_offered.epoch);
    let claim_path = state_path.clone();
    let claim_token = new_token.clone();
    let claim =
        state_task(move || state::claim_state(&claim_path, &claim_token, claim_epoch)).await?;
    let committed = match claim {
        state::ClaimResult::Claimed | state::ClaimResult::AlreadyAccepted => true,
        state::ClaimResult::Aborted => {
            if precommit.is_some() {
                false
            } else {
                let read_path = state_path.clone();
                let current = state_task(move || state::read_state(&read_path)).await?;
                match current {
                    Some(current)
                        if current.token == old_state.token
                            && current.epoch == old_state.epoch
                            && current.accepted =>
                    {
                        match platform::connect(&old_state.control).await {
                            Ok(stream) => {
                                drop(stream);
                                false
                            }
                            Err(error) if is_stale_connection_error(&error) => {
                                let takeover_state = StateFile {
                                    accepted: true,
                                    epoch: new_offered.epoch,
                                    ..new_offered.clone()
                                };
                                let path = state_path.clone();
                                let old_token = old_state.token.clone();
                                let old_epoch = old_state.epoch;
                                state_task(move || {
                                    state::takeover_if_old(
                                        &path,
                                        &old_token,
                                        old_epoch,
                                        &takeover_state,
                                    )
                                })
                                .await?
                            }
                            Err(_) => false,
                        }
                    }
                    _ => false,
                }
            }
        }
    };
    if !committed {
        return Err(RestartError::Protocol(
            "the handoff was aborted or replaced by another process".into(),
        ));
    }

    let active_state = StateFile {
        epoch: claim_epoch,
        accepted: true,
        ..new_offered
    };
    if precommit.is_some() {
        let _ = write_message(reader.get_mut(), &NewMessage::Committed).await;
    }
    drop(reader);

    drive_active(
        server.as_mut(),
        public_clone,
        control_listener,
        active_state,
        state_path.clone(),
        StateOwner {
            path: state_path,
            token: new_token,
        },
        shutdown_tx,
        config,
        state_dir,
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
    owner: StateOwner,
    shutdown_tx: watch::Sender<bool>,
    config: Config,
    state_dir: PathBuf,
) -> Result<(), RestartError>
where
    F: Future<Output = Result<(), ServeError>>,
{
    let shared = Arc::new(ControlShared {
        public_listener: Mutex::new(Some(public_clone)),
        state_path,
        state: Mutex::new(state),
        shutdown: shutdown_tx.clone(),
        handoff: Mutex::new(HandoffState::Idle),
        handoff_delay: config.handoff_delay,
        handlers: AtomicUsize::new(0),
        next_handler: AtomicU64::new(1),
        streams: Mutex::new(HashMap::new()),
        threads: Mutex::new(Vec::new()),
        state_dir,
    });
    let mut control_task = TaskGuard(Some(tokio::spawn(control_accept_loop(
        Arc::clone(&shared),
        control_listener,
    ))));

    let result = server.await;
    let _ = shutdown_tx.send_replace(true);
    take_public_listener(&shared);
    stop_handlers(Arc::clone(&shared)).await;
    if let Some(mut handle) = control_task.take()
        && tokio::time::timeout(Duration::from_secs(1), &mut handle)
            .await
            .is_err()
    {
        handle.abort();
    }
    cleanup_owner(owner).await;
    result?;
    Ok(())
}

struct TaskGuard(Option<tokio::task::JoinHandle<()>>);

impl TaskGuard {
    fn take(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        self.0.take()
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

struct HandlerGuard {
    shared: Arc<ControlShared>,
    id: u64,
}

impl Drop for HandlerGuard {
    fn drop(&mut self) {
        self.shared.handlers.fetch_sub(1, Ordering::SeqCst);
        self.shared
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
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
    state: Mutex<StateFile>,
    shutdown: watch::Sender<bool>,
    handoff: Mutex<HandoffState>,
    handoff_delay: Duration,
    handlers: AtomicUsize,
    next_handler: AtomicU64,
    streams: Mutex<HashMap<u64, StdControlStream>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    state_dir: PathBuf,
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

async fn stop_handlers(shared: Arc<ControlShared>) {
    let _ = tokio::task::spawn_blocking(move || {
        let streams: Vec<StdControlStream> = {
            let mut streams = shared
                .streams
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            streams.drain().map(|(_, stream)| stream).collect()
        };
        for stream in &streams {
            platform::shutdown_stream(stream);
        }
        drop(streams);
        let threads: Vec<JoinHandle<()>> = {
            let mut threads = shared
                .threads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *threads)
        };
        for handle in threads {
            let _ = handle.join();
        }
    })
    .await;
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
                    let id = shared.next_handler.fetch_add(1, Ordering::SeqCst);
                    let guard = HandlerGuard {
                        shared: Arc::clone(&shared),
                        id,
                    };
                    let thread_shared = Arc::clone(&shared);
                    let spawned = std::thread::Builder::new()
                        .name("ruse-restart-handoff".into())
                        .spawn(move || {
                            let _guard = guard;
                            let Ok(mut stream) = platform::into_std(stream) else {
                                return;
                            };
                            if let Ok(clone) = platform::try_clone_stream(&stream) {
                                thread_shared
                                    .streams
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .insert(id, clone);
                            }
                            handle_handoff(&thread_shared, &mut stream);
                        });
                    if let Ok(handle) = spawned {
                        let mut threads = shared
                            .threads
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        threads.retain(|thread| !thread.is_finished());
                        threads.push(handle);
                    }
                }
                Err(error) if is_connection_error(&error) => {}
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
        }
    }
    stop_handlers(Arc::clone(&shared)).await;
}

fn reject_handoff(stream: &mut StdControlStream, reason: &str) {
    let _ = write_message_blocking(
        stream,
        &OldMessage::Rejected {
            reason: reason.into(),
        },
    );
}

struct HandoffAbort {
    restored: Option<StateFile>,
}

impl HandoffAbort {
    fn none() -> Self {
        Self { restored: None }
    }
}

fn handle_handoff(shared: &Arc<ControlShared>, stream: &mut StdControlStream) {
    if platform::set_stream_timeouts(stream, platform::CONTROL_TIMEOUT).is_err() {
        return;
    }
    let hello_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    let Ok(Some(hello)) = read_message_blocking_until::<_, Hello>(stream, hello_deadline) else {
        return;
    };
    let current = shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if hello.protocol != PROTOCOL_VERSION
        || hello.token != current.token
        || hello.epoch != current.epoch
        || !current.accepted
        || !valid_token(&hello.new_token)
        || hello.new_token == current.token
        || !platform::validate_endpoint(&hello.new_control, &shared.state_dir)
    {
        return;
    }
    if *shared.shutdown.borrow() {
        reject_handoff(stream, "the active process is shutting down");
        return;
    }

    let mut state = match shared.handoff.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => {
            reject_handoff(stream, "another handoff is already in progress");
            return;
        }
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    if *state != HandoffState::Idle || *shared.shutdown.borrow() {
        reject_handoff(stream, "another handoff is already in progress");
        return;
    }
    *state = HandoffState::InProgress;
    let outcome = perform_handoff(shared, stream, &current, &hello);
    match outcome {
        Ok(()) => {
            *state = HandoffState::Committed;
            take_public_listener(shared);
            let _ = shared.shutdown.send_replace(true);
        }
        Err(abort) => {
            *state = HandoffState::Idle;
            if let Some(restored) = abort.restored {
                *shared
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = restored;
            }
        }
    }
}

fn resolve_offer_finalize(
    shared: &ControlShared,
    offered: &StateFile,
    old_restored: &StateFile,
) -> Result<(), HandoffAbort> {
    match state::finalize_offer(
        &shared.state_path,
        &offered.token,
        offered.epoch,
        old_restored,
    ) {
        Ok(state::OfferCheck::NewAccepted) => Ok(()),
        Ok(state::OfferCheck::RestoredOld) => Err(HandoffAbort {
            restored: Some(old_restored.clone()),
        }),
        Ok(state::OfferCheck::OldStillOwner | state::OfferCheck::OtherOwner) => {
            Err(HandoffAbort::none())
        }
        Err(_) => Err(HandoffAbort::none()),
    }
}

#[allow(clippy::too_many_lines)]
fn perform_handoff(
    shared: &ControlShared,
    stream: &mut StdControlStream,
    current: &StateFile,
    hello: &Hello,
) -> Result<(), HandoffAbort> {
    let send_result = {
        let listener = lock_public_listener(shared);
        match listener.as_ref() {
            Some(listener) => platform::send_listener(stream, listener, hello.pid),
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "listener is no longer available",
            )),
        }
    };
    send_result.map_err(|_| HandoffAbort::none())?;

    let ready_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    if !matches!(
        read_message_blocking_until::<_, NewMessage>(stream, ready_deadline),
        Ok(Some(NewMessage::Ready))
    ) {
        return Err(HandoffAbort::none());
    }
    if *shared.shutdown.borrow() {
        return Err(HandoffAbort::none());
    }
    if !shared.handoff_delay.is_zero() {
        if !platform::wait_for_peer(stream, shared.handoff_delay) {
            return Err(HandoffAbort::none());
        }
        if platform::set_stream_timeouts(stream, platform::CONTROL_TIMEOUT).is_err() {
            return Err(HandoffAbort::none());
        }
    }
    if *shared.shutdown.borrow() {
        return Err(HandoffAbort::none());
    }

    let offered = StateFile {
        protocol: PROTOCOL_VERSION,
        public: current.public,
        control: hello.new_control.clone(),
        token: hello.new_token.clone(),
        epoch: current.epoch + 1,
        accepted: false,
    };
    let old_restored = StateFile {
        epoch: current.epoch + 2,
        accepted: true,
        ..current.clone()
    };
    match state::offer_state(&shared.state_path, &current.token, current.epoch, &offered) {
        Ok(true) => {}
        _ => return Err(HandoffAbort::none()),
    }

    if write_message_blocking(
        stream,
        &OldMessage::Commit {
            epoch: offered.epoch,
        },
    )
    .is_err()
    {
        return resolve_offer_finalize(shared, &offered, &old_restored);
    }

    let committed_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    match read_message_blocking_until::<_, NewMessage>(stream, committed_deadline) {
        Ok(Some(NewMessage::Committed)) => {
            match state::commit_accepted(&shared.state_path, &offered.token, offered.epoch) {
                Ok(true) => Ok(()),
                _ => resolve_offer_finalize(shared, &offered, &old_restored),
            }
        }
        Err(error) if is_timeout_error(&error) => {
            resolve_offer_finalize(shared, &offered, &old_restored)
        }
        _ => {
            let accepted_alive = match state::read_state(&shared.state_path) {
                Ok(Some(current))
                    if current.token == offered.token
                        && current.epoch == offered.epoch
                        && current.accepted =>
                {
                    platform::probe_control(&hello.new_control)
                }
                _ => false,
            };
            if accepted_alive {
                return Ok(());
            }
            if let Ok(Some(current)) = state::read_state(&shared.state_path)
                && current.token == offered.token
                && current.epoch == offered.epoch
                && current.accepted
                && matches!(
                    state::restore_if_new_crashed(
                        &shared.state_path,
                        &offered.token,
                        offered.epoch,
                        &old_restored,
                    ),
                    Ok(true)
                )
            {
                return Err(HandoffAbort {
                    restored: Some(old_restored),
                });
            }
            resolve_offer_finalize(shared, &offered, &old_restored)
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

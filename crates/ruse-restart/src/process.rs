use std::{
    collections::HashMap,
    fmt,
    future::Future,
    io,
    net::{SocketAddr, TcpListener as StdTcpListener},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use ruse_hyper::{IntoServer, ServerParts};
use tokio::sync::watch;

use crate::{
    RestartError,
    config::{self, MAX_HANDOFF_DELAY},
    platform::{self, ControlListener, ControlStream},
    protocol::{Hello, NewMessage, OldMessage, PROTOCOL_VERSION, read_message, write_message},
    state::{self, StateFile},
};

const HANDOFF_WAIT_MARGIN: Duration = Duration::from_secs(30);
const STARTUP_RETRY_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_INTERVAL: Duration = Duration::from_millis(25);
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_CONTROL_CONNECTIONS: usize = 4;
const STALE_HANDOFF: &str = "the handoff is stale";

type Resolver = Box<dyn FnOnce() -> io::Result<Vec<SocketAddr>> + Send>;

/// A restart handoff listener source for [`ruse_hyper::serve`].
///
/// Pass this as the listener argument to `ruse_hyper::serve`; the server
/// builder continues to own every server option and graceful shutdown behavior:
///
/// ```no_run
/// # use std::time::Duration;
/// # use ruse::Router;
/// # async fn run(router: Router) {
/// ruse_hyper::serve(
///     ruse_restart::handoff("0.0.0.0:3000")
///         .state_dir("/run/my-app")
///         .handoff_delay(Duration::from_millis(500)),
///     router,
/// )
/// .upgrades(ruse_hyper::UpgradeDrain::Immediate)
/// .await
/// .unwrap();
/// # }
/// ```
#[must_use = "a restart handoff source must be passed to ruse_hyper::serve"]
pub struct Handoff {
    resolve: Resolver,
    state_dir: Option<PathBuf>,
    delay: Duration,
}

impl fmt::Debug for Handoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handoff")
            .field("state_dir", &self.state_dir)
            .field("handoff_delay", &self.delay)
            .finish_non_exhaustive()
    }
}

/// Creates a restart handoff listener source for `address`.
///
/// The returned value is configured with [`Handoff::state_dir`] and
/// [`Handoff::handoff_delay`], then passed as the listener to
/// [`ruse_hyper::serve`]. Server options such as draining are configured on
/// the `ruse_hyper::Serve` builder itself.
pub fn handoff<A>(address: A) -> Handoff
where
    A: std::net::ToSocketAddrs + Send + 'static,
{
    let resolve = Box::new(move || {
        let addresses = address.to_socket_addrs()?.collect();
        Ok(addresses)
    });
    Handoff {
        resolve,
        state_dir: None,
        delay: config::DEFAULT_HANDOFF_DELAY,
    }
}

impl Handoff {
    /// Sets where the active process writes its discovery file and control
    /// endpoint.
    ///
    /// Old and new builds must use the same directory. The directory is
    /// restricted to the current user.
    ///
    /// On Unix the control socket lives inside this directory, so the path must
    /// fit the platform's `sun_path` limit (107 bytes on Linux, 103 bytes on
    /// other Unix targets). A longer explicit path fails at startup with an
    /// error naming the path and the limit. The default directory falls back to
    /// a short deterministic directory in the system temporary directory when
    /// it is too long.
    #[must_use = "configured handoff sources must be passed to ruse_hyper::serve"]
    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }

    /// Sets how long a new process must stay connected after becoming ready
    /// before the old process starts draining.
    ///
    /// During this window both processes serve from the same listening socket;
    /// if the new process crashes or exits, the old process stays active as
    /// the sole owner instead of draining. The active old process reports its
    /// own delay in the handshake, so replacement processes may use a
    /// different value.
    #[must_use = "configured handoff sources must be passed to ruse_hyper::serve"]
    pub fn handoff_delay(mut self, delay: Duration) -> Self {
        self.delay = delay.min(MAX_HANDOFF_DELAY);
        self
    }

    fn acquire(self, cancelled: Arc<AtomicBool>) -> Result<PendingServer, RestartError> {
        let candidates = (self.resolve)()?;
        if candidates.is_empty() {
            return Err(RestartError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "address did not resolve",
            )));
        }
        let state_dir = self.state_dir.unwrap_or_else(config::default_state_dir);
        platform::validate_state_dir(&state_dir)?;
        acquire_server(&candidates, &state_dir, self.delay, cancelled)
    }
}

impl IntoServer for Handoff {
    fn into_server(self) -> Pin<Box<dyn Future<Output = io::Result<ServerParts>> + Send>> {
        Box::pin(async move {
            let cancelled = Arc::new(AtomicBool::new(false));
            let mut cancel_guard = CancelGuard {
                flag: Arc::clone(&cancelled),
                armed: true,
            };
            let pending = tokio::task::spawn_blocking(move || self.acquire(cancelled))
                .await
                .map_err(io::Error::other)?
                .map_err(restart_io)?;
            let (listener, lifecycle) = pending.into_lifecycle()?;
            let LifecycleParts {
                shared,
                owner,
                shutdown_rx,
            } = lifecycle;
            let cleanup_shared = Arc::clone(&shared);
            let drain_shared = Arc::clone(&shared);
            let guard = LifecycleGuard { shared };
            cancel_guard.armed = false;
            Ok(ServerParts::new(listener)
                .shutdown(shutdown_signal(shutdown_rx))
                .on_drain(move || begin_shutdown(&drain_shared))
                .cleanup(async move {
                    let _ = tokio::task::spawn_blocking(move || {
                        cleanup_lifecycle(&cleanup_shared, &owner);
                    })
                    .await;
                })
                .guard(guard))
        })
    }
}

fn cancelled_error() -> RestartError {
    RestartError::Io(io::Error::new(
        io::ErrorKind::Interrupted,
        "restart startup was cancelled",
    ))
}

fn restart_io(error: RestartError) -> io::Error {
    match error {
        RestartError::Io(error) => error,
        error @ RestartError::State(_) => io::Error::new(io::ErrorKind::InvalidData, error),
        error @ RestartError::Protocol(_) => {
            io::Error::new(io::ErrorKind::ConnectionAborted, error)
        }
    }
}

fn state_error(error: io::Error) -> RestartError {
    if matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
    ) {
        RestartError::State(error.to_string())
    } else {
        RestartError::Io(error)
    }
}

fn state_call<T>(result: io::Result<T>) -> Result<T, RestartError> {
    result.map_err(state_error)
}

struct PendingParts {
    listener: Option<StdTcpListener>,
    shared: Arc<ControlShared>,
    owner: StateOwner,
    shutdown_rx: watch::Receiver<bool>,
}

struct LifecycleParts {
    shared: Arc<ControlShared>,
    owner: StateOwner,
    shutdown_rx: watch::Receiver<bool>,
}

struct PendingServer {
    inner: Option<PendingParts>,
}

impl PendingServer {
    fn new(
        listener: StdTcpListener,
        shared: Arc<ControlShared>,
        owner: StateOwner,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            inner: Some(PendingParts {
                listener: Some(listener),
                shared,
                owner,
                shutdown_rx,
            }),
        }
    }

    fn into_lifecycle(mut self) -> io::Result<(tokio::net::TcpListener, LifecycleParts)> {
        let listener = self
            .inner
            .as_mut()
            .and_then(|parts| parts.listener.take())
            .expect("pending server listener missing");
        let listener = to_tokio_listener(listener)?;
        let parts = self.inner.take().expect("pending server parts missing");
        Ok((
            listener,
            LifecycleParts {
                shared: parts.shared,
                owner: parts.owner,
                shutdown_rx: parts.shutdown_rx,
            },
        ))
    }
}

impl Drop for PendingServer {
    fn drop(&mut self) {
        if let Some(parts) = self.inner.take() {
            begin_shutdown(&parts.shared);
        }
    }
}

struct CancelGuard {
    flag: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, Ordering::SeqCst);
        }
    }
}
struct ActiveProcess {
    state: StateFile,
    path: PathBuf,
    stream: ControlStream,
}

enum Discovery {
    Active(ActiveProcess),
    Pending,
    None { stale: Vec<SocketAddr> },
}

enum Takeover {
    Done(PendingServer),
    Retry,
}

fn acquire_server(
    candidates: &[SocketAddr],
    state_dir: &Path,
    handoff_delay: Duration,
    cancelled: Arc<AtomicBool>,
) -> Result<PendingServer, RestartError> {
    state::prepare_state_dir(state_dir).map_err(state_error)?;
    platform::cleanup_stale_control_files(state_dir);

    let deadline = Instant::now() + STARTUP_RETRY_TIMEOUT;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Err(cancelled_error());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match find_active(state_dir, candidates)? {
            Discovery::Active(active) => {
                match take_over(
                    active,
                    state_dir,
                    handoff_delay,
                    deadline,
                    Arc::clone(&cancelled),
                )? {
                    Takeover::Done(server) => return Ok(server),
                    Takeover::Retry => thread::sleep(RETRY_INTERVAL),
                }
            }
            Discovery::Pending => {
                if remaining.is_zero() {
                    return Err(RestartError::Protocol(
                        "another handoff is still in progress".into(),
                    ));
                }
                thread::sleep(RETRY_INTERVAL);
            }
            Discovery::None { stale } => match bind_public_with_stale(&stale, candidates) {
                Ok((listener, clone, public)) => {
                    return start_fresh(
                        listener,
                        clone,
                        public,
                        state_dir,
                        handoff_delay,
                        cancelled,
                    );
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                    if remaining.is_zero() {
                        return Err(RestartError::Io(error));
                    }
                    thread::sleep(RETRY_INTERVAL);
                }
                Err(error) => return Err(RestartError::Io(error)),
            },
        }
    }
}

fn remove_stale_state(
    state_dir: &Path,
    path: &Path,
    state: &StateFile,
) -> Result<bool, RestartError> {
    let removed = state_call(state::remove_stale_if_matches(
        path,
        &state.token,
        state.epoch,
    ))?;
    if removed {
        platform::remove_stale_endpoint(&state.control, state_dir, &state.token);
    }
    Ok(removed)
}

fn find_active(state_dir: &Path, candidates: &[SocketAddr]) -> Result<Discovery, RestartError> {
    let mut pending = false;
    let mut stale_addresses = Vec::new();
    for &address in candidates {
        let path = state::state_path(state_dir, address);
        let Some(state) = state_call(state::read_state(&path))? else {
            continue;
        };
        if let Err(error) = validate_state(&state, address, state_dir) {
            if platform::validate_endpoint(&state.control, state_dir) {
                let connect_dead = matches!(
                    platform::connect(&state.control),
                    Err(ref connect_error) if platform::is_stale_connection_error(connect_error)
                );
                if connect_dead {
                    let _ = remove_stale_state(state_dir, &path, &state);
                    if state.public == address {
                        stale_addresses.push(address);
                    }
                    continue;
                }
            }
            return Err(error);
        }
        match platform::probe_control(
            &state.control,
            &state.token,
            state.epoch,
            state.pid,
            platform::CONNECT_TIMEOUT,
        ) {
            (platform::Probe::Alive, Some(stream)) => {
                return Ok(Discovery::Active(ActiveProcess {
                    state,
                    path,
                    stream,
                }));
            }
            (platform::Probe::Alive, None) => pending = true,
            (platform::Probe::Unknown, _) => {
                if state.pid != 0 && !platform::process_is_alive(state.pid) {
                    let _ = remove_stale_state(state_dir, &path, &state);
                    stale_addresses.push(address);
                } else {
                    pending = true;
                }
            }
            (platform::Probe::Dead, _) => {
                let _ = remove_stale_state(state_dir, &path, &state);
                stale_addresses.push(state.public);
            }
        }
    }
    Ok(if pending {
        Discovery::Pending
    } else {
        Discovery::None {
            stale: stale_addresses,
        }
    })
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
    if state.pid == 0 {
        return Err(RestartError::State(
            "discovery file has an invalid process id".into(),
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

fn is_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
    )
}

fn bind_public_with_stale(
    stale: &[SocketAddr],
    candidates: &[SocketAddr],
) -> io::Result<(StdTcpListener, StdTcpListener, SocketAddr)> {
    if stale.is_empty() {
        return bind_public(candidates);
    }
    let mut addresses = Vec::with_capacity(stale.len() + candidates.len());
    addresses.extend_from_slice(stale);
    for address in candidates {
        if !addresses.contains(address) {
            addresses.push(*address);
        }
    }
    bind_public(&addresses)
}

fn bind_public(
    candidates: &[SocketAddr],
) -> io::Result<(StdTcpListener, StdTcpListener, SocketAddr)> {
    let mut last_error = None;
    for &address in candidates {
        match platform::bind_public_listener(address) {
            Ok(listener) => {
                let clone = listener.try_clone()?;
                let actual = listener.local_addr()?;
                return Ok((listener, clone, actual));
            }
            // Never fall through to another resolved address while any
            // candidate is already owned: that would split one logical
            // service across address families.
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "address did not resolve")))
}

fn to_tokio_listener(listener: StdTcpListener) -> io::Result<tokio::net::TcpListener> {
    listener.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(listener)
}

#[derive(Clone, Default)]
struct Workers {
    inner: Arc<Mutex<WorkersState>>,
}

#[derive(Default)]
struct WorkersState {
    closed: bool,
    next_stream: u64,
    streams: HashMap<u64, ControlStream>,
    threads: Vec<JoinHandle<()>>,
}

impl Workers {
    fn lock(&self) -> MutexGuard<'_, WorkersState> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn spawn(&self, f: impl FnOnce() + Send + 'static) -> bool {
        let mut state = self.lock();
        if state.closed {
            return false;
        }
        state.threads.retain(|handle| !handle.is_finished());
        match thread::Builder::new().name("ruse-restart".into()).spawn(f) {
            Ok(handle) => {
                state.threads.push(handle);
                true
            }
            Err(_) => false,
        }
    }

    fn spawn_stream(
        &self,
        stream: ControlStream,
        f: impl FnOnce(ControlStream) + Send + 'static,
    ) -> bool {
        let mut state = self.lock();
        if state.closed || state.streams.len() >= MAX_CONTROL_CONNECTIONS {
            return false;
        }
        let Ok(clone) = platform::try_clone_stream(&stream) else {
            return false;
        };
        let id = state.next_stream;
        state.next_stream += 1;
        state.streams.insert(id, clone);
        let workers = self.clone();
        let wrapped = move || {
            f(stream);
            workers.lock().streams.remove(&id);
        };
        state.threads.retain(|handle| !handle.is_finished());
        if let Ok(handle) = thread::Builder::new()
            .name("ruse-restart".into())
            .spawn(wrapped)
        {
            state.threads.push(handle);
            true
        } else {
            state.streams.remove(&id);
            false
        }
    }

    fn shutdown_streams(&self) {
        let streams = {
            let mut state = self.lock();
            state.closed = true;
            state
                .streams
                .drain()
                .map(|(_, stream)| stream)
                .collect::<Vec<_>>()
        };
        for stream in &streams {
            platform::shutdown_stream(stream);
        }
    }

    fn shutdown_and_join(&self) {
        let (streams, threads) = {
            let mut state = self.lock();
            state.closed = true;
            (
                state
                    .streams
                    .drain()
                    .map(|(_, stream)| stream)
                    .collect::<Vec<_>>(),
                std::mem::take(&mut state.threads),
            )
        };
        for stream in &streams {
            platform::shutdown_stream(stream);
        }
        drop(streams);
        for handle in threads {
            let _ = handle.join();
        }
    }
}

struct LifecycleGuard {
    shared: Arc<ControlShared>,
}

fn begin_shutdown(shared: &ControlShared) {
    let _ = shared.shutdown.send_replace(true);
    take_public_listener(shared);
    let listener = shared
        .control_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    drop(listener);
    shared.workers.shutdown_streams();
}

impl Drop for LifecycleGuard {
    fn drop(&mut self) {
        begin_shutdown(&self.shared);
    }
}

fn cleanup_lifecycle(shared: &ControlShared, owner: &StateOwner) {
    begin_shutdown(shared);
    shared.workers.shutdown_and_join();
    state::remove_if_token(&owner.path, &owner.token);
}

fn create_shared(
    public_clone: StdTcpListener,
    state_path: PathBuf,
    state: StateFile,
    handoff_delay: Duration,
    cancelled: Arc<AtomicBool>,
) -> (Arc<ControlShared>, watch::Receiver<bool>) {
    let (shutdown, shutdown_rx) = watch::channel(false);
    let shared = Arc::new(ControlShared {
        public_listener: Mutex::new(Some(public_clone)),
        state_path,
        state: Mutex::new(state),
        shutdown,
        handoff: Mutex::new(HandoffState::Idle),
        handoff_delay,
        workers: Workers::default(),
        cancelled,
        control_listener: Mutex::new(None),
    });
    (shared, shutdown_rx)
}

async fn shutdown_signal(mut shutdown: watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|&shutting_down| shutting_down).await;
}

struct StateOwner {
    path: PathBuf,
    token: String,
}

fn start_control_workers(
    shared: &Arc<ControlShared>,
    control_listener: ControlListener,
) -> Result<(), RestartError> {
    *shared
        .control_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(control_listener);
    let accept_shared = Arc::clone(shared);
    if !shared
        .workers
        .spawn(move || control_accept_loop(&accept_shared))
    {
        let _ = shared
            .control_listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        return Err(worker_error());
    }
    let monitor_shared = Arc::clone(shared);
    if !shared
        .workers
        .spawn(move || ownership_monitor(&monitor_shared))
    {
        let _ = shared.shutdown.send_replace(true);
        let _ = shared
            .control_listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        shared.workers.shutdown_streams();
        return Err(worker_error());
    }
    Ok(())
}

fn worker_error() -> RestartError {
    RestartError::Io(io::Error::other("could not start restart worker"))
}

fn start_fresh(
    listener: StdTcpListener,
    clone: StdTcpListener,
    public: SocketAddr,
    state_dir: &Path,
    handoff_delay: Duration,
    cancelled: Arc<AtomicBool>,
) -> Result<PendingServer, RestartError> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(cancelled_error());
    }
    let token = state::generate_token()?;
    let (control_listener, control_endpoint) = ControlListener::bind(state_dir, &token)?;
    let state = StateFile {
        protocol: PROTOCOL_VERSION,
        public,
        pid: std::process::id(),
        control: control_endpoint,
        token: token.clone(),
        epoch: 1,
    };
    let path = state::state_path(state_dir, public);
    state_call(state::write_state(&path, &state))?;
    if cancelled.load(Ordering::SeqCst) {
        drop(control_listener);
        let _ = state::remove_if_token(&path, &token);
        return Err(cancelled_error());
    }
    let (shared, shutdown_rx) = create_shared(clone, path.clone(), state, handoff_delay, cancelled);
    if let Err(error) = start_control_workers(&shared, control_listener) {
        let _ = state::remove_if_token(&path, &token);
        return Err(error);
    }
    Ok(PendingServer::new(
        listener,
        shared,
        StateOwner { path, token },
        shutdown_rx,
    ))
}

#[allow(clippy::too_many_lines)]
fn take_over(
    active: ActiveProcess,
    state_dir: &Path,
    handoff_delay: Duration,
    retry_deadline: Instant,
    cancelled: Arc<AtomicBool>,
) -> Result<Takeover, RestartError> {
    if cancelled.load(Ordering::SeqCst) {
        return Err(cancelled_error());
    }
    let remaining = retry_deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(RestartError::Protocol(
            "replacement handoff could not be retried".into(),
        ));
    }
    let new_token = state::generate_token()?;
    let (control_listener, control_endpoint) = ControlListener::bind(state_dir, &new_token)?;
    let old_state = active.state;
    let state_path = active.path;
    let next_epoch = old_state
        .epoch
        .checked_add(1)
        .ok_or_else(|| RestartError::State("discovery file epoch cannot be advanced".into()))?;
    let initial_state = StateFile {
        protocol: PROTOCOL_VERSION,
        public: old_state.public,
        pid: std::process::id(),
        control: control_endpoint,
        token: new_token.clone(),
        epoch: next_epoch,
    };
    let hello = Hello::Handoff {
        protocol: PROTOCOL_VERSION,
        token: old_state.token.clone(),
        epoch: old_state.epoch,
        pid: std::process::id(),
        new_token: new_token.clone(),
    };
    let exchange_timeout = platform::CONTROL_TIMEOUT.min(remaining.max(Duration::from_millis(100)));
    let mut stream = active.stream;
    let exchange = {
        let deadline = Instant::now() + exchange_timeout;
        platform::set_stream_timeouts(&stream, exchange_timeout)
            .and_then(|()| write_message(&mut stream, &hello))
            .and_then(|()| platform::recv_listener(&mut stream, deadline))
    };
    let (listener, old_handoff_delay) = match exchange {
        Ok(exchange) => exchange,
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            if error.to_string() == STALE_HANDOFF {
                drop(control_listener);
                return Ok(Takeover::Retry);
            }
            return Err(RestartError::Protocol(error.to_string()));
        }
        Err(_) => {
            drop(control_listener);
            return Ok(Takeover::Retry);
        }
    };

    if cancelled.load(Ordering::SeqCst) {
        drop(control_listener);
        return Err(cancelled_error());
    }
    let public_clone = listener.try_clone()?;
    let (shared, shutdown_rx) = create_shared(
        public_clone,
        state_path.clone(),
        initial_state.clone(),
        handoff_delay,
        cancelled,
    );
    let ready_sent = write_message(&mut stream, &NewMessage::Ready).is_ok();
    if shared.cancelled.load(Ordering::SeqCst) {
        drop(control_listener);
        return Err(cancelled_error());
    }
    let owner_token = new_token.clone();
    let finish_shared = Arc::clone(&shared);
    let finish_path = state_path.clone();
    let spawned = shared.workers.spawn_stream(stream, move |stream| {
        let result = finish_takeover(
            &finish_shared,
            control_listener,
            stream,
            ready_sent,
            &new_token,
            &old_state,
            &finish_path,
            &initial_state,
            old_handoff_delay,
        );
        if result.is_err() {
            let _ = finish_shared.shutdown.send_replace(true);
        }
    });
    if !spawned {
        let _ = shared.shutdown.send_replace(true);
        return Err(worker_error());
    }
    Ok(Takeover::Done(PendingServer::new(
        listener,
        shared,
        StateOwner {
            path: state_path,
            token: owner_token,
        },
        shutdown_rx,
    )))
}

fn control_reachable(old: &StateFile) -> bool {
    match platform::connect(&old.control) {
        Ok(stream) => platform::connection_matches_pid(&stream, old.pid),
        Err(error) if platform::is_stale_connection_error(&error) => false,
        Err(_) => true,
    }
}

fn shutting_down(shared: &ControlShared) -> bool {
    *shared.shutdown.borrow() || shared.cancelled.load(Ordering::SeqCst)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn finish_takeover(
    shared: &Arc<ControlShared>,
    control_listener: ControlListener,
    mut stream: ControlStream,
    ready_sent: bool,
    new_token: &str,
    old_state: &StateFile,
    state_path: &Path,
    initial_state: &StateFile,
    old_handoff_delay: Duration,
) -> Result<(), RestartError> {
    let precommit: Option<u64> = if ready_sent {
        let wait = old_handoff_delay
            .min(MAX_HANDOFF_DELAY)
            .saturating_add(HANDOFF_WAIT_MARGIN);
        let deadline = Instant::now() + wait;
        match read_message::<_, OldMessage>(&mut stream, deadline) {
            Ok(Some(OldMessage::Commit { epoch })) => Some(epoch),
            Ok(Some(OldMessage::Rejected { reason })) => {
                return Err(RestartError::Protocol(reason));
            }
            Ok(Some(OldMessage::Listener { .. } | OldMessage::Alive { .. }) | None) | Err(_) => {
                None
            }
        }
    } else {
        None
    };
    if shutting_down(shared) {
        return Err(RestartError::Protocol(
            "the process is shutting down".into(),
        ));
    }

    let epoch = match precommit {
        Some(epoch) => epoch,
        None => old_state
            .epoch
            .checked_add(1)
            .ok_or_else(|| RestartError::State("discovery file epoch cannot be advanced".into()))?,
    };
    let new_state = StateFile {
        protocol: PROTOCOL_VERSION,
        public: old_state.public,
        pid: std::process::id(),
        control: initial_state.control.clone(),
        token: new_token.to_owned(),
        epoch,
    };
    if shutting_down(shared) {
        return Err(RestartError::Protocol(
            "the process is shutting down".into(),
        ));
    }
    let active_state = if precommit.is_some() {
        let adopted = state_call(state::adopt_state(
            state_path,
            &old_state.token,
            old_state.epoch,
            &new_state,
        ))?;
        adopted.then_some(new_state)
    } else {
        let current = state_call(state::read_state(state_path))?;
        match current {
            None => state_call(state::restore_old(state_path, None, &new_state))?,
            Some(current)
                if current.token == old_state.token
                    && current.epoch == old_state.epoch
                    && !control_reachable(old_state) =>
            {
                let adopted = state_call(state::adopt_state(
                    state_path,
                    &current.token,
                    current.epoch,
                    &new_state,
                ))?;
                adopted.then_some(new_state)
            }
            _ => None,
        }
    };
    let Some(active_state) = active_state else {
        return Err(RestartError::Protocol(
            "the handoff was aborted or replaced by another process".into(),
        ));
    };
    if shutting_down(shared) {
        return Err(RestartError::Protocol(
            "the process is shutting down".into(),
        ));
    }
    if precommit.is_some() {
        let _ = write_message(&mut stream, &NewMessage::Committed);
    }
    drop(stream);
    match state::is_owner(state_path, new_token, active_state.epoch) {
        Ok(true) | Err(_) => {}
        Ok(false) => {
            return Err(RestartError::Protocol(
                "the handoff was fenced before activation".into(),
            ));
        }
    }
    if shutting_down(shared) {
        return Err(RestartError::Protocol(
            "the process is shutting down".into(),
        ));
    }
    *shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = active_state;
    start_control_workers(shared, control_listener)?;
    Ok(())
}
fn ownership_monitor(shared: &ControlShared) {
    loop {
        if *shared.shutdown.borrow() {
            return;
        }
        let expected = shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Ok(current) = state::read_state(&shared.state_path) else {
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        let heal = {
            let Ok(handoff) = shared.handoff.try_lock() else {
                thread::sleep(Duration::from_millis(100));
                continue;
            };
            if *handoff != HandoffState::Idle
                || *shared
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    != expected
            {
                drop(handoff);
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            match current {
                Some(current) if current.token == expected.token => {
                    if current.epoch != expected.epoch {
                        *shared
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = current;
                    }
                    false
                }
                Some(_) => {
                    drop(handoff);
                    let _ = shared.shutdown.send_replace(true);
                    return;
                }
                None => true,
            }
        };
        if heal && let Ok(Some(restored)) = state::restore_old(&shared.state_path, None, &expected)
        {
            let can_update = match shared.handoff.try_lock() {
                Ok(handoff) => {
                    *handoff == HandoffState::Idle
                        && *shared
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            == expected
                        && !*shared.shutdown.borrow()
                }
                Err(_) => false,
            };
            if can_update {
                *shared
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = restored;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandoffState {
    Idle,
    InProgress,
    Committed,
}

struct ControlShared {
    public_listener: Mutex<Option<StdTcpListener>>,
    state_path: PathBuf,
    state: Mutex<StateFile>,
    shutdown: watch::Sender<bool>,
    handoff: Mutex<HandoffState>,
    handoff_delay: Duration,
    workers: Workers,
    cancelled: Arc<AtomicBool>,
    control_listener: Mutex<Option<ControlListener>>,
}

fn lock_public_listener(shared: &ControlShared) -> MutexGuard<'_, Option<StdTcpListener>> {
    shared
        .public_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn take_public_listener(shared: &ControlShared) {
    let _ = lock_public_listener(shared).take();
}

fn control_accept_loop(shared: &Arc<ControlShared>) {
    loop {
        if *shared.shutdown.borrow() {
            break;
        }
        let accepted = {
            let listener = shared
                .control_listener
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(listener) = listener.as_ref() else {
                break;
            };
            listener.accept()
        };
        match accepted {
            Ok(stream) => {
                if *shared.shutdown.borrow() {
                    drop(stream);
                    break;
                }
                let handler_shared = Arc::clone(shared);
                let _ = shared.workers.spawn_stream(stream, move |stream| {
                    handle_control(&handler_shared, stream);
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(WORKER_POLL_INTERVAL);
            }
            Err(error) if is_connection_error(&error) => {}
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
    let listener = shared
        .control_listener
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    drop(listener);
    shared.workers.shutdown_streams();
}

fn reject_handoff(stream: &mut ControlStream, reason: &str) {
    let _ = write_message(
        stream,
        &OldMessage::Rejected {
            reason: reason.into(),
        },
    );
}

struct PendingRepair {
    new_token: String,
    new_epoch: u64,
    old: StateFile,
}

enum HandoffAbort {
    None,
    Restored(StateFile),
    Repair(Arc<PendingRepair>),
}

#[allow(clippy::too_many_lines)]
fn handle_control(shared: &Arc<ControlShared>, mut stream: ControlStream) {
    if platform::set_stream_timeouts(&stream, platform::CONTROL_TIMEOUT).is_err() {
        return;
    }
    let Some(peer_pid) = platform::authenticated_peer_pid(&stream) else {
        return;
    };
    let mut probed = false;
    loop {
        let deadline = Instant::now() + platform::CONTROL_TIMEOUT;
        let Ok(Some(hello)) = read_message::<_, Hello>(&mut stream, deadline) else {
            return;
        };
        match hello {
            Hello::Probe {
                protocol,
                token,
                epoch,
                pid,
            } => {
                let current = shared
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if protocol != PROTOCOL_VERSION
                    || pid == 0
                    || !platform::validate_peer_pid(peer_pid, pid)
                    || token != current.token
                    || epoch != current.epoch
                {
                    return;
                }
                if probed {
                    return;
                }
                if write_message(
                    &mut stream,
                    &OldMessage::Alive {
                        token: current.token.clone(),
                        epoch: current.epoch,
                    },
                )
                .is_err()
                {
                    return;
                }
                probed = true;
            }
            Hello::Handoff {
                protocol,
                token,
                epoch,
                pid,
                new_token,
            } => {
                let retry_deadline = Instant::now() + Duration::from_millis(100);
                let mut state = loop {
                    match shared.handoff.try_lock() {
                        Ok(guard) => break guard,
                        Err(TryLockError::WouldBlock) if Instant::now() < retry_deadline => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(TryLockError::WouldBlock) => {
                            reject_handoff(&mut stream, "another handoff is already in progress");
                            return;
                        }
                        Err(TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
                    }
                };
                if *state != HandoffState::Idle {
                    reject_handoff(&mut stream, "another handoff is already in progress");
                    return;
                }
                let current = shared
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if protocol != PROTOCOL_VERSION
                    || pid == 0
                    || !platform::validate_peer_pid(peer_pid, pid)
                    || token != current.token
                    || epoch != current.epoch
                    || !valid_token(&new_token)
                    || new_token == current.token
                {
                    reject_handoff(&mut stream, STALE_HANDOFF);
                    return;
                }
                if *shared.shutdown.borrow() {
                    reject_handoff(&mut stream, "the active process is shutting down");
                    return;
                }
                *state = HandoffState::InProgress;
                let outcome = perform_handoff(shared, &mut stream, &current, peer_pid, &new_token);
                match outcome {
                    Ok(()) => {
                        *state = HandoffState::Committed;
                        take_public_listener(shared);
                        let _ = shared.shutdown.send_replace(true);
                    }
                    Err(HandoffAbort::Repair(repair)) => {
                        let repair_shared = Arc::clone(shared);
                        let thread_repair = Arc::clone(&repair);
                        let spawned = shared
                            .workers
                            .spawn(move || repair_state(&repair_shared, &thread_repair));
                        if !spawned {
                            drop(state);
                            repair_state(shared, &repair);
                        }
                    }
                    Err(abort) => {
                        if let HandoffAbort::Restored(restored) = abort {
                            *shared
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = restored;
                        }
                        *state = HandoffState::Idle;
                    }
                }
                return;
            }
        }
    }
}
fn repair_state(shared: &Arc<ControlShared>, repair: &PendingRepair) {
    loop {
        if *shared.shutdown.borrow() {
            return;
        }
        match resolve_handoff(shared, &repair.new_token, repair.new_epoch, &repair.old) {
            Ok(()) => {
                let mut state = shared
                    .handoff
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *state = HandoffState::Committed;
                drop(state);
                take_public_listener(shared);
                let _ = shared.shutdown.send_replace(true);
                return;
            }
            Err(HandoffAbort::Repair(_)) => {}
            Err(abort) => {
                let mut state = shared
                    .handoff
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let HandoffAbort::Restored(restored) = abort {
                    *shared
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = restored;
                }
                *state = HandoffState::Idle;
                return;
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
}
fn wait_for_owner(shared: &ControlShared, current: &StateFile) -> platform::Probe {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if *shared.shutdown.borrow() {
            return platform::Probe::Unknown;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return platform::Probe::Unknown;
        }
        let result = platform::probe_control(
            &current.control,
            &current.token,
            current.epoch,
            current.pid,
            remaining.min(platform::CONNECT_TIMEOUT),
        )
        .0;
        match result {
            platform::Probe::Alive | platform::Probe::Dead => return result,
            platform::Probe::Unknown => {
                if !platform::process_is_alive(current.pid) {
                    return platform::Probe::Dead;
                }
                thread::sleep(Duration::from_millis(50).min(remaining));
            }
        }
    }
}

fn io_retry(
    io_retries: &mut u32,
    new_token: &str,
    new_epoch: u64,
    old_state: &StateFile,
) -> Option<HandoffAbort> {
    *io_retries += 1;
    if *io_retries < 100 {
        thread::sleep(Duration::from_millis(50));
        None
    } else {
        Some(HandoffAbort::Repair(Arc::new(PendingRepair {
            new_token: new_token.to_owned(),
            new_epoch,
            old: old_state.clone(),
        })))
    }
}

fn resolve_handoff(
    shared: &ControlShared,
    new_token: &str,
    new_epoch: u64,
    old_state: &StateFile,
) -> Result<(), HandoffAbort> {
    let mut io_retries = 0u32;
    loop {
        if *shared.shutdown.borrow() {
            return Err(HandoffAbort::None);
        }
        let Ok(current) = state::read_state(&shared.state_path) else {
            if let Some(abort) = io_retry(&mut io_retries, new_token, new_epoch, old_state) {
                return Err(abort);
            }
            continue;
        };
        let expected = match current.as_ref() {
            Some(current) if current.token == new_token && current.epoch == new_epoch => {
                if wait_for_owner(shared, current) == platform::Probe::Alive {
                    return Ok(());
                }
                if *shared.shutdown.borrow() {
                    return Err(HandoffAbort::None);
                }
                Some((current.token.as_str(), current.epoch))
            }
            Some(current) if current.token == old_state.token => {
                if current.epoch > old_state.epoch {
                    return Err(HandoffAbort::Restored(current.clone()));
                }
                Some((current.token.as_str(), current.epoch))
            }
            Some(current) => {
                if wait_for_owner(shared, current) == platform::Probe::Alive {
                    return Ok(());
                }
                if *shared.shutdown.borrow() {
                    return Err(HandoffAbort::None);
                }
                Some((current.token.as_str(), current.epoch))
            }
            None => None,
        };
        match state::restore_old(&shared.state_path, expected, old_state) {
            Ok(Some(restored)) => return Err(HandoffAbort::Restored(restored)),
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                if let Some(abort) = io_retry(&mut io_retries, new_token, new_epoch, old_state) {
                    return Err(abort);
                }
            }
        }
    }
}

fn perform_handoff(
    shared: &ControlShared,
    stream: &mut ControlStream,
    current: &StateFile,
    peer_pid: u32,
    new_token: &str,
) -> Result<(), HandoffAbort> {
    let send_result = {
        let listener = lock_public_listener(shared);
        match listener.as_ref() {
            Some(listener) => {
                platform::send_listener(stream, listener, peer_pid, shared.handoff_delay)
            }
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "listener is no longer available",
            )),
        }
    };
    send_result.map_err(|_| HandoffAbort::None)?;

    let ready_deadline = Instant::now() + platform::CONTROL_TIMEOUT;
    if !matches!(
        read_message::<_, NewMessage>(stream, ready_deadline),
        Ok(Some(NewMessage::Ready))
    ) {
        return Err(HandoffAbort::None);
    }
    if *shared.shutdown.borrow() {
        return Err(HandoffAbort::None);
    }
    if !shared.handoff_delay.is_zero() {
        if !platform::wait_for_peer(stream, shared.handoff_delay) {
            return Err(HandoffAbort::None);
        }
        if platform::set_stream_timeouts(stream, platform::CONTROL_TIMEOUT).is_err() {
            return Err(HandoffAbort::None);
        }
    }
    if *shared.shutdown.borrow() {
        return Err(HandoffAbort::None);
    }

    let Some(next_epoch) = current.epoch.checked_add(1) else {
        return Err(HandoffAbort::None);
    };
    if write_message(stream, &OldMessage::Commit { epoch: next_epoch }).is_err() {
        return resolve_handoff(shared, new_token, next_epoch, current);
    }

    let committed_deadline = Instant::now() + platform::CONTROL_TIMEOUT;
    if matches!(
        read_message::<_, NewMessage>(stream, committed_deadline),
        Ok(Some(NewMessage::Committed))
    ) {
        Ok(())
    } else {
        resolve_handoff(shared, new_token, next_epoch, current)
    }
}

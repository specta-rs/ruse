use std::{
    collections::HashMap,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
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
    RestartError,
    config::{Config, DEFAULT_DRAIN_TIMEOUT, MAX_HANDOFF_DELAY},
    platform::{self, ControlListener, ControlStream, StdControlStream},
    protocol::{
        Hello, NewMessage, OldMessage, PROTOCOL_VERSION, read_message,
        read_message_blocking_with_timeout, write_message, write_message_blocking,
    },
    state::{self, StateFile},
};

const HANDOFF_WAIT_MARGIN: Duration = Duration::from_secs(30);
const STARTUP_RETRY_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HANDOFF_HANDLERS: usize = 4;

type AddressFuture = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>;
type RunningFuture = Pin<Box<dyn Future<Output = Result<(), RestartError>> + Send>>;

/// A restartable server builder returned by [`serve`].
///
/// The server does not start until this value is awaited. Restart-specific
/// options are available as builder methods here, while any `ruse_hyper`
/// server option is configured through [`Serve::configure`]:
///
/// ```no_run
/// # use std::time::Duration;
/// # use ruse::Router;
/// # use ruse_restart::{DrainOptions, UpgradeDrain};
/// # async fn run(router: Router) {
/// ruse_restart::serve("0.0.0.0:3000", router)
///     .handoff_delay(Duration::from_millis(500))
///     .configure(|serve| {
///         serve.drain_options(
///             DrainOptions::new()
///                 .upgrades(UpgradeDrain::Immediate)
///                 .connection_timeout(Duration::from_secs(10)),
///         )
///     })
///     .await
///     .unwrap();
/// # }
/// ```
#[must_use = "servers do nothing unless you `.await` or poll them"]
pub struct Serve {
    address: Option<AddressFuture>,
    router: Option<Router>,
    config: Option<Config>,
    validated: bool,
    running: Option<RunningFuture>,
}

impl std::fmt::Debug for Serve {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Serve")
            .field(
                "state_dir",
                &self
                    .config
                    .as_ref()
                    .and_then(|config| config.state_dir.as_ref()),
            )
            .field(
                "handoff_delay",
                &self.config.as_ref().map(|config| config.handoff_delay),
            )
            .field(
                "configured",
                &self
                    .config
                    .as_ref()
                    .is_some_and(|config| config.configure.is_some()),
            )
            .finish_non_exhaustive()
    }
}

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
/// The returned builder must be awaited to start the server. Use
/// [`Serve::state_dir`], [`Serve::handoff_delay`], and [`Serve::configure`]
/// to configure it.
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
pub fn serve<A>(address: A, router: Router) -> Serve
where
    A: ToSocketAddrs + Send + 'static,
{
    let address = Box::pin(async move {
        let addresses = lookup_host(address).await?;
        Ok::<_, io::Error>(addresses.collect())
    });
    Serve {
        address: Some(address),
        router: Some(router),
        config: Some(Config::new()),
        validated: false,
        running: None,
    }
}

impl Serve {
    /// Sets where the active process writes its discovery file and control
    /// endpoint.
    ///
    /// Old and new builds must use the same directory. The directory is
    /// restricted to the current user.
    #[must_use = "configured servers must be awaited or polled"]
    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        if let Some(config) = self.config.as_mut() {
            config.state_dir = Some(path.into());
        }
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
    #[must_use = "configured servers must be awaited or polled"]
    pub fn handoff_delay(mut self, delay: Duration) -> Self {
        if let Some(config) = self.config.as_mut() {
            config.handoff_delay = delay.min(MAX_HANDOFF_DELAY);
        }
        self
    }

    /// Configures the underlying `ruse_hyper` server builder.
    ///
    /// This composes restart directly onto `ruse_hyper` server options: any
    /// builder method available on [`ruse_hyper::Serve`] can be used here,
    /// including future additions, without needing a restart-specific wrapper
    /// method. The restart layer always installs its own graceful shutdown
    /// signal after this closure runs.
    pub fn configure<F>(mut self, configure: F) -> Self
    where
        F: FnOnce(ruse_hyper::Serve) -> ruse_hyper::Serve + Send + 'static,
    {
        if let Some(config) = self.config.as_mut() {
            config.configure = Some(Box::new(configure));
        }
        self
    }
}

impl Future for Serve {
    type Output = Result<(), RestartError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.as_mut().get_mut();
        if !this.validated {
            this.validated = true;
            if let Some(router) = this.router.as_ref()
                && let Err(error) = router.validate()
            {
                this.address = None;
                this.router = None;
                this.config = None;
                this.running = Some(Box::pin(std::future::ready(Err(RestartError::Validation(
                    error,
                )))));
            }
        }
        if this.running.is_none() {
            let address = this.address.as_mut().expect("address future missing");
            match address.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => {
                    this.address = None;
                    this.router = None;
                    this.config = None;
                    this.running = Some(Box::pin(std::future::ready(Err(RestartError::Io(error)))));
                }
                Poll::Ready(Ok(candidates)) => {
                    this.address = None;
                    if candidates.is_empty() {
                        this.router = None;
                        this.config = None;
                        this.running = Some(Box::pin(std::future::ready(Err(RestartError::Io(
                            io::Error::new(io::ErrorKind::InvalidInput, "address did not resolve"),
                        )))));
                    } else {
                        let router = this.router.take().expect("router missing");
                        let config = this.config.take().expect("config missing");
                        this.running = Some(Box::pin(async move {
                            serve_candidates(candidates, router, config).await
                        }));
                    }
                }
            }
        }
        this.running
            .as_mut()
            .expect("server future missing")
            .as_mut()
            .poll(cx)
    }
}

async fn serve_candidates(
    candidates: Vec<SocketAddr>,
    router: Router,
    config: Config,
) -> Result<(), RestartError> {
    let state_dir = config.state_dir_path();
    let prepare_dir = state_dir.clone();
    let cleanup_candidates = candidates.clone();
    state_task(move || {
        state::prepare_state_dir(&prepare_dir)?;
        platform::cleanup_stale_control_files(&prepare_dir, &cleanup_candidates);
        Ok(())
    })
    .await
    .map_err(as_state_error)?;

    let mut router = Some(router);
    let deadline = Instant::now() + STARTUP_RETRY_TIMEOUT;
    loop {
        match find_active(&state_dir, &candidates).await? {
            Discovery::Active(active) => {
                let router = router.take().expect("router is only used once");
                return Box::pin(take_over(active, router, config, state_dir)).await;
            }
            Discovery::Pending => {
                if Instant::now() >= deadline {
                    return Err(RestartError::Protocol(
                        "another handoff is still in progress".into(),
                    ));
                }
                sleep(Duration::from_millis(25)).await;
            }
            Discovery::None { stale } => match bind_public_with_stale(&stale, &candidates) {
                Ok((listener, clone, public)) => {
                    let router = router.take().expect("router is only used once");
                    return Box::pin(start_fresh(
                        listener, clone, public, router, config, state_dir,
                    ))
                    .await;
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                    if Instant::now() >= deadline {
                        return Err(RestartError::Io(error));
                    }
                    sleep(Duration::from_millis(25)).await;
                }
                Err(error) => return Err(RestartError::Io(error)),
            },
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

async fn probe_control_async(
    endpoint: state::ControlEndpoint,
    token: String,
    epoch: u64,
    pid: u32,
    timeout: Duration,
) -> Result<platform::Probe, RestartError> {
    tokio::task::spawn_blocking(move || {
        platform::probe_control(&endpoint, &token, epoch, pid, timeout)
    })
    .await
    .map_err(|error| RestartError::Io(io::Error::other(error)))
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

async fn remove_stale_state(
    state_dir: &Path,
    path: &Path,
    state: &StateFile,
) -> Result<bool, RestartError> {
    let cleanup_path = path.to_path_buf();
    let cleanup_token = state.token.clone();
    let cleanup_epoch = state.epoch;
    let removed = state_task(move || {
        state::remove_stale_if_matches(&cleanup_path, &cleanup_token, cleanup_epoch)
    })
    .await
    .map_err(as_state_error)?;
    if removed {
        platform::remove_stale_endpoint(&state.control, state_dir, &state.token);
    }
    Ok(removed)
}

#[allow(clippy::too_many_lines)]
async fn find_active(
    state_dir: &Path,
    candidates: &[SocketAddr],
) -> Result<Discovery, RestartError> {
    let mut pending = false;
    let mut stale_addresses = Vec::new();
    for &address in candidates {
        let path = state::state_path(state_dir, address);
        let read_path = path.clone();
        let Some(state) = state_task(move || state::read_state(&read_path))
            .await
            .map_err(as_state_error)?
        else {
            continue;
        };
        if let Err(error) = validate_state(&state, address, state_dir) {
            if platform::validate_endpoint(&state.control, state_dir) {
                let connect_dead = matches!(
                    platform::connect(&state.control).await,
                    Err(ref connect_error) if is_stale_connection_error(connect_error)
                );
                let pid_dead = state.pid != 0 && !platform::process_is_alive(state.pid);
                if connect_dead || pid_dead {
                    let _ = remove_stale_state(state_dir, &path, &state).await;
                    if state.public == address {
                        stale_addresses.push(address);
                    }
                    continue;
                }
            }
            return Err(error);
        }
        if !state.accepted {
            if state.pid != 0 && !platform::process_is_alive(state.pid) {
                let _ = remove_stale_state(state_dir, &path, &state).await;
                if state.public == address {
                    stale_addresses.push(address);
                }
                continue;
            }
            match platform::connect(&state.control).await {
                Ok(stream) => {
                    drop(stream);
                    pending = true;
                    continue;
                }
                Err(error) if is_stale_connection_error(&error) => {
                    let removed = remove_stale_state(state_dir, &path, &state).await?;
                    if removed {
                        if state.public == address {
                            stale_addresses.push(address);
                        }
                    } else {
                        pending = true;
                    }
                    continue;
                }
                Err(error) => {
                    return Err(as_state_error(RestartError::Io(error)));
                }
            }
        }
        if state.pid != 0 && !platform::process_is_alive(state.pid) {
            let _ = remove_stale_state(state_dir, &path, &state).await;
            stale_addresses.push(state.public);
            continue;
        }
        match probe_control_async(
            state.control.clone(),
            state.token.clone(),
            state.epoch,
            state.pid,
            platform::CONNECT_TIMEOUT,
        )
        .await?
        {
            platform::Probe::Alive => match platform::connect(&state.control).await {
                Ok(stream) if platform::connection_matches_pid(&stream, state.pid) => {
                    return Ok(Discovery::Active(ActiveProcess {
                        state,
                        path,
                        stream,
                    }));
                }
                Ok(_) => {
                    pending = true;
                }
                Err(error) if is_stale_connection_error(&error) => {
                    let _ = remove_stale_state(state_dir, &path, &state).await;
                    stale_addresses.push(state.public);
                }
                Err(error) => return Err(RestartError::Io(error)),
            },
            platform::Probe::Dead => {
                let _ = remove_stale_state(state_dir, &path, &state).await;
                stale_addresses.push(state.public);
            }
            platform::Probe::Unknown => {
                pending = true;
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

fn as_state_error(error: RestartError) -> RestartError {
    match error {
        RestartError::Io(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
            ) =>
        {
            RestartError::State(error.to_string())
        }
        other => other,
    }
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

fn bind_public_with_stale(
    stale: &[SocketAddr],
    candidates: &[SocketAddr],
) -> io::Result<(std::net::TcpListener, std::net::TcpListener, SocketAddr)> {
    if !stale.is_empty() {
        let mut addresses = Vec::with_capacity(stale.len() + candidates.len());
        addresses.extend_from_slice(stale);
        for address in candidates {
            if !addresses.contains(address) {
                addresses.push(*address);
            }
        }
        return bind_public(&addresses);
    }
    bind_public(candidates)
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

fn to_tokio_listener(listener: std::net::TcpListener) -> io::Result<TcpListener> {
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}

fn build_server(
    listener: TcpListener,
    router: Router,
    config: &mut Config,
    shutdown_rx: watch::Receiver<bool>,
) -> ruse_hyper::Serve {
    let mut server = ruse_hyper::serve(listener, router).drain_options(
        DrainOptions::new()
            .upgrades(UpgradeDrain::Timeout(DEFAULT_DRAIN_TIMEOUT))
            .connection_timeout(DEFAULT_DRAIN_TIMEOUT),
    );
    if let Some(configure) = config.configure.take() {
        server = configure(server);
    }
    server.graceful_shutdown(shutdown_signal(shutdown_rx))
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
    mut config: Config,
    state_dir: PathBuf,
) -> Result<(), RestartError> {
    let token = state::generate_token()?;
    let (control_listener, control_endpoint) = ControlListener::bind(&state_dir, &token).await?;
    let state = StateFile {
        protocol: PROTOCOL_VERSION,
        public,
        pid: std::process::id(),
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
    .await
    .map_err(as_state_error)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let listener = to_tokio_listener(listener)?;
    let server = build_server(listener, router, &mut config, shutdown_rx);
    tokio::pin!(server);
    drive_active(
        server.as_mut(),
        clone,
        control_listener,
        state,
        path.clone(),
        StateOwner { path, token },
        shutdown_tx,
        config.handoff_delay,
        state_dir,
    )
    .await
}

#[allow(clippy::too_many_lines)]
async fn take_over(
    mut active: ActiveProcess,
    router: Router,
    mut config: Config,
    state_dir: PathBuf,
) -> Result<(), RestartError> {
    let retry_deadline = Instant::now() + STARTUP_RETRY_TIMEOUT;
    'takeover: loop {
        if Instant::now() >= retry_deadline {
            return Err(RestartError::Protocol(
                "replacement handoff could not be retried".into(),
            ));
        }
        let new_token = state::generate_token()?;
        let (control_listener, control_endpoint) =
            ControlListener::bind(&state_dir, &new_token).await?;
        let old_state = active.state.clone();
        let state_path = active.path.clone();
        let offered_epoch = old_state
            .epoch
            .checked_add(1)
            .ok_or_else(|| RestartError::State("discovery file epoch cannot be advanced".into()))?;
        let new_offered = StateFile {
            protocol: PROTOCOL_VERSION,
            public: old_state.public,
            pid: std::process::id(),
            control: control_endpoint.clone(),
            token: new_token.clone(),
            epoch: offered_epoch,
            accepted: false,
        };

        let stream = if platform::connection_matches_pid(&active.stream, old_state.pid) {
            Some(platform::into_std(active.stream)?)
        } else {
            None
        };
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            token: old_state.token.clone(),
            epoch: old_state.epoch,
            pid: std::process::id(),
            new_control: control_endpoint,
            new_token: new_token.clone(),
            probe: false,
        };
        let remaining = retry_deadline.saturating_duration_since(Instant::now());
        let exchange_timeout =
            platform::CONTROL_TIMEOUT.min(remaining.max(Duration::from_millis(100)));
        let exchange = match stream {
            Some(stream) => tokio::task::spawn_blocking(
                move || -> io::Result<(std::net::TcpListener, Duration, StdControlStream)> {
                    let mut stream = stream;
                    let deadline = StdInstant::now() + exchange_timeout;
                    platform::set_stream_timeouts(&stream, exchange_timeout)?;
                    write_message_blocking(&mut stream, &hello)?;
                    let (listener, old_delay) = platform::recv_listener(&mut stream, deadline)?;
                    Ok((listener, old_delay, stream))
                },
            )
            .await
            .map_err(|error| RestartError::Io(io::Error::other(error)))?,
            None => Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "the control endpoint is not the recorded owner",
            )),
        };
        let (listener, old_handoff_delay, stream) = match exchange {
            Ok(exchange) => exchange,
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                return Err(RestartError::Protocol(error.to_string()));
            }
            Err(_) => {
                // The old process may have died before handing over the listener,
                // or another replacement may now own it. Re-enter discovery and
                // bind fresh only if the public address is still free.
                drop(control_listener);
                let failed_token = old_state.token.clone();
                let failed_epoch = old_state.epoch;
                loop {
                    match find_active(&state_dir, &[old_state.public]).await? {
                        Discovery::Active(next) => {
                            let same = next.state.token == failed_token
                                && next.state.epoch == failed_epoch;
                            if same {
                                match probe_control_async(
                                    next.state.control.clone(),
                                    next.state.token.clone(),
                                    next.state.epoch,
                                    next.state.pid,
                                    platform::CONNECT_TIMEOUT,
                                )
                                .await?
                                {
                                    platform::Probe::Alive => {
                                        if Instant::now() >= retry_deadline {
                                            return Err(RestartError::Protocol(
                                                "the active process did not complete the handshake"
                                                    .into(),
                                            ));
                                        }
                                        sleep(Duration::from_millis(25)).await;
                                        continue;
                                    }
                                    platform::Probe::Unknown
                                        if platform::process_is_alive(next.state.pid) =>
                                    {
                                        if Instant::now() >= retry_deadline {
                                            return Err(RestartError::Protocol(
                                                "replacement handoff could not be retried".into(),
                                            ));
                                        }
                                        sleep(Duration::from_millis(25)).await;
                                        continue;
                                    }
                                    _ => {
                                        let _ =
                                            remove_stale_state(&state_dir, &next.path, &next.state)
                                                .await;
                                        if Instant::now() >= retry_deadline {
                                            return Err(RestartError::Protocol(
                                                "replacement handoff could not be retried".into(),
                                            ));
                                        }
                                        sleep(Duration::from_millis(25)).await;
                                        continue;
                                    }
                                }
                            }
                            if Instant::now() >= retry_deadline {
                                return Err(RestartError::Protocol(
                                    "replacement handoff could not be retried".into(),
                                ));
                            }
                            sleep(Duration::from_millis(25)).await;
                            active = next;
                            continue 'takeover;
                        }
                        Discovery::Pending => {
                            if Instant::now() >= retry_deadline {
                                return Err(RestartError::Protocol(
                                    "another handoff is still in progress".into(),
                                ));
                            }
                            sleep(Duration::from_millis(25)).await;
                        }
                        Discovery::None { stale } => {
                            match bind_public_with_stale(&stale, &[old_state.public]) {
                                Ok((listener, clone, public)) => {
                                    return Box::pin(start_fresh(
                                        listener, clone, public, router, config, state_dir,
                                    ))
                                    .await;
                                }
                                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                                    if Instant::now() >= retry_deadline {
                                        return Err(RestartError::Io(error));
                                    }
                                    sleep(Duration::from_millis(25)).await;
                                }
                                Err(error) => return Err(RestartError::Io(error)),
                            }
                        }
                    }
                }
            }
        };

        let public_clone = listener.try_clone()?;
        let listener = to_tokio_listener(listener)?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let server = build_server(listener, router, &mut config, shutdown_rx);
        tokio::pin!(server);

        let stream = platform::from_std(stream)?;
        let mut reader = BufReader::new(stream);
        let ready_sent = write_message(reader.get_mut(), &NewMessage::Ready)
            .await
            .is_ok();

        let precommit: Option<u64> = if ready_sent {
            let wait = old_handoff_delay
                .min(MAX_HANDOFF_DELAY)
                .saturating_add(HANDOFF_WAIT_MARGIN);
            let mut deadline = Box::pin(sleep_until(Instant::now() + wait));
            tokio::select! {
                result = &mut server => return result.map_err(RestartError::from),
                () = &mut deadline => None,
                message = read_message::<_, OldMessage>(&mut reader) => match message {
                    Ok(Some(OldMessage::Commit { epoch })) => Some(epoch),
                    Ok(Some(OldMessage::Rejected { reason })) => {
                        return Err(RestartError::Protocol(reason));
                    }
                    Ok(Some(OldMessage::Listener { .. } | OldMessage::Alive { .. }) | None)
                    | Err(_) => None,
                },
            }
        } else {
            None
        };

        let claim_epoch = precommit.unwrap_or(new_offered.epoch);
        let claim_path = state_path.clone();
        let claim_token = new_token.clone();
        let claim = state_task(move || state::claim_state(&claim_path, &claim_token, claim_epoch))
            .await
            .map_err(as_state_error)?;
        let active_state = match claim {
            state::ClaimResult::Claimed | state::ClaimResult::AlreadyAccepted => Some(StateFile {
                epoch: claim_epoch,
                accepted: true,
                ..new_offered.clone()
            }),
            state::ClaimResult::Aborted => {
                let read_path = state_path.clone();
                let current = state_task(move || state::read_state(&read_path))
                    .await
                    .map_err(as_state_error)?;
                match current {
                    Some(current)
                        if current.accepted
                            && current.token == old_state.token
                            && current.epoch >= old_state.epoch =>
                    {
                        let old_reachable = match platform::connect(&old_state.control).await {
                            Ok(stream) => platform::connection_matches_pid(&stream, old_state.pid),
                            Err(error) if is_stale_connection_error(&error) => false,
                            Err(_) => true,
                        };
                        if old_reachable {
                            None
                        } else {
                            let Some(next_epoch) = current.epoch.checked_add(1) else {
                                return Err(RestartError::State(
                                    "discovery file epoch cannot be advanced".into(),
                                ));
                            };
                            let takeover_state = StateFile {
                                accepted: true,
                                epoch: next_epoch,
                                ..new_offered.clone()
                            };
                            let path = state_path.clone();
                            let old_token = current.token.clone();
                            let old_epoch = current.epoch;
                            let state_for_write = takeover_state.clone();
                            let ok = state_task(move || {
                                state::takeover_if_old(
                                    &path,
                                    &old_token,
                                    old_epoch,
                                    &state_for_write,
                                )
                            })
                            .await
                            .map_err(as_state_error)?;
                            ok.then_some(takeover_state)
                        }
                    }
                    None => {
                        let old_reachable = match platform::connect(&old_state.control).await {
                            Ok(stream) => platform::connection_matches_pid(&stream, old_state.pid),
                            Err(error) if is_stale_connection_error(&error) => false,
                            Err(_) => true,
                        };
                        if old_reachable {
                            None
                        } else {
                            let takeover_state = StateFile {
                                accepted: true,
                                epoch: claim_epoch,
                                ..new_offered.clone()
                            };
                            let path = state_path.clone();
                            let state_for_write = takeover_state.clone();
                            let wrote =
                                state_task(move || state::write_if_absent(&path, &state_for_write))
                                    .await
                                    .map_err(as_state_error)?;
                            wrote.then_some(takeover_state)
                        }
                    }
                    _ => None,
                }
            }
        };
        let Some(active_state) = active_state else {
            return Err(RestartError::Protocol(
                "the handoff was aborted or replaced by another process".into(),
            ));
        };
        if precommit.is_some() {
            let _ = write_message(reader.get_mut(), &NewMessage::Committed).await;
        }
        drop(reader);
        let verify_path = state_path.clone();
        let verify_token = new_token.clone();
        let verify_epoch = active_state.epoch;
        let still_owned =
            state_task(move || state::commit_accepted(&verify_path, &verify_token, verify_epoch))
                .await
                .map_err(as_state_error)?;
        if !still_owned {
            return Err(RestartError::Protocol(
                "the handoff was fenced before activation".into(),
            ));
        }

        return drive_active(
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
            config.handoff_delay,
            state_dir,
        )
        .await;
    }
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
    handoff_delay: Duration,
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
        handoff_generation: AtomicU64::new(0),
        handoff_delay,
        handlers: Mutex::new(HandlerRegistry::default()),
        preauth_tasks: Mutex::new(HashMap::new()),
        next_handler: AtomicU64::new(1),
        state_dir,
    });
    let mut control_task = TaskGuard(Some(tokio::spawn(control_accept_loop(
        Arc::clone(&shared),
        control_listener,
    ))));
    let _ownership_monitor = TaskGuard(Some(tokio::spawn(ownership_monitor(Arc::clone(&shared)))));

    let result = server.await;
    let _ = shutdown_tx.send_replace(true);
    take_public_listener(&shared);
    stop_handlers(Arc::clone(&shared)).await;
    if let Some(handle) = control_task.take() {
        let _ = handle.await;
    }
    cleanup_owner(owner).await;
    result?;
    Ok(())
}

async fn ownership_monitor(shared: Arc<ControlShared>) {
    loop {
        sleep(Duration::from_millis(100)).await;
        if *shared.shutdown.borrow() {
            return;
        }
        let generation_before = shared.handoff_generation.load(Ordering::SeqCst);
        let path = shared.state_path.clone();
        let Ok(Ok(current)) = tokio::task::spawn_blocking(move || state::read_state(&path)).await
        else {
            continue;
        };
        let Ok(handoff) = shared.handoff.try_lock() else {
            continue;
        };
        if *handoff != HandoffState::Idle
            || shared.handoff_generation.load(Ordering::SeqCst) != generation_before
        {
            continue;
        }
        let expected = shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        drop(handoff);
        let owned = current.as_ref().is_some_and(|current| {
            current.token == expected.token && current.epoch == expected.epoch && current.accepted
        });
        if !owned {
            let _ = shared.shutdown.send_replace(true);
            return;
        }
    }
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

#[derive(Default)]
struct HandlerRegistry {
    closed: bool,
    count: usize,
    streams: HashMap<u64, StdControlStream>,
    threads: Vec<JoinHandle<()>>,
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
    handoff_generation: AtomicU64,
    handoff_delay: Duration,
    handlers: Mutex<HandlerRegistry>,
    preauth_tasks: Mutex<HashMap<u64, tokio::task::JoinHandle<()>>>,
    next_handler: AtomicU64,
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
        let (streams, threads) = {
            let mut registry = shared
                .handlers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.closed = true;
            let streams: Vec<StdControlStream> =
                registry.streams.drain().map(|(_, stream)| stream).collect();
            let threads = std::mem::take(&mut registry.threads);
            (streams, threads)
        };
        for stream in &streams {
            platform::shutdown_stream(stream);
        }
        drop(streams);
        for handle in threads {
            let _ = handle.join();
        }
        let tasks = {
            let mut tasks = shared
                .preauth_tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *tasks)
        };
        for (_, handle) in tasks {
            handle.abort();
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
                    let Some(peer_pid) = platform::authenticated_peer_pid(&stream) else {
                        drop(stream);
                        continue;
                    };
                    let id = shared.next_handler.fetch_add(1, Ordering::SeqCst);
                    let task_shared = Arc::clone(&shared);
                    let handle = tokio::spawn(async move {
                        preauth_handoff(task_shared, stream, peer_pid).await;
                    });
                    let mut tasks = shared
                        .preauth_tasks
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    tasks.retain(|_, handle| !handle.is_finished());
                    tasks.insert(id, handle);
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

struct PendingRepair {
    offered: StateFile,
    old: StateFile,
}

struct HandoffAbort {
    restored: Option<StateFile>,
    repair: Option<Box<PendingRepair>>,
}

impl HandoffAbort {
    fn none() -> Self {
        Self {
            restored: None,
            repair: None,
        }
    }

    fn restored(restored: StateFile) -> Self {
        Self {
            restored: Some(restored),
            repair: None,
        }
    }

    fn restored_with_repair(restored: StateFile, offered: &StateFile) -> Self {
        let old = restored.clone();
        Self {
            restored: Some(restored),
            repair: Some(Box::new(PendingRepair {
                offered: offered.clone(),
                old,
            })),
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn preauth_handoff(shared: Arc<ControlShared>, stream: ControlStream, peer_pid: u32) {
    let mut reader = BufReader::new(stream);
    let Ok(Ok(Some(hello))) = tokio::time::timeout(
        platform::CONTROL_TIMEOUT,
        read_message::<_, Hello>(&mut reader),
    )
    .await
    else {
        return;
    };
    let current = shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if hello.probe {
        if hello.protocol == PROTOCOL_VERSION
            && hello.pid != 0
            && platform::validate_peer_pid(peer_pid, hello.pid)
            && hello.token == current.token
            && hello.epoch == current.epoch
            && current.accepted
        {
            let _ = write_message(
                reader.get_mut(),
                &OldMessage::Alive {
                    token: current.token.clone(),
                    epoch: current.epoch,
                },
            )
            .await;
        }
        return;
    }
    if hello.protocol != PROTOCOL_VERSION
        || hello.pid == 0
        || !platform::validate_peer_pid(peer_pid, hello.pid)
        || hello.token != current.token
        || hello.epoch != current.epoch
        || !current.accepted
        || !valid_token(&hello.new_token)
        || hello.new_token == current.token
        || !platform::validate_endpoint(&hello.new_control, &shared.state_dir)
    {
        let _ = write_message(
            reader.get_mut(),
            &OldMessage::Rejected {
                reason: "the handoff is stale".into(),
            },
        )
        .await;
        return;
    }
    if *shared.shutdown.borrow() {
        let _ = write_message(
            reader.get_mut(),
            &OldMessage::Rejected {
                reason: "the active process is shutting down".into(),
            },
        )
        .await;
        return;
    }
    let Ok(mut stream) = platform::into_std(reader.into_inner()) else {
        return;
    };
    let clone = platform::try_clone_stream(&stream).ok();
    let id = shared.next_handler.fetch_add(1, Ordering::SeqCst);
    let thread_shared = Arc::clone(&shared);
    let mut registry = shared
        .handlers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if registry.closed || *shared.shutdown.borrow() || registry.count >= MAX_HANDOFF_HANDLERS {
        drop(registry);
        reject_handoff(&mut stream, "another handoff is already in progress");
        return;
    }
    registry.count += 1;
    if let Some(clone) = clone {
        registry.streams.insert(id, clone);
    }
    let spawned = std::thread::Builder::new()
        .name("ruse-restart-handoff".into())
        .spawn(move || {
            handle_handoff(&thread_shared, stream, &hello, peer_pid);
            let mut registry = thread_shared
                .handlers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.count = registry.count.saturating_sub(1);
            registry.streams.remove(&id);
        });
    if let Ok(handle) = spawned {
        registry.threads.retain(|thread| !thread.is_finished());
        registry.threads.push(handle);
    } else {
        registry.count = registry.count.saturating_sub(1);
        if let Some(mut clone) = registry.streams.remove(&id) {
            reject_handoff(&mut clone, "the handoff could not be started");
        }
    }
}

fn handle_handoff(
    shared: &Arc<ControlShared>,
    mut stream: StdControlStream,
    hello: &Hello,
    peer_pid: u32,
) {
    if platform::set_stream_timeouts(&stream, platform::CONTROL_TIMEOUT).is_err() {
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
    let current = shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if hello.protocol != PROTOCOL_VERSION
        || hello.token != current.token
        || hello.epoch != current.epoch
        || !current.accepted
    {
        *state = HandoffState::Idle;
        reject_handoff(&mut stream, "the handoff is stale");
        return;
    }
    *state = HandoffState::InProgress;
    shared.handoff_generation.fetch_add(1, Ordering::SeqCst);
    let outcome = perform_handoff(shared, &mut stream, &current, hello, peer_pid);
    match outcome {
        Ok(()) => {
            *state = HandoffState::Committed;
            shared.handoff_generation.fetch_add(1, Ordering::SeqCst);
            take_public_listener(shared);
            let _ = shared.shutdown.send_replace(true);
        }
        Err(abort) => {
            if let Some(repair) = abort.repair {
                let fallback = PendingRepair {
                    offered: repair.offered.clone(),
                    old: repair.old.clone(),
                };
                let thread_shared = Arc::clone(shared);
                let spawned = std::thread::Builder::new()
                    .name("ruse-restart-state-repair".into())
                    .spawn(move || repair_state(&thread_shared, &repair));
                if let Ok(handle) = spawned {
                    let mut registry = shared
                        .handlers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    registry.threads.retain(|thread| !thread.is_finished());
                    registry.threads.push(handle);
                } else {
                    drop(state);
                    repair_state(shared, &fallback);
                }
            } else {
                if let Some(restored) = abort.restored {
                    *shared
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = restored;
                }
                *state = HandoffState::Idle;
                shared.handoff_generation.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

fn repair_state(shared: &Arc<ControlShared>, repair: &PendingRepair) {
    loop {
        if *shared.shutdown.borrow() {
            return;
        }
        match resolve_offer_finalize(shared, &repair.offered, &repair.old) {
            Ok(()) => {
                let mut state = shared
                    .handoff
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *state = HandoffState::Committed;
                shared.handoff_generation.fetch_add(1, Ordering::SeqCst);
                drop(state);
                take_public_listener(shared);
                let _ = shared.shutdown.send_replace(true);
                return;
            }
            Err(abort) if abort.repair.is_none() => {
                let mut state = shared
                    .handoff
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(restored) = abort.restored {
                    *shared
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = restored;
                }
                *state = HandoffState::Idle;
                shared.handoff_generation.fetch_add(1, Ordering::SeqCst);
                return;
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn wait_for_owner(shared: &ControlShared, current: &StateFile) -> platform::Probe {
    let deadline = StdInstant::now() + Duration::from_secs(10);
    loop {
        if *shared.shutdown.borrow() {
            return platform::Probe::Unknown;
        }
        let remaining = deadline.saturating_duration_since(StdInstant::now());
        if remaining.is_zero() {
            return platform::Probe::Unknown;
        }
        let result = platform::probe_control(
            &current.control,
            &current.token,
            current.epoch,
            current.pid,
            remaining.min(platform::CONNECT_TIMEOUT),
        );
        match result {
            platform::Probe::Alive | platform::Probe::Dead => return result,
            platform::Probe::Unknown => {
                if !platform::process_is_alive(current.pid) {
                    return platform::Probe::Dead;
                }
                std::thread::sleep(Duration::from_millis(50).min(remaining));
            }
        }
    }
}

#[allow(
    clippy::needless_continue,
    clippy::match_same_arms,
    clippy::too_many_lines,
    clippy::unnested_or_patterns
)]
fn resolve_offer_finalize(
    shared: &ControlShared,
    offered: &StateFile,
    old_restored: &StateFile,
) -> Result<(), HandoffAbort> {
    let mut io_retries = 0u32;
    let mut unaccepted_waits = 0u32;
    loop {
        if *shared.shutdown.borrow() {
            return Err(HandoffAbort::none());
        }
        match state::finalize_offer(
            &shared.state_path,
            &offered.token,
            offered.epoch,
            old_restored,
        ) {
            Ok(state::OfferCheck::NewAccepted(current))
            | Ok(state::OfferCheck::Superseded(current))
                if current.accepted =>
            {
                if *shared.shutdown.borrow() {
                    return Err(HandoffAbort::none());
                }
                if wait_for_owner(shared, &current) == platform::Probe::Alive {
                    return Ok(());
                }
                if *shared.shutdown.borrow() {
                    return Err(HandoffAbort::none());
                }
                match state::restore_old_fenced(
                    &shared.state_path,
                    &current.token,
                    current.epoch,
                    Some(true),
                    old_restored,
                ) {
                    Ok(Some(restored)) => return Err(HandoffAbort::restored(restored)),
                    Ok(None) => {
                        std::thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    Err(_) => {
                        io_retries += 1;
                        if io_retries < 100 {
                            std::thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                        return Err(HandoffAbort::restored_with_repair(
                            old_restored.clone(),
                            offered,
                        ));
                    }
                }
            }
            Ok(state::OfferCheck::NewAccepted(_)) => return Err(HandoffAbort::none()),
            Ok(state::OfferCheck::Superseded(current)) => {
                unaccepted_waits += 1;
                if unaccepted_waits < 100 {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                match state::restore_old_fenced(
                    &shared.state_path,
                    &current.token,
                    current.epoch,
                    Some(false),
                    old_restored,
                ) {
                    Ok(Some(restored)) => return Err(HandoffAbort::restored(restored)),
                    Ok(None) => {
                        unaccepted_waits = 0;
                        std::thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    Err(_) => {
                        io_retries += 1;
                        if io_retries < 100 {
                            std::thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                        return Err(HandoffAbort::restored_with_repair(
                            old_restored.clone(),
                            offered,
                        ));
                    }
                }
            }
            Ok(
                state::OfferCheck::RestoredOld(restored)
                | state::OfferCheck::OldStillOwner(restored),
            ) => {
                return Err(HandoffAbort::restored(restored));
            }
            Err(_) => {
                io_retries += 1;
                if io_retries < 100 {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                return Err(HandoffAbort::restored_with_repair(
                    old_restored.clone(),
                    offered,
                ));
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn perform_handoff(
    shared: &ControlShared,
    stream: &mut StdControlStream,
    current: &StateFile,
    hello: &Hello,
    peer_pid: u32,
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
    send_result.map_err(|_| HandoffAbort::none())?;

    let ready_deadline = StdInstant::now() + platform::CONTROL_TIMEOUT;
    if !matches!(
        read_message_blocking_with_timeout::<_, NewMessage>(stream, ready_deadline),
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

    let Some(offered_epoch) = current.epoch.checked_add(1) else {
        return Err(HandoffAbort::none());
    };
    let Some(restored_epoch) = current.epoch.checked_add(2) else {
        return Err(HandoffAbort::none());
    };
    let offered = StateFile {
        protocol: PROTOCOL_VERSION,
        public: current.public,
        pid: hello.pid,
        control: hello.new_control.clone(),
        token: hello.new_token.clone(),
        epoch: offered_epoch,
        accepted: false,
    };
    let old_restored = StateFile {
        epoch: restored_epoch,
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
    match read_message_blocking_with_timeout::<_, NewMessage>(stream, committed_deadline) {
        Ok(Some(NewMessage::Committed)) => {
            match state::commit_accepted(&shared.state_path, &offered.token, offered.epoch) {
                Ok(true) => Ok(()),
                _ => resolve_offer_finalize(shared, &offered, &old_restored),
            }
        }
        Err(error) if is_timeout_error(&error) => {
            resolve_offer_finalize(shared, &offered, &old_restored)
        }
        _ => resolve_offer_finalize(shared, &offered, &old_restored),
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

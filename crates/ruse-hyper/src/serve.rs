//! The Hyper server.

use std::{
    any::Any,
    cell::RefCell,
    fmt,
    future::{Future, poll_fn},
    io,
    net::SocketAddr,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use futures_core::Stream;
use futures_util::{FutureExt, stream::FuturesUnordered};
use hyper::{
    Request, Response, Uri,
    body::Incoming,
    header::{HeaderValue, SEC_WEBSOCKET_KEY},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use ruse::{
    PeerAddr, Router, Spawner, Timer, ValidationError,
    bytes::{Bytes, BytesMut},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        watch,
    },
    task::JoinHandle,
};

use crate::IntoListener;
#[cfg(feature = "websocket")]
use crate::ws;

/// A failure from [`serve`].
///
/// [`serve`] only returns when the server never started, so every variant
/// means nothing is being served. It implements
/// [`std::error::Error`], with the underlying error as its
/// [`source`](std::error::Error::source).
///
/// ```
/// use ruse::{Endpoint, Request, Responses, Router, Input};
/// use ruse_hyper::ServeError;
///
/// async fn ok(_req: Request<Input>) -> ruse::Result<Responses<()>> {
///     Ok(Responses::empty())
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// // Two endpoints on the same route fail validation before anything is bound.
/// let router = Router::new()
///     .with(Endpoint::<Input>::get("first", "/same").handle(ok))
///     .with(Endpoint::<Input>::get("second", "/same").handle(ok));
///
/// let error = ruse_hyper::serve("127.0.0.1:0", router).await.unwrap_err();
/// assert!(matches!(error, ServeError::Validation(_)));
/// # }
/// ```
#[derive(Debug)]
pub enum ServeError {
    /// The router did not pass [`Router::validate`], so it was never served.
    ///
    /// No socket was opened.
    Validation(ValidationError),
    /// The listener could not be bound.
    ///
    /// Once the listener is bound, accept failures no longer end the server:
    /// see [`serve`].
    Io(io::Error),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "the router is invalid: {error}"),
            Self::Io(error) => write!(f, "the server failed: {error}"),
        }
    }
}

impl std::error::Error for ServeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            Self::Io(error) => Some(error),
        }
    }
}

impl From<ValidationError> for ServeError {
    fn from(error: ValidationError) -> Self {
        Self::Validation(error)
    }
}

impl From<io::Error> for ServeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type ServerFuture = Pin<Box<dyn Future<Output = io::Result<ServerParts>> + Send>>;
type ShutdownFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
type CleanupFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
type RunningFuture = Pin<Box<dyn Future<Output = Result<(), ServeError>> + Send>>;

/// The listener and optional lifecycle hooks returned by [`IntoServer`].
pub struct ServerParts {
    listener: TcpListener,
    shutdown: Option<ShutdownFuture>,
    on_drain: Option<Box<dyn FnOnce() + Send>>,
    cleanup: Option<CleanupFuture>,
    guard: Option<Box<dyn Any + Send>>,
}

impl fmt::Debug for ServerParts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerParts")
            .field("listener", &self.listener)
            .field("shutdown", &self.shutdown.is_some())
            .field("on_drain", &self.on_drain.is_some())
            .field("cleanup", &self.cleanup.is_some())
            .field("guard", &self.guard.is_some())
            .finish()
    }
}

impl ServerParts {
    /// Wraps a bound listener with no extra lifecycle hooks.
    pub fn new(listener: TcpListener) -> Self {
        Self {
            listener,
            shutdown: None,
            on_drain: None,
            cleanup: None,
            guard: None,
        }
    }

    /// Sets a callback invoked when graceful draining starts, before the
    /// listener is dropped and existing connections drain.
    ///
    /// The callback only runs when a shutdown future (from either
    /// [`ServerParts::shutdown`] or [`Serve::graceful_shutdown`]) resolves.
    /// It runs inline on the server task, so it should be quick and must not
    /// block.
    #[must_use = "configured server parts must be passed to ruse_hyper::serve"]
    pub fn on_drain<F>(mut self, callback: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        self.on_drain = Some(Box::new(callback));
        self
    }

    /// Adds a graceful-shutdown future. Resolving it starts a graceful drain,
    /// just like [`Serve::graceful_shutdown`]; either signal can start shutdown.
    #[must_use = "configured server parts must be passed to ruse_hyper::serve"]
    pub fn shutdown<F>(mut self, shutdown: F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.shutdown = Some(Box::pin(shutdown));
        self
    }

    /// Adds work awaited after the server finishes draining.
    #[must_use = "configured server parts must be passed to ruse_hyper::serve"]
    pub fn cleanup<F>(mut self, cleanup: F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.cleanup = Some(Box::pin(cleanup));
        self
    }

    /// Attaches a guard dropped when the server future finishes or is cancelled.
    #[must_use = "configured server parts must be passed to ruse_hyper::serve"]
    pub fn guard<G>(mut self, guard: G) -> Self
    where
        G: Any + Send + 'static,
    {
        self.guard = Some(Box::new(guard));
        self
    }
}

/// A listener source for [`serve`] that may also provide lifecycle hooks.
///
/// Implemented automatically for every [`IntoListener`]. Other sources can
/// return [`ServerParts`] to contribute an extra shutdown trigger, post-drain
/// cleanup, or a drop guard alongside the listener.
pub trait IntoServer {
    /// Produces the bound listener and optional lifecycle hooks.
    fn into_server(self) -> Pin<Box<dyn Future<Output = io::Result<ServerParts>> + Send>>;
}

impl<T: IntoListener> IntoServer for T {
    fn into_server(self) -> Pin<Box<dyn Future<Output = io::Result<ServerParts>> + Send>> {
        let listener = self.into_listener();
        Box::pin(async move {
            let listener = listener.await?;
            Ok(ServerParts::new(listener))
        })
    }
}

/// A configured server builder returned by [`serve`].
///
/// The server does not start until this value is awaited. Configure it with
/// builder methods before awaiting:
///
/// ```no_run
/// # use std::time::Duration;
/// # use ruse::Router;
/// # use ruse_hyper::{DrainOptions, UpgradeDrain};
/// # async fn run(router: Router, shutdown: impl std::future::Future<Output = ()> + Send + 'static) {
/// ruse_hyper::serve("0.0.0.0:3000", router)
///     .graceful_shutdown(shutdown)
///     .drain_options(
///         DrainOptions::new()
///             .upgrades(UpgradeDrain::Immediate)
///             .connection_timeout(Duration::from_secs(10)),
///     )
///     .await
///     .unwrap();
/// # }
/// ```
///
/// Without [`Serve::graceful_shutdown`], dropping the awaited server closes
/// the listener while accepted connections keep running. With a shutdown
/// future, resolving it starts a graceful drain; dropping the server future
/// while it is draining force-closes remaining connections.
#[must_use = "servers do nothing unless you `.await` or poll them"]
pub struct Serve {
    listener: Option<ServerFuture>,
    router: Option<Router>,
    shutdown: Option<ShutdownFuture>,
    drain: DrainOptions,
    validated: bool,
    running: Option<RunningFuture>,
}

impl fmt::Debug for Serve {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Serve")
            .field("drain", &self.drain)
            .field("graceful", &self.shutdown.is_some())
            .finish_non_exhaustive()
    }
}

/// Validates `router` and returns a [`Serve`] builder for `listener`.
///
/// The router is checked with [`Router::validate`] before the listener is
/// polled, so an invalid router fails without opening a socket when the
/// builder is awaited. Accepted connections are then served over HTTP/1.1 by
/// Tokio tasks, batched into a small number of shards that grows with
/// concurrency up to the runtime's worker count; see the
/// [crate documentation](crate) for streaming, `WebSocket`s, the [`Timer`],
/// the [`Spawner`], and shutdown.
///
/// Call it from inside a Tokio runtime with the time driver enabled and await
/// the builder to start serving. The server runs until its future is dropped
/// or its graceful shutdown signal resolves.
///
/// A failed `accept` doesn't stop the server. A connection that was reset
/// or aborted before it was accepted is skipped, and any other error, such as
/// running out of file descriptors, pauses accepting for a second before
/// trying again, so the server recovers once resources are freed.
///
/// ```no_run
/// # use ruse::Router;
/// # async fn run(router: Router) {
/// ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
/// # }
/// ```
///
/// # Errors
///
/// Returns [`ServeError::Validation`] when the router is invalid,
/// and [`ServeError::Io`] when the listener cannot be bound. Errors on an
/// individual connection are not reported; that connection is closed and the
/// server keeps running.
pub fn serve<L>(listener: L, router: Router) -> Serve
where
    L: IntoServer,
{
    Serve {
        listener: Some(listener.into_server()),
        router: Some(router),
        shutdown: None,
        drain: DrainOptions::default(),
        validated: false,
        running: None,
    }
}

impl Serve {
    /// Resolves `shutdown` to drain the server gracefully.
    ///
    /// When `shutdown` resolves, the listener is closed and no new
    /// connections are accepted. Connections that are already being served
    /// are asked to close after their current request, and the server waits
    /// for them to finish before resolving. A connection that was accepted
    /// but has not sent a request yet is allowed to complete its first
    /// request before closing.
    ///
    /// Upgraded `WebSocket` handlers and long-lived streaming responses are
    /// waited for by default; use [`DrainOptions`] and [`Serve::drain_options`]
    /// (or the convenience builder methods) to bound them. A timeout around
    /// the `shutdown` future only delays when shutdown starts; it does not
    /// bound draining. Timing out or cancelling the returned server future
    /// does close remaining connections.
    ///
    /// ```no_run
    /// # use ruse::Router;
    /// # async fn run(router: Router) {
    /// let (shutdown, signal) = tokio::sync::oneshot::channel::<()>();
    /// let server = tokio::spawn(
    ///     ruse_hyper::serve("0.0.0.0:3000", router).graceful_shutdown(async {
    ///         let _ = signal.await;
    ///     }),
    /// );
    /// // Later:
    /// let _ = shutdown.send(());
    /// server.await.unwrap().unwrap();
    /// # }
    /// ```
    pub fn graceful_shutdown<F>(mut self, shutdown: F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.shutdown = Some(Box::pin(shutdown));
        self
    }

    /// Sets all drain options at once.
    #[must_use = "configured servers and drain options must be used"]
    pub fn drain_options(mut self, options: DrainOptions) -> Self {
        self.drain = options;
        self
    }

    /// Sets how upgraded connections such as `WebSocket`s drain.
    #[must_use = "configured servers and drain options must be used"]
    pub fn upgrades(mut self, upgrades: UpgradeDrain) -> Self {
        self.drain.upgrades = upgrades;
        self
    }

    /// Sets a hard timeout for non-upgraded connections after shutdown begins.
    #[must_use = "configured servers and drain options must be used"]
    pub fn connection_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.drain.connection_timeout = Some(timeout);
        self
    }

    /// Sets how long a draining upgraded handler may run after its close
    /// signal before it is cancelled.
    #[must_use = "configured servers and drain options must be used"]
    pub fn upgrade_close_grace(mut self, grace: std::time::Duration) -> Self {
        self.drain.upgrade_close_grace = grace;
        self
    }
}

impl Future for Serve {
    type Output = Result<(), ServeError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.as_mut().get_mut();
        if !this.validated {
            this.validated = true;
            if let Some(router) = this.router.as_ref()
                && let Err(error) = router.validate()
            {
                this.listener = None;
                this.router = None;
                this.running = Some(Box::pin(std::future::ready(Err(ServeError::Validation(
                    error,
                )))));
            }
        }
        if this.running.is_none() {
            let listener = this.listener.as_mut().expect("listener future missing");
            match listener.as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(error)) => {
                    this.listener = None;
                    this.router = None;
                    this.running = Some(Box::pin(std::future::ready(Err(ServeError::Io(error)))));
                }
                Poll::Ready(Ok(parts)) => {
                    this.listener = None;
                    let router = this.router.take().expect("router missing");
                    let shutdown = match (this.shutdown.take(), parts.shutdown) {
                        (None, None) => None,
                        (Some(shutdown), None) | (None, Some(shutdown)) => Some(shutdown),
                        (Some(a), Some(b)) => Some(Box::pin(async move {
                            let mut a = a;
                            let mut b = b;
                            tokio::select! {
                                () = &mut a => {}
                                () = &mut b => {}
                            }
                        }) as ShutdownFuture),
                    };
                    let drain = this.drain;
                    let listener = parts.listener;
                    let on_drain = parts.on_drain;
                    let cleanup = parts.cleanup;
                    let guard = parts.guard;
                    let shutdown: Option<ShutdownFuture> = shutdown.map(|shutdown| {
                        Box::pin(async move {
                            shutdown.await;
                            if let Some(on_drain) = on_drain {
                                on_drain();
                            }
                        }) as ShutdownFuture
                    });
                    this.running = Some(Box::pin(async move {
                        let _guard = guard;
                        let result = match shutdown {
                            Some(shutdown) => {
                                serve_listener_graceful(listener, router, shutdown, drain).await
                            }
                            None => serve_listener(listener, router).await,
                        };
                        if let Some(cleanup) = cleanup {
                            cleanup.await;
                        }
                        result
                    }));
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

/// How upgraded connections (currently `WebSocket`s) are handled during a
/// graceful drain configured on [`Serve`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UpgradeDrain {
    /// Wait for upgraded connections to close on their own.
    #[default]
    Wait,
    /// Close upgraded connections as soon as shutdown begins.
    Immediate,
    /// Close upgraded connections if they are still open after this duration.
    Timeout(std::time::Duration),
}

/// Options for graceful draining configured on [`Serve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrainOptions {
    /// How to handle upgraded connections such as `WebSocket`s.
    pub upgrades: UpgradeDrain,
    /// If set, close non-upgraded connections that have not finished this
    /// long after shutdown begins.
    pub connection_timeout: Option<std::time::Duration>,
    /// How long a draining upgraded handler has to close and finish before its
    /// task is cancelled.
    pub upgrade_close_grace: std::time::Duration,
}

impl Default for DrainOptions {
    fn default() -> Self {
        Self {
            upgrades: UpgradeDrain::default(),
            connection_timeout: None,
            upgrade_close_grace: std::time::Duration::from_millis(250),
        }
    }
}

impl DrainOptions {
    /// Creates default drain options (wait for connections and upgrades).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets how upgraded connections drain.
    #[must_use = "configured servers and drain options must be used"]
    pub fn upgrades(mut self, upgrades: UpgradeDrain) -> Self {
        self.upgrades = upgrades;
        self
    }

    /// Sets a hard timeout for non-upgraded connections after shutdown begins.
    #[must_use = "configured servers and drain options must be used"]
    pub fn connection_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.connection_timeout = Some(timeout);
        self
    }

    /// Sets how long a draining upgraded handler may run after its close
    /// signal before it is cancelled.
    #[must_use = "configured servers and drain options must be used"]
    pub fn upgrade_close_grace(mut self, grace: std::time::Duration) -> Self {
        self.upgrade_close_grace = grace;
        self
    }
}

async fn serve_listener(listener: TcpListener, router: Router) -> Result<(), ServeError> {
    let router = Arc::new(router);
    let (drain_tx, drain_rx) = watch::channel(false);
    let (hard_drain_tx, hard_drain_rx) = watch::channel(false);
    let mut shards = ShardPool::new(drain_rx, hard_drain_rx, None);
    // Held for as long as the server runs. Dropping the server future drops
    // the senders, which tells existing connection tasks to keep going.
    let _drain_tx = (drain_tx, hard_drain_tx);
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) if is_connection_error(&error) => continue,
            // Usually `EMFILE`/`ENFILE`: retrying at once would spin, so wait
            // for open connections to finish and free their descriptors.
            Err(_) => {
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        // Disable Nagle so a response is not held back waiting for an ACK
        // when it is written in more than one segment.
        let _ = stream.set_nodelay(true);
        shards.assign(stream, peer, &router);
    }
}

async fn serve_listener_graceful<F>(
    listener: TcpListener,
    router: Router,
    shutdown: F,
    options: DrainOptions,
) -> Result<(), ServeError>
where
    F: Future<Output = ()> + Send,
{
    let router = Arc::new(router);
    let (drain_tx, drain_rx) = watch::channel(false);
    let (hard_drain_tx, hard_drain_rx) = watch::channel(false);
    let tasks = Tasks::new(options.upgrade_close_grace);
    let mut shards = ShardPool::new(drain_rx, hard_drain_rx, Some(Arc::clone(&tasks)));
    let _cancel_guard = GracefulCancelGuard {
        hard_drain_tx: hard_drain_tx.clone(),
        tasks: Arc::clone(&tasks),
    };
    tokio::pin!(shutdown);
    loop {
        let accepted = tokio::select! {
            biased;
            () = &mut shutdown => break,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) if is_connection_error(&error) => continue,
            // Usually `EMFILE`/`ENFILE`: retrying at once would spin, so wait
            // for open connections to finish and free their descriptors while
            // still allowing shutdown to proceed.
            Err(_) => {
                tokio::select! {
                    biased;
                    () = &mut shutdown => break,
                    () = tokio::time::sleep(ACCEPT_BACKOFF) => continue,
                }
            }
        };
        let _ = stream.set_nodelay(true);
        shards.assign(stream, peer, &router);
    }
    drop(listener);
    if matches!(options.upgrades, UpgradeDrain::Immediate) {
        tasks.close_upgraded();
    }
    let upgrade_timeout_task = match options.upgrades {
        UpgradeDrain::Timeout(timeout) => {
            let deadline = tokio::time::Instant::now() + timeout;
            let tasks = Arc::clone(&tasks);
            Some(AbortOnDrop(tokio::spawn(async move {
                tokio::time::sleep_until(deadline).await;
                tasks.close_upgraded();
            })))
        }
        UpgradeDrain::Wait | UpgradeDrain::Immediate => None,
    };
    let connection_timeout_task = options.connection_timeout.map(|timeout| {
        let deadline = tokio::time::Instant::now() + timeout;
        let hard_drain_tx = hard_drain_tx.clone();
        AbortOnDrop(tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let _ = hard_drain_tx.send_replace(true);
        }))
    });
    let _ = drain_tx.send(true);
    for join in shards.shutdown() {
        let _ = join.await;
    }
    drop(connection_timeout_task);
    tasks.wait_zero().await;
    drop(upgrade_timeout_task);
    drop(hard_drain_tx);
    Ok(())
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct GracefulCancelGuard {
    hard_drain_tx: watch::Sender<bool>,
    tasks: Arc<Tasks>,
}

impl Drop for GracefulCancelGuard {
    fn drop(&mut self) {
        let _ = self.hard_drain_tx.send_replace(true);
        self.tasks.close_upgraded();
    }
}

/// Connections driven together by one shard task.
///
/// A shard task polls its connections through a [`FuturesUnordered`], so it
/// wakes once for whichever connection became ready and processes all ready
/// work before parking again. Batching connections this way avoids paying a
/// task wake and scheduler park for every request on a lightly loaded
/// runtime while still scaling out to every worker as concurrency grows. On a
/// multi-worker runtime, two shards are used as soon as there are two
/// connections so one connection's work does not pin all others to a single
/// worker.
const CONNECTIONS_PER_SHARD: usize = 32;

/// A connection accepted by the server, waiting in a shard's queue.
type AssignedConnection = (
    TcpStream,
    SocketAddr,
    ConnectionGuard,
    watch::Receiver<bool>,
    watch::Receiver<bool>,
    Option<Arc<Tasks>>,
);

/// A task driving a group of connections.
struct Shard {
    connections: UnboundedSender<AssignedConnection>,
    active: Arc<AtomicUsize>,
}

/// The connection shards and the number of live connections.
struct ShardPool {
    shards: Vec<Shard>,
    joins: Vec<JoinHandle<()>>,
    active: Arc<AtomicUsize>,
    drain: watch::Receiver<bool>,
    hard_drain: watch::Receiver<bool>,
    tasks: Option<Arc<Tasks>>,
    max: usize,
}

impl ShardPool {
    fn new(
        drain: watch::Receiver<bool>,
        hard_drain: watch::Receiver<bool>,
        tasks: Option<Arc<Tasks>>,
    ) -> Self {
        let max = tokio::runtime::Handle::try_current()
            .map_or(1, |handle| handle.metrics().num_workers().max(1));
        Self {
            shards: Vec::new(),
            joins: Vec::new(),
            active: Arc::new(AtomicUsize::new(0)),
            drain,
            hard_drain,
            tasks,
            max,
        }
    }

    fn assign(&mut self, stream: TcpStream, peer: SocketAddr, router: &Arc<Router>) {
        self.joins.retain(|join| !join.is_finished());
        let active = self.active.fetch_add(1, Ordering::Relaxed) + 1;
        // Use two shards as soon as there are two connections so a lightly
        // loaded multi-worker runtime can use more than one worker, and add
        // more shards as connections grow.
        let desired = if active < 2 || self.max < 2 {
            1
        } else {
            active.div_ceil(CONNECTIONS_PER_SHARD).max(2).min(self.max)
        };
        while self.shards.len() < desired {
            let (connections, incoming) = unbounded_channel();
            let shard_active = Arc::new(AtomicUsize::new(0));
            let join = tokio::spawn(serve_shard(incoming, Arc::clone(router)));
            self.joins.push(join);
            self.shards.push(Shard {
                connections,
                active: shard_active,
            });
        }
        while self.shards.len() > desired {
            let index = self
                .shards
                .iter()
                .enumerate()
                .min_by_key(|(_, shard)| shard.active.load(Ordering::Relaxed))
                .map_or(self.shards.len() - 1, |(index, _)| index);
            self.shards.swap_remove(index);
        }
        let index = self
            .shards
            .iter()
            .enumerate()
            .min_by_key(|(_, shard)| shard.active.load(Ordering::Relaxed))
            .map_or(0, |(index, _)| index);
        let shard = &mut self.shards[index];
        shard.active.fetch_add(1, Ordering::Relaxed);
        let guard = ConnectionGuard::new(Arc::clone(&self.active), Arc::clone(&shard.active));
        let _ = shard.connections.send((
            stream,
            peer,
            guard,
            self.drain.clone(),
            self.hard_drain.clone(),
            self.tasks.clone(),
        ));
    }

    /// Closes the shard queues and returns every shard task so a graceful
    /// shutdown can wait for them.
    fn shutdown(mut self) -> Vec<JoinHandle<()>> {
        self.shards.clear();
        self.joins
    }
}

/// Drives a shard's connections until its channel closes and they finish.
async fn serve_shard(mut incoming: UnboundedReceiver<AssignedConnection>, router: Arc<Router>) {
    let mut connections = FuturesUnordered::new();
    let mut incoming_open = true;
    poll_fn(|cx| {
        loop {
            let mut progress = false;
            if incoming_open {
                loop {
                    match incoming.poll_recv(cx) {
                        Poll::Ready(Some((stream, peer, guard, drain, hard_drain, tasks))) => {
                            let router = Arc::clone(&router);
                            connections.push(async move {
                                let _guard = guard;
                                // The router answers a panicking handler with
                                // a `500`. Anything else that panics, such as
                                // the adapter itself, drops only this
                                // connection, not the shard's others.
                                let connection = serve_connection(
                                    stream, peer, router, drain, hard_drain, tasks,
                                );
                                let _ = AssertUnwindSafe(connection).catch_unwind().await;
                            });
                            progress = true;
                        }
                        Poll::Ready(None) => {
                            incoming_open = false;
                            progress = true;
                            break;
                        }
                        Poll::Pending => break,
                    }
                }
            }
            while let Poll::Ready(Some(())) = Pin::new(&mut connections).poll_next(cx) {
                progress = true;
            }
            if !progress {
                break;
            }
        }
        if connections.is_empty() && !incoming_open {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Decrements the live connection counters when a connection finishes.
struct ConnectionGuard {
    total: Arc<AtomicUsize>,
    shard: Arc<AtomicUsize>,
}

impl ConnectionGuard {
    fn new(total: Arc<AtomicUsize>, shard: Arc<AtomicUsize>) -> Self {
        Self { total, shard }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.total.fetch_sub(1, Ordering::Relaxed);
        self.shard.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How long to pause accepting after an error that isn't about one
/// connection.
const ACCEPT_BACKOFF: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether an accept error only concerns the one connection being accepted.
fn is_connection_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::Interrupted
    )
}

/// Tracks detached tasks, such as upgraded `WebSocket` handlers, so a
/// graceful shutdown can wait for them.
pub(crate) struct Tasks {
    count: watch::Sender<usize>,
    upgraded_close: watch::Sender<bool>,
    #[cfg(feature = "websocket")]
    close_grace: std::time::Duration,
}

impl Tasks {
    pub(crate) fn new(close_grace: std::time::Duration) -> Arc<Self> {
        let (count, _) = watch::channel(0);
        let (upgraded_close, _) = watch::channel(false);
        #[cfg(not(feature = "websocket"))]
        let _ = close_grace;
        Arc::new(Self {
            count,
            upgraded_close,
            #[cfg(feature = "websocket")]
            close_grace,
        })
    }

    #[cfg(feature = "websocket")]
    pub(crate) fn close_grace(&self) -> std::time::Duration {
        self.close_grace
    }

    #[cfg(feature = "websocket")]
    pub(crate) fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        self.count.send_modify(|count| *count += 1);
        let sender = self.count.clone();
        tokio::spawn(async move {
            struct Guard(watch::Sender<usize>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.send_modify(|count| *count -= 1);
                }
            }
            let _guard = Guard(sender);
            future.await;
        });
    }

    #[cfg(feature = "websocket")]
    pub(crate) fn upgraded_close(&self) -> watch::Receiver<bool> {
        self.upgraded_close.subscribe()
    }

    pub(crate) fn close_upgraded(&self) {
        let _ = self.upgraded_close.send_replace(true);
    }

    async fn wait_zero(&self) {
        let mut receiver = self.count.subscribe();
        let _ = receiver.wait_for(|&count| count == 0).await;
    }
}

async fn serve_connection(
    stream: TcpStream,
    peer: SocketAddr,
    router: Arc<Router>,
    mut drain: watch::Receiver<bool>,
    mut hard_drain: watch::Receiver<bool>,
    tasks: Option<Arc<Tasks>>,
) -> Result<(), hyper::Error> {
    let (started_tx, started_rx) = watch::channel(false);
    let in_flight = Arc::new(AtomicBool::new(false));
    let service_in_flight = Arc::clone(&in_flight);
    let service_drain = drain.clone();
    let service = service_fn(move |mut request| {
        let _ = started_tx.send_replace(true);
        service_in_flight.store(true, Ordering::SeqCst);
        let websocket = detach_request(&mut request);
        let router = Arc::clone(&router);
        let tasks = tasks.clone();
        let in_flight = Arc::clone(&service_in_flight);
        let service_drain = service_drain.clone();
        async move {
            let mut response = match handle(&router, request, peer, websocket, tasks).await {
                Ok(response) => response,
                Err(never) => match never {},
            };
            if response.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
                in_flight.store(false, Ordering::SeqCst);
            }
            // A connection that had not completed a request when drain began
            // was left alone so its first request can still be served. Ask
            // Hyper to close it after this response instead.
            if *service_drain.borrow()
                && response.status() != hyper::StatusCode::SWITCHING_PROTOCOLS
            {
                let connection = hyper::header::CONNECTION;
                let existing = response
                    .headers()
                    .get(&connection)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let value = match existing {
                    Some(existing)
                        if existing
                            .split(',')
                            .any(|token| token.trim().eq_ignore_ascii_case("close")) =>
                    {
                        existing
                    }
                    Some(existing) => format!("{existing}, close"),
                    None => "close".to_owned(),
                };
                if let Ok(value) = HeaderValue::from_str(&value) {
                    response.headers_mut().insert(connection, value);
                }
            }
            Ok::<_, std::convert::Infallible>(response)
        }
    });
    let connection = http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(connection);
    if *hard_drain.borrow_and_update() {
        return Ok(());
    }
    let mut draining = *drain.borrow_and_update();
    if draining && *started_rx.borrow() && !in_flight.load(Ordering::SeqCst) {
        connection.as_mut().graceful_shutdown();
    }
    loop {
        tokio::select! {
            result = connection.as_mut() => return result,
            changed = hard_drain.changed() => {
                if changed.is_ok() {
                    if *hard_drain.borrow_and_update() {
                        return Ok(());
                    }
                } else {
                    if *hard_drain.borrow() {
                        return Ok(());
                    }
                    return connection.as_mut().await;
                }
            },
            changed = drain.changed(), if !draining => {
                if changed.is_ok() {
                    if *drain.borrow_and_update() {
                        draining = true;
                        // Close idle connections immediately. In-flight
                        // requests get Connection: close from the service
                        // instead; disabling keep-alive while a 101
                        // handshake is in flight corrupts the upgrade.
                        if *started_rx.borrow() && !in_flight.load(Ordering::SeqCst) {
                            connection.as_mut().graceful_shutdown();
                        }
                    }
                } else {
                    // The plain server future was dropped; keep serving.
                    if *hard_drain.borrow() {
                        return Ok(());
                    }
                    return connection.as_mut().await;
                }
            }
        }
    }
}

/// Copies the URI and header values off Hyper's read buffer.
///
/// Hyper parses them as slices of the connection's read buffer. Holding those
/// slices across the response prevents Hyper from reusing that buffer for the
/// next request, so it allocates a fresh one for every request. Detaching them
/// synchronously before the async handler keeps the read buffer reusable.
///
/// The copies go into a small per-thread slab and are split off as shared
/// bytes, so a small request usually needs no allocation of its own.
fn detach_request(request: &mut Request<Incoming>) -> bool {
    let (has_origin_path, path_len) = {
        let uri = request.uri();
        match (
            uri.scheme().is_none() && uri.authority().is_none(),
            uri.path_and_query(),
        ) {
            (true, Some(path)) => (true, path.as_str().len()),
            _ => (false, 0),
        }
    };
    let absolute_uri = (!has_origin_path).then(|| request.uri().to_string());
    let mut header_bytes = 0;
    let mut websocket = false;
    for (name, value) in request.headers() {
        header_bytes += value.as_bytes().len();
        if name == SEC_WEBSOCKET_KEY {
            websocket = true;
        }
    }
    let total = path_len + header_bytes;
    let buffer = detach_bytes(total, |buffer| {
        if has_origin_path && let Some(path) = request.uri().path_and_query() {
            buffer.extend_from_slice(path.as_str().as_bytes());
        }
        for value in request.headers().values() {
            buffer.extend_from_slice(value.as_bytes());
        }
    });
    let mut cursor = 0;
    if has_origin_path {
        let path = buffer.slice_ref(&buffer[..path_len]);
        if let Ok(uri) = Uri::from_maybe_shared(path) {
            *request.uri_mut() = uri;
        }
        cursor += path_len;
    }
    for value in request.headers_mut().values_mut() {
        let len = value.as_bytes().len();
        let bytes = buffer.slice_ref(&buffer[cursor..cursor + len]);
        cursor += len;
        let sensitive = value.is_sensitive();
        if let Ok(mut owned) = HeaderValue::from_maybe_shared(bytes) {
            if sensitive {
                owned.set_sensitive(true);
            }
            *value = owned;
        }
    }
    if let Some(uri) = absolute_uri
        && let Ok(uri) = uri.parse::<Uri>()
    {
        *request.uri_mut() = uri;
    }
    websocket
}

/// Copies request data into a reusable slab and splits off a shared handle.
const DETACH_SLAB: usize = 1024;
const DETACH_MAX_RETAINED: usize = 16 * 1024;

thread_local! {
    static DETACH_BUFFER: RefCell<BytesMut> = RefCell::new(BytesMut::new());
}

fn detach_bytes(total: usize, fill: impl FnOnce(&mut BytesMut)) -> Bytes {
    if total == 0 {
        return Bytes::new();
    }
    DETACH_BUFFER.with(|cell| {
        if let Ok(mut buffer) = cell.try_borrow_mut() {
            if buffer.capacity() < total {
                *buffer = BytesMut::with_capacity(total.max(DETACH_SLAB));
            }
            fill(&mut buffer);
            debug_assert_eq!(buffer.len(), total);
            let bytes = buffer.split_to(total).freeze();
            if buffer.capacity() > DETACH_MAX_RETAINED {
                *buffer = BytesMut::with_capacity(DETACH_SLAB);
            }
            bytes
        } else {
            let mut buffer = BytesMut::with_capacity(total.max(DETACH_SLAB));
            fill(&mut buffer);
            buffer.split_to(total).freeze()
        }
    })
}

/// Routes one request.
///
/// Both bodies stream: the request body is handed to the router as Hyper's
/// `Incoming`, read only as far as the endpoint needs, and the response body
/// is sent as the router produces it.
/// Tokio's timer is handed to the router for features such as
/// [`Sse::keep_alive`](ruse::Sse::keep_alive), and Tokio's task spawner for
/// [`Endpoint::uninterruptible`](ruse::Endpoint::uninterruptible): the work
/// runs in its own task, so Hyper dropping the response future on disconnect
/// does not cancel it. The connection's peer address goes in as a
/// [`PeerAddr`](ruse::PeerAddr).
async fn handle(
    router: &Router,
    mut request: Request<Incoming>,
    peer: SocketAddr,
    #[cfg_attr(not(feature = "websocket"), allow(unused_variables))] websocket: bool,
    tasks: Option<Arc<Tasks>>,
) -> Result<Response<ruse::Body>, std::convert::Infallible> {
    static TIMER: OnceLock<Timer> = OnceLock::new();
    static SPAWNER: OnceLock<Spawner> = OnceLock::new();
    if request.extensions().is_empty() {
        let extensions = ruse::take_adapter_extensions().unwrap_or_else(|| {
            ruse::adapter_extensions(
                TIMER.get_or_init(|| Timer::new(tokio::time::sleep)).clone(),
                SPAWNER
                    .get_or_init(|| Spawner::new(|future| drop(tokio::spawn(future))))
                    .clone(),
            )
        });
        *request.extensions_mut() = extensions;
    } else {
        ruse::insert_adapter_extensions(
            request.extensions_mut(),
            TIMER.get_or_init(|| Timer::new(tokio::time::sleep)).clone(),
            SPAWNER
                .get_or_init(|| Spawner::new(|future| drop(tokio::spawn(future))))
                .clone(),
        );
    }
    request.extensions_mut().insert(PeerAddr(peer));
    #[cfg(feature = "websocket")]
    let pending = if websocket {
        ws::prepare(&mut request)
    } else {
        None
    };
    let response = router.handle(request).await;
    #[cfg(feature = "websocket")]
    let mut response = response;
    #[cfg(feature = "websocket")]
    if pending.is_some() || !response.extensions().is_empty() {
        ws::finish(&mut response, pending, tasks);
    }
    #[cfg(not(feature = "websocket"))]
    let _ = tasks;
    Ok(response)
}

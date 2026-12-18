//! The Hyper server.

use std::{
    cell::RefCell,
    fmt,
    future::poll_fn,
    io,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
};

use futures_core::Stream;
use futures_util::stream::FuturesUnordered;
use hyper::{
    Request, Response, Uri,
    body::Incoming,
    header::{HeaderValue, SEC_WEBSOCKET_KEY},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use ruse::{
    Router, Spawner, Timer, ValidationError,
    bytes::{Bytes, BytesMut},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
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

/// Validates `router` and serves it on `listener`.
///
/// The router is checked with [`Router::validate`] before the listener is
/// bound, so an invalid router fails without opening a socket. Accepted
/// connections are then served over HTTP/1.1 by Tokio tasks, batched into a
/// small number of shards that grows with concurrency up to the runtime's
/// worker count; see the [crate documentation](crate) for streaming,
/// `WebSocket`s, the [`Timer`] and [`Spawner`] every request receives, and
/// shutdown.
///
/// Call it from inside a Tokio runtime with the time driver enabled. Once the
/// listener is bound the returned future never completes; drop it to stop
/// accepting connections.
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
pub async fn serve<L>(listener: L, router: Router) -> Result<(), ServeError>
where
    L: IntoListener,
{
    router.validate()?;
    let listener = listener.into_listener().await?;
    serve_listener(listener, router).await
}

async fn serve_listener(listener: TcpListener, router: Router) -> Result<(), ServeError> {
    let router = Arc::new(router);
    let mut shards = ShardPool::new();
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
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
        shards.assign(stream, &router);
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

/// A task driving a group of connections.
struct Shard {
    connections: UnboundedSender<(TcpStream, ConnectionGuard)>,
    active: Arc<AtomicUsize>,
}

/// The connection shards and the number of live connections.
struct ShardPool {
    shards: Vec<Shard>,
    active: Arc<AtomicUsize>,
    max: usize,
}

impl ShardPool {
    fn new() -> Self {
        let max = tokio::runtime::Handle::try_current()
            .map_or(1, |handle| handle.metrics().num_workers().max(1));
        Self {
            shards: Vec::new(),
            active: Arc::new(AtomicUsize::new(0)),
            max,
        }
    }

    fn assign(&mut self, stream: TcpStream, router: &Arc<Router>) {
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
            tokio::spawn(serve_shard(incoming, Arc::clone(router)));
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
        let _ = shard.connections.send((stream, guard));
    }
}

/// Drives a shard's connections until its channel closes and they finish.
async fn serve_shard(
    mut incoming: UnboundedReceiver<(TcpStream, ConnectionGuard)>,
    router: Arc<Router>,
) {
    let mut connections = FuturesUnordered::new();
    let mut incoming_open = true;
    poll_fn(|cx| {
        loop {
            let mut progress = false;
            if incoming_open {
                loop {
                    match incoming.poll_recv(cx) {
                        Poll::Ready(Some((stream, guard))) => {
                            let router = Arc::clone(&router);
                            connections.push(async move {
                                let _guard = guard;
                                let _ = serve_connection(stream, router).await;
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

async fn serve_connection(stream: TcpStream, router: Arc<Router>) -> Result<(), hyper::Error> {
    let service = service_fn(|mut request| {
        let websocket = detach_request(&mut request);
        handle(&router, request, websocket)
    });
    http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await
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
/// does not cancel it.
async fn handle(
    router: &Router,
    mut request: Request<Incoming>,
    #[cfg_attr(not(feature = "websocket"), allow(unused_variables))] websocket: bool,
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
        ws::finish(&mut response, pending);
    }
    Ok(response)
}

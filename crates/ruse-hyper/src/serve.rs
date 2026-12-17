//! The Hyper server.

use std::{
    fmt, io,
    sync::{Arc, OnceLock},
};

use hyper::{
    Request, Response, Uri,
    body::{Bytes, Incoming},
    header::HeaderValue,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use ruse::{Router, Spawner, Timer, ValidationError};
use tokio::net::{TcpListener, TcpStream};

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
/// use ruse::{Endpoint, Request, Responses, Router};
/// use ruse_hyper::ServeError;
///
/// async fn ok(_req: Request<()>) -> ruse::Result<Responses<()>> {
///     Ok(Responses::empty())
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// // Two endpoints on the same route fail validation before anything is bound.
/// let router = Router::new()
///     .with(Endpoint::<()>::get("first", "/same").handle(ok))
///     .with(Endpoint::<()>::get("second", "/same").handle(ok));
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
/// bound, so an invalid router fails without opening a socket. Each accepted
/// connection is then served by its own Tokio task over HTTP/1.1; see the
/// [crate documentation](crate) for streaming, `WebSocket`s, the
/// [`Timer`] and [`Spawner`] every request receives, and shutdown.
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
        let router = Arc::clone(&router);
        tokio::spawn(async move {
            let _ = serve_connection(stream, router).await;
        });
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
    let service = service_fn(move |mut request| {
        detach_request(&mut request);
        let router = Arc::clone(&router);
        async move { Ok::<_, std::convert::Infallible>(handle(&router, request).await) }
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
fn detach_request(request: &mut Request<Incoming>) {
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
    let header_bytes: usize = request
        .headers()
        .values()
        .map(|value| value.as_bytes().len())
        .sum();
    let total = path_len + header_bytes;
    let mut buffer = Vec::with_capacity(total);
    if has_origin_path && let Some(path) = request.uri().path_and_query() {
        buffer.extend_from_slice(path.as_str().as_bytes());
    }
    for value in request.headers().values() {
        buffer.extend_from_slice(value.as_bytes());
    }
    let buffer = Bytes::from(buffer);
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
async fn handle(router: &Router, mut request: Request<Incoming>) -> Response<ruse::Body> {
    static TIMER: OnceLock<Timer> = OnceLock::new();
    static SPAWNER: OnceLock<Spawner> = OnceLock::new();
    request
        .extensions_mut()
        .insert(TIMER.get_or_init(|| Timer::new(tokio::time::sleep)).clone());
    request.extensions_mut().insert(
        SPAWNER
            .get_or_init(|| Spawner::new(|future| drop(tokio::spawn(future))))
            .clone(),
    );
    #[cfg(feature = "websocket")]
    let pending = ws::prepare(&mut request);
    let response = router.handle(request).await;
    #[cfg(feature = "websocket")]
    let mut response = response;
    #[cfg(feature = "websocket")]
    ws::finish(&mut response, pending);
    response
}

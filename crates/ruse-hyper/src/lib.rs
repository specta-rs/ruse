//! [Hyper](https://hyper.rs) adapter for [`ruse`](https://crates.io/crates/ruse).
//!
//! [`serve`] validates a [`Router`] and serves it on Tokio using `hyper` 1.
//!
//! ```no_run
//! # use ruse::Router;
//! # async fn run(router: Router) {
//! ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
//! # }
//! ```
#![forbid(unsafe_code)]

use std::{
    fmt,
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Bytes, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use ruse::{Router, ValidationError};
use tokio::net::{TcpListener, TcpStream};

/// A listener [`serve`] can bind.
///
/// Implemented for `&str` and `String` socket addresses, for `(Ipv4Addr, u16)`,
/// `(Ipv6Addr, u16)` and `(IpAddr, u16)` pairs, and for an already-bound
/// [`TcpListener`].
pub trait IntoListener {
    /// Binds the listener.
    fn into_listener(self) -> impl Future<Output = io::Result<TcpListener>> + Send;
}

impl IntoListener for &str {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for String {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for (Ipv4Addr, u16) {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for (Ipv6Addr, u16) {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for (IpAddr, u16) {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for SocketAddr {
    async fn into_listener(self) -> io::Result<TcpListener> {
        TcpListener::bind(self).await
    }
}

impl IntoListener for TcpListener {
    fn into_listener(self) -> impl Future<Output = io::Result<TcpListener>> + Send {
        std::future::ready(Ok(self))
    }
}

/// A failure from [`serve`].
#[derive(Debug)]
pub enum ServeError {
    /// The router did not pass validation, so it was never served.
    Validation(ValidationError),
    /// The listener could not be bound or a connection could not be accepted.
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
/// The router is validated before the listener is bound, so an invalid router
/// fails without opening a socket. Each connection is served by its own Tokio
/// task.
///
/// ```no_run
/// # use ruse::Router;
/// # async fn run(router: Router) {
/// ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
/// # }
/// ```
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
        let (stream, _) = listener.accept().await?;
        let router = Arc::clone(&router);
        tokio::spawn(async move {
            let _ = serve_connection(stream, router).await;
        });
    }
}

async fn serve_connection(stream: TcpStream, router: Arc<Router>) -> Result<(), hyper::Error> {
    let service = service_fn(move |request| {
        let router = Arc::clone(&router);
        async move { Ok::<_, std::convert::Infallible>(handle(&router, request).await) }
    });
    http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .await
}

async fn handle(router: &Router, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    let Ok(body) = body
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
    else {
        let mut response = Response::new(Full::new(Bytes::new()));
        *response.status_mut() = hyper::StatusCode::BAD_REQUEST;
        return response;
    };

    let response = router
        .handle(Request::from_parts(parts, body.to_vec()))
        .await;
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, Full::new(Bytes::from(body)))
}

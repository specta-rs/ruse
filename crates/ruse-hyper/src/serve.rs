//! The Hyper server.

use std::{
    fmt, io,
    sync::{Arc, OnceLock},
};

use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use ruse::{Router, Spawner, Timer, ValidationError};
use tokio::net::{TcpListener, TcpStream};

use crate::{IntoListener, ws};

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
        .with_upgrades()
        .await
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
    let pending = ws::prepare(&mut request);
    let mut response = router.handle(request).await;
    ws::finish(&mut response, pending);
    response
}

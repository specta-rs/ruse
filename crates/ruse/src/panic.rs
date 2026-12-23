//! Catching panics from handlers, middleware and fallbacks.
//!
//! A [`Router`](crate::Router) catches a panic in a request's handler,
//! middleware or fallback and answers that request with an empty `500`
//! instead of unwinding into the server. The response carries a
//! [`Panicked`] extension so [`ServerLayer`](crate::ServerLayer)s, such as
//! `ruse-tracing`, can tell it apart from a `500` the handler chose to send.
//! The panic message is never sent to the client.
//!
//! Catching needs `panic = "unwind"`, the default on native targets. Under
//! `panic = "abort"`, the default for `wasm32-unknown-unknown`, a panic ends
//! the process (or Worker isolate) before anything can catch it, and none of
//! this applies.

use std::{
    any::Any,
    error::Error,
    fmt,
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
};

use futures_util::FutureExt;
use http::{Response as HttpResponse, StatusCode};

use crate::{body::Body, handler::status_response};

/// A caught panic, as a response extension.
///
/// The router inserts it on the empty `500` it sends when a handler,
/// middleware or fallback panics. A [`ServerLayer`](crate::ServerLayer)
/// reads it with `response.extensions().get::<Panicked>()`, and
/// [`CatchPanicLayer`](crate::CatchPanicLayer) turns it into a declared
/// error. It's also the error a response body yields when the stream behind
/// it panics.
///
/// Rust's panic hook has already printed the message and location to
/// `stderr` by the time the router catches the panic, so ruse doesn't log it
/// again.
///
/// ```
/// use ruse::{Body, Endpoint, Panicked, Responses, Router, StatusCode, response, Input};
///
/// const BOOM: Endpoint<Input, response::Ok<String>> = Endpoint::get("boom", "/boom");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(BOOM.handle(|_req| async {
///     if true {
///         panic!("the database is on fire");
///     }
///     Ok(Responses::new(String::new()))
/// }));
///
/// let request = http::Request::get("/boom").body(Body::empty()).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
/// let panicked = response.extensions().get::<Panicked>().unwrap();
/// assert_eq!(panicked.message(), Some("the database is on fire"));
/// // The client sees an empty body, never the message.
/// assert!(response.into_body().collect().await.unwrap().is_empty());
/// # }
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Panicked {
    message: Option<String>,
}

impl Panicked {
    /// Reads the message from a panic payload, such as the error of
    /// [`std::panic::catch_unwind`].
    ///
    /// `panic!("literal")` and `panic!("{formatted}")` carry a `&str` or a
    /// `String`, which become the message. Other payloads, such as those of
    /// [`std::panic::panic_any`], have none.
    #[must_use]
    pub fn from_payload(payload: &(dyn Any + Send)) -> Self {
        let message = payload
            .downcast_ref::<&'static str>()
            .map(|message| (*message).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned());
        Self { message }
    }

    /// The panic's message, or `None` if its payload wasn't a string.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

impl fmt::Debug for Panicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Panicked")
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for Panicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(message) => write!(f, "panicked: {message}"),
            None => f.write_str("panicked"),
        }
    }
}

impl Error for Panicked {}

/// The empty `500` for a caught panic, with its [`Panicked`] extension.
#[cold]
#[allow(clippy::needless_pass_by_value)] // the shape `unwrap_or_else` hands over
pub(crate) fn response(payload: Box<dyn Any + Send>) -> HttpResponse<Body> {
    let mut response = status_response(StatusCode::INTERNAL_SERVER_ERROR);
    response
        .extensions_mut()
        .insert(Panicked::from_payload(&*payload));
    response
}

/// Runs `make`, which builds a response future, and turns a panic while
/// building it into `ready` of a `500`.
///
/// Building a handler's future runs code before the first poll: decoding the
/// request and the synchronous part of a handler closure.
#[inline(always)]
pub(crate) fn guard<T>(make: impl FnOnce() -> T, ready: impl FnOnce(HttpResponse<Body>) -> T) -> T {
    match catch_unwind(AssertUnwindSafe(make)) {
        Ok(value) => value,
        Err(payload) => ready(response(payload)),
    }
}

/// Wraps a response future so a panic while polling it becomes a `500`.
#[inline(always)]
pub(crate) fn catch<F>(future: F) -> impl Future<Output = HttpResponse<Body>> + Send
where
    F: Future<Output = HttpResponse<Body>> + Send,
{
    AssertUnwindSafe(future)
        .catch_unwind()
        .map(|result| result.unwrap_or_else(response))
}

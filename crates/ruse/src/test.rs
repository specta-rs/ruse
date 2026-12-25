//! Test helpers.
//!
//! The test client calls a [`Router`] in memory, so a test
//! exercises the same validation, decoding, routing, middleware and encoding
//! the server does without opening a socket or starting a runtime-specific
//! adapter.
//!
//! [`client`] returns the same [`Client`] the real transports use, such as
//! [`ruse-client`](https://docs.rs/ruse-client)'s [`reqwest`](https://docs.rs/reqwest)
//! one, so a test and production share one encoding. Calls go through the
//! endpoint `const`s: `ENDPOINT.call(&client, Args::new(path, query,
//! headers, payload))`, with [`NoPayload`](crate::NoPayload) for an endpoint
//! without a payload.
//!
//! # Examples
//!
//! ```
//! use ruse::{
//!     Endpoint, HttpStatus, NoPayload, Responses, Router, StatusCode, client::{Args, ClientError}, response, Input,
//! };
//!
//! #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! struct UserPath {
//!     id: u32,
//! }
//!
//! #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
//! struct User {
//!     id: u32,
//!     name: String,
//! }
//!
//! #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! struct UserNotFound {
//!     id: u32,
//! }
//!
//! impl HttpStatus for UserNotFound {
//!     const STATUS: StatusCode = StatusCode::NOT_FOUND;
//! }
//!
//! const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
//!     Endpoint::get("getUser", "/users/:id");
//!
//! fn router() -> Router {
//!     Router::new().with(GET_USER.handle(|req| async move {
//!         match req.path.id {
//!             1 => Ok(Responses::new(User { id: 1, name: "Ferris".into() })),
//!             id => Err(ruse::Errors::new(UserNotFound { id })),
//!         }
//!     }))
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let client = ruse::test::client(router());
//!
//! let user = GET_USER
//!     .call(&client, Args::new(UserPath { id: 1 }, (), (), NoPayload))
//!     .await
//!     .unwrap()
//!     .take::<User, _>()
//!     .unwrap();
//! assert_eq!(user, User { id: 1, name: "Ferris".into() });
//!
//! let Err(ClientError::Declared(errors)) = GET_USER
//!     .call(&client, Args::new(UserPath { id: 2 }, (), (), NoPayload))
//!     .await
//! else {
//!     panic!("expected a 404");
//! };
//! assert_eq!(errors.take::<UserNotFound, _>().unwrap().id, 2);
//! # }
//! ```
//!
//! # Raw requests
//!
//! [`TestRequest`] sends a request through [`Router::handle`] for the
//! HTTP-level cases the typed client hides, such as a status or header on a
//! declared response, an unknown route, a malformed payload or a middleware
//! header. It returns a [`TestResponse`] with the status, headers and
//! buffered body, plus assertion and decoding helpers:
//!
//! ```
//! use ruse::{Endpoint, Input, Responses, Router, StatusCode, response, test::TestRequest};
//!
//! const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new()
//!     .with(PING.handle(|_req| async { Ok(Responses::new("pong".to_owned())) }));
//!
//! TestRequest::get(&router, "/ping")
//!     .header("accept", "application/json")
//!     .send()
//!     .await
//!     .assert_status(StatusCode::OK)
//!     .assert_header("content-type", "application/json")
//!     .assert_json(&"pong");
//! # }
//! ```
//!
//! The builder covers the common request parts: [`query`](TestRequest::query)
//! from a `Serialize` value, [`cookie`](TestRequest::cookie),
//! [`bearer`](TestRequest::bearer), a body in any codec with
//! [`encoded`](TestRequest::encoded), a `multipart/form-data` body with
//! `multipart` (with the `multipart` feature), a request extension such as
//! a [`Spawner`](crate::Spawner) with [`extension`](TestRequest::extension),
//! and a security middleware's credential with
//! [`authenticate`](TestRequest::authenticate). The response checks
//! [`assert_status`](TestResponse::assert_status),
//! [`assert_header`](TestResponse::assert_header),
//! [`assert_header_all`](TestResponse::assert_header_all),
//! [`assert_no_header`](TestResponse::assert_no_header),
//! [`assert_json`](TestResponse::assert_json) and
//! [`assert_error`](TestResponse::assert_error), and every failure names the
//! request, the status and the body.
//!
//! # Typed requests with raw responses
//!
//! [`TestRequest::endpoint`] builds the request from an endpoint const and
//! its [`Args`](crate::client::Args), with the same encoding the client uses,
//! so a test doesn't spell out URLs or JSON by hand.
//! [`TestResponse::decode`] then reads the typed body back from the raw
//! response. See [`TestRequest::endpoint`] for an example.
//!
//! # Streaming responses
//!
//! [`TestRequest::send_streaming`] returns a [`TestStream`] as soon as the
//! head is ready. Read it a chunk at a time, or as server-sent events
//! ([`SseEvent`]) with [`TestStream::next_event`] or
//! [`TestStream::sse_events`]. See [`TestStream`] for an example.
//!
//! # Other services
//!
//! A [`TestRequest`] can target anything that implements [`TestService`]:
//! a [`Router`], a closure from `http::Request<Body>` to a response future,
//! or another crate's service such as `ruse_static::StaticAssets`.
use std::{fmt, future::Future};

mod request;
mod stream;
pub use request::{TestRequest, TestResponse};
pub use stream::{SseEvent, TestStream};

use crate::{
    Body, Router,
    client::{Client, Routes, Transport, TransportFuture},
};

/// Anything a [`TestRequest`] can send a request to.
///
/// Implemented for [`Router`], for a closure from `http::Request<Body>` to
/// a future of `http::Response<Body>`, and by other crates for their own
/// services, such as `ruse_static::StaticAssets`. A closure is the way to
/// test a hand-written fallback or an adapter-level wrapper:
///
/// ```
/// use ruse::{Body, StatusCode, test::TestRequest};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let teapot = |_request: http::Request<Body>| async {
///     http::Response::builder().status(418).body(Body::empty()).unwrap()
/// };
/// TestRequest::get(&teapot, "/").send().await.assert_status(StatusCode::IM_A_TEAPOT);
/// # }
/// ```
pub trait TestService {
    /// Handles one request.
    fn call(&self, request: http::Request<Body>) -> impl Future<Output = http::Response<Body>>;

    /// Checks the service is valid before a request is sent.
    ///
    /// [`TestRequest`] panics with the message when this fails, unless the
    /// request is [`unchecked`](TestRequest::unchecked). A [`Router`] runs
    /// [`Router::validate`]; the default accepts everything.
    ///
    /// # Errors
    ///
    /// Returns a description of why the service is invalid.
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }

    /// The service's route table, used by [`TestRequest::endpoint`] to find
    /// the full path of an endpoint behind a group or `nest` prefix.
    ///
    /// `None`, the default, sends an endpoint to its own path.
    fn routes(&self) -> Option<Routes> {
        None
    }
}

impl TestService for Router {
    fn call(&self, request: http::Request<Body>) -> impl Future<Output = http::Response<Body>> {
        self.handle(request)
    }

    fn validate(&self) -> Result<(), String> {
        Router::validate(self).map_err(|error| error.to_string())
    }

    fn routes(&self) -> Option<Routes> {
        Some(Routes::of(self))
    }
}

impl<F, Fut> TestService for F
where
    F: Fn(http::Request<Body>) -> Fut,
    Fut: Future<Output = http::Response<Body>>,
{
    fn call(&self, request: http::Request<Body>) -> impl Future<Output = http::Response<Body>> {
        self(request)
    }
}
/// A [`Transport`] that calls a [`Router`] in memory.
///
/// Build a client for it with [`client`]. Each request is passed to
/// [`Router::handle`] as it is, so the transport never fails; no
/// [`Spawner`](crate::Spawner) or [`Timer`](crate::Timer) is inserted
/// unless a [`Client::map_request`] hook adds one.
pub struct RouterTransport {
    router: Router,
}

impl RouterTransport {
    /// Wraps a router.
    ///
    /// The router isn't validated here; [`client`] validates it, and
    /// [`Router::handle`](crate::Router::handle) answers an invalid router
    /// where it can rather than panicking.
    pub fn new(router: Router) -> Self {
        Self { router }
    }

    /// The router the transport calls.
    pub fn router(&self) -> &Router {
        &self.router
    }
}

impl Transport for RouterTransport {
    fn send(&self, request: http::Request<Body>) -> TransportFuture<'_> {
        Box::pin(async move { Ok(self.router.handle(request).await) })
    }
}

impl fmt::Debug for RouterTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouterTransport").finish_non_exhaustive()
    }
}

/// A typed client that calls `router` in memory.
///
/// This is the same [`Client`] a real transport uses, with [`Routes`] set
/// from the router so group and `nest` prefixes are applied. Configure it
/// further like any client, for example with
/// [`Client::authenticate`] for an endpoint behind
/// [`security`](crate::security) middleware. See the
/// [module documentation](self) for an example.
///
/// # Panics
///
/// Panics when the router is invalid, with the
/// [`ValidationError`](crate::ValidationError) as the message. Tests should
/// fail loudly rather than send requests to a router the server would refuse.
pub fn client(router: Router) -> Client<RouterTransport> {
    if let Err(error) = router.validate() {
        panic!("the router is invalid: {error}");
    }
    let table = Routes::of(&router);
    Client::new(RouterTransport::new(router)).routes(table)
}

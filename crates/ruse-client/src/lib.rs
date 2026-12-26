//! A [`reqwest`](https://docs.rs/reqwest) transport for Ruse's typed client.
//!
//! In Ruse the server and the client are driven by the same
//! [`Endpoint`](ruse::Endpoint) consts. The server serves a
//! [`Router`](ruse::Router) built from them; the client calls the same consts
//! with [`Endpoint::call`](ruse::Endpoint::call), which encodes the typed
//! [`Args`] into a request and decodes the response into the endpoint's
//! declared responses or errors. Nothing is generated, and a change to an
//! endpoint's types is a compile error on both sides.
//!
//! The core [`ruse::client`] module has no HTTP client. This crate supplies
//! [`ReqwestTransport`], a [`Transport`] over [`reqwest`](https://docs.rs/reqwest),
//! and re-exports the client types so one dependency is enough. For tests that
//! don't need a socket, [`ruse::test::client`] calls a router in memory with
//! the same encoding.
//!
//! # Getting started
//!
//! ```toml
//! [dependencies]
//! ruse = "0.2"
//! ruse-client = "0.2"
//! ```
//!
//! Share the endpoint consts between the server and the client, for example
//! in a crate both depend on. Then build a client with [`client`], give it the
//! router's [`Routes`] so group and `nest` prefixes are applied, and call
//! the endpoints:
//!
//! ```
//! use ruse::{Endpoint, Errors, Json, ReplyOf, RequestOf, Responses, Router, response, Input};
//! use ruse_client::{Args, ClientError, Routes};
//! use serde::{Deserialize, Serialize};
//! use specta::Type;
//!
//! // Shared by the server and the client ----------------------------------------
//!
//! #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
//! struct User {
//!     id: u32,
//!     name: String,
//! }
//!
//! #[derive(Deserialize, Serialize, Type)]
//! struct UserPath {
//!     id: u32,
//! }
//!
//! #[derive(Deserialize, Serialize, Type)]
//! struct CreateUser {
//!     name: String,
//! }
//!
//! #[derive(Deserialize, Serialize, Type)]
//! struct NoSuchUser {
//!     id: u32,
//! }
//!
//! type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>, response::NotFound<NoSuchUser>>;
//! const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");
//!
//! type CreateUserApi = Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created<User>>;
//! const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");
//!
//! fn app() -> Router {
//!     let api = Router::new()
//!         .with(GET_USER.handle(get_user))
//!         .with(CREATE_USER.handle(create_user));
//!     // Served under `/v1`, which the endpoint consts don't know about.
//!     Router::new().nest("/v1", api)
//! }
//!
//! // The server ------------------------------------------------------------------
//!
//! async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
//!     match req.path.id {
//!         1 => Ok(Responses::new(User { id: 1, name: "ferris".to_owned() })),
//!         id => Err(Errors::new(NoSuchUser { id })),
//!     }
//! }
//!
//! async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
//!     Ok(Responses::new(User { id: 2, name: req.payload.name }))
//! }
//!
//! # #[tokio::main]
//! # async fn main() {
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
//! let address = listener.local_addr().unwrap();
//! let server = tokio::spawn(ruse_hyper::serve(listener, app()));
//!
//! // The client ------------------------------------------------------------------
//!
//! let client = ruse_client::client(format!("http://{address}")).routes(Routes::of(&app()));
//!
//! // `GET /v1/users/1`
//! let user = GET_USER
//!     .call(&client, Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload))
//!     .await
//!     .unwrap()
//!     .take::<User, _>()
//!     .unwrap();
//! assert_eq!(user, User { id: 1, name: "ferris".to_owned() });
//!
//! // `POST /v1/users` with a JSON body.
//! let created = CREATE_USER
//!     .call(&client, Args::new((), (), (), CreateUser { name: "corro".to_owned() }))
//!     .await
//!     .unwrap()
//!     .take::<User, _>()
//!     .unwrap();
//! assert_eq!(created.name, "corro");
//!
//! // A declared error is typed too.
//! let Err(ClientError::Declared(errors)) = GET_USER
//!     .call(&client, Args::new(UserPath { id: 9 }, (), (), ruse::NoPayload))
//!     .await
//! else {
//!     panic!("expected a 404");
//! };
//! assert_eq!(errors.take::<NoSuchUser, _>().unwrap().id, 9);
//! # server.abort();
//! # }
//! ```
//!
//! See [`Client`] for the base URL, request and response hooks, credentials
//! ([`Client::authenticate`]) and the response size limit, and
//! [`ClientError`] for how a call fails.
//!
//! # `wasm32`
//!
//! On `wasm32`, reqwest uses the browser's `fetch`; streamed request bodies
//! are buffered first because a `fetch` body can't be fed chunk by chunk.
//! Browser `fetch` follows redirects and exposes no redirect policy, so
//! declared redirect responses are followed on `wasm32`; native targets use
//! [`ReqwestTransport::default`](crate::ReqwestTransport) without redirect
//! following.
//!
//! # Response size
//!
//! A decoded response body is limited by [`Client::max_response_size`] (2 MiB
//! by default). On native targets reqwest streams the body, so a response
//! over the limit is abandoned without being read into memory. On `wasm32`
//! `fetch` hands the whole body over at once, so the limit is applied after
//! the browser has buffered it: it still stops the response from being
//! decoded and read further, but can't prevent `fetch` buffering it.
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

use std::fmt;

// Re-exported so depending on `ruse-client` is enough to build and call a client.
pub use ruse::client::{
    Accept, AcceptDeclared, Args, Client, ClientError, ClientPayload, Routes, Transport,
    TransportFuture,
};

/// A [`Transport`] that sends requests with [`reqwest`](https://docs.rs/reqwest).
///
/// It owns a [`reqwest::Client`], whose connection pool is shared by every
/// call; [`Client`] borrows the transport for each call. Request and response
/// bodies stream on native targets. A connection, TLS or timeout failure is
/// reported as [`ClientError::Transport`]; any HTTP status is passed on for the
/// client to decode.
///
/// On native targets, [`ReqwestTransport::default`] disables redirect
/// following, so a declared redirect response reaches the typed client with
/// its status and `Location` header instead of being followed. A client passed
/// to [`ReqwestTransport::new`] / [`client_with`] uses that client's own
/// redirect policy; set `reqwest::redirect::Policy::none()` when it calls
/// endpoints that declare redirect responses. On browser `wasm32`, `fetch`
/// follows redirects and reqwest exposes no redirect policy, so declared
/// redirects are followed there.
///
/// [`client`] and [`client_with`] build a [`Client`] around one. Build it
/// yourself when you want to set more on the [`Client`] first:
///
/// ```
/// use ruse_client::{Client, ReqwestTransport};
///
/// let client = Client::new(ReqwestTransport::default())
///     .base_url("https://api.example.com")
///     .max_response_size(Some(8 * 1024 * 1024));
/// ```
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Wraps a reqwest client.
    ///
    /// Configure timeouts, proxies, redirect policy and connection limits on
    /// the [`reqwest::Client`], and use one transport for every call.
    /// [`ReqwestTransport::default`] wraps a reqwest client with redirect
    /// following disabled on native targets; browser `wasm32` has no reqwest
    /// redirect policy.
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }

    /// The reqwest client the transport sends with.
    ///
    /// Reach it from a [`Client`] with [`Client::transport`], for a request
    /// that isn't a Ruse endpoint:
    ///
    /// ```
    /// let client = ruse_client::client("http://localhost:3000");
    /// let request = client.transport().client().get("http://localhost:3000/metrics");
    /// ```
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        #[cfg(not(all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none"))))]
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("the default reqwest client builds");
        #[cfg(all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none")))]
        let client = reqwest::Client::new();
        Self::new(client)
    }
}

impl fmt::Debug for ReqwestTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReqwestTransport").finish_non_exhaustive()
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: http::Request<ruse::Body>) -> TransportFuture<'_> {
        let client = self.client.clone();
        Box::pin(send(client, request))
    }
}

async fn send(
    client: reqwest::Client,
    request: http::Request<ruse::Body>,
) -> Result<http::Response<ruse::Body>, ruse::BoxError> {
    let (parts, body) = request.into_parts();

    // `fetch` needs the whole body before it starts, so wasm buffers it.
    // Native reqwest streams it as it arrives.
    #[cfg(target_arch = "wasm32")]
    let body = reqwest::Body::from(body.collect().await?);
    #[cfg(not(target_arch = "wasm32"))]
    let body = reqwest::Body::wrap_stream(body);

    let request = client
        .request(parts.method, parts.uri.to_string())
        .headers(parts.headers)
        .body(body)
        .build()?;
    let response = client.execute(request).await?;

    let status = response.status();
    #[cfg(not(target_arch = "wasm32"))]
    let version = response.version();
    let headers = response.headers().clone();

    // A browser response body isn't `Send`, which `ruse::Body` requires.
    // Native responses stream.
    #[cfg(target_arch = "wasm32")]
    let body = ruse::Body::from(response.bytes().await?);
    #[cfg(not(target_arch = "wasm32"))]
    let body = ruse::Body::from_stream(response.bytes_stream());

    let mut response = http::Response::new(body);
    *response.status_mut() = status;
    #[cfg(not(target_arch = "wasm32"))]
    {
        *response.version_mut() = version;
    }
    *response.headers_mut() = headers;
    Ok(response)
}

/// A client with a default reqwest transport and a base URL.
///
/// It has no [`Routes`], so calls use each endpoint's own path. Add them with
/// [`Client::routes`] so group and `nest` prefixes are applied. Nothing is
/// sent until an endpoint is called. See the [crate docs](crate) for a
/// complete example.
///
/// ```
/// # fn app() -> ruse::Router { ruse::Router::new() }
/// let client = ruse_client::client("http://localhost:3000")
///     .routes(ruse_client::Routes::of(&app()));
/// ```
///
/// # Panics
///
/// Panics like `reqwest::Client::new()` when reqwest can't initialise its TLS
/// backend or resolver. Use [`client_with`] to handle that error.
pub fn client(base_url: impl Into<String>) -> Client<ReqwestTransport> {
    Client::new(ReqwestTransport::default()).base_url(base_url)
}

/// A client with a configured reqwest client and a base URL.
///
/// Use it to share one connection pool with other code, or to configure
/// timeouts, proxies, default headers or TLS on the
/// [`reqwest::Client`]. The supplied client keeps its own redirect policy;
/// set `reqwest::redirect::Policy::none()` on native targets to receive
/// declared redirect responses (browser `wasm32` uses `fetch`'s redirect
/// handling):
///
/// ```
/// let reqwest = reqwest::Client::builder()
///     .timeout(std::time::Duration::from_secs(10))
///     .build()
///     .unwrap();
/// let client = ruse_client::client_with(reqwest, "http://localhost:3000");
/// ```
pub fn client_with(
    reqwest: reqwest::Client,
    base_url: impl Into<String>,
) -> Client<ReqwestTransport> {
    Client::new(ReqwestTransport::new(reqwest)).base_url(base_url)
}

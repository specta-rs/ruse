//! A [reqwest](https://docs.rs/reqwest) transport for Ruse's typed client.
//!
//! The client, URL builder and test client come from the same
//! [`Endpoint`](ruse::Endpoint) const. This crate supplies the network
//! [`Transport`] and re-exports [`ruse::client`] so one dependency is enough:
//!
//! ```no_run
//! # use ruse::{Endpoint, Path, Reply, ReplyOf, RequestOf, Responses, response};
//! # use serde::{Deserialize, Serialize};
//! # use specta::Type;
//! # #[derive(Deserialize, Serialize, Type)]
//! # struct UserPath { id: u32 }
//! # #[derive(Deserialize, Serialize, Type)]
//! # struct User { id: u32, name: String }
//! # type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>>;
//! # const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let client = ruse_client::client("http://localhost:3000");
//! let responses = GET_USER
//!     .call(&client, ruse_client::Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload))
//!     .await?;
//! let user: &User = responses.get().expect("the server returned a user");
//! # Ok(())
//! # }
//! ```
//!
//! On `wasm32`, reqwest uses the browser's `fetch`; streamed request bodies
//! are buffered first because a `fetch` body can't be fed chunk by chunk.
//!
//! A decoded response body is limited by [`Client::max_response_size`] (2 MiB
//! by default). On native targets reqwest streams the body, so a response
//! over the limit is abandoned without being read into memory. On `wasm32`
//! `fetch` hands the whole body over at once, so the limit is applied after
//! the browser has buffered it: it still stops the response from being
//! decoded and read further, but can't prevent `fetch` buffering it.
#![forbid(unsafe_code)]

use std::fmt;

pub use ruse::client::{
    Args, Client, ClientError, ClientPayload, Routes, Transport, TransportFuture,
};

/// A [`Transport`] that sends requests with `reqwest`.
///
/// It owns a [`reqwest::Client`], so cloning it would share the connection
/// pool; [`Client`] borrows it for each call.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Wraps a reqwest client.
    ///
    /// Configure timeouts, proxies and connection limits on the
    /// [`reqwest::Client`], and use one transport for every call.
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }

    /// The reqwest client the transport sends with.
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new(reqwest::Client::new())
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

/// A client with a reqwest transport and a base URL.
///
/// It has no [`Routes`], so calls use each endpoint's own path. Add them with
/// [`Client::routes`] so group and `nest` prefixes are applied:
///
/// ```no_run
/// let mut router = ruse::Router::new();
/// let client = ruse_client::client("http://localhost:3000")
///     .routes(ruse_client::Routes::of(&router));
/// ```
pub fn client(base_url: impl Into<String>) -> Client<ReqwestTransport> {
    Client::new(ReqwestTransport::default()).base_url(base_url)
}

/// A client with a configured reqwest client and a base URL.
///
/// Use it to share one connection pool or configure timeouts:
///
/// ```no_run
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

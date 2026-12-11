//! A typed client for endpoints.
//!
//! The client, the URL builder and the test client all come from the same
//! [`Endpoint`](crate::Endpoint) const. An endpoint's types describe a
//! function, so the client encodes the [`Args`] into an HTTP request and
//! decodes the response back into the endpoint's
//! [`Responses`](crate::Responses) or [`Errors`](crate::Errors):
//!
//! ```ignore
//! let client = ruse_client::client("http://localhost:3000");
//! let user = GET_USER.call(&client, Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload)).await?;
//! let user: &User = user.get().expect("the server returned a user");
//! ```
//!
//! The core crate has no HTTP client dependency: a platform adapter supplies
//! a [`Transport`], such as `ruse_client::ReqwestTransport`, and
//! [`test::client`](crate::test::client) supplies an in-memory one that calls
//! a [`Router`](crate::Router) directly.
//!
//! An endpoint const knows its own path but not the prefixes a group,
//! [`Router::nest`](crate::Router::nest) or [`Router::merge`](crate::Router::merge)
//! add. Build [`Routes::of`] from the router and pass it to
//! [`Client::routes`] so the client uses the full path. Without routes, the
//! endpoint-level path is used under [`Client::base_url`].

use std::{fmt, future::Future, pin::Pin};

use crate::{
    body::{Body, BoxError},
    method::Method,
    payload::DEFAULT_MAX_SIZE,
};

mod args;
mod call;
#[doc(hidden)]
pub mod decode;
mod error;
mod routes;
mod url;

pub use args::{Args, ClientPayload};
pub use error::ClientError;
pub use routes::Routes;

/// The future a [`Transport`] returns.
///
/// It is `Send` on native targets so generic client futures stay `Send`.
/// On `wasm32` it is not, because browser APIs such as `fetch` run on one
/// thread and their futures aren't `Send`.
#[cfg(not(target_arch = "wasm32"))]
pub type TransportFuture<'a> =
    Pin<Box<dyn Future<Output = Result<http::Response<Body>, BoxError>> + Send + 'a>>;

/// The future a [`Transport`] returns.
///
/// It is `Send` on native targets so generic client futures stay `Send`.
/// On `wasm32` it is not, because browser APIs such as `fetch` run on one
/// thread and their futures aren't `Send`.
#[cfg(target_arch = "wasm32")]
pub type TransportFuture<'a> =
    Pin<Box<dyn Future<Output = Result<http::Response<Body>, BoxError>> + 'a>>;

/// Sends an HTTP request and returns the response.
///
/// Implement it for an HTTP client library. `ruse_client` does it for
/// `reqwest`, and [`test::RouterTransport`](crate::test::RouterTransport)
/// calls a [`Router`](crate::Router) in memory.
///
/// A transport owns anything it needs, such as a connection pool, and is
/// borrowed for the duration of the call. The request and response bodies
/// are [`Body`], which streams in both directions.
pub trait Transport {
    /// Sends `request` and returns the response.
    ///
    /// The error is any failure from the transport; a response with a
    /// non-success status is still `Ok`.
    fn send(&self, request: http::Request<Body>) -> TransportFuture<'_>;
}

/// A transformation of an outgoing request.
type RequestMap = Box<dyn Fn(http::Request<Body>) -> http::Request<Body> + Send + Sync>;

/// A transformation of an incoming response.
type ResponseMap = Box<dyn Fn(http::Response<Body>) -> http::Response<Body> + Send + Sync>;

/// A typed client for a set of endpoints.
///
/// Build it with a [`Transport`], an optional base URL and optional
/// transformations:
///
/// ```ignore
/// let client = Client::new(ReqwestTransport::new(reqwest::Client::new()))
///     .base_url("http://localhost:3000")
///     .routes(Routes::of(&router));
/// ```
///
/// The same client calls any endpoint const.
pub struct Client<T> {
    transport: T,
    base_url: String,
    map_request: Option<RequestMap>,
    map_response: Option<ResponseMap>,
    routes: Option<Routes>,
    max_response_size: Option<usize>,
}

impl<T> Client<T> {
    /// Creates a client with no base URL, no transformations and no routes.
    ///
    /// Add a base URL with [`base_url`](Self::base_url). Without
    /// [`routes`](Self::routes), calls use each endpoint's own path.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            base_url: String::new(),
            map_request: None,
            map_response: None,
            routes: None,
            max_response_size: Some(usize::try_from(DEFAULT_MAX_SIZE).unwrap_or(usize::MAX)),
        }
    }

    /// Sets the URL every request's path is appended to.
    ///
    /// A trailing slash is ignored, so `"http://localhost:3000"` and
    /// `"http://localhost:3000/"` are the same. The default is empty, which
    /// produces a relative URL.
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Transforms every request before it is sent.
    ///
    /// Use it for a header every request needs, such as authentication:
    ///
    /// ```ignore
    /// client.map_request(|mut request| {
    ///     request.headers_mut().insert("authorization", token.clone());
    ///     request
    /// })
    /// ```
    ///
    /// Transformations run in the order they were added, before
    /// [`map_response`](Self::map_response).
    #[must_use]
    pub fn map_request<F>(mut self, map: F) -> Self
    where
        F: Fn(http::Request<Body>) -> http::Request<Body> + Send + Sync + 'static,
    {
        self.map_request = Some(match self.map_request {
            Some(previous) => Box::new(move |request| map(previous(request))),
            None => Box::new(map),
        });
        self
    }

    /// Transforms every response before it is decoded.
    ///
    /// Use it to read a header, log a response or rewrite a body. It runs
    /// after [`map_request`](Self::map_request).
    #[must_use]
    pub fn map_response<F>(mut self, map: F) -> Self
    where
        F: Fn(http::Response<Body>) -> http::Response<Body> + Send + Sync + 'static,
    {
        self.map_response = Some(match self.map_response {
            Some(previous) => Box::new(move |response| map(previous(response))),
            None => Box::new(map),
        });
        self
    }

    /// Sets the routes the client uses to resolve each endpoint's full path.
    ///
    /// Build them with [`Routes::of`]. Without routes, an endpoint's own path
    /// is used, so group and `nest` prefixes are missing.
    #[must_use]
    pub fn routes(mut self, routes: Routes) -> Self {
        self.routes = Some(routes);
        self
    }

    /// Sets the largest response body the client decodes, in bytes.
    ///
    /// The default is [`DEFAULT_MAX_SIZE`] (2 MiB), the same as the default
    /// limit for a buffered payload. [`Endpoint::call`](crate::Endpoint::call)
    /// and `call_with_raw` fail with [`ClientError::TooLarge`] when a buffered
    /// response is larger, and a streamed [`Body`] response is handed over
    /// with the limit still applied, so reading past it fails.
    ///
    /// `None` removes the limit. Use it only when the response size is bounded
    /// some other way: an unbounded response is read into memory.
    ///
    /// The limit doesn't reach [`call_raw`](crate::Endpoint::call_raw), which
    /// returns the raw response for the caller to read. That is the escape
    /// hatch for responses larger than the limit.
    #[must_use]
    pub fn max_response_size(mut self, limit: Option<usize>) -> Self {
        self.max_response_size = limit;
        self
    }

    /// The transport the client sends with.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// The base URL, without a trailing slash.
    pub(crate) fn base_url_str(&self) -> &str {
        self.base_url.trim_end_matches('/')
    }

    /// The largest response body a buffered decode will read.
    pub(crate) fn response_limit(&self) -> Option<usize> {
        self.max_response_size
    }

    /// Resolves the full path an endpoint's request is sent to.
    pub(crate) fn route(
        &self,
        method: Method,
        id: &str,
        path: &str,
    ) -> Result<String, error::RequestError> {
        let Some(routes) = &self.routes else {
            return Ok(path.to_owned());
        };
        match routes.resolve(method, id, path) {
            Ok(Some(full)) => Ok(full.to_owned()),
            Ok(None) => Err(error::RequestError::Route(format!(
                "the endpoint `{id}` is not part of the client's routes"
            ))),
            Err(message) => Err(error::RequestError::Route(message)),
        }
    }
}

impl<T: Transport> Client<T> {
    /// Applies the transformations, sends the request and maps the response.
    pub(crate) async fn execute(
        &self,
        mut request: http::Request<Body>,
    ) -> Result<http::Response<Body>, error::RequestError> {
        if let Some(map) = &self.map_request {
            request = map(request);
        }
        let mut response = self
            .transport
            .send(request)
            .await
            .map_err(error::RequestError::Transport)?;
        if let Some(map) = &self.map_response {
            response = map(response);
        }
        Ok(response)
    }
}

impl<T> fmt::Debug for Client<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.base_url)
            .field("routes", &self.routes)
            .field("map_request", &self.map_request.is_some())
            .field("map_response", &self.map_response.is_some())
            .field("max_response_size", &self.max_response_size)
            .finish_non_exhaustive()
    }
}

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

use std::{any::TypeId, fmt, future::Future, marker::PhantomData, pin::Pin, sync::Arc};

use crate::{
    body::{Body, BoxError},
    method::Method,
    middleware::{
        Middleware,
        list::{Cons, Nil},
    },
    payload::DEFAULT_MAX_SIZE,
    security::{CredentialOf, SchemeList},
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
///
/// `A` lists the security middleware the client has
/// [`authenticate`](Self::authenticate)d for. Calling an endpoint whose
/// stack has a security middleware that isn't in `A` fails to compile.
pub struct Client<T, A = Nil> {
    transport: T,
    base_url: String,
    map_request: Option<RequestMap>,
    map_response: Option<ResponseMap>,
    routes: Option<Routes>,
    max_response_size: Option<usize>,
    auth: Vec<Authentication>,
    _auth: PhantomData<fn() -> A>,
}

/// Writes a credential onto an outgoing request.
type ApplyCredential = Arc<dyn Fn(&mut http::Request<Body>) + Send + Sync>;

/// Sends one security middleware's credential.
#[derive(Clone)]
struct Authentication {
    key: TypeId,
    apply: ApplyCredential,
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
            auth: Vec::new(),
            _auth: PhantomData,
        }
    }
}

impl<T, A> Client<T, A> {
    /// Authenticates the client for the security middleware `M`.
    ///
    /// `credential` is what `M`'s layer receives on the server: a
    /// [`Redacted`](crate::security::Redacted) token or key,
    /// [`Credentials`](crate::security::Credentials) for Basic, or a
    /// [`one_of`](crate::one_of) enum choosing one of several schemes. It's
    /// sent with every call to an endpoint behind `M`, and only those:
    ///
    /// ```ignore
    /// let client = ruse_client::client("http://localhost:3000")
    ///     .authenticate::<SessionAuth>(Redacted::new(token));
    /// ```
    ///
    /// The client's type records `M`, so calling an endpoint behind a
    /// security middleware the client hasn't authenticated for fails to
    /// compile. Authenticating twice for the same middleware does too.
    #[must_use]
    pub fn authenticate<M>(self, credential: CredentialOf<M>) -> Client<T, Cons<M, A>>
    where
        M: Middleware,
    {
        let mut auth = self.auth;
        let credential = Arc::new(credential);
        auth.push(Authentication {
            key: TypeId::of::<M>(),
            apply: Arc::new(move |request| {
                <M::Security as SchemeList>::apply(&credential, request);
            }),
        });
        Client {
            transport: self.transport,
            base_url: self.base_url,
            map_request: self.map_request,
            map_response: self.map_response,
            routes: self.routes,
            max_response_size: self.max_response_size,
            auth,
            _auth: PhantomData,
        }
    }

    /// Sends the credentials for the security middleware `keys`.
    pub(crate) fn authenticate_request(&self, keys: &[TypeId], request: &mut http::Request<Body>) {
        for key in keys {
            if let Some(found) = self.auth.iter().find(|auth| auth.key == *key) {
                (found.apply)(request);
            }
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

impl<T: Transport, A> Client<T, A> {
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

impl<T, A> fmt::Debug for Client<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.base_url)
            .field("routes", &self.routes)
            .field("map_request", &self.map_request.is_some())
            .field("map_response", &self.map_response.is_some())
            .field("max_response_size", &self.max_response_size)
            .field("authenticated", &self.auth.len())
            .finish_non_exhaustive()
    }
}

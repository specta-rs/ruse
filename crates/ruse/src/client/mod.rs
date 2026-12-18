//! A typed client for endpoints.
//!
//! The server, the client, the URL builder and the test client all come from
//! the same [`Endpoint`](crate::Endpoint) const. The server routes and
//! decodes requests with its types; the client uses the same types the other
//! way round. An endpoint's types describe a function, so
//! [`Endpoint::call`](crate::Endpoint::call) encodes the [`Args`] into an
//! HTTP request and decodes the response back into the endpoint's
//! [`Responses`](crate::Responses), or its
//! [`Errors`](crate::Errors) inside [`ClientError::Declared`]:
//!
//! ```
//! use ruse::{Endpoint, ReplyOf, RequestOf, Responses, Router, client::Args, response, Input};
//! use serde::{Deserialize, Serialize};
//! use specta::Type;
//!
//! #[derive(Deserialize, Serialize, Type)]
//! struct UserPath {
//!     id: u32,
//! }
//!
//! #[derive(Deserialize, Serialize, Type)]
//! struct User {
//!     id: u32,
//!     name: String,
//! }
//!
//! // One const declares the route, its input and its responses.
//! type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>>;
//! const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");
//!
//! // The server side: a handler checked against the const's types.
//! async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
//!     Ok(Responses::new(User { id: req.path.id, name: "ferris".to_owned() }))
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(GET_USER.handle(get_user));
//!
//! // The client side: the same const, called through a transport. The test
//! // client calls the router in memory; `ruse_client::client(url)` would send
//! // the same request over the network.
//! let client = ruse::test::client(router);
//! let responses = GET_USER
//!     .call(&client, Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload))
//!     .await
//!     .unwrap();
//! let user: &User = responses.get().expect("the server returned a user");
//! assert_eq!(user.name, "ferris");
//!
//! // And the URL builder, for links and redirects.
//! assert_eq!(GET_USER.url(&UserPath { id: 1 }, &()), "/users/1");
//! # }
//! ```
//!
//! The core crate has no HTTP client dependency: a platform adapter supplies
//! a [`Transport`], such as `ReqwestTransport` from
//! [`ruse-client`](https://docs.rs/ruse-client), and
//! [`test::client`](crate::test::client) supplies an in-memory one that calls
//! a [`Router`](crate::Router) directly.
//!
//! An endpoint const knows its own path, including
//! [`Endpoint::prefix`](crate::Endpoint::prefix), but not the prefixes a
//! group, [`Router::nest`](crate::Router::nest) or
//! [`Router::merge`](crate::Router::merge) add. Build [`Routes::of`] from the
//! router and pass it to [`Client::routes`] so the client uses the full path.
//! Without routes, the endpoint-level path is used under
//! [`Client::base_url`].
//!
//! The main items:
//!
//! - [`Client`]: the transport, base URL, routes, credentials and response
//!   limit shared by every call.
//! - [`Args`]: the path, query, headers and payload of one call.
//! - [`Endpoint::call`](crate::Endpoint::call),
//!   [`call_with_raw`](crate::Endpoint::call_with_raw) and
//!   [`call_raw`](crate::Endpoint::call_raw): send a call and decode as much
//!   of the response as you need.
//! - [`Endpoint::url`](crate::Endpoint::url) and
//!   [`try_url`](crate::Endpoint::try_url): the relative URL without sending
//!   anything.
//! - [`ClientError`]: why a call failed.
//! - [`Routes`]: the full paths a router serves each endpoint at.
//! - [`Transport`]: the trait an HTTP client implements.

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
pub use call::CallFuture;
#[doc(hidden)]
pub mod decode;
mod error;
mod routes;
mod url;

pub use args::{Args, ClientInput, ClientPayload};
pub use error::ClientError;
pub use routes::Routes;

/// The future a [`Transport`] returns.
///
/// It resolves to the response, or to a [`BoxError`] when
/// the request couldn't be sent or answered at all. Build one with
/// `Box::pin(async move { .. })`; see [`Transport`] for an example.
///
/// It is `Send` on native targets so generic client futures stay `Send`.
/// On `wasm32` it is not, because browser APIs such as `fetch` run on one
/// thread and their futures aren't `Send`.
#[cfg(not(target_arch = "wasm32"))]
pub type TransportFuture<'a> =
    Pin<Box<dyn Future<Output = Result<http::Response<Body>, BoxError>> + Send + 'a>>;

/// The future a [`Transport`] returns.
///
/// It resolves to the response, or to a [`BoxError`] when
/// the request couldn't be sent or answered at all. Build one with
/// `Box::pin(async move { .. })`; see [`Transport`] for an example.
///
/// It is `Send` on native targets so generic client futures stay `Send`.
/// On `wasm32` it is not, because browser APIs such as `fetch` run on one
/// thread and their futures aren't `Send`.
#[cfg(target_arch = "wasm32")]
pub type TransportFuture<'a> =
    Pin<Box<dyn Future<Output = Result<http::Response<Body>, BoxError>> + 'a>>;

/// Sends an HTTP request and returns the response.
///
/// Implement it for an HTTP client library.
/// [`ruse-client`](https://docs.rs/ruse-client) does it for
/// [`reqwest`](https://docs.rs/reqwest), and
/// [`test::RouterTransport`](crate::test::RouterTransport) calls a
/// [`Router`](crate::Router) in memory. Wrap it in a [`Client`] to call
/// endpoints with it.
///
/// A transport owns anything it needs, such as a connection pool, and is
/// borrowed for the duration of the call. The request and response bodies
/// are [`Body`], which streams in both directions. The request arrives fully
/// built: an absolute URL when the client has a
/// [`base_url`](Client::base_url), the encoded headers and body, any
/// credentials and the result of [`Client::map_request`].
///
/// # Examples
///
/// A transport that answers every request itself, which is handy for testing
/// how a client handles a particular response:
///
/// ```
/// use ruse::{
///     Body, Endpoint, client::{Args, Client, Transport, TransportFuture}, response, Input,
/// };
/// # use serde::{Deserialize, Serialize};
/// # use specta::Type;
/// # #[derive(Deserialize, Serialize, Type)]
/// # struct UserPath { id: u32 }
/// # #[derive(Deserialize, Serialize, Type)]
/// # struct User { id: u32, name: String }
///
/// struct Canned;
///
/// impl Transport for Canned {
///     fn send(&self, request: http::Request<Body>) -> TransportFuture<'_> {
///         Box::pin(async move {
///             assert_eq!(request.uri(), "http://api.test/users/7");
///             let response = http::Response::builder()
///                 .status(200)
///                 .header("content-type", "application/json")
///                 .body(Body::from(r#"{"id":7,"name":"ferris"}"#))?;
///             Ok(response)
///         })
///     }
/// }
///
/// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>> =
///     Endpoint::get("getUser", "/users/:id");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let client = Client::new(Canned).base_url("http://api.test");
/// let user = GET_USER
///     .call(&client, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload))
///     .await
///     .unwrap()
///     .take::<User, _>()
///     .unwrap();
/// assert_eq!(user.name, "ferris");
/// # }
/// ```
pub trait Transport {
    /// Sends `request` and returns the response.
    ///
    /// The error is any failure from the transport, which the call reports as
    /// [`ClientError::Transport`]; a response with a non-success status is
    /// still `Ok`, and the client decodes it against the endpoint's declared
    /// errors.
    fn send(&self, request: http::Request<Body>) -> TransportFuture<'_>;
}

/// A transformation of an outgoing request.
type RequestMap = Box<dyn Fn(http::Request<Body>) -> http::Request<Body> + Send + Sync>;

/// A transformation of an incoming response.
type ResponseMap = Box<dyn Fn(http::Response<Body>) -> http::Response<Body> + Send + Sync>;

/// A typed client for a set of endpoints.
///
/// Build it with a [`Transport`], an optional base URL, the router's
/// [`Routes`] and optional transformations, then pass it to
/// [`Endpoint::call`](crate::Endpoint::call) (or
/// [`call_with_raw`](crate::Endpoint::call_with_raw) /
/// [`call_raw`](crate::Endpoint::call_raw)) of any endpoint const. A client
/// isn't tied to one endpoint: the endpoint's types decide what is encoded
/// and decoded.
///
/// Most code doesn't call [`Client::new`] directly:
/// `ruse_client::client(url)` from [`ruse-client`](https://docs.rs/ruse-client)
/// builds one over [`reqwest`](https://docs.rs/reqwest), and
/// [`test::client`](crate::test::client) builds one that calls a router in
/// memory. Builder methods take and return the client, so they chain:
///
/// ```
/// use ruse::{Router, client::{Client, Routes}, test::RouterTransport, Input};
///
/// # fn app() -> Router { Router::new() }
/// let router = app();
/// let client = Client::new(RouterTransport::new(app()))
///     .base_url("http://localhost:3000")
///     .routes(Routes::of(&router))
///     .max_response_size(Some(64 * 1024));
/// ```
///
/// `A` lists the security middleware the client has
/// [`authenticate`](Self::authenticate)d for; it starts empty. Calling an
/// endpoint whose stack has a security middleware that isn't in `A` fails to
/// compile.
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
    /// [`routes`](Self::routes), calls use each endpoint's own path. The
    /// response limit starts at 2 MiB; see
    /// [`max_response_size`](Self::max_response_size).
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
    /// sent with every call to an endpoint behind `M`, and only those, in the
    /// place `M`'s [`Security`](crate::Middleware::Security) scheme reads it
    /// from (an `Authorization` header for
    /// [`Bearer`](crate::security::Bearer), a header, query parameter or
    /// cookie for [`ApiKey`](crate::security::ApiKey), and so on).
    ///
    /// The client's type records `M`, so calling an endpoint behind a
    /// security middleware the client hasn't authenticated for fails to
    /// compile. Authenticating twice for the same middleware does too.
    ///
    /// A credential is sent as given; whether it's accepted is up to the
    /// server's layer. A rejected one comes back as the middleware's declared
    /// error, such as [`Unauthorized`](crate::errors::Unauthorized), in
    /// [`ClientError::Declared`].
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{
    ///     Body, Endpoint, Errors, Group, GroupDef, LayerRequest, Middleware, Next, Responses, Router, client::Args, errors, response, security::{Bearer, CredentialOf, Name, Redacted, SecurityLayer}, Input,
    /// };
    ///
    /// /// Names the scheme in `OpenAPI`.
    /// struct Token;
    /// impl Name for Token {
    ///     const NAME: &'static str = "token";
    /// }
    ///
    /// /// A middleware that needs a bearer token.
    /// struct TokenAuth;
    /// impl Middleware for TokenAuth {
    ///     type Provides = ();
    ///     type Requires = ();
    ///     type Errors = response::Of<errors::Unauthorized>;
    ///     type Security = (Bearer<Token>,);
    /// }
    ///
    /// # struct TokenAuthLayer;
    /// # impl SecurityLayer for TokenAuthLayer {
    /// #     type Middleware = TokenAuth;
    /// #     async fn authenticate(
    /// #         &self,
    /// #         token: CredentialOf<TokenAuth>,
    /// #         request: LayerRequest,
    /// #         next: Next<TokenAuth>,
    /// #     ) -> Result<http::Response<Body>, Errors<response::Of<errors::Unauthorized>>> {
    /// #         if token.expose() == "secret" {
    /// #             Ok(next.run(request, ()).await)
    /// #         } else {
    /// #             Err(Errors::new(errors::Unauthorized))
    /// #         }
    /// #     }
    /// # }
    /// struct Private;
    /// impl GroupDef for Private {
    ///     const ID: &'static str = "private";
    ///     type Api = ();
    ///     type Middleware = (TokenAuth,);
    /// }
    ///
    /// const SECRET: Endpoint<Input, response::Ok<String>, (), Private> =
    ///     Endpoint::get("secret", "/secret");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().group(
    ///     Group::<Private>::new()
    ///         .middleware(TokenAuthLayer)
    ///         .with(SECRET.handle(|_req| async { Ok(Responses::new("hidden".to_owned())) })),
    /// );
    ///
    /// // Without this line, `SECRET.call(&client, ..)` fails to compile.
    /// let client = ruse::test::client(router)
    ///     .authenticate::<TokenAuth>(Redacted::new("secret".to_owned()));
    ///
    /// let secret = SECRET
    ///     .call(&client, Args::new((), (), (), ruse::NoPayload))
    ///     .await
    ///     .unwrap()
    ///     .take::<String, _>()
    ///     .unwrap();
    /// assert_eq!(secret, "hidden");
    /// # }
    /// ```
    ///
    /// # Compile errors
    ///
    /// Calling an endpoint behind `TokenAuth` with a client that hasn't
    /// authenticated for it is rejected, because the client's type doesn't
    /// list `TokenAuth`. Fix it by calling
    /// `.authenticate::<TokenAuth>(credential)` first:
    ///
    /// ```compile_fail,E0277
    /// # use ruse::{
    /// #     Body, Endpoint, Errors, Group, GroupDef, LayerRequest, Middleware, Next, Responses, Router, client::Args, errors, response, security::{Bearer, CredentialOf, Name, SecurityLayer}, Input,
    /// # };
    /// # struct Token;
    /// # impl Name for Token { const NAME: &'static str = "token"; }
    /// # struct TokenAuth;
    /// # impl Middleware for TokenAuth {
    /// #     type Provides = ();
    /// #     type Requires = ();
    /// #     type Errors = response::Of<errors::Unauthorized>;
    /// #     type Security = (Bearer<Token>,);
    /// # }
    /// # struct TokenAuthLayer;
    /// # impl SecurityLayer for TokenAuthLayer {
    /// #     type Middleware = TokenAuth;
    /// #     async fn authenticate(
    /// #         &self,
    /// #         _token: CredentialOf<TokenAuth>,
    /// #         request: LayerRequest,
    /// #         next: Next<TokenAuth>,
    /// #     ) -> Result<http::Response<Body>, Errors<response::Of<errors::Unauthorized>>> {
    /// #         Ok(next.run(request, ()).await)
    /// #     }
    /// # }
    /// # struct Private;
    /// # impl GroupDef for Private {
    /// #     const ID: &'static str = "private";
    /// #     type Api = ();
    /// #     type Middleware = (TokenAuth,);
    /// # }
    /// # const SECRET: Endpoint<Input, response::Ok<String>, (), Private> =
    /// #     Endpoint::get("secret", "/secret");
    /// # async fn run() {
    /// # let router = Router::new().group(
    /// #     Group::<Private>::new()
    /// #         .middleware(TokenAuthLayer)
    /// #         .with(SECRET.handle(|_req| async { Ok(Responses::new("hidden".to_owned())) })),
    /// # );
    /// let client = ruse::test::client(router);
    /// // error: the client hasn't authenticated for `TokenAuth`
    /// SECRET.call(&client, Args::new((), (), (), ruse::NoPayload)).await;
    /// # }
    /// # fn main() {}
    /// ```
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
    /// produces a relative URL. A base URL with a path, such as
    /// `"https://example.com/api"`, is kept in front of every endpoint's path.
    ///
    /// The base URL is plain text joined to the path; it isn't validated here.
    /// A request whose joined URL isn't a valid URI fails with
    /// [`ClientError::Encode`].
    ///
    /// # Examples
    ///
    /// ```
    /// # use ruse::{Body, Endpoint, client::{Args, Client, Transport, TransportFuture}, Input};
    /// # use serde::{Deserialize, Serialize};
    /// # use specta::Type;
    /// # #[derive(Deserialize, Serialize, Type)]
    /// # struct UserPath { id: u32 }
    /// /// Answers `204`, and checks the URL it was sent to.
    /// struct ExpectUri(&'static str);
    ///
    /// impl Transport for ExpectUri {
    ///     fn send(&self, request: http::Request<Body>) -> TransportFuture<'_> {
    ///         assert_eq!(request.uri(), self.0);
    ///         Box::pin(async { Ok(http::Response::builder().status(204).body(Body::empty())?) })
    ///     }
    /// }
    ///
    /// const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let client = Client::new(ExpectUri("https://example.com/api/users/7"))
    ///     .base_url("https://example.com/api/");
    /// DELETE_USER
    ///     .call(&client, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload))
    ///     .await
    ///     .unwrap();
    /// # }
    /// ```
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Transforms every request before it is sent.
    ///
    /// Use it for something every request needs that no endpoint declares,
    /// such as a client version or tracing header. For credentials an
    /// endpoint's security middleware reads, prefer
    /// [`authenticate`](Self::authenticate), which the type system checks
    /// and which sends the credential only to endpoints that need it.
    ///
    /// It runs on the fully built request: after the URL, headers, payload
    /// and credentials are set and before the [`Transport`] sends it.
    /// Transformations run in the order they were added, before
    /// [`map_response`](Self::map_response).
    ///
    /// # Examples
    ///
    /// ```
    /// use http::HeaderValue;
    ///
    /// # let router = ruse::Router::new();
    /// let version = HeaderValue::from_static("docs/1.0");
    /// let client = ruse::test::client(router).map_request(move |mut request| {
    ///     request.headers_mut().insert("x-client-version", version.clone());
    ///     request
    /// });
    /// ```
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
    /// after [`map_request`](Self::map_request) and the [`Transport`], and
    /// before the response is decoded (or returned, for
    /// [`call_raw`](crate::Endpoint::call_raw)). It isn't called when the
    /// transport fails. Transformations run in the order they were added.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::{Arc, atomic::{AtomicU16, Ordering}};
    ///
    /// use ruse::{Endpoint, Responses, Router, client::Args, response, Input};
    ///
    /// const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(PING.handle(|_req| async { Ok(Responses::new("pong".to_owned())) }));
    ///
    /// let last_status = Arc::new(AtomicU16::new(0));
    /// let seen = Arc::clone(&last_status);
    /// let client = ruse::test::client(router).map_response(move |response| {
    ///     seen.store(response.status().as_u16(), Ordering::Relaxed);
    ///     response
    /// });
    ///
    /// PING.call(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap();
    /// assert_eq!(last_status.load(Ordering::Relaxed), 200);
    /// # }
    /// ```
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
    /// Build them with [`Routes::of`] from the router the server serves.
    /// Without routes, an endpoint's own path is used, so group and `nest`
    /// prefixes are missing. With routes, calling an endpoint that isn't in
    /// them, or that is mounted more than once, fails with
    /// [`ClientError::Route`]. A later call replaces earlier routes.
    ///
    /// See [`Routes`] for an example.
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
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, client::{Args, ClientError}, response, Input};
    ///
    /// const REPORT: Endpoint<Input, response::Ok<String>> = Endpoint::get("report", "/report");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(REPORT.handle(|_req| async { Ok(Responses::new("x".repeat(100))) }));
    /// let client = ruse::test::client(router).max_response_size(Some(16));
    ///
    /// let error = REPORT.call(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap_err();
    /// assert!(matches!(error, ClientError::TooLarge { limit: 16 }));
    ///
    /// // `call_raw` hands the response over unread, whatever its size.
    /// let raw = REPORT.call_raw(&client, Args::new((), (), (), ruse::NoPayload)).await.unwrap();
    /// assert_eq!(raw.status(), 200);
    /// # }
    /// ```
    #[must_use]
    pub fn max_response_size(mut self, limit: Option<usize>) -> Self {
        self.max_response_size = limit;
        self
    }

    /// The transport the client sends with.
    ///
    /// Use it to reach the underlying HTTP client, such as
    /// `ReqwestTransport::client` in
    /// [`ruse-client`](https://docs.rs/ruse-client) or
    /// [`RouterTransport::router`](crate::test::RouterTransport::router).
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

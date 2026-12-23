use std::{
    fmt,
    future::Future,
    sync::{Arc, OnceLock},
};

use bytes::Bytes;
use http::{
    HeaderMap, HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode,
    header::ALLOW,
};
use serde::Serialize;

use crate::{
    Annotation, Annotations, Spawner,
    body::{Body, BoxError},
    codec::DecodeError,
    decode_error::{DecodeErrorResponse, DecodeErrors},
    group::{Group, GroupInfo, SharedGroup},
    handler::{
        BoxFuture, EndpointScope, ErasedEndpoint, Incoming, ParamRanges, PathParams,
        ResponseFuture, status_response,
    },
    layer::{self, HeadBodyRequested, ServerFuture, ServerLayer, ServerRequest},
    method::Method,
    middleware::{Complete, GroupDef},
    panic, prefix,
    status::HttpStatus,
    validate::{self, ValidationError},
};

/// A collection of endpoints.
///
/// Build one up with [`Router::with`], [`Router::group`],
/// [`Router::merge`] and [`Router::nest`], optionally check it with
/// [`Router::validate`], then call it with [`Router::handle`]. Adapters such as
/// [`ruse-hyper`](https://docs.rs/ruse-hyper) and
/// [`ruse-workers`](https://docs.rs/ruse-workers) do the last two steps for
/// you.
///
/// `Router` has no runtime dependency: [`Router::handle`] takes an
/// [`http::Request`](https://docs.rs/http/latest/http/request/struct.Request.html)
/// with any [`http_body::Body`] and returns an `http::Response<Body>`, so
/// tests and adapters can drive it directly. [`test::client`](crate::test::client)
/// wraps it in the typed client for tests.
///
/// # Composition
///
/// Everything a router serves starts as an [`Endpoint`](crate::Endpoint)
/// `const` and reaches the router along one of these paths:
///
/// ```text
/// Endpoint ─handle─▶ ErasedEndpoint ───────────────────────────────▶ Router::with
/// Endpoint<_, _, _, G> ─handle─▶ Handled<G> ─▶ Group<G> ───────────▶ Router::group
/// Endpoint<_, _, _, G> ─handle─▶ Handled<G> ─▶ Group<G> ─▶ Api<A> ─▶ Api::into_router
/// Router ─────────────────────────────────────────────────────────▶ Router::merge / nest
/// ```
///
/// - An endpoint without a group becomes an [`ErasedEndpoint`] and goes
///   straight into [`with`](Self::with).
/// - A grouped endpoint becomes a [`Handled<G>`](crate::Handled), which only
///   its [`Group<G>`](crate::Group) accepts, so the group's middleware can't
///   be skipped. A group outside any API is added with
///   [`group`](Self::group).
/// - The groups of an API with middleware go through an [`Api<A>`](crate::Api),
///   whose [`into_router`](crate::Api::into_router) is an ordinary router.
/// - Routers combine with [`merge`](Self::merge) (same paths) and
///   [`nest`](Self::nest) (under a prefix). The result is one flat list of
///   endpoints, [`endpoints`](Self::endpoints), validated as a whole.
///
/// Finally an adapter serves the router, and the same endpoint `const`s call
/// it through the typed [`client`](crate::client) and document it with
/// [`ruse-openapi`](https://docs.rs/ruse-openapi).
///
/// # Prefixes
///
/// An endpoint's full path, [`ErasedEndpoint::path`], is built from the
/// inside out:
///
/// 1. the path given to [`Endpoint::get`](crate::Endpoint::get) and the
///    other constructors;
/// 2. its own [`Endpoint::prefix`](crate::Endpoint::prefix);
/// 3. its group's [`GroupDef::PREFIX`](crate::GroupDef::PREFIX);
/// 4. each [`nest`](Self::nest) prefix, innermost first.
///
/// [`merge`](Self::merge), [`with`](Self::with) and [`group`](Self::group)
/// add no prefix. A prefix must start with `/` and must not end with `/`;
/// it is concatenated with the path, and a path of `/` becomes the prefix
/// itself, so `nest("/users", ..)` with a `"/"` endpoint serves `/users`,
/// never `/users/`. A prefix may declare `:name` parameters, which the
/// endpoint's path type must then include. An invalid
/// prefix doesn't panic: [`validate`](Self::validate) reports it as
/// [`InvalidPrefix`](crate::ValidationErrorKind::InvalidPrefix).
///
/// The client keys endpoints by the path their type determines (steps 1 to
/// 3, [`ErasedEndpoint::endpoint_path`]), and
/// [`Routes::of`](crate::client::Routes::of) maps it to the full path, so a
/// client built from the router follows `nest` prefixes too.
///
/// # Examples
///
/// ```
/// use ruse::{
///     Endpoint, Group, GroupDef, NoPayload, Responses, Router, client::Args, response, Input,
/// };
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UserPath {
///     id: u32,
/// }
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct User {
///     id: u32,
/// }
///
/// struct Users;
/// impl GroupDef for Users {
///     const ID: &'static str = "users";
///     const PREFIX: Option<&'static str> = Some("/users");
///     type Api = ();
///     type Middleware = ();
/// }
///
/// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, (), Users> =
///     Endpoint::get("get", "/:id");
/// const HEALTH: Endpoint = Endpoint::get("health", "/health");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let users = Group::<Users>::new().with(GET_USER.handle(|req| async move {
///     Ok(Responses::new(User { id: req.path.id }))
/// }));
///
/// let v1 = Router::new().group(users);
/// let router = Router::new()
///     .with(HEALTH.handle(|_req| async { Ok(Responses::empty()) }))
///     .nest("/v1", v1);
///
/// let paths: Vec<_> = router.endpoints().iter().map(|e| e.path()).collect();
/// assert_eq!(paths, ["/health", "/v1/users/:id"]);
/// assert_eq!(router.endpoints()[1].operation_id(), "users.get");
///
/// // The client resolves `GET_USER` to `/v1/users/7`.
/// let client = ruse::test::client(router);
/// let user = GET_USER
///     .call(&client, Args::new(UserPath { id: 7 }, (), (), NoPayload))
///     .await
///     .unwrap()
///     .take::<User, _>()
///     .unwrap();
/// assert_eq!(user.id, 7);
/// # }
/// ```
pub struct Router {
    endpoints: Vec<ErasedEndpoint>,
    decode_error: Option<DecodeErrorResponse>,
    annotations: Annotations,
    fallbacks: Vec<FallbackEntry>,
    invalid_prefixes: Vec<&'static str>,
    layers: Vec<Arc<dyn ServerLayer>>,
    /// `layers` as shared by every fallback `HEAD` request's
    /// [`HeadBodyRequested`], rebuilt when a layer is added.
    head_layers: OnceLock<Arc<[Arc<dyn ServerLayer>]>>,
    routes: OnceLock<RouteTable>,
    validation: OnceLock<Result<(), ValidationError>>,
}

impl Default for Router {
    fn default() -> Self {
        Self {
            endpoints: Vec::new(),
            decode_error: None,
            annotations: Annotations::EMPTY,
            fallbacks: Vec::new(),
            invalid_prefixes: Vec::new(),
            layers: Vec::new(),
            head_layers: OnceLock::new(),
            routes: OnceLock::new(),
            validation: OnceLock::new(),
        }
    }
}

impl Router {
    /// Creates an empty router.
    ///
    /// An empty router answers every request with `404`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an endpoint.
    ///
    /// `endpoint` is what [`Endpoint::handle`](crate::Endpoint::handle)
    /// returns for an endpoint without a group. When several endpoints'
    /// patterns match a path, the most specific wins: a static segment beats
    /// a `:param`, compared from the left, so `/users/me` is matched before
    /// `/users/:id` whichever was added first. Two endpoints with the same
    /// method and path fail [`validate`](Self::validate). Layers already added with [`layer`](Self::layer)
    /// apply to it too.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping");
    ///
    /// let router = Router::new().with(PING.handle(|_req| async { Ok(Responses::empty()) }));
    /// assert_eq!(router.endpoints().len(), 1);
    /// ```
    #[must_use]
    pub fn with(mut self, mut endpoint: ErasedEndpoint) -> Self {
        self.wrap_endpoint(&mut endpoint);
        self.endpoints.push(endpoint);
        self.routes = OnceLock::new();
        self.validation = OnceLock::new();
        self
    }

    /// Adds every endpoint in `group` after this router's own.
    ///
    /// The group's endpoint defaults, state, decode error replacement and
    /// layers are applied when it's added, so builder order inside the group
    /// doesn't matter. Only a group with every layer supplied and no API
    /// (`type Api = ()`) can be added here; a group of an API goes through
    /// [`Api::group`](crate::Api::group).
    ///
    /// The group's [`GroupDef::PREFIX`](crate::GroupDef::PREFIX) is already
    /// part of each endpoint's path, so `group` adds no prefix of its own.
    /// See [`Group`](crate::Group) for an example.
    ///
    /// # Compile errors
    ///
    /// A group with a middleware that has no layer yet isn't accepted.
    /// Supply it with [`Group::middleware`](crate::Group::middleware) or
    /// [`Group::state`](crate::Group::state):
    ///
    /// ```compile_fail
    /// use ruse::{Group, GroupDef, Provide, Router, Input};
    ///
    /// #[derive(Clone)]
    /// struct AppState;
    ///
    /// struct Users;
    /// impl GroupDef for Users {
    ///     const ID: &'static str = "users";
    ///     type Api = ();
    ///     type Middleware = (Provide<AppState>,);
    /// }
    ///
    /// // Missing `.state(AppState)`.
    /// let router = Router::new().group(Group::<Users>::new());
    /// ```
    #[must_use]
    pub fn group<G, Missing>(self, group: Group<G, Missing>) -> Self
    where
        G: GroupDef<Api = ()>,
        Missing: Complete,
    {
        let (info, endpoints) = group.into_parts();
        self.group_parts(info, endpoints)
    }

    /// Adds a resolved group's endpoints.
    pub(crate) fn group_parts(mut self, info: GroupInfo, endpoints: Vec<ErasedEndpoint>) -> Self {
        let info: SharedGroup = Arc::new(info);
        let uninterruptible = info.uninterruptible();
        for mut endpoint in endpoints {
            endpoint.set_group(Arc::clone(&info));
            if uninterruptible {
                endpoint.set_uninterruptible(true);
            }
            self.wrap_endpoint(&mut endpoint);
            self.endpoints.push(endpoint);
        }
        self.routes = OnceLock::new();
        self.validation = OnceLock::new();
        self
    }

    /// Adds every endpoint from `other` after this router's own.
    ///
    /// `other`'s router-level annotations, decode error default and state
    /// become a merged scope on its endpoints only. This router's own
    /// endpoints are unaffected, and this router's own defaults are used by
    /// `other`'s endpoints only when `other` declared none.
    ///
    /// Validation still runs across the whole result, so duplicate operation
    /// ids and routes are rejected just as if they had been added with
    /// [`with`](Self::with). A root fallback in `other` is kept at this
    /// router's root; two fallbacks at the same prefix fail validation.
    ///
    /// `other`'s [layers](Self::layer) keep wrapping its own endpoints, and
    /// this router's layers wrap them as well. `other`'s layers no longer
    /// see requests that match none of its endpoints.
    ///
    /// Use `merge` to assemble an application from routers built by
    /// separate modules or crates, such as
    /// `ruse_openapi::scalar::docs`, without changing their paths.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, Input};
    ///
    /// const HEALTH: Endpoint = Endpoint::get("health", "/health");
    /// const METRICS: Endpoint = Endpoint::get("metrics", "/metrics");
    ///
    /// let ops = Router::new().with(METRICS.handle(|_req| async { Ok(Responses::empty()) }));
    /// let router = Router::new()
    ///     .with(HEALTH.handle(|_req| async { Ok(Responses::empty()) }))
    ///     .merge(ops);
    ///
    /// let paths: Vec<_> = router.endpoints().iter().map(|e| e.path()).collect();
    /// assert_eq!(paths, ["/health", "/metrics"]);
    /// ```
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        self.adopt(other, None)
    }

    /// Adds every endpoint from `other`, prefixed by `prefix`.
    ///
    /// Works like [`merge`](Self::merge), and also prefixes each endpoint's
    /// path and each fallback's scope. A fallback under the prefix receives
    /// request paths relative to it, so `/v1/users` reaches it as `/users`.
    /// The prefix must start with `/` and must not end with `/`; an invalid
    /// one is reported by validation. Nesting composes: a router nested
    /// under `/v1` that itself nested another under `/admin` serves the
    /// latter under `/v1/admin`. See [Prefixes](Self#prefixes) for every
    /// rule.
    ///
    /// The endpoints keep their identifiers, so nesting the same router twice
    /// fails validation with a duplicate identifier.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Responses, Router, StatusCode, response, Input};
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// const GET_USER: Endpoint<Input<UserPath>, response::Ok<u32>> =
    ///     Endpoint::get("getUser", "/users/:id");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let api = Router::new()
    ///     .with(GET_USER.handle(|req| async move { Ok(Responses::new(req.path.id)) }));
    /// let router = Router::new().nest("/v1", api);
    /// assert_eq!(router.endpoints()[0].path(), "/v1/users/:id");
    ///
    /// let get = |uri| http::Request::get(uri).body(Body::empty()).unwrap();
    /// assert_eq!(router.handle(get("/v1/users/7")).await.status(), StatusCode::OK);
    /// assert_eq!(router.handle(get("/users/7")).await.status(), StatusCode::NOT_FOUND);
    ///
    /// // An invalid prefix is reported by validation.
    /// let invalid = Router::new().nest("v1/", Router::new());
    /// let error = invalid.validate().unwrap_err();
    /// assert_eq!(error.kind(), ruse::ValidationErrorKind::InvalidPrefix);
    /// # }
    /// ```
    #[must_use]
    pub fn nest(self, prefix: &'static str, other: Self) -> Self {
        let mut router = self.adopt(other, Some(prefix));
        if !prefix::is_valid(prefix) {
            router.invalid_prefixes.push(prefix);
        }
        router
    }

    /// Adds a handler for paths no endpoint matches.
    ///
    /// The handler is called instead of the `404` for an unmatched path.
    /// A path that matches an endpoint with another method still answers
    /// `405` as usual, and the fallback isn't part of `OpenAPI`.
    ///
    /// A fallback added here applies at this router's root. When the router
    /// is [nested](Self::nest), its fallbacks move under the prefix; when it's
    /// [merged](Self::merge), they keep their scopes. The longest matching
    /// prefix wins, and two fallbacks at the same prefix fail validation. A
    /// fallback receives the request path with its scope's prefix removed,
    /// while the query string is preserved.
    ///
    /// The handler gets the whole untyped request, body included, and its
    /// response is sent as it is. Use it for a custom `404` page or to hand
    /// unmatched paths to another service; use [`Raw`](crate::Raw) for a
    /// typed endpoint that takes an undecoded body instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Responses, Router, StatusCode, Input};
    ///
    /// const PING: Endpoint = Endpoint::get("adminPing", "/ping");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let admin = Router::new()
    ///     .with(PING.handle(|_req| async { Ok(Responses::empty()) }))
    ///     // Sees `/admin/missing?x=1` as `/missing?x=1`.
    ///     .fallback(|req| async move {
    ///         let mut response = http::Response::new(Body::from(req.uri().to_string()));
    ///         *response.status_mut() = StatusCode::NOT_FOUND;
    ///         response
    ///     });
    ///
    /// let router = Router::new().nest("/admin", admin).fallback(|_req| async {
    ///     let mut response = http::Response::new(Body::from("not found"));
    ///     *response.status_mut() = StatusCode::NOT_FOUND;
    ///     response
    /// });
    ///
    /// let get = |uri| http::Request::get(uri).body(Body::empty()).unwrap();
    /// let nested = router.handle(get("/admin/missing?x=1")).await;
    /// assert_eq!(nested.into_body().collect().await.unwrap(), "/missing?x=1");
    /// let root = router.handle(get("/elsewhere")).await;
    /// assert_eq!(root.into_body().collect().await.unwrap(), "not found");
    ///
    /// // A known path with another method is still a `405`.
    /// let post = http::Request::post("/admin/ping").body(Body::empty()).unwrap();
    /// assert_eq!(router.handle(post).await.status(), StatusCode::METHOD_NOT_ALLOWED);
    /// # }
    /// ```
    #[must_use]
    pub fn fallback<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(HttpRequest<Body>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse<Body>> + Send + 'static,
    {
        self.fallbacks.push(FallbackEntry {
            prefix: String::new(),
            handler: Arc::new(FallbackHandler { handler }),
        });
        self.validation = OnceLock::new();
        self
    }

    /// Attaches an annotation to the router itself.
    ///
    /// Router annotations describe the router or the document it generates,
    /// so they aren't copied onto its endpoints. They become a merged scope
    /// on every endpoint when this router is merged or nested into another
    /// one.
    ///
    /// A later annotation with the same key replaces an earlier one for
    /// single-valued keys.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::Router;
    /// use ruse_openapi::OpenAPI;
    ///
    /// let router = Router::new().annotate(OpenAPI::Description("The users service"));
    /// assert_eq!(router.annotations().iter().count(), 1);
    /// ```
    #[must_use]
    pub fn annotate(mut self, annotation: Annotation) -> Self {
        self.annotations = self.annotations.push(annotation);
        self
    }

    /// The router's own annotations, attached with
    /// [`annotate`](Self::annotate).
    pub fn annotations(&self) -> Annotations {
        self.annotations
    }

    /// Adds a server-only layer around every request this router handles.
    ///
    /// Layers are for behaviour the server observes, such as tracing and
    /// logging: they never appear in an endpoint's type, the client or the
    /// `OpenAPI` document. The layer receives the matched endpoint, the
    /// request metadata and the rest of the pipeline as a future, and returns
    /// the future to run. See [`ServerLayer`](crate::ServerLayer).
    ///
    /// A layer applies to every endpoint of this router whatever the builder
    /// order, and to this router's `404`, `405` and fallback responses. The
    /// last layer added is the outermost. When a router is merged or nested,
    /// its layers wrap only its own endpoints; the outer router's layers wrap
    /// everything it handles.
    ///
    /// [`ruse-tracing`](https://docs.rs/ruse-tracing) provides a layer that
    /// opens one [`tracing`](https://docs.rs/tracing) span per request.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{
    ///     Body, Endpoint, ErasedEndpoint, Responses, Router, ServerFuture, ServerLayer, ServerRequest, Input,
    /// };
    ///
    /// /// Tags every response with the endpoint that produced it.
    /// struct Served;
    ///
    /// impl ServerLayer for Served {
    ///     fn wrap(
    ///         &self,
    ///         endpoint: Option<&ErasedEndpoint>,
    ///         _request: &ServerRequest,
    ///         next: ServerFuture,
    ///     ) -> ServerFuture {
    ///         let id = endpoint.map_or("none", |endpoint| endpoint.id());
    ///         Box::pin(async move {
    ///             let mut response = next.await;
    ///             response.headers_mut().insert("x-served-by", id.parse().unwrap());
    ///             response
    ///         })
    ///     }
    /// }
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(PING.handle(|_req| async { Ok(Responses::empty()) }))
    ///     .layer(Served);
    ///
    /// let get = |uri| http::Request::get(uri).body(Body::empty()).unwrap();
    /// let ping = router.handle(get("/ping")).await;
    /// assert_eq!(ping.headers()["x-served-by"], "ping");
    /// // The layer wraps the `404` too.
    /// let missing = router.handle(get("/missing")).await;
    /// assert_eq!(missing.headers()["x-served-by"], "none");
    /// # }
    /// ```
    #[must_use]
    pub fn layer<L: ServerLayer>(mut self, layer: L) -> Self {
        let layer: Arc<dyn ServerLayer> = Arc::new(layer);
        for endpoint in &mut self.endpoints {
            endpoint.push_layer(Arc::clone(&layer));
        }
        self.layers.push(layer);
        self.head_layers = OnceLock::new();
        self.validation = OnceLock::new();
        self
    }

    /// Replaces the default `400 DecodeError` response for every endpoint
    /// that doesn't set its own.
    ///
    /// `T` is built from the [`DecodeError`] and sent as JSON with `T`'s
    /// [`HttpStatus`] status, for example a `422` validation error.
    ///
    /// The default is resolved when the router handles a request, so it also
    /// applies to endpoints added before this call. More specific defaults
    /// win: an endpoint's own
    /// [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error), its
    /// group's, then a merged or nested router's. `413` and `415` are
    /// unaffected.
    ///
    /// Each endpoint the default applies to must declare the replacement in
    /// its `Err`, like the endpoint's own. A client can otherwise not tell
    /// what the status and body mean, and validation rejects the router.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{
    ///     Body, DecodeError, Endpoint, HttpStatus, Responses, Router, StatusCode, response, Input,
    /// };
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct UserPath {
    ///     id: u32,
    /// }
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct ValidationError {
    ///     message: String,
    /// }
    ///
    /// impl HttpStatus for ValidationError {
    ///     const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
    /// }
    ///
    /// impl From<DecodeError> for ValidationError {
    ///     fn from(error: DecodeError) -> Self {
    ///         Self { message: error.message }
    ///     }
    /// }
    ///
    /// const GET_USER: Endpoint<Input<UserPath>, response::Ok<u32>, response::Of<ValidationError>> =
    ///     Endpoint::get("getUser", "/users/:id");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(GET_USER.handle(|req| async move { Ok(Responses::new(req.path.id)) }))
    ///     .on_decode_error::<ValidationError>();
    /// router.validate().unwrap();
    ///
    /// let request = http::Request::get("/users/abc").body(Body::empty()).unwrap();
    /// let response = router.handle(request).await;
    /// assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    /// # }
    /// ```
    #[must_use]
    pub fn on_decode_error<T>(self) -> Self
    where
        T: From<DecodeError> + Serialize + specta::Type + HttpStatus + Send + 'static,
    {
        Self {
            decode_error: Some(DecodeErrorResponse::new::<T>()),
            routes: OnceLock::new(),
            validation: OnceLock::new(),
            ..self
        }
    }

    /// The decode failure replacement that applies to `endpoint`.
    ///
    /// This is the endpoint's own declaration, its group's, a merged or
    /// nested router's, then this router's default. Use it to document a
    /// router the way [`handle`](Self::handle) serves it.
    pub fn on_decode_error_for(&self, endpoint: &ErasedEndpoint) -> Option<DecodeErrorResponse> {
        endpoint.local_decode_error().or(self.decode_error)
    }

    /// The endpoints in the order they were added.
    ///
    /// The runtime metadata of each endpoint is available here, which is what
    /// [`ruse-openapi`](https://docs.rs/ruse-openapi) uses to generate a
    /// document. Endpoints from groups, merged and nested routers are listed
    /// with their final paths; fallbacks aren't endpoints and aren't listed.
    pub fn endpoints(&self) -> &[ErasedEndpoint] {
        &self.endpoints
    }

    /// Checks every endpoint and the router as a whole.
    ///
    /// The rules are listed in [`ValidationErrorKind`](crate::ValidationErrorKind):
    /// for example path parameters that don't match the path type, a payload
    /// on a `GET`, a status declared twice, duplicate identifiers or routes,
    /// an invalid prefix and an undeclared decode error replacement. Most
    /// type-level mistakes fail to compile; these are the rules that depend
    /// on runtime metadata such as paths and methods.
    ///
    /// [`ruse_hyper::serve`](https://docs.rs/ruse-hyper),
    /// [`ruse_openapi::generate`](https://docs.rs/ruse-openapi) and
    /// [`test::client`](crate::test::client) call this too, so an invalid
    /// router is never served. [`handle`](Self::handle) doesn't, and answers
    /// an invalid router as well as it can.
    ///
    /// # Errors
    ///
    /// Returns the first rule broken, as a
    /// [`ValidationError`](crate::ValidationError) naming the endpoint.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, ValidationErrorKind, Input};
    ///
    /// const PING: Endpoint = Endpoint::get("ping", "/ping");
    /// const PONG: Endpoint = Endpoint::get("ping", "/pong");
    ///
    /// let router = Router::new()
    ///     .with(PING.handle(|_req| async { Ok(Responses::empty()) }))
    ///     .with(PONG.handle(|_req| async { Ok(Responses::empty()) }));
    ///
    /// let error = router.validate().unwrap_err();
    /// assert_eq!(error.kind(), ValidationErrorKind::DuplicateIdentifier);
    /// ```
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.validation
            .get_or_init(|| {
                let fallbacks = self
                    .fallbacks
                    .iter()
                    .map(|fallback| fallback.prefix.as_str())
                    .collect::<Vec<_>>();
                validate::validate(
                    &self.endpoints,
                    self.decode_error,
                    &fallbacks,
                    &self.invalid_prefixes,
                )
            })
            .clone()
    }

    /// Routes a request and returns its response.
    ///
    /// The request body is only read if the matched endpoint takes a
    /// payload, and only as far as the payload needs: buffered payloads are
    /// read up to their limit, streamed ones by the handler. The response
    /// body may be a stream. Nothing here performs I/O itself.
    ///
    /// An unknown path responds `404` unless a
    /// [fallback](Self::fallback) covers it, and a known path with the wrong
    /// method responds `405` with an `Allow` header.
    ///
    /// A WebSocket response carries a [`ws::OnUpgrade`](crate::ws::OnUpgrade)
    /// extension. The adapter finishes the handshake and runs it.
    ///
    /// A `HEAD` response keeps its status and headers but loses its body,
    /// which RFC 9110 §9.3.2 requires. Neither a `Content-Length` nor the
    /// body is invented for it.
    ///
    /// A `HEAD` request for a path whose only route is a `GET` is served by
    /// that `GET` endpoint, again as RFC 9110 §9.3.2 allows; an explicit
    /// `HEAD` endpoint on the same path wins. This implicit route doesn't
    /// appear in `OpenAPI`. A `405` lists `HEAD` in its `Allow` wherever a
    /// `GET` is allowed.
    ///
    /// [Layers](Self::layer) wrap the matched endpoint, or the `404`, `405`
    /// or fallback response. An
    /// [uninterruptible](crate::Endpoint::uninterruptible) endpoint is run
    /// through the request's [`Spawner`], if it has one. Features that wait,
    /// such as [`Sse::keep_alive`](crate::Sse::keep_alive), read a
    /// [`Timer`](crate::Timer) from the request's extensions; an adapter
    /// inserts both, and a caller driving the router directly can too.
    ///
    /// Other status codes come from the endpoint: `400` (or an
    /// [`on_decode_error`](Self::on_decode_error) replacement) when a part
    /// fails to decode, `413` when a buffered payload exceeds its limit,
    /// `415` when the content type isn't one the payload accepts, and `500`
    /// when a response can't be encoded or a middleware has no layer.
    ///
    /// A panic in a handler, middleware, fallback or layer doesn't unwind
    /// out of `handle`: that request gets an empty `500` with a
    /// [`Panicked`](crate::Panicked) extension and every other request
    /// carries on. Layers see that response like any other, except when the
    /// panic is in a layer itself. A response body whose stream panics ends
    /// with a `Panicked` error instead, because its status has already been
    /// sent. Catching needs `panic = "unwind"`; see [`Panicked`](crate::Panicked).
    /// To answer a panic with a declared error, see
    /// [`CatchPanic`](crate::CatchPanic).
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Responses, Router, StatusCode, response, Input};
    ///
    /// const HELLO: Endpoint<Input, response::Ok<String>> = Endpoint::get("hello", "/hello");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(HELLO.handle(|_req| async { Ok(Responses::new("hi".to_owned())) }));
    ///
    /// let get = |uri| http::Request::get(uri).body(Body::empty()).unwrap();
    ///
    /// let response = router.handle(get("/hello")).await;
    /// assert_eq!(response.status(), StatusCode::OK);
    /// assert_eq!(response.into_body().collect().await.unwrap(), "\"hi\"");
    ///
    /// // `HEAD` is served by the `GET` endpoint, without a body.
    /// let head = http::Request::head("/hello").body(Body::empty()).unwrap();
    /// let response = router.handle(head).await;
    /// assert_eq!(response.status(), StatusCode::OK);
    /// assert!(response.into_body().collect().await.unwrap().is_empty());
    ///
    /// let delete = http::Request::delete("/hello").body(Body::empty()).unwrap();
    /// let response = router.handle(delete).await;
    /// assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    /// assert_eq!(response.headers()["allow"], "GET, HEAD");
    ///
    /// assert_eq!(router.handle(get("/nope")).await.status(), StatusCode::NOT_FOUND);
    /// # }
    /// ```
    #[inline(always)]
    pub async fn handle<B>(&self, request: HttpRequest<B>) -> HttpResponse<Body>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        // Handlers, middleware and fallbacks catch their own panics, inside
        // the server layers, so the layers see the `500`. This catches a
        // panicking layer.
        panic::catch(self.dispatch(request)).await
    }

    /// Routes and answers a request; see [`handle`](Self::handle).
    #[inline(always)]
    #[allow(clippy::too_many_lines)]
    async fn dispatch<B>(&self, request: HttpRequest<B>) -> HttpResponse<Body>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let (parts, body) = request.into_parts();
        let method = Method::from_http(&parts.method);
        let path = parts.uri.path();

        let routes = self
            .routes
            .get_or_init(|| RouteTable::new(&self.endpoints, self.decode_error));
        let outcome = routes.match_route(method, path);

        let allowed = match outcome {
            RouteOutcome::Matched {
                endpoint: index,
                params,
            } => {
                let endpoint = &self.endpoints[index];
                let spawner = endpoint
                    .is_uninterruptible()
                    .then(|| parts.extensions.get::<Spawner>().cloned())
                    .flatten();
                let decode_errors = DecodeErrors::new(routes.decode_error(index));
                if !endpoint.has_middleware() {
                    let body = if endpoint.has_payload() {
                        Some(Body::new(body))
                    } else {
                        drop(body);
                        None
                    };
                    let mut parts = Some(parts);
                    if endpoint.layers().is_empty() {
                        if endpoint.is_uninterruptible() && spawner.is_some() {
                            let response = panic::guard(
                                || {
                                    endpoint.call_parts(
                                        &mut parts,
                                        params,
                                        body,
                                        decode_errors,
                                        true,
                                    )
                                },
                                ResponseFuture::ready,
                            );
                            return for_head(detach(response.into_boxed(), spawner).await, method);
                        }
                        let response = panic::guard(
                            || endpoint.call_parts_eager(&mut parts, params, body, decode_errors),
                            ResponseFuture::ready,
                        )
                        .await;
                        return for_head(response, method);
                    }
                    // Only a layered request pays for the metadata copy.
                    let metadata = ServerRequest::new(parts.as_ref().expect("parts are present"));
                    let response = layer::wrap(
                        endpoint.layers(),
                        Some(endpoint),
                        &metadata,
                        panic::guard(
                            || endpoint.call_parts(&mut parts, params, body, decode_errors, false),
                            ResponseFuture::ready,
                        )
                        .into_boxed(),
                    );
                    let response = if endpoint.is_uninterruptible() && spawner.is_some() {
                        detach(response, spawner).await
                    } else {
                        response.await
                    };
                    return for_head(response, method);
                }
                let body = if endpoint.has_payload() {
                    Body::new(body)
                } else {
                    drop(body);
                    Body::empty()
                };
                let raw = Incoming {
                    path_params: params,
                    parts,
                    body,
                };
                if endpoint.layers().is_empty() {
                    let response =
                        panic::guard(|| endpoint.call(raw, decode_errors), ResponseFuture::ready);
                    let response = if endpoint.is_uninterruptible() && spawner.is_some() {
                        detach(response.into_boxed(), spawner).await
                    } else {
                        response.await
                    };
                    return for_head(response, method);
                }
                // Only a layered request pays for the metadata copy.
                let metadata = ServerRequest::new(&raw.parts);
                let response = layer::wrap(
                    endpoint.layers(),
                    Some(endpoint),
                    &metadata,
                    panic::guard(|| endpoint.call(raw, decode_errors), ResponseFuture::ready)
                        .into_boxed(),
                );
                let response = if endpoint.is_uninterruptible() && spawner.is_some() {
                    detach(response, spawner).await
                } else {
                    response.await
                };
                return for_head(response, method);
            }
            RouteOutcome::MethodNotAllowed(allowed) => allowed,
            RouteOutcome::NotFound => AllowedMethods::default(),
        };

        if self.layers.is_empty() {
            let response = if allowed.is_empty() {
                if let Some(fallback) = self.fallback_for(path) {
                    let handler = Arc::clone(&fallback.handler);
                    if fallback.prefix.is_empty() {
                        handler.call(HttpRequest::from_parts(parts, Body::new(body)))
                    } else {
                        let mut parts = parts;
                        parts.uri = relative_uri(&parts.uri, &fallback.prefix);
                        handler.call(HttpRequest::from_parts(parts, Body::new(body)))
                    }
                    .await
                } else {
                    status_response(StatusCode::NOT_FOUND)
                }
            } else {
                method_not_allowed(allowed)
            };
            return for_head(response, method);
        }

        // Shared with a fallback `HEAD` request's marker, so layers judge it
        // against the same metadata they wrap.
        let metadata = Arc::new(ServerRequest::new(&parts));
        let response: ServerFuture = if allowed.is_empty() {
            if let Some(fallback) = self.fallback_for(path) {
                let handler = Arc::clone(&fallback.handler);
                let prefix = fallback.prefix.clone();
                let head_body = (method == Some(Method::Head)).then(|| {
                    let layers = self
                        .head_layers
                        .get_or_init(|| self.layers.as_slice().into());
                    HeadBodyRequested::new(Arc::clone(layers), Arc::clone(&metadata))
                });
                Box::pin(async move {
                    let mut parts = parts;
                    if !prefix.is_empty() {
                        parts.uri = relative_uri(&parts.uri, &prefix);
                    }
                    if let Some(head_body) = head_body {
                        parts.extensions.insert(head_body);
                    }
                    handler
                        .call(HttpRequest::from_parts(parts, Body::new(body)))
                        .await
                })
            } else {
                Box::pin(async { status_response(StatusCode::NOT_FOUND) })
            }
        } else {
            Box::pin(async move { method_not_allowed(allowed) })
        };
        let response = layer::wrap(&self.layers, None, &metadata, response);
        for_head(response.await, method)
    }

    /// Prepends this router's layers to an endpoint it adds or adopts.
    ///
    /// Endpoints store their layers oldest first. Appending in builder order
    /// leaves the most recently added layer outermost, which is the order
    /// `Router::layer` maintains for endpoints that already exist.
    fn wrap_endpoint(&self, endpoint: &mut ErasedEndpoint) {
        for layer in &self.layers {
            endpoint.push_layer(Arc::clone(layer));
        }
    }

    /// Adds `other`'s endpoints and fallbacks, optionally under a prefix.
    fn adopt(mut self, other: Self, prefix: Option<&'static str>) -> Self {
        let Self {
            endpoints,
            decode_error,
            annotations,
            fallbacks,
            invalid_prefixes,
            layers: _,
            head_layers: _,
            routes: _,
            validation: _,
        } = other;
        let scope = Arc::new(EndpointScope {
            annotations,
            decode_error,
        });
        for mut endpoint in endpoints {
            if let Some(prefix) = prefix {
                endpoint.prepend_prefix(prefix);
            }
            endpoint.push_scope(Arc::clone(&scope));
            self.wrap_endpoint(&mut endpoint);
            self.endpoints.push(endpoint);
        }
        for mut fallback in fallbacks {
            if let Some(prefix) = prefix {
                fallback.prefix = prefix::join(prefix, &fallback.prefix);
            }
            self.fallbacks.push(fallback);
        }
        self.invalid_prefixes.extend(invalid_prefixes);
        self.routes = OnceLock::new();
        self.validation = OnceLock::new();
        self
    }

    /// The fallback with the longest prefix that covers `path`.
    fn fallback_for(&self, path: &str) -> Option<&FallbackEntry> {
        self.fallbacks
            .iter()
            .filter(|fallback| path_under(path, &fallback.prefix))
            .max_by_key(|fallback| fallback.prefix.len())
    }
}

impl fmt::Debug for Router {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Router")
            .field("endpoints", &self.endpoints)
            .field("decode_error", &self.decode_error)
            .field("annotations", &self.annotations)
            .field("fallbacks", &self.fallbacks)
            .field("invalid_prefixes", &self.invalid_prefixes)
            .field("layers", &self.layers.len())
            .field("head_layers", &self.head_layers.get().is_some())
            .field("routes", &self.routes.get().is_some())
            .field("validation", &self.validation.get().is_some())
            .finish()
    }
}

/// A custom handler for unmatched paths.
trait Fallback: Send + Sync + 'static {
    fn call(&self, request: HttpRequest<Body>) -> BoxFuture<HttpResponse<Body>>;
}

struct FallbackHandler<F> {
    handler: F,
}

impl<F, Fut> Fallback for FallbackHandler<F>
where
    F: Fn(HttpRequest<Body>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = HttpResponse<Body>> + Send + 'static,
{
    fn call(&self, request: HttpRequest<Body>) -> BoxFuture<HttpResponse<Body>> {
        panic::guard(
            || -> BoxFuture<HttpResponse<Body>> { Box::pin(panic::catch((self.handler)(request))) },
            |response| Box::pin(std::future::ready(response)),
        )
    }
}

/// A fallback and the path prefix it applies under.
struct FallbackEntry {
    /// Empty for the router's root.
    prefix: String,
    handler: Arc<dyn Fallback>,
}

impl fmt::Debug for FallbackEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FallbackEntry")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// Drops the body of a `HEAD` response, keeping its status and headers.
///
/// The headers are the ones the response would carry for a `GET`, including
/// any `Content-Length` an encoder set. One is never invented from the body.
#[inline(always)]
fn for_head(mut response: HttpResponse<Body>, method: Option<Method>) -> HttpResponse<Body> {
    if method == Some(Method::Head) {
        *response.body_mut() = Body::empty();
    }
    response
}

/// Whether `path` is `prefix` itself or below it.
///
/// The prefix is matched segment by segment, so a nested fallback under a
/// prefix that declares `:params`, such as `/org/:org`, covers
/// `/org/acme/..` like the routes under it do.
fn path_under(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    let mut path_segments = path.trim_start_matches('/').split('/');
    for segment in prefix.trim_start_matches('/').split('/') {
        let Some(path_segment) = path_segments.next() else {
            return false;
        };
        if segment.strip_prefix(':').is_some() {
            if path_segment.is_empty() {
                return false;
            }
        } else if segment != path_segment {
            return false;
        }
    }
    true
}

/// Removes the scope `prefix` from `uri`'s path, keeping its query string.
///
/// The prefix has already matched the path through [`path_under`].
fn relative_uri(uri: &http::Uri, prefix: &str) -> http::Uri {
    let prefix = prefix.trim_start_matches('/');
    if prefix.is_empty() {
        return uri.clone();
    }

    let depth = prefix.split('/').count();
    let rest = uri
        .path()
        .trim_start_matches('/')
        .splitn(depth + 1, '/')
        .nth(depth)
        .unwrap_or("");
    let path = if rest.is_empty() {
        "/".to_owned()
    } else {
        format!("/{rest}")
    };
    let path_and_query = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    let Ok(path_and_query) = path_and_query.parse::<http::uri::PathAndQuery>() else {
        return uri.clone();
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query);
    http::Uri::from_parts(parts).unwrap_or_else(|_| uri.clone())
}

/// The path's segments, without leading slashes, matching `str::split('/')`
/// without decoding characters.
#[derive(Clone)]
struct PathSegments<'a> {
    rest: &'a str,
    done: bool,
}

impl<'a> PathSegments<'a> {
    #[inline(always)]
    fn new(path: &'a str) -> Self {
        Self {
            rest: path.strip_prefix('/').unwrap_or(path),
            done: false,
        }
    }

    #[inline]
    fn next(&mut self) -> Option<&'a str> {
        if self.done {
            return None;
        }
        let bytes = self.rest.as_bytes();
        let mut index = 0;
        while index < bytes.len() && bytes[index] != b'/' {
            index += 1;
        }
        if index < bytes.len() {
            let (segment, rest) = self.rest.split_at(index);
            self.rest = &rest[1..];
            Some(segment)
        } else {
            self.done = true;
            Some(self.rest)
        }
    }
}

/// The compiled routing trie, built once per router from its endpoints.
///
/// Every node represents one path segment. Static segments are sorted so a
/// lookup is a binary search, and at most one `:param` child exists per
/// node. Walking the trie allocates nothing until an endpoint is chosen, and
/// visiting static children before the parameter child preserves the
/// "static beats parameter" specificity order.
struct RouteTable {
    nodes: Vec<RouteNode>,
    /// Endpoints with a fully static path, sorted by path for direct lookup.
    static_paths: Vec<(Box<str>, RouteEntry)>,
    /// Parameter names for each endpoint, shared with matched requests.
    param_names: Vec<Option<Arc<[Box<str>]>>>,
    /// Whether an endpoint has typed middleware, which may rewrite the URI.
    has_middleware: Vec<bool>,
    /// The resolved decode error replacement for each endpoint.
    decode_errors: Vec<Option<Arc<DecodeErrorResponse>>>,
}

#[derive(Default)]
struct RouteNode {
    /// Sorted by segment, so small lookups are a binary search.
    static_children: Vec<(Box<str>, usize)>,
    /// An open-addressed table for nodes with many static children.
    static_table: Vec<StaticSlot>,
    static_mask: usize,
    param_child: Option<usize>,
    /// Endpoints whose pattern ends at this node, in router order.
    routes: Vec<RouteEntry>,
}

#[derive(Clone, Copy)]
struct StaticSlot {
    hash: u64,
    name: usize,
    child: usize,
}

impl Default for StaticSlot {
    fn default() -> Self {
        Self {
            hash: 0,
            name: 0,
            child: usize::MAX,
        }
    }
}

/// A fast hash for path segments.
#[inline(always)]
fn segment_hash(segment: &str) -> u64 {
    const PRIME: u64 = 0x517c_c1b7_2722_0a95;
    let bytes = segment.as_bytes();
    let mut hash = bytes.len() as u64;
    let mut index = 0;
    while index + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[index..index + 8].try_into().expect("eight bytes"));
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(PRIME);
        index += 8;
    }
    while index < bytes.len() {
        hash = (hash.rotate_left(5) ^ u64::from(bytes[index])).wrapping_mul(PRIME);
        index += 1;
    }
    hash
}

/// One endpoint ending at a node, with its method cached for matching.
#[derive(Clone, Copy)]
struct RouteEntry {
    endpoint: usize,
    method: Method,
}

/// What routing a request path and method resolved to.
enum RouteOutcome {
    Matched { endpoint: usize, params: PathParams },
    MethodNotAllowed(AllowedMethods),
    NotFound,
}

/// The `Allow` methods of a `405`, in order.
///
/// There are at most seven methods, so they fit inline and building a `405`
/// allocates no list.
#[derive(Clone, Copy, Debug)]
struct AllowedMethods {
    len: u8,
    methods: [Method; 7],
}

impl Default for AllowedMethods {
    fn default() -> Self {
        Self {
            len: 0,
            methods: [Method::Get; 7],
        }
    }
}

impl AllowedMethods {
    #[inline(always)]
    fn is_empty(self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    fn contains(self, method: Method) -> bool {
        self.methods[..usize::from(self.len)].contains(&method)
    }

    fn push(&mut self, method: Method) {
        if !self.contains(method) {
            self.methods[usize::from(self.len)] = method;
            self.len += 1;
        }
    }

    fn iter(self) -> impl Iterator<Item = Method> {
        self.methods.into_iter().take(usize::from(self.len))
    }
}

/// The `Allow` methods of the entries matching a path, in endpoint order.
fn allowed_from<'a>(
    entries: impl Iterator<Item = &'a RouteEntry>,
    method: Option<Method>,
) -> AllowedMethods {
    let mut allowed = AllowedMethods::default();
    for entry in entries {
        let endpoint_method = entry.method;
        if Some(endpoint_method) == method {
            continue;
        }
        if method == Some(Method::Head) && endpoint_method == Method::Get {
            // A HEAD request would have matched the implicit GET already.
        } else {
            allowed.push(endpoint_method);
        }
        if endpoint_method == Method::Get {
            allowed.push(Method::Head);
        }
    }
    allowed
}

/// Endpoint indices matched by a path, kept inline for the common case.
struct MatchedIndices {
    inline: [RouteEntry; 8],
    inline_len: usize,
    overflow: Option<Vec<RouteEntry>>,
}

impl MatchedIndices {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [RouteEntry {
                endpoint: 0,
                method: Method::Get,
            }; 8],
            inline_len: 0,
            overflow: None,
        }
    }

    fn push(&mut self, entry: RouteEntry) {
        if let Some(overflow) = &mut self.overflow {
            overflow.push(entry);
            return;
        }
        if self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = entry;
            self.inline_len += 1;
            return;
        }
        let mut overflow = Vec::with_capacity(self.inline.len() * 2);
        overflow.extend_from_slice(&self.inline);
        overflow.push(entry);
        self.overflow = Some(overflow);
    }

    fn extend_from_slice(&mut self, entries: &[RouteEntry]) {
        for &entry in entries {
            self.push(entry);
        }
    }

    fn as_slice(&self) -> &[RouteEntry] {
        match &self.overflow {
            Some(overflow) => overflow,
            None => &self.inline[..self.inline_len],
        }
    }

    fn as_mut_slice(&mut self) -> &mut [RouteEntry] {
        match &mut self.overflow {
            Some(overflow) => overflow,
            None => &mut self.inline[..self.inline_len],
        }
    }
}

impl RouteTable {
    #[allow(clippy::cast_possible_truncation)]
    fn new(endpoints: &[ErasedEndpoint], decode_error: Option<DecodeErrorResponse>) -> Self {
        let mut nodes = vec![RouteNode::default()];
        let mut static_paths: Vec<(Box<str>, RouteEntry)> = Vec::new();
        let mut param_names = Vec::with_capacity(endpoints.len());
        let mut has_middleware = Vec::with_capacity(endpoints.len());
        let mut decode_errors = Vec::with_capacity(endpoints.len());
        for (index, endpoint) in endpoints.iter().enumerate() {
            let entry = RouteEntry {
                endpoint: index,
                method: endpoint.method(),
            };
            if !endpoint.path().contains(':') {
                static_paths.push((Box::from(endpoint.path()), entry));
            }
            has_middleware.push(endpoint.has_middleware());
            decode_errors.push(endpoint.local_decode_error().or(decode_error).map(Arc::new));
            let names = endpoint
                .path()
                .trim_start_matches('/')
                .split('/')
                .filter_map(|segment| segment.strip_prefix(':'))
                .map(Box::from)
                .collect::<Vec<_>>();
            param_names.push((!names.is_empty()).then(|| Arc::<[Box<str>]>::from(names)));
            let mut node = 0usize;
            for segment in endpoint.path().trim_start_matches('/').split('/') {
                if segment.starts_with(':') {
                    let child = if let Some(child) = nodes[node].param_child {
                        child
                    } else {
                        let child = nodes.len();
                        nodes.push(RouteNode::default());
                        nodes[node].param_child = Some(child);
                        child
                    };
                    node = child;
                } else {
                    let existing = nodes[node]
                        .static_children
                        .iter()
                        .find(|(name, _)| name.as_ref() == segment)
                        .map(|(_, child)| *child);
                    let child = if let Some(child) = existing {
                        child
                    } else {
                        let child = nodes.len();
                        nodes.push(RouteNode::default());
                        nodes[node]
                            .static_children
                            .push((Box::from(segment), child));
                        child
                    };
                    node = child;
                }
            }
            nodes[node].routes.push(RouteEntry {
                endpoint: index,
                method: endpoint.method(),
            });
        }
        for node in &mut nodes {
            node.static_children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            if node.static_children.len() > 4 {
                let capacity = (node.static_children.len() * 2).next_power_of_two();
                let mut table = vec![StaticSlot::default(); capacity];
                let mask = capacity - 1;
                for (name, &(_, child)) in node.static_children.iter().enumerate() {
                    let hash = segment_hash(&node.static_children[name].0);
                    let mut slot = hash as usize & mask;
                    while table[slot].child != usize::MAX {
                        slot = (slot + 1) & mask;
                    }
                    table[slot] = StaticSlot { hash, name, child };
                }
                node.static_table = table;
                node.static_mask = mask;
            }
        }
        static_paths
            .sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.endpoint.cmp(&b.1.endpoint)));
        Self {
            nodes,
            static_paths,
            param_names,
            has_middleware,
            decode_errors,
        }
    }

    #[inline]
    fn decode_error(&self, endpoint: usize) -> Option<Arc<DecodeErrorResponse>> {
        self.decode_errors[endpoint].clone()
    }

    /// Matches a fully static path directly, if one exists for `method`.
    #[inline(always)]
    fn match_static(&self, method: Method, path: &str) -> Option<usize> {
        let start = self
            .static_paths
            .partition_point(|(candidate, _)| candidate.as_ref() < path);
        let entries = self.static_paths.get(start..)?;
        if entries
            .first()
            .is_none_or(|(candidate, _)| candidate.as_ref() != path)
        {
            return None;
        }
        if method == Method::Head {
            let mut implicit = None;
            for (candidate, route) in entries {
                if candidate.as_ref() != path {
                    break;
                }
                match route.method {
                    Method::Head => return Some(route.endpoint),
                    Method::Get if implicit.is_none() => implicit = Some(route.endpoint),
                    _ => {}
                }
            }
            return implicit;
        }
        entries
            .iter()
            .take_while(|(candidate, _)| candidate.as_ref() == path)
            .find(|(_, route)| route.method == method)
            .map(|(_, route)| route.endpoint)
    }

    #[inline(always)]
    fn match_route(&self, method: Option<Method>, path: &str) -> RouteOutcome {
        if let Some(method) = method
            && path.starts_with('/')
            && !path[1..].contains('/')
            && let Some(endpoint) = self.match_static(method, path)
        {
            return RouteOutcome::Matched {
                endpoint,
                params: PathParams::None,
            };
        }
        if method == Some(Method::Head) {
            let mut raw = None;
            let mut implicit = None;
            let mut path_matched = false;
            let mut segments = PathSegments::new(path);
            if let Some((endpoint, ranges)) = self.walk_head(
                0,
                path,
                &mut segments,
                &mut raw,
                &mut implicit,
                &mut path_matched,
            ) {
                return RouteOutcome::Matched {
                    endpoint,
                    params: self.path_params(endpoint, ranges, path),
                };
            }
            if let Some((endpoint, ranges)) = implicit {
                return RouteOutcome::Matched {
                    endpoint,
                    params: self.path_params(endpoint, ranges, path),
                };
            }
            if path_matched {
                return RouteOutcome::MethodNotAllowed(self.allowed(method, path));
            }
            return RouteOutcome::NotFound;
        }

        if method.is_some() {
            let mut path_matched = false;
            let mut leaf = None;
            if let Some((endpoint, ranges)) =
                self.walk_find_fast(method, path, &mut path_matched, &mut leaf)
            {
                return RouteOutcome::Matched {
                    endpoint,
                    params: self.path_params(endpoint, ranges, path),
                };
            }
            if !path_matched {
                return RouteOutcome::NotFound;
            }
            // The fast walk follows one path through the trie, so when it
            // reaches a leaf with no matching method those are all the
            // endpoints that match the path.
            if let Some(node) = leaf {
                let allowed = allowed_from(self.nodes[node].routes.iter(), method);
                return RouteOutcome::MethodNotAllowed(allowed);
            }
        }
        let allowed = self.allowed(method, path);
        if allowed.is_empty() {
            RouteOutcome::NotFound
        } else {
            RouteOutcome::MethodNotAllowed(allowed)
        }
    }

    #[inline(always)]
    fn path_params(&self, endpoint: usize, ranges: Option<ParamRanges>, path: &str) -> PathParams {
        let Some(names) = &self.param_names[endpoint] else {
            return PathParams::None;
        };
        let names = Arc::clone(names);
        let ranges = ranges.unwrap_or_else(ParamRanges::new);
        if self.has_middleware[endpoint] {
            let values = ranges
                .iter()
                .map(|(start, len)| {
                    crate::codec::path_decode_cow(&path[start..start + len]).into_owned()
                })
                .collect();
            PathParams::Owned { names, values }
        } else {
            PathParams::Matched { names, ranges }
        }
    }

    #[inline(always)]
    #[allow(clippy::cast_possible_truncation)]
    fn static_child(&self, node: usize, segment: &str) -> Option<usize> {
        let route = &self.nodes[node];
        let children = &route.static_children;
        match children.as_slice() {
            [] => None,
            [(name, child)] => (name.as_ref() == segment).then_some(*child),
            [(a, a_child), (b, b_child)] => {
                if a.as_ref() == segment {
                    Some(*a_child)
                } else if b.as_ref() == segment {
                    Some(*b_child)
                } else {
                    None
                }
            }
            [(a, a_child), (b, b_child), (c, c_child)] => {
                if a.as_ref() == segment {
                    Some(*a_child)
                } else if b.as_ref() == segment {
                    Some(*b_child)
                } else if c.as_ref() == segment {
                    Some(*c_child)
                } else {
                    None
                }
            }
            _ if !route.static_table.is_empty() => {
                let hash = segment_hash(segment);
                let mut slot = hash as usize & route.static_mask;
                loop {
                    let entry = route.static_table[slot];
                    if entry.child == usize::MAX {
                        return None;
                    }
                    if entry.hash == hash && children[entry.name].0.as_ref() == segment {
                        return Some(entry.child);
                    }
                    slot = (slot + 1) & route.static_mask;
                }
            }
            _ => children
                .iter()
                .find_map(|(name, child)| (name.as_ref() == segment).then_some(*child)),
        }
    }

    /// Walks a path whose nodes don't have both a static and a parameter child.
    ///
    /// This is the common case and avoids recursion and backtracking. Nodes
    /// with both children fall back to the general walker.
    #[inline(always)]
    fn walk_find_fast(
        &self,
        method: Option<Method>,
        path: &str,
        path_matched: &mut bool,
        leaf: &mut Option<usize>,
    ) -> Option<(usize, Option<ParamRanges>)> {
        let mut node = 0;
        let mut raw: Option<ParamRanges> = None;
        let mut segments = PathSegments::new(path);
        loop {
            if self.nodes[node].param_child.is_some()
                && !self.nodes[node].static_children.is_empty()
            {
                return self.walk_find(node, path, &mut segments, &mut raw, method, path_matched);
            }
            let Some(segment) = segments.next() else {
                let routes = &self.nodes[node].routes;
                if !routes.is_empty() {
                    *path_matched = true;
                }
                for route in routes {
                    if Some(route.method) == method {
                        return Some((route.endpoint, raw));
                    }
                }
                if !routes.is_empty() {
                    *leaf = Some(node);
                }
                return None;
            };
            if let Some(child) = self.static_child(node, segment) {
                node = child;
            } else if !segment.is_empty()
                && let Some(child) = self.nodes[node].param_child
            {
                raw.get_or_insert_with(ParamRanges::new).push(
                    segment.as_ptr() as usize - path.as_ptr() as usize,
                    segment.len(),
                );
                node = child;
            } else {
                return None;
            }
        }
    }

    /// Finds the first endpoint accepting `method` in specificity order.
    #[inline]
    fn walk_find(
        &self,
        node: usize,
        path: &str,
        segments: &mut PathSegments<'_>,
        raw: &mut Option<ParamRanges>,
        method: Option<Method>,
        path_matched: &mut bool,
    ) -> Option<(usize, Option<ParamRanges>)> {
        let Some(segment) = segments.next() else {
            for route in &self.nodes[node].routes {
                *path_matched = true;
                if Some(route.method) == method {
                    return Some((route.endpoint, raw.clone()));
                }
            }
            return None;
        };
        if let Some(child) = self.static_child(node, segment) {
            if self.nodes[node].param_child.is_some() {
                let mut rest = segments.clone();
                if let Some(found) =
                    self.walk_find(child, path, &mut rest, raw, method, path_matched)
                {
                    return Some(found);
                }
            } else if let Some(found) =
                self.walk_find(child, path, segments, raw, method, path_matched)
            {
                return Some(found);
            }
        }
        if !segment.is_empty()
            && let Some(child) = self.nodes[node].param_child
        {
            raw.get_or_insert_with(ParamRanges::new).push(
                segment.as_ptr() as usize - path.as_ptr() as usize,
                segment.len(),
            );
            let found = self.walk_find(child, path, segments, raw, method, path_matched);
            if let Some(ranges) = raw {
                ranges.pop();
            }
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Finds an explicit `HEAD` endpoint, or the most specific `GET` one.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn walk_head(
        &self,
        node: usize,
        path: &str,
        segments: &mut PathSegments<'_>,
        raw: &mut Option<ParamRanges>,
        implicit: &mut Option<(usize, Option<ParamRanges>)>,
        path_matched: &mut bool,
    ) -> Option<(usize, Option<ParamRanges>)> {
        let Some(segment) = segments.next() else {
            for route in &self.nodes[node].routes {
                *path_matched = true;
                match route.method {
                    Method::Head => {
                        return Some((route.endpoint, raw.clone()));
                    }
                    Method::Get if implicit.is_none() => {
                        *implicit = Some((route.endpoint, raw.clone()));
                    }
                    _ => {}
                }
            }
            return None;
        };
        if let Some(child) = self.static_child(node, segment) {
            if self.nodes[node].param_child.is_some() {
                let mut rest = segments.clone();
                if let Some(found) =
                    self.walk_head(child, path, &mut rest, raw, implicit, path_matched)
                {
                    return Some(found);
                }
            } else if let Some(found) =
                self.walk_head(child, path, segments, raw, implicit, path_matched)
            {
                return Some(found);
            }
        }
        if !segment.is_empty()
            && let Some(child) = self.nodes[node].param_child
        {
            raw.get_or_insert_with(ParamRanges::new).push(
                segment.as_ptr() as usize - path.as_ptr() as usize,
                segment.len(),
            );
            let found = self.walk_head(child, path, segments, raw, implicit, path_matched);
            if let Some(ranges) = raw {
                ranges.pop();
            }
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// The methods of every endpoint whose pattern matches `path`, in router
    /// order, with the same deduplication and implicit `HEAD` rules as the
    /// router has always used.
    fn allowed(&self, method: Option<Method>, path: &str) -> AllowedMethods {
        let mut matched = MatchedIndices::new();
        let mut segments = PathSegments::new(path);
        self.collect_matched(0, &mut segments, &mut matched);
        matched
            .as_mut_slice()
            .sort_unstable_by_key(|entry| entry.endpoint);
        allowed_from(matched.as_slice().iter(), method)
    }

    #[inline]
    fn collect_matched(
        &self,
        node: usize,
        segments: &mut PathSegments<'_>,
        matched: &mut MatchedIndices,
    ) {
        let Some(segment) = segments.next() else {
            matched.extend_from_slice(&self.nodes[node].routes);
            return;
        };
        if let Some(child) = self.static_child(node, segment) {
            let mut rest = segments.clone();
            self.collect_matched(child, &mut rest, matched);
        }
        if !segment.is_empty()
            && let Some(child) = self.nodes[node].param_child
        {
            self.collect_matched(child, segments, matched);
        }
    }
}

/// Runs an uninterruptible endpoint's response future through the spawner.
///
/// The spawned task owns the handler work, so dropping the future returned by
/// [`Router::handle`] — which is what an adapter does when the client
/// disconnects — only drops the oneshot receiver. Without a spawner, or for an
/// interruptible endpoint, the future runs inline as usual.
async fn detach(response: ServerFuture, spawner: Option<Spawner>) -> HttpResponse<Body> {
    let Some(spawner) = spawner else {
        return response.await;
    };

    let (sender, receiver) = futures_channel::oneshot::channel();
    spawner.spawn(Box::pin(async move {
        // The receiver is gone when the client disconnected; the work still
        // runs to completion.
        let _ = sender.send(response.await);
    }));

    match receiver.await {
        Ok(response) => response,
        // The spawned task panicked or released its sender without a response.
        Err(_) => status_response(StatusCode::INTERNAL_SERVER_ERROR),
    }
}
#[inline]
fn method_not_allowed(allowed: AllowedMethods) -> HttpResponse<Body> {
    let count = usize::from(allowed.len);
    let static_value = if count == 1 {
        Some(HeaderValue::from_static(allowed.methods[0].as_str()))
    } else if count == 2 && allowed.methods[0] == Method::Get && allowed.methods[1] == Method::Head
    {
        Some(HeaderValue::from_static("GET, HEAD"))
    } else {
        None
    };
    let value = if static_value.is_some() {
        None
    } else {
        let length = allowed
            .iter()
            .map(|method| method.as_str().len())
            .sum::<usize>()
            + count.saturating_sub(1) * 2;
        let mut value = String::with_capacity(length);
        for (index, method) in allowed.iter().enumerate() {
            if index > 0 {
                value.push_str(", ");
            }
            value.push_str(method.as_str());
        }
        HeaderValue::from_maybe_shared(Bytes::from(value)).ok()
    };
    let mut response = status_response(StatusCode::METHOD_NOT_ALLOWED);
    *response.headers_mut() = HeaderMap::with_capacity(1);
    if let Some(value) = static_value.or(value) {
        response.headers_mut().insert(ALLOW, value);
    }
    response
}

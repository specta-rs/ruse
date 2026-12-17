use std::{fmt, future::Future, sync::Arc};

use bytes::Bytes;
use http::{
    HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode, header::ALLOW,
};
use serde::Serialize;

use crate::{
    Annotation, Annotations, Spawner,
    body::{Body, BoxError},
    codec::{self, DecodeError},
    decode_error::{DecodeErrorResponse, DecodeErrors},
    group::{Group, GroupInfo, SharedGroup},
    handler::{BoxFuture, EndpointScope, ErasedEndpoint, Incoming, status_response},
    layer::{self, ServerFuture, ServerLayer, ServerRequest},
    method::Method,
    middleware::{Complete, GroupDef},
    prefix,
    status::HttpStatus,
    validate::{self, ValidationError},
};

/// A collection of endpoints.
///
/// Build one up with [`Router::with`], [`Router::group`],
/// [`Router::merge`] and [`Router::nest`], optionally check it with
/// [`Router::validate`], then call it with [`Router::handle`]. Adapters such as
/// `ruse-hyper` do the last two steps for you.
///
/// `Router` has no runtime dependency: [`Router::handle`] takes an
/// `http::Request` with any [`http_body::Body`] and returns an
/// `http::Response<Body>`, so tests and adapters can drive it directly.
pub struct Router {
    endpoints: Vec<ErasedEndpoint>,
    decode_error: Option<DecodeErrorResponse>,
    annotations: Annotations,
    fallbacks: Vec<FallbackEntry>,
    invalid_prefixes: Vec<&'static str>,
    layers: Vec<Arc<dyn ServerLayer>>,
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
        }
    }
}

impl Router {
    /// Creates an empty router.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an endpoint.
    #[must_use]
    pub fn with(mut self, mut endpoint: ErasedEndpoint) -> Self {
        self.wrap_endpoint(&mut endpoint);
        self.endpoints.push(endpoint);
        self
    }

    /// Adds every endpoint in `group` after this router's own.
    ///
    /// The group's endpoint defaults, state, decode error replacement and
    /// layers are applied when it's added, so builder order inside the group
    /// doesn't matter. Only a group with every layer supplied and no API
    /// middleware can be added here; a group of an API with middleware goes
    /// through [`Api::group`](crate::Api::group).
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
    /// one is reported by validation.
    ///
    /// ```ignore
    /// let api = Router::new().with(GET_USER.handle(get_user));
    /// let router = Router::new().nest("/v1", api);
    /// // GET /v1/users/:id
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
    /// ```ignore
    /// let router = Router::new()
    ///     .with(GET_USER.handle(get_user))
    ///     .layer(ruse_tracing::Tracing::new());
    /// ```
    #[must_use]
    pub fn layer<L: ServerLayer>(mut self, layer: L) -> Self {
        let layer: Arc<dyn ServerLayer> = Arc::new(layer);
        for endpoint in &mut self.endpoints {
            endpoint.push_layer(Arc::clone(&layer));
        }
        self.layers.push(layer);
        self
    }

    /// Replaces the default `400 DecodeError` response for every endpoint
    /// that doesn't set its own.
    ///
    /// `T` is built from the [`DecodeError`] and sent as JSON with `T`'s
    /// [`HttpStatus`] status, for example a `422` validation error:
    ///
    /// ```ignore
    /// let router = Router::new()
    ///     .with(CREATE_USER.handle(create_user))
    ///     .on_decode_error::<ValidationError>();
    /// ```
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
    #[must_use]
    pub fn on_decode_error<T>(self) -> Self
    where
        T: From<DecodeError> + Serialize + specta::Type + HttpStatus + Send + 'static,
    {
        Self {
            decode_error: Some(DecodeErrorResponse::new::<T>()),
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
    /// `ruse-openapi` uses to generate a document.
    pub fn endpoints(&self) -> &[ErasedEndpoint] {
        &self.endpoints
    }

    /// Checks every endpoint and the router as a whole.
    ///
    /// The rules are listed in [`ValidationErrorKind`](crate::ValidationErrorKind).
    /// `ruse-hyper::serve` and
    /// `ruse_openapi::generate` call this too.
    pub fn validate(&self) -> Result<(), ValidationError> {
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
    /// through the request's [`Spawner`], if it has one.
    pub async fn handle<B>(&self, request: HttpRequest<B>) -> HttpResponse<Body>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let (parts, body) = request.into_parts();
        let method = Method::from_http(&parts.method);
        let path = parts.uri.path();
        let spawner = parts.extensions.get::<Spawner>().cloned();

        let mut matched = None;
        // A `HEAD` request with no explicit `HEAD` endpoint is served by the
        // matching `GET` one, as RFC 9110 §9.3.2 allows. An explicit `HEAD`
        // endpoint found later ends the scan and wins.
        let mut implicit_head = None;
        let mut allowed = Vec::new();
        for endpoint in &self.endpoints {
            let Some(params) = match_path(endpoint.path(), path) else {
                continue;
            };
            if Some(endpoint.method()) == method {
                matched = Some((endpoint, params));
                break;
            }
            if method == Some(Method::Head)
                && endpoint.method() == Method::Get
                && implicit_head.is_none()
            {
                implicit_head = Some((endpoint, params));
            } else if !allowed.contains(&endpoint.method()) {
                allowed.push(endpoint.method());
            }
            // `HEAD` is allowed wherever `GET` is, implicitly or explicitly.
            if endpoint.method() == Method::Get && !allowed.contains(&Method::Head) {
                allowed.push(Method::Head);
            }
        }

        if let Some((endpoint, params)) = matched.or(implicit_head) {
            // Only a layered request pays for the metadata copy.
            let metadata = (!endpoint.layers().is_empty()).then(|| ServerRequest::new(&parts));
            let raw = Incoming {
                path_params: params,
                parts,
                body: Body::new(body),
            };
            let decode_errors = DecodeErrors::new(self.on_decode_error_for(endpoint));
            let response = endpoint.call(raw, decode_errors);
            let response = match &metadata {
                Some(metadata) => {
                    layer::wrap(endpoint.layers(), Some(endpoint), metadata, response)
                }
                None => response,
            };
            let response = detach(response, endpoint.is_uninterruptible(), spawner).await;
            return for_head(response, method);
        }

        let metadata = (!self.layers.is_empty()).then(|| ServerRequest::new(&parts));
        let response: ServerFuture = if allowed.is_empty() {
            if let Some(fallback) = self.fallback_for(path) {
                let handler = Arc::clone(&fallback.handler);
                let prefix = fallback.prefix.clone();
                Box::pin(async move {
                    let mut parts = parts;
                    if !prefix.is_empty() {
                        parts.uri = relative_uri(&parts.uri, &prefix);
                    }
                    handler
                        .call(HttpRequest::from_parts(parts, Body::new(body)))
                        .await
                })
            } else {
                Box::pin(async { status_response(StatusCode::NOT_FOUND) })
            }
        } else {
            Box::pin(async move { method_not_allowed(&allowed) })
        };
        let response = match &metadata {
            Some(metadata) => layer::wrap(&self.layers, None, metadata, response),
            None => response,
        };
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
        Box::pin((self.handler)(request))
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
    let depth = prefix
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count();
    if depth == 0 {
        return uri.clone();
    }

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

fn match_path(pattern: &str, path: &str) -> Option<Vec<(String, String)>> {
    let pattern_segments = pattern
        .trim_start_matches('/')
        .split('/')
        .collect::<Vec<_>>();
    let path_segments = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
    if pattern_segments.len() != path_segments.len() {
        return None;
    }

    let mut params = Vec::new();
    for (pattern_segment, path_segment) in pattern_segments.iter().zip(path_segments) {
        if let Some(name) = pattern_segment.strip_prefix(':') {
            // A path parameter is one non-empty segment: `/users/` doesn't
            // match `/users/:slug` and `/` doesn't match `/:slug`.
            if path_segment.is_empty() {
                return None;
            }
            params.push((name.to_owned(), codec::path_decode(path_segment)));
        } else if *pattern_segment != path_segment {
            return None;
        }
    }
    Some(params)
}

/// Runs an uninterruptible endpoint's response future through the spawner.
///
/// The spawned task owns the handler work, so dropping the future returned by
/// [`Router::handle`] — which is what an adapter does when the client
/// disconnects — only drops the oneshot receiver. Without a spawner, or for an
/// interruptible endpoint, the future runs inline as usual.
async fn detach(
    response: ServerFuture,
    uninterruptible: bool,
    spawner: Option<Spawner>,
) -> HttpResponse<Body> {
    let Some(spawner) = spawner.filter(|_| uninterruptible) else {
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
fn method_not_allowed(allowed: &[Method]) -> HttpResponse<Body> {
    let value = allowed
        .iter()
        .map(|method| method.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut response = status_response(StatusCode::METHOD_NOT_ALLOWED);
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().insert(ALLOW, value);
    }
    response
}

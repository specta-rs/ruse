//! Server-only layers.

use std::{future::Future, pin::Pin, sync::Arc};

use http::{HeaderMap, Method, Response as HttpResponse, Uri, Version};

use crate::{body::Body, handler::ErasedEndpoint};

/// A boxed response future a [`ServerLayer`] wraps.
///
/// It's the rest of the pipeline in [`ServerLayer::wrap`], and what the
/// layer returns. A layer's future is usually `Box::pin(async move { .. })`
/// around `next.await`.
pub type ServerFuture = Pin<Box<dyn Future<Output = HttpResponse<Body>> + Send + 'static>>;

/// The request metadata a [`ServerLayer`] sees.
///
/// The body and the endpoint's decoded parts are deliberately absent: a layer
/// runs outside the typed request and never consumes the body. Method, URI,
/// version and headers are copies taken before the request moves into the
/// handler, because the wrapped future has to be `'static`. Extensions
/// aren't copied.
#[derive(Clone, Debug)]
pub struct ServerRequest {
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
}

impl ServerRequest {
    /// Copies the metadata of an incoming request.
    pub(crate) fn new(parts: &http::request::Parts) -> Self {
        Self {
            method: parts.method.clone(),
            uri: parts.uri.clone(),
            version: parts.version,
            headers: parts.headers.clone(),
        }
    }

    /// The request's HTTP method.
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The request's URI, including its path and query.
    pub fn uri(&self) -> &Uri {
        &self.uri
    }

    /// The request's HTTP version.
    pub const fn version(&self) -> Version {
        self.version
    }

    /// The request's headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }
}

/// A server-only layer wrapping each request a [`Router`](crate::Router)
/// handles.
///
/// Layers are for behaviour only the server observes: tracing, logging,
/// metrics and similar infrastructure. They never appear in an endpoint's
/// type, the client or the `OpenAPI` document, and they cannot change what a
/// handler receives or returns. Middleware that provides values, declares
/// errors or reads credentials is typed instead: see
/// [`middleware`](crate::middleware).
///
/// A layer receives the matched endpoint (or `None` for a `404`, `405` or
/// fallback), the request metadata, and the rest of the pipeline as a boxed
/// future. It returns the future to run, usually wrapping `next`.
///
/// Implement it for anything `Send + Sync + 'static` and add it with
/// [`Router::layer`](crate::Router::layer). A layer can observe and change
/// the final `http::Response`, such as adding a header, but it can't read
/// the body of the request or the decoded parts, and what it does is
/// invisible to the client and to `OpenAPI`. A layer that answers without
/// awaiting `next` skips the handler.
///
/// # Examples
///
/// A layer that counts requests and records the status of each one:
///
/// ```
/// use std::sync::{Arc, Mutex};
///
/// use ruse::{
///     Body, Endpoint, ErasedEndpoint, Responses, Router, ServerFuture, ServerLayer,
///     ServerRequest, StatusCode,
/// };
///
/// #[derive(Clone, Default)]
/// struct AccessLog(Arc<Mutex<Vec<String>>>);
///
/// impl ServerLayer for AccessLog {
///     fn wrap(
///         &self,
///         endpoint: Option<&ErasedEndpoint>,
///         request: &ServerRequest,
///         next: ServerFuture,
///     ) -> ServerFuture {
///         // Copy what the future needs: it must be `'static`.
///         let route = endpoint.map_or("-".to_owned(), |e| e.operation_id().into_owned());
///         let path = request.uri().path().to_owned();
///         let log = Arc::clone(&self.0);
///         Box::pin(async move {
///             let response = next.await;
///             log.lock().unwrap().push(format!("{route} {path} {}", response.status()));
///             response
///         })
///     }
/// }
///
/// const PING: Endpoint = Endpoint::get("ping", "/ping");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let log = AccessLog::default();
/// let router = Router::new()
///     .with(PING.handle(|_req| async { Ok(Responses::empty()) }))
///     .layer(log.clone());
///
/// let get = |uri| http::Request::get(uri).body(Body::empty()).unwrap();
/// router.handle(get("/ping")).await;
/// router.handle(get("/missing")).await;
///
/// assert_eq!(
///     *log.0.lock().unwrap(),
///     ["ping /ping 204 No Content", "- /missing 404 Not Found"],
/// );
/// # }
/// ```
///
/// # Scope
///
/// Layers added with [`Router::layer`](crate::Router::layer) apply to every
/// endpoint of that router whatever the builder order, and to the router's
/// own `404`, `405` and fallback responses. When the router is merged or
/// nested, its layers apply only to its endpoints: the outer router's layers
/// wrap them too, but the inner router no longer sees the requests that
/// match nothing under its prefix.
///
/// The last layer added is the outermost: it sees the request first and the
/// response last. A layer wraps the typed [`middleware`](crate::middleware)
/// stack, decoding and the handler alike.
pub trait ServerLayer: Send + Sync + 'static {
    /// Wraps one request.
    ///
    /// `endpoint` is the endpoint the router matched, if any. `request` is
    /// the request metadata and `next` runs the rest of the pipeline: the
    /// layers added after this one, the handler, and response encoding.
    fn wrap(
        &self,
        endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture;
}

/// Wraps `next` in every layer, oldest first so the newest is outermost.
pub(crate) fn wrap(
    layers: &[Arc<dyn ServerLayer>],
    endpoint: Option<&ErasedEndpoint>,
    request: &ServerRequest,
    next: ServerFuture,
) -> ServerFuture {
    let mut future = next;
    for layer in layers {
        future = layer.wrap(endpoint, request, future);
    }
    future
}

//! Server-only layers.

use std::{future::Future, pin::Pin, sync::Arc};

use http::{HeaderMap, Method, Response as HttpResponse, Uri, Version};

use crate::{body::Body, handler::ErasedEndpoint};

/// A boxed response future a [`ServerLayer`] wraps.
pub type ServerFuture = Pin<Box<dyn Future<Output = HttpResponse<Body>> + Send + 'static>>;

/// The request metadata a [`ServerLayer`] sees.
///
/// The body and the endpoint's decoded parts are deliberately absent: a layer
/// runs outside the typed request and never consumes the body. Method, URI,
/// version and headers are copies taken before the request moves into the
/// handler, because the wrapped future has to be `'static`.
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
/// handler receives or returns. That boundary is what `PLAN-MIDDLEWARE.md`
/// calls the untyped server layer; typed middleware, which provides values or
/// declares errors, is deferred.
///
/// A layer receives the matched endpoint (or `None` for a `404`, `405` or
/// fallback), the request metadata, and the rest of the pipeline as a boxed
/// future. It returns the future to run, usually wrapping `next`.
///
/// # Scope
///
/// Layers added with [`Router::layer`](crate::Router::layer) apply to every
/// endpoint of that router whatever the builder order, and to the router's
/// own `404`, `405` and fallback responses. When the router is merged or
/// nested, its layers apply only to its endpoints: the outer router's layers
/// wrap them too, but the inner router no longer sees the requests that
/// match nothing under its prefix.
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

//! Server-only layers.

use std::{
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
};

use http::{HeaderMap, HeaderName, HeaderValue, Method, Response as HttpResponse, Uri, Version};

use crate::{body::Body, handler::ErasedEndpoint, peer::PeerAddr};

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
/// aren't copied, apart from the peer address.
pub struct ServerRequest {
    method: Method,
    uri: Uri,
    version: Version,
    peer_addr: Option<PeerAddr>,
    source: HeaderSource,
    headers: OnceLock<HeaderMap>,
}

/// The request's headers, copied without allocating for the common small
/// request and only turned into a `HeaderMap` when a layer asks for it.
#[derive(Clone)]
enum HeaderSource {
    Inline(Option<(HeaderName, HeaderValue)>),
    Heap(PooledHeaders),
}

/// A header list whose buffer comes from, and returns to, a per-thread pool,
/// so copying the headers of each layered request doesn't allocate once the
/// thread has served a few.
struct PooledHeaders(Vec<(HeaderName, HeaderValue)>);

/// The most buffers a thread keeps for [`PooledHeaders`].
const MAX_POOLED_HEADER_BUFFERS: usize = 8;

/// The largest buffer, in headers, a thread keeps. Larger ones are freed.
const MAX_POOLED_HEADER_CAPACITY: usize = 64;

thread_local! {
    static HEADER_BUFFERS: std::cell::RefCell<Vec<Vec<(HeaderName, HeaderValue)>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl PooledHeaders {
    fn from_iter<'a>(
        len: usize,
        headers: impl Iterator<Item = (&'a HeaderName, &'a HeaderValue)>,
    ) -> Self {
        let mut pairs = HEADER_BUFFERS
            .try_with(|buffers| buffers.borrow_mut().pop())
            .ok()
            .flatten()
            .unwrap_or_default();
        pairs.reserve(len);
        pairs.extend(headers.map(|(name, value)| (name.clone(), value.clone())));
        Self(pairs)
    }
}

impl Clone for PooledHeaders {
    fn clone(&self) -> Self {
        Self::from_iter(
            self.0.len(),
            self.0.iter().map(|(name, value)| (name, value)),
        )
    }
}

impl Drop for PooledHeaders {
    fn drop(&mut self) {
        let mut pairs = std::mem::take(&mut self.0);
        if pairs.capacity() > MAX_POOLED_HEADER_CAPACITY {
            return;
        }
        pairs.clear();
        // Freed instead when the thread is shutting down or the pool is full.
        let _ = HEADER_BUFFERS.try_with(|buffers| {
            let mut buffers = buffers.borrow_mut();
            if buffers.len() < MAX_POOLED_HEADER_BUFFERS {
                buffers.push(pairs);
            }
        });
    }
}

impl HeaderSource {
    fn new(headers: &HeaderMap) -> Self {
        let mut iter = headers.iter();
        let Some((name, value)) = iter.next() else {
            return Self::Inline(None);
        };
        if iter.next().is_none() {
            return Self::Inline(Some((name.clone(), value.clone())));
        }
        Self::Heap(PooledHeaders::from_iter(headers.len(), headers.iter()))
    }

    fn materialize(&self) -> HeaderMap {
        match self {
            Self::Inline(None) => HeaderMap::new(),
            Self::Inline(Some((name, value))) => {
                let mut map = HeaderMap::with_capacity(1);
                map.append(name.clone(), value.clone());
                map
            }
            Self::Heap(PooledHeaders(pairs)) => {
                let mut map = HeaderMap::with_capacity(pairs.len());
                for (name, value) in pairs {
                    map.append(name.clone(), value.clone());
                }
                map
            }
        }
    }
}

impl Clone for ServerRequest {
    fn clone(&self) -> Self {
        Self {
            method: self.method.clone(),
            uri: self.uri.clone(),
            version: self.version,
            peer_addr: self.peer_addr,
            source: self.source.clone(),
            headers: OnceLock::new(),
        }
    }
}

#[allow(clippy::missing_fields_in_debug)]
impl fmt::Debug for ServerRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerRequest")
            .field("method", &self.method)
            .field("uri", &self.uri)
            .field("version", &self.version)
            .field("peer_addr", &self.peer_addr)
            .field("headers", self.headers())
            .finish()
    }
}

impl ServerRequest {
    /// Copies the metadata of an incoming request.
    pub(crate) fn new(parts: &http::request::Parts) -> Self {
        Self {
            method: parts.method.clone(),
            uri: parts.uri.clone(),
            version: parts.version,
            peer_addr: parts.extensions.get::<PeerAddr>().copied(),
            source: HeaderSource::new(&parts.headers),
            headers: OnceLock::new(),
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

    /// The address of the client's TCP connection, if an adapter accepted the
    /// request over TCP. See [`PeerAddr`] for what it is and isn't.
    pub fn peer_addr(&self) -> Option<PeerAddr> {
        self.peer_addr
    }

    /// The request's headers.
    pub fn headers(&self) -> &HeaderMap {
        self.headers.get_or_init(|| self.source.materialize())
    }

    /// The values of the header `name`, read without building the
    /// `HeaderMap` [`headers`](Self::headers) allocates.
    #[cfg_attr(not(feature = "compression"), allow(dead_code))]
    pub(crate) fn header_values<'a>(
        &'a self,
        name: &'a HeaderName,
    ) -> impl Iterator<Item = &'a HeaderValue> + Clone + 'a {
        let pairs: &[(HeaderName, HeaderValue)] = match &self.source {
            HeaderSource::Inline(None) => &[],
            HeaderSource::Inline(Some(pair)) => std::slice::from_ref(pair),
            HeaderSource::Heap(PooledHeaders(pairs)) => pairs,
        };
        pairs
            .iter()
            .filter(move |(header, _)| header == name)
            .map(|(_, value)| value)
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
///     Body, Endpoint, ErasedEndpoint, Responses, Router, ServerFuture, ServerLayer, ServerRequest, StatusCode,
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
///
/// Responses may already carry a `Content-Length`, such as `HEAD` responses
/// from `ruse-static`. A layer that replaces or rewrites the body must update
/// or remove that header, or the response is sent with a length that doesn't
/// match its body.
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

    /// Whether this layer reads the body of a `HEAD` response with the given
    /// `Content-Type` to `request`.
    ///
    /// The router drops the body of every `HEAD` response after the layers
    /// run. Fallback handlers such as `ruse-static` skip building that body
    /// unless a layer returns `true` here for the request and the response's
    /// `Content-Type`, so a layer that derives headers from the body, such
    /// as response compression setting `Content-Encoding` and
    /// `Content-Length`, should return `true` when it would use the body.
    /// Return `false` when the request means the body can't change the
    /// response, such as compression with no acceptable encoding, so the
    /// handler doesn't read it for nothing. Defaults to `false`.
    fn reads_head_body(&self, request: &ServerRequest, content_type: &str) -> bool {
        let _ = (request, content_type);
        false
    }
}

/// The `Content-Type` of the representation a `304 Not Modified` revalidates,
/// as a response extension.
///
/// RFC 9110 discourages representation metadata such as `Content-Type` on a
/// `304`, so handlers such as `ruse-static` attach it here instead, for
/// layers that decide how to treat the `304` from the type of the `200` it
/// stands for, such as response compression.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct NotModifiedContentType(pub HeaderValue);

/// Internal marker inserted on fallback `HEAD` requests that run through
/// layers (see [`ServerLayer::reads_head_body`]).
///
/// Handlers ask [`wants`](Self::wants) whether to build a `HEAD` body the
/// router discards, so they only do so when a layer will read it.
#[doc(hidden)]
#[derive(Clone)]
pub struct HeadBodyRequested {
    layers: Arc<[Arc<dyn ServerLayer>]>,
    request: Arc<ServerRequest>,
}

impl HeadBodyRequested {
    pub(crate) fn new(layers: Arc<[Arc<dyn ServerLayer>]>, request: Arc<ServerRequest>) -> Self {
        Self { layers, request }
    }

    /// Whether a layer reads this request's `HEAD` body with this
    /// `Content-Type`.
    #[must_use]
    pub fn wants(&self, content_type: &str) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.reads_head_body(&self.request, content_type))
    }
}

impl fmt::Debug for HeadBodyRequested {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeadBodyRequested").finish_non_exhaustive()
    }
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

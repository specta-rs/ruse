use bytes::Bytes;
use http::{
    HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode, header::ALLOW,
};

use crate::{
    body::{Body, BoxError},
    codec,
    handler::{ErasedEndpoint, RawRequest, status_response},
    method::Method,
    timer::Timer,
    validate::{self, ValidationError},
};

/// A collection of endpoints.
///
/// Build one up with [`Router::with`], optionally check it with
/// [`Router::validate`], then call it with [`Router::handle`]. Adapters such as
/// `ruse-hyper` do the last two steps for you.
///
/// `Router` has no runtime dependency: [`Router::handle`] takes an
/// `http::Request` with any [`http_body::Body`] and returns an
/// `http::Response<Body>`, so tests and adapters can drive it directly.
#[derive(Debug, Default)]
pub struct Router {
    endpoints: Vec<ErasedEndpoint>,
}

impl Router {
    /// Creates an empty router.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an endpoint.
    #[must_use]
    pub fn with(mut self, endpoint: ErasedEndpoint) -> Self {
        self.endpoints.push(endpoint);
        self
    }

    /// Adds every endpoint from `other` after this router's own.
    ///
    /// Validation still runs across the whole result, so duplicate identifiers
    /// and routes are rejected just as if they had been added with
    /// [`with`](Self::with).
    #[must_use]
    pub fn merge(mut self, other: Self) -> Self {
        self.endpoints.extend(other.endpoints);
        self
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
        validate::validate(&self.endpoints)
    }

    /// Routes a request and returns its response.
    ///
    /// The request body is only read if the matched endpoint takes a
    /// payload, and only as far as the payload needs: buffered payloads are
    /// read up to their limit, streamed ones by the handler. The response
    /// body may be a stream. Nothing here performs I/O itself.
    ///
    /// An unknown path responds `404`, and a known path with the wrong method
    /// responds `405` with an `Allow` header.
    ///
    /// A WebSocket response carries a [`ws::OnUpgrade`](crate::ws::OnUpgrade)
    /// extension. The adapter finishes the handshake and runs it.
    pub async fn handle<B>(&self, request: HttpRequest<B>) -> HttpResponse<Body>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let (parts, body) = request.into_parts();
        let method = Method::from_http(&parts.method);
        let path = parts.uri.path();

        let mut matched = None;
        let mut allowed = Vec::new();
        for endpoint in &self.endpoints {
            let Some(params) = match_path(endpoint.path(), path) else {
                continue;
            };
            if Some(endpoint.method()) == method {
                matched = Some((endpoint, params));
                break;
            }
            if !allowed.contains(&endpoint.method()) {
                allowed.push(endpoint.method());
            }
        }

        if let Some((endpoint, params)) = matched {
            let raw = RawRequest {
                path_params: params,
                query: parts.uri.query().map(str::to_owned),
                headers: parts.headers,
                timer: parts.extensions.get::<Timer>().cloned(),
                body: Body::new(body),
            };
            return endpoint.call(raw).await;
        }

        if allowed.is_empty() {
            status_response(StatusCode::NOT_FOUND)
        } else {
            method_not_allowed(&allowed)
        }
    }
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
            params.push((name.to_owned(), codec::path_decode(path_segment)));
        } else if *pattern_segment != path_segment {
            return None;
        }
    }
    Some(params)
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

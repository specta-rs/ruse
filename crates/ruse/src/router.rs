use bytes::Bytes;
use http::{
    HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode, header::ALLOW,
};
use serde::Serialize;

use crate::{
    body::{Body, BoxError},
    codec::{self, DecodeError},
    decode_error::{DecodeErrorResponse, DecodeErrors},
    handler::{ErasedEndpoint, Incoming, status_response},
    method::Method,
    status::HttpStatus,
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
    decode_error: Option<DecodeErrorResponse>,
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
    ///
    /// If this router has no [`on_decode_error`](Self::on_decode_error)
    /// default, `other`'s is adopted; otherwise this router's stays.
    #[must_use]
    pub fn merge(mut self, other: Self) -> Self {
        self.endpoints.extend(other.endpoints);
        self.decode_error = self.decode_error.or(other.decode_error);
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
    /// applies to endpoints added before this call. An endpoint's own
    /// [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error) takes
    /// precedence. `413` and `415` are unaffected.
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
    /// This is the endpoint's own declaration, otherwise this router's
    /// default. Use it to document a router the way
    /// [`handle`](Self::handle) serves it.
    pub fn on_decode_error_for(&self, endpoint: &ErasedEndpoint) -> Option<DecodeErrorResponse> {
        endpoint.on_decode_error().or(self.decode_error)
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
        validate::validate(&self.endpoints, self.decode_error)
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
            let raw = Incoming {
                path_params: params,
                parts,
                body: Body::new(body),
            };
            let decode_errors = DecodeErrors::new(endpoint.on_decode_error().or(self.decode_error));
            return endpoint.call(raw, decode_errors).await;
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

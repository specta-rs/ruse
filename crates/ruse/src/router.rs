use http::{
    HeaderName, HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode,
    header::ALLOW,
};

use crate::{
    codec,
    handler::{ErasedEndpoint, RawRequest, RawResponse},
    method::Method,
    validate::{self, ValidationError},
};

/// A collection of endpoints.
///
/// Build one up with [`Router::with`], optionally check it with
/// [`Router::validate`], then call it with [`Router::handle`]. Adapters such as
/// `ruse-hyper` do the last two steps for you.
///
/// `Router` has no runtime dependency: [`Router::handle`] takes an
/// `http::Request<Vec<u8>>` and returns an `http::Response<Vec<u8>>`, so tests
/// and adapters can drive it directly.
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
    /// The request and response body type is `Vec<u8>`; adapters convert to
    /// and from their own body types. Nothing here performs I/O.
    ///
    /// An unknown path responds `404`, and a known path with the wrong method
    /// responds `405` with an `Allow` header.
    pub async fn handle(&self, request: HttpRequest<Vec<u8>>) -> HttpResponse<Vec<u8>> {
        let (parts, body) = request.into_parts();
        let method = Method::from_http(&parts.method);
        let path = parts.uri.path();
        let query = parts.uri.query().map(str::to_owned);
        let headers = parts
            .headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().unwrap_or_default().to_owned(),
                )
            })
            .collect::<Vec<_>>();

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
                query,
                headers,
                body,
            };
            return to_http(endpoint.call(raw).await);
        }

        if allowed.is_empty() {
            not_found()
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

fn to_http(response: RawResponse) -> HttpResponse<Vec<u8>> {
    let mut result = HttpResponse::new(response.body);
    *result.status_mut() = response.status;
    for (name, value) in response.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            result.headers_mut().append(name, value);
        }
    }
    result
}

fn not_found() -> HttpResponse<Vec<u8>> {
    let mut response = HttpResponse::new(Vec::new());
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

fn method_not_allowed(allowed: &[Method]) -> HttpResponse<Vec<u8>> {
    let value = allowed
        .iter()
        .map(|method| method.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut response = HttpResponse::new(Vec::new());
    *response.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().insert(ALLOW, value);
    }
    response
}

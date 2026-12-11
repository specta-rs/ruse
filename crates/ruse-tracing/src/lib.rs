//! Automatic [`tracing`] spans for [Ruse](https://crates.io/crates/ruse) requests.
//!
//! [`Tracing`] is a [`ServerLayer`]: add it with
//! [`Router::layer`](ruse::Router::layer) and every request gets one span,
//! including `404`s and fallbacks. Handlers don't need
//! `#[tracing::instrument]`; their events are recorded inside the request
//! span because the handler future is instrumented.
//!
//! ```no_run
//! # use ruse::Router;
//! # fn build() -> Router { Router::new() }
//! tracing_subscriber::fmt().init();
//!
//! let router = build().layer(ruse_tracing::Tracing::new());
//! # let _ = router;
//! ```
//!
//! The span is named `request` and carries the fields
//! [OpenTelemetry's HTTP semantic conventions](https://opentelemetry.io/docs/specs/semconv/http/)
//! use where they fit:
//!
//! | Field | Value |
//! | --- | --- |
//! | `http.request.method` | the request method |
//! | `url.path` | the request path |
//! | `http.route` | the full route pattern, when an endpoint matched |
//! | `ruse.operation_id` | the endpoint's operation id |
//! | `ruse.group` | the endpoint's group id |
//! | `ruse.summary` | the endpoint's `OpenAPI` summary (the `openapi` feature) |
//! | `otel.name` | `"{METHOD} {route}"`, or the path for an unmatched request |
//! | `http.response.status_code` | recorded once the response is ready |
//!
//! The default level is `INFO`, and request and response headers are not
//! recorded. [`Tracing::level`] and [`Tracing::headers`] change that; headers
//! pass through the same redaction of `Authorization`, `Cookie`, `Set-Cookie`
//! and similar sensitive names.
//!
//! The layer is server-only: it never appears in an endpoint's type, the
//! client or the `OpenAPI` document.
#![forbid(unsafe_code)]

use std::fmt;

use http::HeaderMap;
use ruse::{ErasedEndpoint, ServerFuture, ServerLayer, ServerRequest};
use tracing::{Level, field, instrument::Instrument};

/// A [`ServerLayer`] opening one `tracing` span per request.
///
/// See the [crate documentation](crate) for the span's name and fields.
#[derive(Clone, Debug)]
pub struct Tracing {
    level: Level,
    headers: bool,
}

impl Default for Tracing {
    fn default() -> Self {
        Self::new()
    }
}

impl Tracing {
    /// Creates a layer that opens `INFO` spans and doesn't record headers.
    pub fn new() -> Self {
        Self {
            level: Level::INFO,
            headers: false,
        }
    }

    /// Sets the level the request span is created at.
    #[must_use]
    pub fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    /// Records the request and response headers as span fields.
    ///
    /// Off by default. Sensitive headers are redacted, but header values are
    /// still request data: only enable this where that is acceptable.
    #[must_use]
    pub fn headers(mut self, headers: bool) -> Self {
        self.headers = headers;
        self
    }

    /// Builds the request's span from the endpoint and request metadata.
    fn span(&self, endpoint: Option<&ErasedEndpoint>, request: &ServerRequest) -> tracing::Span {
        let method = request.method().as_str();
        let path = request.uri().path();
        let route = endpoint.map(ErasedEndpoint::path);
        let name = match route {
            Some(route) => format!("{method} {route}"),
            None => format!("{method} {path}"),
        };

        // `tracing` builds a static callsite per macro invocation, so the
        // level has to be a literal. The match picks the callsite whose level
        // the layer was configured with.
        macro_rules! request_span {
            ($level:ident, $method:expr, $path:expr, $name:expr) => {
                tracing::$level!(
                    "request",
                    http.request.method = %$method,
                    url.path = %$path,
                    otel.name = %$name,
                    http.route = field::Empty,
                    http.response.status_code = field::Empty,
                    ruse.operation_id = field::Empty,
                    ruse.group = field::Empty,
                    ruse.summary = field::Empty,
                    http.request.headers = field::Empty,
                    http.response.headers = field::Empty,
                )
            };
        }

        let span = if self.level == Level::TRACE {
            request_span!(trace_span, method, path, name)
        } else if self.level == Level::DEBUG {
            request_span!(debug_span, method, path, name)
        } else if self.level == Level::INFO {
            request_span!(info_span, method, path, name)
        } else if self.level == Level::WARN {
            request_span!(warn_span, method, path, name)
        } else {
            request_span!(error_span, method, path, name)
        };

        if let Some(route) = route {
            span.record("http.route", route);
        }
        if let Some(endpoint) = endpoint {
            span.record("ruse.operation_id", field::display(endpoint.operation_id()));
            if let Some(group) = endpoint.group() {
                span.record("ruse.group", group.id());
            }
            if let Some(summary) = summary(endpoint) {
                span.record("ruse.summary", summary);
            }
        }
        if self.headers {
            span.record(
                "http.request.headers",
                field::debug(Headers(request.headers())),
            );
        }
        span
    }
}

#[cfg(feature = "openapi")]
fn summary(endpoint: &ErasedEndpoint) -> Option<&'static str> {
    ruse_openapi::summary(endpoint)
}

#[cfg(not(feature = "openapi"))]
fn summary(_endpoint: &ErasedEndpoint) -> Option<&'static str> {
    None
}

impl ServerLayer for Tracing {
    fn wrap(
        &self,
        endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let span = self.span(endpoint, request);
        let headers = self.headers;
        let instrument = span.clone();
        Box::pin(
            async move {
                let response = next.await;
                span.record("http.response.status_code", response.status().as_u16());
                if headers {
                    span.record(
                        "http.response.headers",
                        field::debug(Headers(response.headers())),
                    );
                }
                response
            }
            .instrument(instrument),
        )
    }
}

/// A [`HeaderMap`] formatted with sensitive values redacted.
struct Headers<'a>(&'a HeaderMap);

impl fmt::Debug for Headers<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for (name, value) in self.0 {
            if is_sensitive(name.as_str()) {
                map.entry(&name.as_str(), &"<redacted>");
            } else {
                map.entry(&name.as_str(), &value.to_str().unwrap_or("<binary>"));
            }
        }
        map.finish()
    }
}

/// Whether a header's value must not be recorded.
fn is_sensitive(name: &str) -> bool {
    matches!(
        name,
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
    )
}

//! Automatic [`tracing`](https://docs.rs/tracing) spans for
//! [Ruse](https://docs.rs/ruse) requests.
//!
//! [`Tracing`] is a [`ServerLayer`]: add it with
//! [`Router::layer`](ruse::Router::layer) and every request gets one span,
//! including `404`s, `405`s and fallbacks. Handlers don't need
//! `#[tracing::instrument]`; their events are recorded inside the request
//! span because the handler future is instrumented.
//!
//! # Getting started
//!
//! The layer only creates spans. To see them, install a subscriber, such as
//! [`tracing-subscriber`](https://docs.rs/tracing-subscriber)'s `fmt`
//! subscriber, once at startup:
//!
//! ```toml
//! [dependencies]
//! ruse-tracing = "0.2"
//! tracing = "0.1"
//! tracing-subscriber = "0.3"
//! ```
//!
//! ```
//! use ruse::{Endpoint, ErasedEndpoint, NoPayload, Responses, Router, client::Args, response, Input};
//!
//! const HELLO: Endpoint<Input, response::Ok<String>> = Endpoint::get("hello", "/hello");
//!
//! fn hello() -> ErasedEndpoint {
//!     HELLO.handle(|_req| async {
//!         // Recorded inside the request span.
//!         tracing::info!("saying hello");
//!         Ok(Responses::new("Hello".to_owned()))
//!     })
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! tracing_subscriber::fmt().init();
//!
//! let router = Router::new().with(hello()).layer(ruse_tracing::Tracing::new());
//!
//! // Logs `INFO request{http.request.method=GET url.path=/hello ...}: saying hello`.
//! let client = ruse::test::client(router);
//! let reply = HELLO.call(&client, Args::new((), (), (), NoPayload)).await.unwrap();
//! assert_eq!(reply.take::<String, _>().unwrap(), "Hello");
//! # }
//! ```
//!
//! The layer works the same under every adapter, such as
//! [`ruse-hyper`](https://docs.rs/ruse-hyper) and
//! [`ruse-workers`](https://docs.rs/ruse-workers), and with the in-memory
//! [`ruse::test::client`].
//!
//! # The request span
//!
//! The span is named `request`, has the target `ruse_tracing` (filter it with
//! a directive such as `ruse_tracing=info`) and is created at
//! [`Tracing::level`], `INFO` by default. Its fields follow
//! [OpenTelemetry's HTTP semantic conventions](https://opentelemetry.io/docs/specs/semconv/http/)
//! where they fit:
//!
//! | Field | Value |
//! | --- | --- |
//! | `http.request.method` | the request method, such as `GET` |
//! | `url.path` | the request path, without the query string |
//! | `otel.name` | `"{METHOD} {route}"`, such as `"GET /users/:id"`, or `"{METHOD}"` alone when no endpoint matched, following the [OpenTelemetry HTTP span conventions](https://opentelemetry.io/docs/specs/semconv/http/http-spans/#name) |
//! | `http.route` | the endpoint's full route pattern with every prefix, such as `/users/:id`; empty when no endpoint matched |
//! | `ruse.operation_id` | the endpoint's [operation id](ruse::ErasedEndpoint::operation_id), such as `getUser` or `users.get`; empty when no endpoint matched |
//! | `ruse.group` | the endpoint's [group id](ruse::GroupInfo::id); empty outside a group |
//! | `ruse.summary` | the endpoint's `OpenAPI` summary; empty without one or without the `openapi` feature |
//! | `http.response.status_code` | the response status, such as `200`, recorded once the response is ready |
//! | `panic.message` | the message of a panic the router caught for this request (see [`ruse::Panicked`]); empty when the panic's payload isn't a string, absent when nothing panicked |
//! | `http.request.headers` | the request headers, redacted; only with [`Tracing::headers`] |
//! | `http.response.headers` | the response headers, redacted; only with [`Tracing::headers`] |
//!
//! Fields with no value are declared on the span but left empty, so
//! subscribers that skip empty fields omit them. Path parameters and unmatched
//! paths appear in `url.path` but never in `http.route` or `otel.name`,
//! which keeps those low-cardinality and suitable for grouping. The status code is recorded when
//! the response head is ready, before a streamed body has been sent.
//!
//! A caught panic also emits an `ERROR` event, `request panicked`, inside
//! the span with the same `panic.message` field, so error-level filters and
//! alerting see it. The router has already turned the panic into an empty
//! `500` (or a [`CatchPanic`](ruse::CatchPanic) error), which is the status
//! recorded.
//!
//! `otel.name` sets the span's name when it is exported through
//! [`tracing-opentelemetry`](https://docs.rs/tracing-opentelemetry).
//!
//! # Headers
//!
//! Request and response headers are not recorded by default.
//! [`Tracing::headers`] turns them on; the values of `Authorization`,
//! `Proxy-Authorization`, `Cookie`, `Set-Cookie` and `X-Api-Key` are replaced
//! with `<redacted>`, and values that aren't valid UTF-8 with `<binary>`.
//!
//! # Feature flags
//!
//! - `openapi` (default): records the endpoint's
//!   [`OpenAPI::Summary`](https://docs.rs/ruse-openapi/latest/ruse_openapi/struct.OpenAPI.html)
//!   annotation from [`ruse-openapi`](https://docs.rs/ruse-openapi) as
//!   `ruse.summary`. Disable default features to drop the dependency; the
//!   field is then always empty.
//!
//! The layer is server-only: it never appears in an endpoint's type, the
//! client or the `OpenAPI` document.
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

use std::fmt;

use http::HeaderMap;
use ruse::{ErasedEndpoint, Panicked, ServerFuture, ServerLayer, ServerRequest};
use tracing::{Level, field, instrument::Instrument};

/// A [`ServerLayer`] opening one `tracing` span per request.
///
/// Add it with [`Router::layer`](ruse::Router::layer). It applies to every
/// endpoint of the router whatever the builder order, and to the router's own
/// `404`, `405` and fallback responses. See the [crate documentation](crate)
/// for the span's name and fields.
///
/// ```
/// use ruse::Router;
/// use ruse_tracing::Tracing;
/// use tracing::Level;
///
/// let router = Router::new().layer(Tracing::new().level(Level::DEBUG).headers(true));
/// # let _ = router;
/// ```
///
/// [`Tracing::default`] is the same as [`Tracing::new`].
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
    ///
    /// ```
    /// let router = ruse::Router::new().layer(ruse_tracing::Tracing::new());
    /// # let _ = router;
    /// ```
    pub fn new() -> Self {
        Self {
            level: Level::INFO,
            headers: false,
        }
    }

    /// Sets the level the request span is created at.
    ///
    /// Defaults to [`Level::INFO`]. A subscriber or filter that disables the
    /// level disables the span, and the fields are not recorded. Events from
    /// handlers keep their own levels and are still parented to the span when
    /// it is enabled.
    ///
    /// ```
    /// let layer = ruse_tracing::Tracing::new().level(tracing::Level::DEBUG);
    /// # let _ = ruse::Router::new().layer(layer);
    /// ```
    #[must_use]
    pub fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    /// Records the request and response headers as span fields.
    ///
    /// Off by default. When on, the request headers are recorded as
    /// `http.request.headers` when the span opens and the response headers as
    /// `http.response.headers` once the response is ready, each formatted as
    /// a map. The values of `Authorization`, `Proxy-Authorization`,
    /// `Cookie`, `Set-Cookie` and `X-Api-Key` are replaced with
    /// `<redacted>`, but other header values are still request data: only
    /// enable this where that is acceptable.
    ///
    /// ```
    /// let layer = ruse_tracing::Tracing::new().headers(true);
    /// # let _ = ruse::Router::new().layer(layer);
    /// ```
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
            // The raw path would make one span name per URL; the
            // OpenTelemetry HTTP conventions name a routeless span after its
            // method alone.
            None => method.to_owned(),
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
                    panic.message = field::Empty,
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
                if let Some(panicked) = response.extensions().get::<Panicked>() {
                    let message = panicked.message().unwrap_or("");
                    span.record("panic.message", message);
                    tracing::error!(panic.message = message, "request panicked");
                }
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

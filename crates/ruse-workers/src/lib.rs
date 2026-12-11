//! Cloudflare Workers adapter for [`ruse`](https://crates.io/crates/ruse).
//!
//! [`App`] validates a [`Router`] and bridges the Workers [`fetch` handler][fetch]
//! to [`Router::handle`]. It does not build or spawn a runtime: the Workers
//! runtime already drives each request on a single thread.
//!
//! ```no_run
//! # fn build() -> ruse::Router { ruse::Router::new() }
//! let app = ruse_workers::App::new(build()).expect("the router is valid");
//! # let _ = app;
//! ```
//!
//! The fetch handler can then hand each request to [`App::handle`]. See
//! `examples/workers` for a complete `#[worker::event(fetch)]` entry point.
//!
//! Request and response bodies stream: the request body is read only as far as
//! the endpoint needs, and a streamed response body is piped to the client as
//! it's produced. WebSocket endpoints are answered with a `WebSocketPair`.
//!
//! [fetch]: https://developers.cloudflare.com/workers/runtime-apis/handlers/fetch/
#![forbid(unsafe_code)]

mod timer;
mod ws;

use ruse::{Router, ValidationError};
use worker::{HttpRequest, Result};

/// The response type [`App::handle`] returns.
///
/// [`ruse::Body`] implements `http_body::Body`, so the Workers `fetch` event
/// can convert it into a `web_sys::Response` without collecting it first.
pub type HttpResponse = http::Response<ruse::Body>;

/// A validated Ruse router ready to serve Cloudflare Workers requests.
#[derive(Debug)]
pub struct App {
    router: Router,
}

impl App {
    /// Validates `router` and wraps it for the Workers runtime.
    ///
    /// An invalid router fails here, before the first request is served.
    pub fn new(router: Router) -> std::result::Result<Self, ValidationError> {
        router.validate()?;
        Ok(Self { router })
    }

    /// Handles a Workers fetch request.
    pub async fn handle(&self, mut request: HttpRequest) -> Result<HttpResponse> {
        request.extensions_mut().insert(timer::timer());
        let mut response = self.router.handle(request).await;
        ws::finish(&mut response)?;
        Ok(response)
    }
}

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
//! [fetch]: https://developers.cloudflare.com/workers/runtime-apis/handlers/fetch/
#![forbid(unsafe_code)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use ruse::{Router, ValidationError};
use worker::{HttpRequest, Result};

/// The response body type [`App::handle`] returns.
///
/// It implements `http_body::Body`, so the Workers `fetch`
/// event can convert it into a `web_sys::Response`.
pub type HttpResponse = http::Response<Full<Bytes>>;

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
    ///
    /// The request body is collected before routing, matching
    /// [`Router::handle`]'s `Vec<u8>` body. The returned response streams its
    /// body from the bytes the router produced.
    pub async fn handle(&self, request: HttpRequest) -> Result<HttpResponse> {
        let (parts, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        let response = self
            .router
            .handle(http::Request::from_parts(parts, body.to_vec()))
            .await;
        let (parts, body) = response.into_parts();
        Ok(http::Response::from_parts(
            parts,
            Full::new(Bytes::from(body)),
        ))
    }
}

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
//! An async builder is run at most once per isolate with [`App::lazy`], and
//! every request reuses the validated router:
//!
//! ```no_run
//! # async fn build() -> ruse::Router { ruse::Router::new() }
//! let app = ruse_workers::App::lazy(build);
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

use std::{
    fmt,
    future::Future,
    sync::{Arc, OnceLock},
};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use ruse::{Router, ValidationError};
use worker::{HttpRequest, Result};

/// The response type [`App::handle`] returns.
///
/// [`ruse::Body`] implements `http_body::Body`, so the Workers `fetch` event
/// can convert it into a `web_sys::Response` without collecting it first.
pub type HttpResponse = http::Response<ruse::Body>;

/// The build future shared by every request for a lazy [`App`].
type BuildFuture = Shared<BoxFuture<'static, std::result::Result<Arc<Router>, ValidationError>>>;

/// The async builder stored by [`App::lazy`].
type Builder =
    Box<dyn Fn() -> BoxFuture<'static, std::result::Result<Router, ValidationError>> + Send + Sync>;

/// A validated Ruse router ready to serve Cloudflare Workers requests.
pub struct App {
    ready: OnceLock<Arc<Router>>,
    build: Option<Builder>,
    shared: OnceLock<BuildFuture>,
}

impl App {
    /// Validates `router` and wraps it for the Workers runtime.
    ///
    /// An invalid router fails here, before the first request is served.
    pub fn new(router: Router) -> std::result::Result<Self, ValidationError> {
        router.validate()?;
        let ready = OnceLock::new();
        let _ = ready.set(Arc::new(router));
        Ok(Self {
            ready,
            build: None,
            shared: OnceLock::new(),
        })
    }

    /// Wraps an async router builder.
    ///
    /// The builder runs at most once per [`App`], which is one isolate in the
    /// Workers runtime. The first request that needs it runs it and validates
    /// the result; every later request clones the shared router. A validation
    /// failure is returned from [`App::handle`] and remembered, so the
    /// builder isn't retried.
    ///
    /// ```no_run
    /// # async fn build() -> ruse::Router { ruse::Router::new() }
    /// let app = ruse_workers::App::lazy(build);
    /// ```
    pub fn lazy<F, Fut>(build: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Router> + Send + 'static,
    {
        Self {
            ready: OnceLock::new(),
            build: Some(Box::new(move || {
                let future = build();
                Box::pin(async move { Ok(future.await) })
            })),
            shared: OnceLock::new(),
        }
    }

    /// The shared router, building and validating it on first use.
    ///
    /// For an [`App::new`] router this is the router it was built from. Call
    /// it to force a lazy build before the first request, for example in a
    /// test.
    pub async fn router(&self) -> std::result::Result<Arc<Router>, ValidationError> {
        if let Some(router) = self.ready.get() {
            return Ok(Arc::clone(router));
        }

        let shared = if let Some(shared) = self.shared.get() {
            shared.clone()
        } else {
            let build = self
                .build
                .as_ref()
                .expect("an unready App always has a builder");
            let future = build();
            self.shared
                .get_or_init(|| {
                    async move {
                        let router = future.await?;
                        router.validate()?;
                        Ok(Arc::new(router))
                    }
                    .boxed()
                    .shared()
                })
                .clone()
        };

        let result = shared.await;
        if let Ok(router) = &result {
            let _ = self.ready.set(Arc::clone(router));
        }
        result
    }

    /// Handles a Workers fetch request.
    pub async fn handle(&self, mut request: HttpRequest) -> Result<HttpResponse> {
        let router = self
            .router()
            .await
            .map_err(|error| worker::Error::RustError(error.to_string()))?;
        request.extensions_mut().insert(timer::timer());
        let mut response = router.handle(request).await;
        ws::finish(&mut response)?;
        Ok(response)
    }
}

impl fmt::Debug for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App")
            .field("ready", &self.ready.get().is_some())
            .field("lazy", &self.build.is_some())
            .finish_non_exhaustive()
    }
}

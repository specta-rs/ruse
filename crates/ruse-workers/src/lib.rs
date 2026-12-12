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
//! A router can also be built on first use, from the request's
//! [`worker::Env`], with [`App::lazy`]. That builder is the way to reach
//! bindings such as KV, D1 and secrets:
//!
//! ```no_run
//! # fn hello(greeting: String) -> ruse::ErasedEndpoint {
//! #     ruse::Endpoint::<(), ruse::response::Ok<String>>::get("hello", "/hello")
//! #         .handle(move |_| { let greeting = greeting.clone(); async move { Ok(ruse::Responses::new(greeting)) } })
//! # }
//! let app = ruse_workers::App::lazy(|env| async move {
//!     // `env` is the request's `worker::Env`. The build future doesn't need
//!     // to be `Send`, so `!Send` bindings can be used directly.
//!     let greeting = env.var("GREETING").map(|value| value.to_string());
//!     ruse::Router::new().with(hello(greeting.unwrap_or_else(|_| "Hello".to_owned())))
//! });
//! # let _ = app;
//! ```
//!
//! The builder runs at most once per isolate and every request reuses the
//! validated router.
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

mod lazy;
mod spawner;
mod timer;
mod ws;

use std::{future::Future, sync::Arc};

use lazy::RouterCell;
use ruse::{Router, ValidationError};
use worker::{Context, Env, HttpRequest, Result};

/// The response type [`App::handle`] returns.
///
/// [`ruse::Body`] implements `http_body::Body`, so the Workers `fetch` event
/// can convert it into a `web_sys::Response` without collecting it first.
pub type HttpResponse = http::Response<ruse::Body>;

/// A validated Ruse router ready to serve Cloudflare Workers requests.
#[derive(Debug)]
pub struct App {
    /// The router, or the builder that produces it on first use.
    cell: RouterCell,
}

impl App {
    /// Validates `router` and wraps it for the Workers runtime.
    ///
    /// An invalid router fails here, before the first request is served.
    pub fn new(router: Router) -> std::result::Result<Self, ValidationError> {
        router.validate()?;
        Ok(Self {
            cell: RouterCell::ready(router),
        })
    }

    /// Wraps an async router builder that reads the request's [`Env`].
    ///
    /// The builder runs at most once per [`App`], which is one isolate in the
    /// Workers runtime. The first request that needs it runs it and validates
    /// the result; every later request clones the shared router. A request
    /// arriving while the build is pending awaits the same build, and a
    /// validation failure is returned from [`App::handle`] and remembered, so
    /// the builder isn't retried.
    ///
    /// The future the builder returns doesn't have to be `Send`: Workers run
    /// each isolate on one thread, so bindings and their futures may be used
    /// directly.
    ///
    /// ```no_run
    /// use ruse::Router;
    /// # fn hello(greeting: String) -> ruse::ErasedEndpoint {
    /// #     ruse::Endpoint::<(), ruse::response::Ok<String>>::get("hello", "/hello")
    /// #         .handle(move |_| { let greeting = greeting.clone(); async move { Ok(ruse::Responses::new(greeting)) } })
    /// # }
    ///
    /// let app = ruse_workers::App::lazy(|env| async move {
    ///     let greeting = env.var("GREETING").map(|value| value.to_string());
    ///     Router::new().with(hello(greeting.unwrap_or_else(|_| "Hello".to_owned())))
    /// });
    /// ```
    pub fn lazy<F, Fut>(build: F) -> Self
    where
        F: Fn(Env) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Router> + 'static,
    {
        Self {
            cell: RouterCell::lazy(build),
        }
    }

    /// The shared router, building and validating it on first use.
    ///
    /// An [`App::new`] router ignores `env`. Call this to force a lazy build
    /// before the first request, for example in a test.
    pub async fn router(&self, env: &Env) -> std::result::Result<Arc<Router>, ValidationError> {
        self.cell.get(env).await
    }

    /// Handles a Workers fetch request.
    ///
    /// `env` is handed to the [`App::lazy`] builder on the first request; an
    /// [`App::new`] router ignores it. `context` keeps an
    /// [`uninterruptible`](ruse::Endpoint::uninterruptible) endpoint's work
    /// alive with the Workers runtime's `waitUntil`, so it finishes even if
    /// the client disconnects or the response is already sent.
    pub async fn handle(
        &self,
        mut request: HttpRequest,
        env: &Env,
        context: &Context,
    ) -> Result<HttpResponse> {
        let router = self
            .cell
            .get(env)
            .await
            .map_err(|error| worker::Error::RustError(error.to_string()))?;
        request.extensions_mut().insert(timer::timer());
        request.extensions_mut().insert(spawner::spawner(context));
        let mut response = router.handle(request).await;
        ws::finish(&mut response)?;
        Ok(response)
    }
}

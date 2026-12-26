//! [Cloudflare Workers](https://developers.cloudflare.com/workers/) adapter for
//! [`ruse`](https://docs.rs/ruse).
//!
//! [`App`] validates a [`Router`] and bridges the Workers
//! [`fetch` handler][fetch] of [`worker`](https://docs.rs/worker)
//! ([workers-rs](https://github.com/cloudflare/workers-rs)) to
//! [`Router::handle`]. It does not build or spawn a runtime: the Workers
//! runtime already drives each request, on a single thread per isolate.
//!
//! # Getting started
//!
//! A Worker is a `cdylib` crate compiled to `wasm32-unknown-unknown` with
//! [`worker-build`](https://crates.io/crates/worker-build). Cloudflare's
//! [Rust guide](https://developers.cloudflare.com/workers/languages/rust/)
//! covers the toolchain; the crate needs `worker` with its `http` feature, so
//! the fetch handler speaks [`http`](https://docs.rs/http) types:
//!
//! ```toml
//! [lib]
//! crate-type = ["cdylib"]
//!
//! [dependencies]
//! ruse = "0.2"
//! ruse-workers = "0.2"
//! worker = { version = "0.9", features = ["http"] }
//! ```
//!
//! `wrangler.jsonc` points at the JavaScript shim `worker-build` writes and
//! runs the build:
//!
//! ```jsonc
//! {
//!   "name": "my-worker",
//!   "main": "build/index.js",
//!   "compatibility_date": "2026-12-11",
//!   "build": {
//!     "command": "cargo install -q \"worker-build@^0.9\" && worker-build --release"
//!   }
//! }
//! ```
//!
//! ```sh
//! rustup target add wasm32-unknown-unknown
//! npx wrangler dev      # serve locally on localhost:8787
//! npx wrangler deploy   # publish to <name>.<account>.workers.dev
//! ```
//!
//! The entry point is a `#[worker::event(fetch)]` function that hands every
//! request to one [`App`], kept in a `static` so the router is built once per
//! isolate:
//!
//! ```no_run
//! use std::sync::OnceLock;
//!
//! use ruse::{Endpoint, ErasedEndpoint, Responses, Router, response, Input};
//!
//! const HELLO: Endpoint<Input, response::Ok<String>> = Endpoint::get("hello", "/hello");
//!
//! fn hello() -> ErasedEndpoint {
//!     HELLO.handle(|_req| async { Ok(Responses::new("Hello, Ferris!".to_owned())) })
//! }
//!
//! fn app() -> &'static ruse_workers::App {
//!     static APP: OnceLock<ruse_workers::App> = OnceLock::new();
//!     APP.get_or_init(|| {
//!         ruse_workers::App::new(Router::new().with(hello())).expect("the router is valid")
//!     })
//! }
//!
//! #[worker::event(fetch)]
//! async fn fetch(
//!     request: worker::HttpRequest,
//!     env: worker::Env,
//!     ctx: worker::Context,
//! ) -> worker::Result<ruse_workers::HttpResponse> {
//!     app().handle(request, &env, &ctx).await
//! }
//! # fn main() {}
//! ```
//!
//! The repository's
//! [`examples/workers`](https://github.com/specta-rs/ruse/tree/main/examples/workers)
//! is a complete Worker with `OpenAPI` docs, uploads, server-sent events and
//! `WebSocket`s.
//!
//! # Reading bindings
//!
//! Bindings such as vars, secrets, KV and D1 live on the request's
//! [`worker::Env`]. [`App::lazy`] builds the router from it on first use:
//!
//! ```no_run
//! # fn hello(greeting: String) -> ruse::ErasedEndpoint {
//! #     ruse::Endpoint::<ruse::Input, ruse::response::Ok<String>>::get("hello", "/hello")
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
//! validated router. Hand the values handlers need to them by capturing them
//! in the handler, or through a [`Provide`](ruse::Provide) middleware as
//! `examples/workers` does.
//!
//! # What the adapter provides
//!
//! - **Single-threaded.** An isolate runs on one thread, so nothing here is
//!   moved between threads. [`App::lazy`]'s build future doesn't need to be
//!   `Send`; handlers still have to be `Send` because the [`Router`] requires
//!   it, so keep `!Send` binding types such as `worker::kv::KvStore` out of
//!   handler futures, or wrap them with `worker::send::SendWrapper`.
//! - **Streaming.** The request body is read only as far as the endpoint
//!   needs, and a streamed response body, such as [`Sse`](ruse::Sse), is piped
//!   to the client as it's produced.
//! - **Timer.** Every request carries a [`Timer`](ruse::Timer) backed by the
//!   Workers [`Delay`](worker::Delay), used by features such as
//!   [`Sse::keep_alive`](ruse::Sse::keep_alive).
//! - **Spawner.** Every request carries a [`Spawner`](ruse::Spawner) backed by
//!   the fetch [`Context`]'s `waitUntil`, so an
//!   [`uninterruptible`](ruse::Endpoint::uninterruptible) endpoint's work
//!   finishes even if the client disconnects or the response has been sent.
//! - **`WebSocket`s.** A [`WebSocket`](ruse::WebSocket) endpoint that accepts a
//!   handshake is answered with a [`WebSocketPair`](worker::WebSocketPair):
//!   the client end goes back in the `101` response and the endpoint's socket
//!   handler runs on the server end. Text, binary and close frames reach the
//!   handler; pings and pongs are answered by the runtime and are not
//!   forwarded, and sending them is a no-op.
//! - **No panic catching.** `wasm32-unknown-unknown` builds with
//!   `panic = "abort"`, so the router's panic catch, which turns a panic into
//!   a `500` with a [`Panicked`](ruse::Panicked) extension, and
//!   [`CatchPanic`](ruse::CatchPanic) never run here: a panic aborts the
//!   isolate and the runtime fails the request. Test panic handling natively.
//!
//! # Testing
//!
//! A [`worker::Env`] can only be constructed inside the Workers runtime, so
//! test the router natively with [`ruse::test::client`]: keep the router in a
//! function that takes plain values (as `examples/workers` does) and call that
//! function from both the [`App::lazy`] builder and your tests.
//!
//! [fetch]: https://developers.cloudflare.com/workers/runtime-apis/handlers/fetch/
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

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
/// Return it from a `#[worker::event(fetch)]` function as
/// `worker::Result<HttpResponse>`.
pub type HttpResponse = http::Response<ruse::Body>;

/// A validated Ruse router ready to serve Cloudflare Workers requests.
///
/// Create one with [`App::new`] from a router you already have, or with
/// [`App::lazy`] to build the router from the request's [`Env`]. Keep it for
/// the life of the isolate, typically in a `static`
/// [`OnceLock`](std::sync::OnceLock), and call [`App::handle`] from the
/// fetch entry point. See the [crate documentation](crate) for a complete
/// Worker.
#[derive(Debug)]
pub struct App {
    /// The router, or the builder that produces it on first use.
    cell: RouterCell,
}

impl App {
    /// Validates `router` and wraps it for the Workers runtime.
    ///
    /// Use this when the router doesn't need anything from the [`Env`];
    /// otherwise use [`App::lazy`].
    ///
    /// ```
    /// use ruse::{Endpoint, Request, Responses, Router, Input};
    ///
    /// async fn ok(_req: Request<Input>) -> ruse::Result<Responses<()>> {
    ///     Ok(Responses::empty())
    /// }
    ///
    /// let app = ruse_workers::App::new(Router::new().with(Endpoint::<Input>::get("ping", "/ping").handle(ok)));
    /// assert!(app.is_ok());
    ///
    /// // Two endpoints on one route are rejected before the first request.
    /// let invalid = Router::new()
    ///     .with(Endpoint::<Input>::get("first", "/same").handle(ok))
    ///     .with(Endpoint::<Input>::get("second", "/same").handle(ok));
    /// assert!(ruse_workers::App::new(invalid).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the [`ValidationError`] from [`Router::validate`] when the
    /// router is invalid, before the first request is served.
    pub fn new(router: Router) -> std::result::Result<Self, ValidationError> {
        router.validate()?;
        Ok(Self {
            cell: RouterCell::ready(router),
        })
    }

    /// Wraps an async router builder that reads the request's [`Env`].
    ///
    /// Use this to read vars, secrets, KV, D1 and other bindings while
    /// building the router. The builder runs at most once per [`App`], which
    /// is one isolate in the Workers runtime. The first request that needs it
    /// runs it and validates the result; every later request shares the same
    /// router. A request arriving while the build is pending awaits the same
    /// build, and a validation failure is returned from [`App::handle`] and
    /// remembered, so the builder isn't retried.
    ///
    /// The future the builder returns doesn't have to be `Send`: Workers run
    /// each isolate on one thread, so bindings and their futures may be used
    /// directly.
    ///
    /// ```no_run
    /// use ruse::Router;
    /// # fn hello(greeting: String) -> ruse::ErasedEndpoint {
    /// #     ruse::Endpoint::<ruse::Input, ruse::response::Ok<String>>::get("hello", "/hello")
    /// #         .handle(move |_| { let greeting = greeting.clone(); async move { Ok(ruse::Responses::new(greeting)) } })
    /// # }
    ///
    /// let app = ruse_workers::App::lazy(|env| async move {
    ///     let greeting = env.var("GREETING").map(|value| value.to_string());
    ///     Router::new().with(hello(greeting.unwrap_or_else(|_| "Hello".to_owned())))
    /// });
    /// ```
    ///
    /// The builder can't fail. A binding that is required should be checked
    /// in the builder and turned into a panic or a fallback value, as the
    /// example does for a missing `GREETING`.
    pub fn lazy<F, Fut>(build: F) -> Self
    where
        F: Fn(Env) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Router> + 'static,
    {
        Self {
            cell: RouterCell::lazy(build),
        }
    }

    /// Returns the shared router, building and validating it on first use.
    ///
    /// An [`App::new`] router ignores `env`. Call this to force an
    /// [`App::lazy`] build before the first request, or to inspect the
    /// router, for example to generate an `OpenAPI` document from it.
    ///
    /// ```no_run
    /// # async fn run(app: ruse_workers::App, env: worker::Env) {
    /// let router = app.router(&env).await.expect("the router is valid");
    /// # let _ = router;
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the [`ValidationError`] when the built router is invalid. The
    /// error is remembered, so later calls return it again without rebuilding.
    pub async fn router(&self, env: &Env) -> std::result::Result<Arc<Router>, ValidationError> {
        self.cell.get(env).await
    }

    /// Handles a Workers fetch request.
    ///
    /// Call it from the `#[worker::event(fetch)]` entry point with the
    /// request, `env` and `context` the event receives. `env` is handed to the
    /// [`App::lazy`] builder on the first request; an [`App::new`] router
    /// ignores it. `context` keeps an
    /// [`uninterruptible`](ruse::Endpoint::uninterruptible) endpoint's work
    /// alive with the Workers runtime's `waitUntil`, so it finishes even if
    /// the client disconnects or the response is already sent.
    ///
    /// Unmatched routes, decode failures and handler errors are answered by
    /// the router as ordinary responses (`404`, `400` and so on), not as
    /// errors.
    ///
    /// ```no_run
    /// # static APP: std::sync::OnceLock<ruse_workers::App> = std::sync::OnceLock::new();
    /// # fn app() -> &'static ruse_workers::App { APP.get().unwrap() }
    /// #[worker::event(fetch)]
    /// async fn fetch(
    ///     request: worker::HttpRequest,
    ///     env: worker::Env,
    ///     ctx: worker::Context,
    /// ) -> worker::Result<ruse_workers::HttpResponse> {
    ///     app().handle(request, &env, &ctx).await
    /// }
    /// # fn main() {}
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`worker::Error::RustError`] with the validation message when an
    /// [`App::lazy`] router is invalid, which fails the fetch event. Also returns the runtime's error
    /// when a `WebSocketPair` for a `WebSocket` upgrade can't be created or accepted.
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

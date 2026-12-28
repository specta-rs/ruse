//! [Hyper](https://hyper.rs) adapter for [`ruse`](https://docs.rs/ruse).
//!
//! [`serve`] validates a [`ruse::Router`] and serves it over HTTP/1.1 with
//! [`hyper`](https://docs.rs/hyper) 1 on the [`tokio`](https://docs.rs/tokio)
//! runtime, using [`hyper-util`](https://docs.rs/hyper-util) to connect the
//! two. Request and response bodies stream in both directions, and
//! `WebSocket` endpoints upgrade through
//! [`tokio-tungstenite`](https://docs.rs/tokio-tungstenite).
//!
//! # Getting started
//!
//! Add the crate next to `ruse` and Tokio:
//!
//! ```toml
//! [dependencies]
//! ruse = "0.2"
//! ruse-hyper = "0.2"
//! tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
//! ```
//!
//! Build a [`Router`](ruse::Router) and hand it to [`serve`] from inside a
//! Tokio runtime:
//!
//! ```no_run
//! use ruse::{Endpoint, ErasedEndpoint, Responses, Router, response, Input};
//!
//! const HEALTH: Endpoint<Input, response::Ok<String>> = Endpoint::get("health", "/health");
//!
//! fn health() -> ErasedEndpoint {
//!     HEALTH.handle(|_req| async { Ok(Responses::new("ok".to_owned())) })
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let router = Router::new().with(health());
//!     ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
//! }
//! ```
//!
//! There is no async router constructor to learn: build the router however
//! you like, awaiting whatever it needs (a database pool, configuration), and
//! pass it in.
//!
//! ```no_run
//! # use ruse::Router;
//! # async fn build() -> Router { Router::new() }
//! # async fn run() {
//! ruse_hyper::serve("0.0.0.0:3000", build().await).await.unwrap();
//! # }
//! ```
//!
//! The listener can be any [`IntoListener`]: an address string, an
//! `(IpAddr, u16)` pair, a [`SocketAddr`](std::net::SocketAddr) or a
//! [`TcpListener`](tokio::net::TcpListener) you bound yourself. Binding port
//! `0` yourself is the way to learn the port the OS picked, for example in a
//! test:
//!
//! ```
//! use ruse::{Endpoint, ErasedEndpoint, Responses, Router, response, Input};
//! use tokio::io::{AsyncReadExt, AsyncWriteExt};
//!
//! const HEALTH: Endpoint<Input, response::Ok<String>> = Endpoint::get("health", "/health");
//!
//! fn health() -> ErasedEndpoint {
//!     HEALTH.handle(|_req| async { Ok(Responses::new("ok".to_owned())) })
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
//! let address = listener.local_addr().unwrap();
//! tokio::spawn(ruse_hyper::serve(listener, Router::new().with(health())));
//!
//! let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
//! stream
//!     .write_all(b"GET /health HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
//!     .await
//!     .unwrap();
//! let mut response = String::new();
//! stream.read_to_string(&mut response).await.unwrap();
//! assert!(response.starts_with("HTTP/1.1 200 OK"));
//! # }
//! ```
//!
//! For tests that don't need a socket, call the router in memory with
//! [`ruse::test::client`] instead.
//!
//! # What the adapter provides
//!
//! - **HTTP version.** Connections are served with Hyper's HTTP/1 server
//!   (HTTP/1.0 and HTTP/1.1, with keep-alive). HTTP/2 is not supported; put a
//!   proxy in front if you need it.
//! - **Concurrency.** Accepted connections are driven by a small number of
//!   Tokio tasks that share the runtime's workers, so [`serve`] works on the
//!   multi-threaded and the current-thread runtime. Connections are batched
//!   per task up to a modest concurrency; on a multi-worker runtime two tasks
//!   are used once there are two connections, and more tasks are added as
//!   live connections grow, up to the runtime's worker count. A connection
//!   that fails (a malformed request, a client reset) is dropped without
//!   affecting the others.
//! - **Streaming.** The request body is passed to the router as Hyper's
//!   incoming body and is read only as far as the endpoint needs; a streamed
//!   response body, such as [`Sse`](ruse::Sse) or a [`Body`](ruse::Body)
//!   stream, is written to the client as it is produced.
//! - **Timer.** Every request carries a [`Timer`](ruse::Timer) backed by
//!   [`tokio::time::sleep`], used by features such as
//!   [`Sse::keep_alive`](ruse::Sse::keep_alive). The runtime needs its time
//!   driver enabled (`#[tokio::main]` does this; a hand-built runtime needs
//!   `enable_time` or `enable_all`).
//! - **Spawner.** Every request carries a [`Spawner`](ruse::Spawner) backed by
//!   [`tokio::spawn`], so an
//!   [`uninterruptible`](ruse::Endpoint::uninterruptible) endpoint's decode,
//!   handler and encode work runs in its own task and finishes even when the
//!   client disconnects. Other endpoints are cancelled at their next `await`
//!   when Hyper drops the response future on disconnect.
//! - **Peer address.** A request accepted over TCP carries the connection's
//!   [`PeerAddr`](ruse::PeerAddr), read with
//!   [`Request::peer_addr`](ruse::Request::peer_addr) in a handler or
//!   `peer_addr` on a layer's request. It is the address of the socket's
//!   peer, not a client address from a header such as `X-Forwarded-For`.
//! - **`WebSocket`s.** Enabled by the default `websocket` feature. When a
//!   [`WebSocket`](ruse::WebSocket) endpoint accepts a handshake, the adapter
//!   adds the `Sec-WebSocket-Accept` header to the router's `101` response and,
//!   once Hyper hands over the upgraded connection, runs the endpoint's socket
//!   handler on a [`tokio-tungstenite`](https://docs.rs/tokio-tungstenite)
//!   stream in its own task. Text, binary, ping, pong and close frames map to
//!   [`ruse::ws::Message`]. No `WebSocket` extensions (such as
//!   `permessage-deflate`) are negotiated.
//!
//! # Shutdown
//!
//! [`serve`] returns a `#[must_use]` [`Serve`] builder that starts when
//! awaited. Once its listener is bound, it runs until its future is dropped or
//! its graceful shutdown signal resolves; accept errors are retried rather than
//! ending the server. Without a graceful shutdown signal, dropping the server
//! only closes the listener and accepted connections keep running.
//!
//! Configure graceful shutdown on the builder with
//! [`Serve::graceful_shutdown`], and bound draining with
//! [`Serve::drain_options`] or the convenience methods
//! [`Serve::upgrades`], [`Serve::connection_timeout`], and
//! [`Serve::upgrade_close_grace`]:
//!
//! ```no_run
//! # use std::time::Duration;
//! # use ruse::Router;
//! # use ruse_hyper::{DrainOptions, UpgradeDrain};
//! # async fn run(router: Router, shutdown: impl std::future::Future<Output = ()> + Send + 'static) {
//! ruse_hyper::serve("0.0.0.0:3000", router)
//!     .graceful_shutdown(shutdown)
//!     .upgrades(UpgradeDrain::Timeout(Duration::from_secs(10)))
//!     .connection_timeout(Duration::from_secs(10))
//!     .await
//!     .unwrap();
//! # }
//! ```
//!
//! Resolving the shutdown future stops accepting, lets in-progress requests
//! finish, closes keep-alive connections after their current request, and waits
//! for connections and upgraded `WebSocket` handlers to finish. Upgraded
//! connections can instead be closed immediately or after a timeout with
//! [`UpgradeDrain`].
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

mod into_listener;
mod serve;
#[cfg(feature = "websocket")]
mod ws;

pub use into_listener::IntoListener;
pub use serve::{DrainOptions, IntoServer, Serve, ServeError, ServerParts, UpgradeDrain, serve};

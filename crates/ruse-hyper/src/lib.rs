//! [Hyper](https://hyper.rs) adapter for [`ruse`](https://crates.io/crates/ruse).
//!
//! [`serve`] validates a [`ruse::Router`] and serves it on Tokio using `hyper` 1.
//! Request and response bodies stream in both directions, and WebSocket
//! endpoints upgrade through `tokio-tungstenite`.
//!
//! ```no_run
//! # use ruse::Router;
//! # async fn run(router: Router) {
//! ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
//! # }
//! ```
//!
//! There is no async router constructor to learn: build the router however
//! you like and pass it in.
//!
//! ```no_run
//! # use ruse::Router;
//! # async fn build() -> Router { Router::new() }
//! # async fn run() {
//! ruse_hyper::serve("0.0.0.0:3000", build().await).await.unwrap();
//! # }
//! ```
#![forbid(unsafe_code)]

mod into_listener;
mod serve;
mod ws;

pub use into_listener::IntoListener;
pub use serve::{ServeError, serve};

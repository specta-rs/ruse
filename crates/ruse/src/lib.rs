//! A modern typesafe web framework.
//!
//! This crate is the platform-agnostic core of Ruse: routing, requests, responses and
//! middleware live here. Runtime integrations are provided by adapter crates such as
//! [`ruse-hyper`](https://crates.io/crates/ruse-hyper) and
//! [`ruse-workers-rs`](https://crates.io/crates/ruse-workers-rs).
#![forbid(unsafe_code)]

mod endpoint;
mod method;
mod openapi;
mod response;
mod router;

pub use endpoint::Endpoint;
pub use method::Method;
pub use response::Response;
pub use router::Router;

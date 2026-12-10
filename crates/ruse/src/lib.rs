//! A modern typesafe web framework.
//!
//! This crate is the platform-agnostic core of Ruse: endpoint definitions, request
//! and response types, routing and validation live here. Runtime integrations are
//! provided by adapter crates such as
//! [`ruse-hyper`](https://crates.io/crates/ruse-hyper) and
//! [`ruse-workers-rs`](https://crates.io/crates/ruse-workers-rs).
//!
//! Endpoints are `const` values built with `const fn` methods. Handlers are
//! ordinary async functions or closures whose signature the compiler checks
//! against the endpoint.
#![forbid(unsafe_code)]

mod annotation;
mod body;
mod codec;
mod endpoint;
mod handler;
mod input;
mod method;
mod payload;
mod response;
mod router;
mod union;
mod validate;

pub use annotation::{Annotation, Annotations};
pub use body::{BodyList, BodyMeta, PartMeta, PayloadMeta, ResponseList, ResponseMeta};
pub use codec::{DecodeError, DecodeLocation};
pub use endpoint::Endpoint;
pub use handler::{ErasedEndpoint, Request};
pub use http::StatusCode;
pub use input::{Input, InputMeta, InputType};
pub use method::Method;
pub use payload::Payload;
pub use response::{HttpStatus, Response, WithHeaders};
pub use router::Router;
pub use union::{Contains, Declared, Errors, Here, Responses, There};
pub use validate::{ValidationError, ValidationErrorKind};

/// A result whose error defaults to "no declared errors".
///
/// Handlers return `Result<Responses<Out>, Errors<Err>>`; endpoints without
/// errors can leave the error type out entirely.
pub type Result<T, E = Errors<()>> = core::result::Result<T, E>;

//! A modern typesafe web framework.
//!
//! This crate is the platform-agnostic core of Ruse: endpoint definitions, request
//! and response types, routing and validation live here. Runtime integrations are
//! provided by adapter crates such as
//! [`ruse-hyper`](https://crates.io/crates/ruse-hyper) and
//! [`ruse-workers`](https://crates.io/crates/ruse-workers).
//!
//! An endpoint's type declares its request parts and its responses, each one
//! a status, a body and optional headers:
//!
//! ```ignore
//! type CreateUserApi = Endpoint<
//!     Input<(), (), (), CreateUser>,
//!     (response::Created<User, Location>, response::Accepted<Queued>),
//!     (response::Of<ValidationError>,),
//! >;
//! ```
//!
//! Endpoint values are built with `const fn` methods that only attach
//! metadata, so the same type works as a `const` or as a turbofish on an
//! inline definition. Handlers are ordinary async functions or closures whose
//! signature the compiler checks against the endpoint; the endpoint's types
//! are never inferred from the handler.
#![forbid(unsafe_code)]

mod annotation;
mod body;
mod codec;
mod endpoint;
mod handler;
mod input;
mod method;
mod payload;
pub mod response;
mod router;
pub mod status;
mod union;
mod validate;

pub use annotation::{Annotation, Annotations};
pub use body::{BodyMeta, PayloadMeta, ResponseMeta};
pub use codec::{DecodeError, DecodeLocation};
pub use endpoint::{Endpoint, EndpointTypes, NotInferred, ReplyOf, RequestOf, Specifies};
pub use handler::{ErasedEndpoint, Request};
pub use http::StatusCode;
pub use input::{DeclaredPayload, Input, InputMeta, InputType, NoPayload, PayloadPart};
pub use method::Method;
pub use payload::Payload;
pub use response::{Bytes, NoHeaders, Response, WithHeaders};
pub use router::Router;
pub use status::HttpStatus;
pub use union::{Contains, Declared, Errors, Here, ResponseSet, Responses, There};
pub use validate::{ValidationError, ValidationErrorKind};

/// A result whose error defaults to "no declared errors".
///
/// Endpoints without errors can leave the error type out entirely.
pub type Result<T, E = Errors<()>> = core::result::Result<T, E>;

/// What a handler returns: one of the `Out` declarations' values, or one of
/// the `Err` declarations' values.
///
/// [`ReplyOf`] names it from an endpoint type.
pub type Reply<Out = (), Err = ()> = Result<Responses<Out>, Errors<Err>>;

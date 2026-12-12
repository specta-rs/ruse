//! A modern typesafe web framework.
//!
//! This crate is the platform-agnostic core of Ruse: endpoint definitions, request
//! and response types, encodings, routing and validation live here. Runtime
//! integrations are provided by adapter crates such as
//! [`ruse-hyper`](https://crates.io/crates/ruse-hyper) and
//! [`ruse-workers`](https://crates.io/crates/ruse-workers).
//!
//! An endpoint's type declares its request parts and its responses, each one
//! a status, a body and optional headers:
//!
//! ```ignore
//! type CreateUserApi = Endpoint<
//!     Json<CreateUser>,
//!     (response::Created<User, Location>, response::Accepted<Queued>),
//!     response::Of<ValidationError>,
//! >;
//! ```
//!
//! A body type picks its encoding too. Plain types are JSON; [`Form`],
//! [`Text`], [`Bytes`], `Xml` and [`Accepts`] pick another codec without
//! changing what the handler sees. [`Body`] streams raw bytes,
//! [`multipart`] reads forms and uploads, [`sse`] sends server-sent events,
//! and [`ws`] upgrades to a WebSocket.
//!
//! Endpoint values are built with `const fn` methods that only attach
//! metadata, so the same type works as a `const` or as a turbofish on an
//! inline definition. Handlers are ordinary async functions or closures whose
//! signature the compiler checks against the endpoint; the endpoint's types
//! are never inferred from the handler.
//!
//! The escape hatches are there when the typed API isn't enough:
//! [`Request::raw`] returns the request's method, URI, headers and extensions,
//! [`Endpoint::handle_raw`] hands over the undecoded body, and
//! [`Responses::raw`] and [`Errors::raw`] send a response the schema doesn't
//! describe. [`ResponseExt`] adds headers and cookies to either union.
//!
//! Middleware that the handler or a client can observe is typed, as in
//! Effect's `HttpApiMiddleware`. An endpoint names its group
//! (`Endpoint<In, Out, Err, Users>`); the group's [`GroupDef`] and its API's
//! [`ApiDef`] list [`Middleware`] declarations, whose provided values reach
//! the handler as `req.provided`, whose errors join the endpoint's, and whose
//! [`security`] schemes the client must authenticate for. Implementations
//! are [`Layer`]s supplied to [`Group`] and [`Api`], and a missing one fails
//! to compile. State is a [`Provide`] middleware. See [`middleware`].
//!
//! Server-only behaviour stays out of the endpoint's type:
//! [`Router::layer`] wraps every request with a [`ServerLayer`] for tracing or
//! logging, and [`Endpoint::uninterruptible`] finishes the handler on the
//! adapter's [`Spawner`] after the client disconnects.
#![forbid(unsafe_code)]

mod annotation;
mod api;
mod body;
pub mod client;
pub mod codec;
mod cookie;
mod decode_error;
mod encoded;
mod endpoint;
pub mod errors;
mod group;
mod handler;
mod input;
mod layer;
mod meta;
mod method;
pub mod middleware;
#[cfg(feature = "multipart")]
pub mod multipart;
pub mod one_of;
mod parts;
mod payload;
mod prefix;
pub mod response;
mod router;
pub mod security;
mod spawner;
pub mod sse;
mod state;
pub mod status;
pub mod test;
mod timer;
mod union;
mod validate;
pub mod ws;

pub use annotation::{Annotation, Annotations};
pub use api::Api;
pub use body::{Body, BoxError};
pub use bytes;
pub use codec::{DecodeError, DecodeLocation};
pub use cookie::{Cookie, SameSite};
pub use decode_error::DecodeErrorResponse;
#[cfg(feature = "xml")]
pub use encoded::Xml;
pub use encoded::{Accepts, Bytes, Encoded, Form, Json, Text};
pub use endpoint::{
    Endpoint, EndpointTypes, MergedErrors, NotInferred, RawRequestOf, ReplyOf, RequestOf, Specifies,
};
pub use group::{Group, GroupInfo};
pub use handler::{ErasedEndpoint, RawRequest, Request};
pub use http::StatusCode;
pub use input::{Alternative, DeclaredPayload, InputMeta, InputType, NoPayload, PayloadPart};
pub use layer::{ServerFuture, ServerLayer, ServerRequest};
pub use meta::{BodyKind, BodyMeta, Format, MediaType, PayloadMeta, ResponseMeta, Schema};
pub use method::Method;
pub use middleware::{
    ApiDef, GroupDef, Handled, Layer, LayerRequest, Middleware, Next, Provided, ProvidesOf, Stack,
    With,
};
#[cfg(feature = "multipart")]
pub use multipart::{File, Multipart, MultipartStream};
pub use one_of::OneOf;
pub use parts::{
    Headers, InputParts, MergeHeaders, MergePath, MergePayload, MergeQuery, Path, Query, Set, Slot,
    Unset,
};
pub use payload::{DEFAULT_MAX_SIZE, Limits, Payload};
pub use response::{NoHeaders, Response, WithHeaders};
pub use router::Router;
pub use spawner::Spawner;
pub use sse::{Event, Sse};
pub use state::{Provide, State};
pub use status::HttpStatus;
pub use timer::Timer;
pub use union::{
    At, Contains, Declared, DecodeOutput, DecodeResponses, Errors, Left, Merge, ResponseExt,
    ResponseSet, Responses, Right,
};
pub use validate::{ValidationError, ValidationErrorKind};
pub use ws::{Socket, WebSocket};

/// A result whose error defaults to "no declared errors".
///
/// Endpoints without errors can leave the error type out entirely.
pub type Result<T, E = Errors<()>> = core::result::Result<T, E>;

/// What a handler returns: one of the `Out` declarations' values, or one of
/// the `Err` declarations' values.
///
/// [`ReplyOf`] names it from an endpoint type.
pub type Reply<Out = (), Err = ()> = Result<Responses<Out>, Errors<Err>>;

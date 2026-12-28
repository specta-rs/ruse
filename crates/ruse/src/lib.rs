//! A typesafe web framework where an endpoint's type is its contract.
//!
//! An endpoint is a `const` whose type, [`Endpoint<In, Out, Err, G>`](Endpoint),
//! declares everything about it: the request parts it decodes, every response
//! and error it can send (each a status, a body and optional headers), and the
//! group and middleware it runs behind. From that one definition Ruse
//!
//! - checks the handler at compile time: it receives exactly the declared
//!   inputs and can only return declared responses and errors;
//! - decodes, validates and encodes requests and responses at run time;
//! - generates an `OpenAPI` 3.1 document ([`ruse-openapi`]);
//! - calls the endpoint from Rust with a typed client, in memory
//!   ([`test::client`]) or over HTTP ([`ruse-client`]).
//!
//! This crate is the platform-agnostic core. It has no runtime of its own and
//! nothing in it is `async` until a request arrives; adapter crates serve a
//! [`Router`] on a platform.
//!
//! # Crates
//!
//! | Crate | Purpose |
//! |-------|---------|
//! | [`ruse`] | Endpoints, handlers, routing, encodings, middleware, the typed client. |
//! | [`ruse-hyper`] | Serves a [`Router`] with [`hyper`] 1 on [`tokio`]. |
//! | [`ruse-workers`] | Serves a [`Router`] on Cloudflare Workers through [`worker`] (workers-rs). |
//! | [`ruse-openapi`] | Generates an `OpenAPI` 3.1 document; serves Scalar and Swagger UI. |
//! | [`ruse-client`] | A [`reqwest`] transport for the typed client. |
//! | [`ruse-tracing`] | One [`tracing`] span per request, named after the endpoint. |
//! | [`ruse-static`] | Serves static files and embedded bundles with `ETag`s. |
//! | [`ruse-static-build`] | Build-script helper that embeds a directory of assets. |
//!
//! Types are described with [`specta`] and (de)serialized with [`serde`];
//! request and response types are [`http`]'s. Every request, response and
//! error body type therefore derives `serde::Serialize` and/or
//! `serde::Deserialize` and `specta::Type`.
//!
//! # Getting started
//!
//! ```toml
//! [dependencies]
//! ruse = "0.2"
//! ruse-hyper = "0.2"
//! ruse-openapi = { version = "0.2", features = ["scalar-bundled"] }
//! serde = { version = "1", features = ["derive"] }
//! # The same version `ruse` depends on; check with `cargo tree -i specta`.
//! specta = { version = "2.0.0-rc.29", features = ["derive"] }
//! tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
//! ```
//!
//! A complete server with one endpoint, an `OpenAPI` document and interactive
//! docs at `/docs`:
//!
//! ```no_run
//! use ruse::{Endpoint, ErasedEndpoint, Errors, HttpStatus, Responses, Router, StatusCode, response, Input};
//! use serde::{Deserialize, Serialize};
//! use specta::Type;
//!
//! #[derive(Deserialize, Type)]
//! struct UserPath {
//!     id: u32,
//! }
//!
//! #[derive(Serialize, Type)]
//! struct User {
//!     id: u32,
//!     name: String,
//! }
//!
//! /// An error body. `HttpStatus` gives it a status, which `response::Of` uses.
//! #[derive(Serialize, Type)]
//! struct UserNotFound {
//!     id: u32,
//! }
//!
//! impl HttpStatus for UserNotFound {
//!     const STATUS: StatusCode = StatusCode::NOT_FOUND;
//! }
//!
//! // The type is the contract: a path parameter in, a `200 User` or a
//! // `404 UserNotFound` out. "getUser" is the operation id.
//! const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
//!     Endpoint::get("getUser", "/users/:id");
//!
//! // The closure's request and reply types come from `GET_USER`.
//! fn get_user() -> ErasedEndpoint {
//!     GET_USER.handle(|req| async move {
//!         if req.path.id == 0 {
//!             return Err(Errors::new(UserNotFound { id: 0 }));
//!         }
//!         Ok(Responses::new(User { id: req.path.id, name: "Ferris".into() }))
//!     })
//! }
//!
//! #[tokio::main]
//! async fn main() {
//!     let router = Router::new().with(get_user());
//!
//!     // `generate` validates the router and describes every endpoint in it.
//!     let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Users", "0.1.0"))
//!         .expect("the router is valid");
//!     let router = router
//!         .with(ruse_openapi::json_endpoint("/openapi.json", spec))
//!         .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));
//!
//!     // `serve` validates the router again and serves it until it fails.
//!     ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
//! }
//! ```
//!
//! The same router runs in a test without a socket. [`test::client`] calls it
//! in memory through the same decoding, routing and encoding as the server,
//! and the endpoint const is the client's call site too:
//!
//! ```
//! # use ruse::{Endpoint, ErasedEndpoint, Errors, HttpStatus, Responses, Router, StatusCode, response, Input};
//! # use serde::{Deserialize, Serialize};
//! # use specta::Type;
//! # #[derive(Deserialize, Serialize, Type)]
//! # struct UserPath { id: u32 }
//! # #[derive(Deserialize, Serialize, Type)]
//! # struct User { id: u32, name: String }
//! # #[derive(Deserialize, Serialize, Type)]
//! # struct UserNotFound { id: u32 }
//! # impl HttpStatus for UserNotFound { const STATUS: StatusCode = StatusCode::NOT_FOUND; }
//! # const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
//! #     Endpoint::get("getUser", "/users/:id");
//! # fn get_user() -> ErasedEndpoint {
//! #     GET_USER.handle(|req| async move {
//! #         if req.path.id == 0 { return Err(Errors::new(UserNotFound { id: 0 })); }
//! #         Ok(Responses::new(User { id: req.path.id, name: "Ferris".into() }))
//! #     })
//! # }
//! use ruse::client::{Args, ClientError};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let client = ruse::test::client(Router::new().with(get_user()));
//!
//! // `Args::new(path, query, headers, payload)`, typed from `GET_USER`.
//! let user = GET_USER
//!     .call(&client, Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload))
//!     .await
//!     .unwrap()
//!     .take::<User, _>()
//!     .unwrap();
//! assert_eq!(user.name, "Ferris");
//!
//! // A declared error arrives typed, as `ClientError::Declared`.
//! let Err(ClientError::Declared(errors)) = GET_USER
//!     .call(&client, Args::new(UserPath { id: 0 }, (), (), ruse::NoPayload))
//!     .await
//! else {
//!     panic!("expected a 404");
//! };
//! assert_eq!(errors.take::<UserNotFound, _>().unwrap().id, 0);
//! # }
//! ```
//!
//! For HTTP-level checks, [`test::TestRequest`] sends a raw or typed
//! request ([`TestRequest::endpoint`](test::TestRequest::endpoint)) and
//! asserts on the status, headers, JSON body, declared errors and streamed
//! server-sent events. See the [`test`](mod@test) module.
//!
//! # Endpoints
//!
//! `Endpoint<In = Input, Out = (), Err = (), G = ()>` has four slots:
//!
//! | Slot | Holds | Examples |
//! |------|-------|----------|
//! | `In` | The request parts, by position: `Input<Path, Query, Headers, Payload>`. A part the endpoint doesn't take is `()` (`NoPayload` for the payload); trailing ones can be left off. | `Input`, `Input<UserPath>`, `Input<(), ListQuery>`, `Input<UserPath, (), (), Json<UpdateUser>>` |
//! | `Out` | Success responses: one alone or several in a tuple. | `response::Ok<User>`, `(response::Created<User, Location>, response::Accepted<Queued>)` |
//! | `Err` | Error responses: one alone or several in a tuple. | `response::Of<NotFound>`, `response::Unauthorized<Unauthorized>` |
//! | `G` | The group and its middleware. | `()`, `Users` (a [`GroupDef`]), `With<Users, (RateLimit,)>` |
//!
//! The value is built with `const fn`s: [`Endpoint::get`] (and `post`, `put`,
//! `patch`, `delete`, `head`, `options`) take an identifier, which becomes the
//! `OpenAPI` `operationId` (behind the group's id, and behind a
//! [`namespace`](ErasedEndpoint::namespace) set on the handled endpoint), and
//! a path whose parameters are written `:name`.
//! The other builder methods only attach metadata and never change the type:
//! [`annotate`](Endpoint::annotate) (for example
//! `ruse_openapi::OpenAPI::Summary`), [`payload`](Endpoint::payload) for size
//! limits, [`responses`](Endpoint::responses) and [`errors`](Endpoint::errors)
//! for per-response annotations and fixed headers,
//! [`prefix`](Endpoint::prefix), [`on_decode_error`](Endpoint::on_decode_error)
//! and [`uninterruptible`](Endpoint::uninterruptible).
//!
//! An endpoint with no `Out` responds `204 No Content`. A `GET`, `HEAD` or
//! `OPTIONS` endpoint can't declare a payload; put its input in the query.
//!
//! ## Request parts
//!
//! | Part | Decoded from | Handler reads |
//! |------|--------------|---------------|
//! | path, `Input<T>` | `:name` segments | `req.path: T` |
//! | query, `Input<(), T>` | the query string; `Vec<_>` fields take repeated keys | `req.query: T` |
//! | headers, `Input<(), (), T>` | request headers, by lowercase name | `req.headers: T` |
//!
//! The payload is the fourth position, `Input<(), (), (), B>`:
//!
//! | Payload | Decoded from | Handler reads |
//! |---------|--------------|---------------|//! | [`Json<T>`] | an `application/json` body | `req.payload: T` |
//! | [`Form<T>`] | an `application/x-www-form-urlencoded` body | `req.payload: T` |
//! | [`Text`], [`Bytes`] | a text or binary body | `String`, [`bytes::Bytes`] |
//! | `Xml<T>` (feature `xml`) | an `application/xml` body | `T` |
//! | `Yaml<T>` (feature `yaml`) | an `application/yaml` body | `T` |
//! | [`Accepts<T, (codec::Form, codec::Json)>`](Accepts) | any of the listed codecs, by `Content-Type` | `T` |
//! | [`OneOf<(Json<A>, Text)>`](OneOf) | whichever alternative's content type matches | an enum, [`one_of::Two`] etc. |
//! | [`Multipart<T>`] / [`MultipartStream<T>`] | `multipart/form-data`, buffered or streamed | `T` / the parts |
//! | [`Body`] | the raw body, as it arrives | a byte stream |
//! | [`Raw<P>`](Raw) | the raw body, documented as `P` | a byte stream |
//!
//! `Path`, `Query` and `Headers` types are flat structs of string-decodable
//! fields; `Option<T>` makes a field optional. A request that doesn't decode
//! never reaches the handler: it gets `400` with a [`DecodeError`] body (or the
//! replacement set by `on_decode_error`), `413` when it's over a size limit,
//! and `415` when its `Content-Type` doesn't match.
//!
//! ## Uploads
//!
//! A browser-style upload is a [`Multipart<T>`] payload with [`File`] fields,
//! buffered and decoded before the handler runs. A large one is a
//! [`MultipartStream<T>`], read part by part as it arrives. [`Payload`] sets
//! size limits (`413`) and the content types each file field accepts
//! (`415`, with [`Payload::file_content_types`]). The typed client sends a
//! `Multipart<T>` when `T` is `Serialize`, with files built by
//! [`File::new`]. A file sent as the whole body is a [`Body`] payload, and
//! files too large to pass through the server go straight to object storage
//! through presigned URLs. The [`multipart`] module covers each of these,
//! and why a client's file name must never become a path.
//!
//! ## Responses and errors
//!
//! A declaration is [`Response<Status, Body, Headers = NoHeaders>`](Response).
//! The aliases in [`response`] name the common statuses, so
//! `response::Created<User>` is `Response<status::Code<201>, User>`.
//! [`response::Of<T>`] takes the status from `T`'s [`HttpStatus`] impl, and
//! [`errors`] has ready-made bodies for the common error statuses.
//!
//! A response body type picks its encoding the way a payload does, except
//! that a plain type is JSON (a request payload is always wrapped, as in
//! `Json<T>`); and [`Text`], [`Bytes`], [`Form`], [`Accepts`] (negotiated by
//! `Accept`), [`Representations`] (a different type per media type, picked
//! by `Accept`), [`Body`] (streamed), [`Sse`] (server-sent events) and
//! [`WebSocket`] (a `101` upgrade) choose another. Typed response headers are
//! the third parameter: `response::Created<User, Location>` makes the handler
//! return [`WithHeaders(user, location)`](WithHeaders).
//!
//! ## Handlers
//!
//! [`Endpoint::handle`] attaches a handler and returns an [`ErasedEndpoint`]
//! (or a [`Handled<G>`](Handled) for an endpoint in a group). The handler is
//! an async closure or function from [`Request<In>`](Request) to
//! [`Reply<Out, Err>`](Reply), which is
//! `Result<Responses<Out>, Errors<Err>>`:
//!
//! - [`Responses::new`] and [`Errors::new`] accept a declared response's
//!   handed-over value — the body's value type (`T` for `Json<T>`), or
//!   [`WithStatus`] for a [`Tagged`](response::Tagged) body, wrapped in
//!   [`WithHeaders`] when the declaration has typed headers — and nothing
//!   else; [`Responses::empty`] answers an endpoint without `Out`;
//! - [`Declared::declared`] converts a `Result<T, E>` whose `E` is a declared
//!   error, so `?` works;
//! - `req.path`, `req.query`, `req.headers` and `req.payload` are the decoded
//!   parts, `req.provided` holds the values middleware provided,
//!   [`req.raw()`](Request::raw) the request's method, URI, headers and
//!   extensions, and [`req.cookie(name)`](Request::cookie) a cookie.
//!
//! Types only flow from the endpoint into the handler, never back, so the
//! endpoint's type must be written on a `const` or with a turbofish:
//!
//! ```
//! # use ruse::{Endpoint, ErasedEndpoint, Responses, response, Input};
//! fn ping() -> ErasedEndpoint {
//!     Endpoint::<Input, response::Ok<String>>::get("ping", "/ping")
//!         .handle(|_req| async { Ok(Responses::new("pong".to_owned())) })
//! }
//! ```
//!
//! State is either moved into the closure, or provided by a [`Provide<T>`]
//! middleware and read with `req.provided.get::<T>()`.
//!
//! # Composition
//!
//! ```text
//!  Endpoint const ──handle──▶ ErasedEndpoint ─────────────────with──▶ Router
//!  Endpoint<_, _, _, G> ─handle─▶ Handled<G> ─with─▶ Group<G> ─group─▶ Router
//!                                                    Group<G> ─group─▶ Api<A> ─into_router─▶ Router
//!  Router ─merge / nest─▶ Router ─layer(ServerLayer)─▶ Router ─▶ ruse_hyper::serve / ruse_workers::App
//! ```
//!
//! - [`Router::with`] adds a handled endpoint; [`Router::merge`] combines
//!   routers; [`Router::nest`] mounts one under a path prefix;
//!   [`Router::fallback`] answers unmatched paths;
//!   [`Router::on_decode_error`] replaces the `400` for every endpoint in it.
//! - A [`GroupDef`] names a set of endpoints with a shared identifier, prefix
//!   and middleware. [`Group<G>`](Group) holds their handlers and the layers
//!   for the group's middleware; [`Router::group`] adds it.
//! - An [`ApiDef`] declares middleware for every group in it; [`Api<A>`](Api)
//!   holds its layers and groups and becomes a router with
//!   [`Api::into_router`].
//! - [`Router::layer`] adds a [`ServerLayer`]: server-only behaviour such as
//!   tracing or logging that isn't part of any endpoint's contract and so
//!   never reaches the client or the document.
//!
//! ## Middleware
//!
//! Middleware that a handler or a client can observe is typed. A
//! [`Middleware`] declaration lists what it `Provides` to the handler, what it
//! `Requires` from middleware outside it, the `Errors` it adds to every
//! endpoint it applies to, and the [`security`] schemes a client must
//! authenticate with. Its implementation is a [`Layer`] (or a
//! [`security::SecurityLayer`]) supplied to the `Group`, `Api` or
//! [`Endpoint::handle_with`]. On the typed client, a
//! [`client::ClientLayer`] does the caller's side for one middleware, such
//! as sending a credential or signing a request; security middleware, and
//! any marked [`security::ClientRequired`], must have one. The effective stack, outermost first, is the
//! API's, the group's, then the endpoint's own, and every mismatch (a missing
//! layer, an unmet requirement, a client without credentials) is a compile
//! error. See [`middleware`] and the [middleware example].
//!
//! ## Panics
//!
//! A panic in a handler, middleware, fallback or [`ServerLayer`] answers
//! only that request, with an empty `500` carrying a [`Panicked`]
//! extension; the router keeps serving and the message is never sent.
//! Layers such as `ruse-tracing` read the extension. To make the panic part
//! of the contract, declare [`CatchPanic<E>`](CatchPanic) middleware and
//! supply a [`CatchPanicLayer`]: the panic becomes the declared error `E`
//! (by default [`errors::InternalServerError`]), documented in `OpenAPI`
//! and decoded by the client. A streamed body that panics after its status
//! went out ends with a `Panicked` error instead. Catching needs
//! `panic = "unwind"`, which `wasm32` targets such as Workers don't use.
//!
//! # Validation
//!
//! Some rules can't be expressed in types. [`Router::validate`] checks them,
//! and [`ruse_hyper::serve`](https://docs.rs/ruse-hyper/latest/ruse_hyper/fn.serve.html),
//! `ruse_openapi::generate` and [`test::client`] call it for you: path
//! parameters match the `Path` type's fields, no payload on bodyless methods,
//! no status or handed-over value type declared twice, no duplicate routes or
//! identifiers,
//! valid prefixes and headers. Each failure is a [`ValidationError`] with a
//! [`ValidationErrorKind`].
//!
//! # Escape hatches
//!
//! When the typed API isn't enough: [`Request::raw`] exposes the request's
//! [`http::request::Parts`], [`Raw`] hands over the undecoded body,
//! [`Responses::raw`] and [`Errors::raw`] send any [`http::Response`], and
//! [`ResponseExt`] adds headers and cookies to either union. Server-only
//! behaviour belongs in a [`ServerLayer`];
//! [`Endpoint::uninterruptible`] keeps a handler running on the adapter's
//! [`Spawner`] after the client disconnects.
//!
//! # Feature flags
//!
//! - `multipart` (default): [`Multipart`], [`MultipartStream`] and [`File`].
//! - `xml`: `Xml<T>` bodies (`application/xml`).
//! - `yaml`: `Yaml<T>` bodies (`application/yaml`).
//! - `compression`: `Compression`, a [`ServerLayer`] that negotiates
//!   Brotli or gzip response encoding.
//!
//! # Examples
//!
//! The repository's [examples] are complete applications:
//! [basic](https://github.com/specta-rs/ruse/blob/main/examples/basic/src/main.rs)
//! (the core syntax), [composition] (groups, prefixes, nesting, state,
//! tracing), [encodings] (forms, uploads, streams, SSE, `WebSocket`s),
//! [errors] (predefined errors and decode error replacement), the
//! [middleware example] (typed middleware and security), and
//! [workers](https://github.com/specta-rs/ruse/tree/main/examples/workers)
//! (Cloudflare Workers).
//!
//! # For AI coding agents
//!
//! An [agent skill] teaches coding agents to set up and extend a Ruse
//! project. Install it into your project with:
//!
//! ```sh
//! npx skills add specta-rs/ruse
//! ```
//!
//! The rules an agent most often needs:
//!
//! 1. Write the full `Endpoint<In, Out, Err, G>` type on a `const` (or a
//!    turbofish). It is never inferred from the handler; a missing type is
//!    a "type annotations needed" error on `handle`.
//! 2. Every body type derives `specta::Type` plus `serde::Serialize` (for
//!    responses) or `serde::Deserialize` (for request parts).
//! 3. Return `Ok(Responses::new(value))` or `Err(Errors::new(value))` where
//!    `value`'s type is declared in `Out` or `Err`; an undeclared type is a
//!    compile error. Use `.declared()?` to propagate a declared error.
//! 4. `response::Of<T>` needs `impl HttpStatus for T`; otherwise pick a
//!    status alias such as `response::NotFound<T>`.
//! 5. An endpoint in a group handles to `Handled<G>` and is added with
//!    `Group::<G>::new().with(..)`, never `Router::with`.
//! 6. Path parameters are `:name` and must match the `Path` struct's fields.
//!    Run `router.validate()` (or `ruse::test::client`) in a test to catch
//!    runtime-checked rules.
//!
//! [`ruse`]: https://docs.rs/ruse
//! [`ruse-hyper`]: https://docs.rs/ruse-hyper
//! [`ruse-workers`]: https://docs.rs/ruse-workers
//! [`ruse-openapi`]: https://docs.rs/ruse-openapi
//! [`ruse-client`]: https://docs.rs/ruse-client
//! [`ruse-tracing`]: https://docs.rs/ruse-tracing
//! [`ruse-static`]: https://docs.rs/ruse-static
//! [`ruse-static-build`]: https://docs.rs/ruse-static-build
//! [`hyper`]: https://hyper.rs
//! [`tokio`]: https://tokio.rs
//! [`worker`]: https://docs.rs/worker
//! [`reqwest`]: https://docs.rs/reqwest
//! [`tracing`]: https://docs.rs/tracing
//! [`specta`]: https://docs.rs/specta
//! [`serde`]: https://serde.rs
//! [`http`]: https://docs.rs/http
//! [examples]: https://github.com/specta-rs/ruse/tree/main/examples
//! [composition]: https://github.com/specta-rs/ruse/blob/main/examples/composition/src/main.rs
//! [encodings]: https://github.com/specta-rs/ruse/blob/main/examples/encodings/src/main.rs
//! [errors]: https://github.com/specta-rs/ruse/blob/main/examples/errors/src/main.rs
//! [middleware example]: https://github.com/specta-rs/ruse/blob/main/examples/middleware/src/main.rs
//! [agent skill]: https://github.com/specta-rs/ruse/tree/main/skills/ruse
#![forbid(unsafe_code)]
#![allow(clippy::inline_always)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(
    html_logo_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg",
    html_favicon_url = "https://github.com/specta-rs/ruse/raw/main/assets/logo-light.svg"
)]

mod annotation;
mod api;
mod body;
pub mod client;
pub mod codec;
#[cfg(feature = "compression")]
mod compression;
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
mod panic;
mod payload;
mod peer;
mod prefix;
pub mod representations;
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
#[cfg(feature = "compression")]
pub use compression::Compression;
pub use cookie::{Cookie, SameSite};
pub use decode_error::DecodeErrorResponse;
#[cfg(feature = "xml")]
pub use encoded::Xml;
#[cfg(feature = "yaml")]
pub use encoded::Yaml;
pub use encoded::{Accepts, Bytes, Encoded, Form, Json, Text};
pub use endpoint::{
    Endpoint, EndpointTypes, MergedErrors, NotInferred, ReplyOf, RequestOf, Specifies,
};
pub use group::{Group, GroupInfo};
pub use handler::{ErasedEndpoint, Request};
#[doc(hidden)]
pub use handler::{
    Negotiation, adapter_extensions, insert_adapter_extensions, take_adapter_extensions,
};
pub use http::StatusCode;
pub use input::{
    Alternative, DeclaredPayload, Input, InputMeta, InputType, NoPayload, PayloadPart, Raw,
};
#[doc(hidden)]
pub use layer::{HeadBodyRequested, NotModifiedContentType};
pub use layer::{ServerFuture, ServerLayer, ServerRequest};
pub use meta::{BodyKind, BodyMeta, Format, MediaType, PayloadMeta, ResponseMeta, Schema};
pub use method::Method;
pub use middleware::{
    Admits, ApiDef, CatchPanic, CatchPanicLayer, GroupDef, Handled, Layer, LayerRequest,
    Middleware, Next, Provided, ProvidesOf, Stack, With,
};
#[cfg(feature = "multipart")]
pub use multipart::{File, Multipart, MultipartStream};
pub use one_of::OneOf;
pub use panic::Panicked;
pub use payload::{DEFAULT_MAX_SIZE, FileContentTypes, Limits, Payload};
pub use peer::PeerAddr;
pub use representations::{Negotiated, Representations};
pub use response::{NoHeaders, Response, WithHeaders, WithStatus};
pub use router::Router;
pub use spawner::Spawner;
pub use sse::{Event, Sse};
pub use state::{Provide, State};
pub use status::HttpStatus;
pub use timer::Timer;
pub use union::{
    At, Contains, Declared, DecodeOutput, DecodeResponses, ErasedResponse, Errors, Left, Merge,
    ResponseExt, ResponseSet, ResponseStorage, Responses, Right, SingleResponse, TupleResponse,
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

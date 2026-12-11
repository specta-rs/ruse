//! Response declarations.
//!
//! A response is declared by its type, `Response<S, B, H>`: the status `S`
//! (see [`crate::status`]), the body `B` and the typed headers `H`. A body is
//! JSON unless it's [`Bytes<A>`], which is sent as-is.
//! The aliases in this module name the common statuses, so
//! `response::Created<User, Location>` is `Response<status::Code<201>, User, Location>`.
//!
//! Endpoints list their declarations in the `Out` and `Err` tuples of
//! [`Endpoint`](crate::Endpoint). A `Response` value carries metadata that
//! doesn't change the handler's types (annotations, fixed headers and a byte
//! body's content type), passed to the endpoint with
//! [`Endpoint::responses`](crate::Endpoint::responses) and
//! [`Endpoint::errors`](crate::Endpoint::errors).

use std::{any::Any, fmt, marker::PhantomData};

use http::StatusCode;
use serde::{Serialize, Serializer};
use specta::{Type, Types, datatype::DataType};

use crate::{
    annotation::{Annotation, Annotations},
    body::{BodyMeta, ResponseMeta, StaticHeaders},
    status::{self, StatusFor},
};

/// A response declaration.
///
/// `S` is the status, `B` the body and `H` the typed headers. With headers,
/// the handler supplies the body as [`WithHeaders<B, H>`].
///
/// The type is the declaration. A value carries annotations and fixed
/// headers, and its type is usually inferred from the endpoint:
///
/// ```ignore
/// pub const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users")
///     .responses((
///         Response::new().annotate(OpenAPI::Description("The new user")),
///         Response::new(),
///     ));
/// ```
pub struct Response<S, B = (), H = NoHeaders> {
    annotations: Annotations,
    headers: StaticHeaders,
    content_type: Option<&'static str>,
    #[allow(clippy::type_complexity)]
    _marker: PhantomData<fn() -> (S, B, H)>,
}

impl<S, B, H> Response<S, B, H> {
    /// A declaration with no annotations.
    pub const fn new() -> Self {
        Self {
            annotations: Annotations::EMPTY,
            headers: StaticHeaders::EMPTY,
            content_type: None,
            _marker: PhantomData,
        }
    }

    /// Attaches an annotation to this response.
    #[must_use]
    pub const fn annotate(self, annotation: Annotation) -> Self {
        Self {
            annotations: self.annotations.push(annotation),
            ..self
        }
    }

    /// Adds a response header with a fixed value.
    ///
    /// The header is sent alongside any typed headers. Up to 16 fixed headers
    /// can be declared on one response.
    #[must_use]
    pub const fn header(self, name: &'static str, value: &'static str) -> Self {
        Self {
            headers: self.headers.push(name, value),
            ..self
        }
    }
}

impl<S, A, H> Response<S, Bytes<A>, H> {
    /// Sets the `Content-Type` a byte body is served with.
    ///
    /// Without it, a [`Bytes`] body is served as `application/octet-stream`.
    #[must_use]
    pub const fn content_type(self, content_type: &'static str) -> Self {
        Self {
            content_type: Some(content_type),
            ..self
        }
    }
}

impl<S, B, H> Default for Response<S, B, H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S, B, H> Copy for Response<S, B, H> {}

impl<S, B, H> Clone for Response<S, B, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, B, H> fmt::Debug for Response<S, B, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &std::any::type_name::<S>())
            .field("body", &std::any::type_name::<B>())
            .field("headers", &std::any::type_name::<H>())
            .field("annotations", &self.annotations)
            .field("static_headers", &self.headers)
            .field("content_type", &self.content_type)
            .finish()
    }
}

/// The default `H` of a [`Response`]: no typed headers.
#[derive(Clone, Copy, Debug)]
pub struct NoHeaders;

/// A body together with the typed headers that go with it.
///
/// A response declared with headers, such as `response::Created<User,
/// Location>`, takes this as its value. Encoders send the body as usual and
/// take the headers from the second field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WithHeaders<T, H>(
    /// The response body.
    pub T,
    /// The typed response headers.
    pub H,
);

impl<T: Type, H> Type for WithHeaders<T, H> {
    fn definition(types: &mut Types) -> DataType {
        T::definition(types)
    }
}

impl<T: Serialize, H> Serialize for WithHeaders<T, H> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

/// A body sent as raw bytes instead of JSON.
///
/// Declare it as the body type, `response::Ok<Bytes<String>>`, and return
/// `Bytes(value)` from the handler. The value is sent exactly as
/// `AsRef<[u8]>` returns it, as `application/octet-stream` unless the
/// declaration sets [`Response::content_type`]. `A` only needs
/// `AsRef<[u8]>` and `specta::Type`, not `Serialize`.
///
/// Typed headers aren't supported together with a byte body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Bytes<A>(
    /// The body.
    pub A,
);

impl<A: Type> Type for Bytes<A> {
    fn definition(types: &mut Types) -> DataType {
        A::definition(types)
    }
}

impl<A: AsRef<[u8]>> AsRef<[u8]> for Bytes<A> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}

/// The content type of a [`Bytes`] body that doesn't set one.
const BYTES_CONTENT_TYPE: &str = "application/octet-stream";

fn no_headers(_: &(dyn Any + Send)) -> Vec<(String, String)> {
    Vec::new()
}

fn encode_headers<B, H>(value: &(dyn Any + Send)) -> Vec<(String, String)>
where
    B: 'static,
    H: Serialize + 'static,
{
    match value.downcast_ref::<WithHeaders<B, H>>() {
        Some(WithHeaders(_, headers)) => crate::codec::header_pairs(headers),
        None => Vec::new(),
    }
}

/// Turns a response's `H` parameter into the value the handler supplies and
/// the metadata that encodes it.
///
/// Implemented for [`NoHeaders`] and for any serializable headers type. Users
/// never implement it by hand.
#[doc(hidden)]
pub trait Attach<B> {
    /// What the handler passes to `Responses::new` or `Errors::new`.
    type Value: Send + 'static;

    /// The runtime metadata of a response with this status.
    fn meta(status: StatusCode) -> ResponseMeta;
}

impl<B> Attach<B> for NoHeaders
where
    B: Type + Serialize + Send + 'static,
{
    type Value = B;

    fn meta(status: StatusCode) -> ResponseMeta {
        ResponseMeta {
            status,
            headers: None,
            static_headers: StaticHeaders::EMPTY,
            body: BodyMeta::encodable::<B>(),
            annotations: Annotations::EMPTY,
            header_encoder: no_headers,
        }
    }
}

impl<A> Attach<Bytes<A>> for NoHeaders
where
    A: Type + AsRef<[u8]> + Send + 'static,
{
    type Value = Bytes<A>;

    fn meta(status: StatusCode) -> ResponseMeta {
        ResponseMeta {
            status,
            headers: None,
            static_headers: StaticHeaders::EMPTY,
            body: BodyMeta::bytes::<Bytes<A>>(BYTES_CONTENT_TYPE),
            annotations: Annotations::EMPTY,
            header_encoder: no_headers,
        }
    }
}

impl<B, H> Attach<B> for H
where
    B: Type + Serialize + Send + 'static,
    H: Type + Serialize + Send + 'static,
{
    type Value = WithHeaders<B, H>;

    fn meta(status: StatusCode) -> ResponseMeta {
        ResponseMeta {
            status,
            headers: Some(BodyMeta::of::<H>()),
            static_headers: StaticHeaders::EMPTY,
            body: BodyMeta::encodable::<WithHeaders<B, H>>(),
            annotations: Annotations::EMPTY,
            header_encoder: encode_headers::<B, H>,
        }
    }
}

/// A complete response declaration.
///
/// Implemented by every well-formed [`Response`]. Users never implement it by
/// hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a response declaration",
    label = "expected a `Response<Status, Body, Headers>`",
    note = "`Out` and `Err` list declarations such as `response::Ok<{Self}>`, not body types"
)]
pub trait Declare: Copy + 'static {
    /// What the handler passes to `Responses::new` or `Errors::new`.
    type Value: Send + 'static;

    /// A declaration with no annotations.
    const EMPTY: Self;

    /// The runtime metadata, including this value's annotations.
    fn meta(&self) -> ResponseMeta;
}

impl<S, B, H> Declare for Response<S, B, H>
where
    S: StatusFor<B> + 'static,
    B: 'static,
    H: Attach<B> + 'static,
{
    type Value = H::Value;

    const EMPTY: Self = Self::new();

    fn meta(&self) -> ResponseMeta {
        let meta = H::meta(S::status());
        ResponseMeta {
            annotations: self.annotations,
            static_headers: self.headers,
            body: match self.content_type {
                Some(content_type) => meta.body.with_content_type(content_type),
                None => meta.body,
            },
            ..meta
        }
    }
}

/// Any status code. `response::Of<B>` takes it from `B: HttpStatus`.
pub type Of<B, H = NoHeaders> = Response<status::Of, B, H>;
/// `200 OK`.
pub type Ok<B = (), H = NoHeaders> = Response<status::Code<200>, B, H>;
/// `201 Created`.
pub type Created<B = (), H = NoHeaders> = Response<status::Code<201>, B, H>;
/// `202 Accepted`.
pub type Accepted<B = (), H = NoHeaders> = Response<status::Code<202>, B, H>;
/// `204 No Content`. The body is never sent.
pub type NoContent<B = (), H = NoHeaders> = Response<status::Code<204>, B, H>;
/// `304 Not Modified`. The body is never sent.
pub type NotModified<B = (), H = NoHeaders> = Response<status::Code<304>, B, H>;
/// `400 Bad Request`.
pub type BadRequest<B = (), H = NoHeaders> = Response<status::Code<400>, B, H>;
/// `401 Unauthorized`.
pub type Unauthorized<B = (), H = NoHeaders> = Response<status::Code<401>, B, H>;
/// `403 Forbidden`.
pub type Forbidden<B = (), H = NoHeaders> = Response<status::Code<403>, B, H>;
/// `404 Not Found`.
pub type NotFound<B = (), H = NoHeaders> = Response<status::Code<404>, B, H>;
/// `409 Conflict`.
pub type Conflict<B = (), H = NoHeaders> = Response<status::Code<409>, B, H>;
/// `422 Unprocessable Entity`.
pub type UnprocessableEntity<B = (), H = NoHeaders> = Response<status::Code<422>, B, H>;
/// `500 Internal Server Error`.
pub type InternalServerError<B = (), H = NoHeaders> = Response<status::Code<500>, B, H>;

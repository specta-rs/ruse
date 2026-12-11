//! Response declarations.
//!
//! A response is declared by its type, `Response<S, B, H>`: the status `S`
//! (see [`crate::status`]), the body `B` and the typed headers `H`. The body
//! picks the encoding too:
//!
//! | Body                         | The handler returns           |
//! |------------------------------|-------------------------------|
//! | `T` or `Json<T>`             | `T`, as JSON                  |
//! | `Form<T>`, `Xml<T>`, `Text`  | `T` / a `String`              |
//! | `Bytes<T>`                   | anything `Into<bytes::Bytes>` |
//! | `Accepts<T, (Json, Xml)>`    | `T`, negotiated by `Accept`   |
//! | [`Body`]                     | a streamed body               |
//! | [`Sse<T, E>`](crate::sse::Sse) | a stream of events          |
//! | [`WebSocket<In, Out>`](crate::ws::WebSocket) | an upgrade    |
//!
//! The aliases in this module name the common statuses, so
//! `response::Created<User, Location>` is `Response<status::Code<201>, User, Location>`.
//!
//! Endpoints list their declarations in the `Out` and `Err` tuples of
//! [`Endpoint`](crate::Endpoint). A `Response` value carries metadata that
//! doesn't change the handler's types (annotations, fixed headers and the
//! content type), passed to the endpoint with
//! [`Endpoint::responses`](crate::Endpoint::responses) and
//! [`Endpoint::errors`](crate::Endpoint::errors).

use std::{
    any::{Any, TypeId},
    fmt,
    marker::PhantomData,
};

use http::{HeaderName, HeaderValue, StatusCode, header};
use serde::{Serialize, Serializer};
use specta::{Type, Types, datatype::DataType};

use crate::{
    annotation::{Annotation, Annotations},
    body::{Body, BoxError},
    codec::{self, Codec, EncodeSet},
    encoded::Encoded,
    meta::{BodyKind, BodyMeta, MediaType, ResponseMeta, Schema, StaticHeaders},
    status::{self, StatusFor},
    timer::Timer,
    ws::OnUpgrade,
};

/// A response declaration.
///
/// `S` is the status, `B` the body and `H` the typed headers. With headers,
/// the handler supplies the body as [`WithHeaders<B, H>`].
///
/// The type is the declaration. A value carries annotations, fixed headers
/// and the content type, and its type is usually inferred from the endpoint:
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
    bodyless: bool,
    bodyless_value: Option<fn() -> Box<dyn Any + Send>>,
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
            bodyless: false,
            bodyless_value: None,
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

    /// Sets the `Content-Type` the body is sent with, such as `text/csv` for
    /// a [`Text`](crate::Text) body or `application/problem+json` for JSON.
    ///
    /// The body is still encoded by its codec. On an
    /// [`Accepts`](crate::Accepts) body this replaces negotiation.
    #[must_use]
    pub const fn content_type(self, content_type: &'static str) -> Self {
        Self {
            content_type: Some(content_type),
            ..self
        }
    }

    /// Marks the declaration as bodyless: the status is sent with an empty
    /// body and no content type.
    ///
    /// The declaration still takes a value from the handler, which is what
    /// makes the status reachable through a union. The value is not encoded.
    /// Use it for an error that carries no information a client needs, such as
    /// [`errors::NotFound::no_content()`](crate::errors::NotFound::no_content):
    ///
    /// ```ignore
    /// Endpoint::<Path<UserPath>, (), response::Of<errors::NotFound>>::get(..)
    ///     .errors(errors::NotFound::no_content())
    /// ```
    ///
    /// Requiring `B: Default` restricts it to bodies a future client could
    /// recreate from nothing, such as a unit error type. A declaration with
    /// typed headers needs `H: Default` too, so the client can rebuild
    /// `WithHeaders(B::default(), H::default())`.
    ///
    /// A `204` or `304` response must either have a `()` body or be marked
    /// with this method; validation rejects a body type that would otherwise
    /// be silently dropped.
    #[must_use]
    pub const fn no_content(mut self) -> Self
    where
        B: Default,
        H: BodylessDefault<B>,
    {
        self.bodyless = true;
        self.bodyless_value = <H as BodylessDefault<B>>::DEFAULT;
        self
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
            .field("bodyless", &self.bodyless)
            .field("bodyless_value", &self.bodyless_value.is_some())
            .finish()
    }
}

/// The default `H` of a [`Response`]: no typed headers.
#[derive(Clone, Copy, Debug)]
pub struct NoHeaders;

/// A body together with the typed headers that go with it.
///
/// A response declared with headers, such as `response::Created<User,
/// Location>`, takes this as its value. The body is encoded as usual and the
/// headers come from the second field.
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

/// Builds the value a [`no_content`](Response::no_content) declaration takes
/// when a client decodes it.
///
/// A bodyless response has no bytes to decode, so the client recreates the
/// handler-side value from nothing. `no_content` already requires the body to
/// be `Default`; this trait adds the header type, and keeps `NoHeaders` from
/// needing a `Default` impl of its own. Users never implement it by hand.
#[doc(hidden)]
pub trait BodylessDefault<B> {
    /// A function that builds the declaration's value, or `None` when it
    /// can't be recreated.
    const DEFAULT: Option<fn() -> Box<dyn Any + Send>>;
}

impl<B: Default + Send + 'static> BodylessDefault<B> for NoHeaders {
    const DEFAULT: Option<fn() -> Box<dyn Any + Send>> = Some(|| Box::new(B::default()));
}

impl<B, H> BodylessDefault<B> for H
where
    B: Default + Send + 'static,
    H: Default + Type + Serialize + Send + 'static,
{
    const DEFAULT: Option<fn() -> Box<dyn Any + Send>> =
        Some(|| Box::new(WithHeaders(B::default(), H::default())));
}

/// How a response body is encoded. Users never build it.
#[doc(hidden)]
#[derive(Debug)]
pub struct EncodeCx<'a> {
    pub(crate) accept: Option<&'a HeaderValue>,
    pub(crate) body: BodyMeta,
    pub(crate) upgrade: bool,
    /// The request's `Sec-WebSocket-Protocol` offer.
    pub(crate) protocols: Option<&'a HeaderValue>,
    pub(crate) timer: Option<&'a Timer>,
}

/// An encoded response body. Users never build it.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Encoding {
    pub(crate) content_type: Option<&'static str>,
    pub(crate) headers: Vec<(HeaderName, HeaderValue)>,
    pub(crate) body: Body,
    pub(crate) upgrade: Option<OnUpgrade>,
}

impl Encoding {
    /// A body sent with `content_type`.
    pub(crate) fn new(content_type: Option<&'static str>, body: Body) -> Self {
        Self {
            content_type,
            body,
            ..Self::default()
        }
    }
}

/// Why a response could not be encoded. Users never build it.
#[doc(hidden)]
#[derive(Debug)]
pub enum EncodeError {
    /// The body failed to encode: `500`.
    Failed(BoxError),
    /// A WebSocket was returned for a request that isn't a WebSocket
    /// handshake: `426`.
    UpgradeRequired,
}

/// The erased function that encodes a handed-over value.
pub(crate) type ResponseEncoder =
    fn(Box<dyn Any + Send>, &EncodeCx<'_>, bool) -> Result<Encoding, EncodeError>;

/// A response body: a value and its encoding.
///
/// Implemented for serializable types (JSON), [`Encoded`] bodies, [`Body`],
/// [`Sse`](crate::sse::Sse) and [`WebSocket`](crate::ws::WebSocket). Users
/// never implement it by hand.
#[doc(hidden)]
pub trait ResponseBody: 'static {
    /// What the handler returns for this body.
    type Value: Send + 'static;

    /// The body's runtime metadata.
    fn meta() -> BodyMeta;

    /// Encodes the handler's value.
    fn encode(value: Self::Value, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError>;
}

/// A body with no wrapper is JSON.
impl<T> ResponseBody for T
where
    T: Type + Serialize + Send + 'static,
{
    type Value = T;

    fn meta() -> BodyMeta {
        BodyMeta::new::<T>(
            Some(Schema::of::<T>()),
            &[codec::Json::MEDIA_TYPE],
            BodyKind::Encoded,
        )
    }

    fn encode(value: T, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        let body = codec::to_json(&value).map_err(EncodeError::Failed)?;
        Ok(Encoding::new(content_type(cx, 0), Body::from(body)))
    }
}

impl<C, T> ResponseBody for Encoded<C, T>
where
    C: EncodeSet<T>,
    T: Type + Send + 'static,
{
    type Value = T;

    fn meta() -> BodyMeta {
        BodyMeta::new::<T>(Some(Schema::of::<T>()), C::MEDIA, BodyKind::Encoded)
    }

    fn encode(value: T, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        let negotiated = C::MEDIA.len() > 1 && !cx.body.is_overridden();
        let index = if negotiated {
            codec::negotiate(cx.body.media(), cx.accept)
        } else {
            0
        };
        let body = C::encode(index, value).map_err(EncodeError::Failed)?;
        let mut encoding = Encoding::new(content_type(cx, index), Body::from(body));
        if negotiated {
            encoding
                .headers
                .push((header::VARY, HeaderValue::from_static("accept")));
        }
        Ok(encoding)
    }
}

/// A streamed response body.
impl ResponseBody for Body {
    type Value = Self;

    fn meta() -> BodyMeta {
        BodyMeta::new::<Self>(None, &[codec::Binary::MEDIA_TYPE], BodyKind::Stream)
    }

    fn encode(value: Self, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        Ok(Encoding::new(content_type(cx, 0), value))
    }
}

/// The content type of the body's media type at `index`.
pub(crate) fn content_type(cx: &EncodeCx<'_>, index: usize) -> Option<&'static str> {
    cx.body.media_at(index).map(MediaType::content_type)
}

fn encode_plain<B: ResponseBody>(
    value: Box<dyn Any + Send>,
    cx: &EncodeCx<'_>,
    with_body: bool,
) -> Result<Encoding, EncodeError> {
    let value = value
        .downcast::<B::Value>()
        .expect("the value's type matches its declaration");
    if with_body {
        B::encode(*value, cx)
    } else {
        Ok(Encoding::default())
    }
}

fn encode_with_headers<B, H>(
    value: Box<dyn Any + Send>,
    cx: &EncodeCx<'_>,
    with_body: bool,
) -> Result<Encoding, EncodeError>
where
    B: ResponseBody,
    H: Serialize + 'static,
{
    let WithHeaders(value, headers) = *value
        .downcast::<WithHeaders<B::Value, H>>()
        .expect("the value's type matches its declaration");
    let mut encoding = if with_body {
        B::encode(value, cx)?
    } else {
        Encoding::default()
    };
    for (name, value) in codec::header_pairs(&headers) {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            encoding.headers.push((name, value));
        }
    }
    Ok(encoding)
}

/// Turns a response's `H` parameter into the metadata that encodes it.
///
/// Implemented for [`NoHeaders`] and for any serializable headers type. Users
/// never implement it by hand.
#[doc(hidden)]
pub trait Attach {
    /// The runtime metadata of a response with this status and body.
    fn meta<B: ResponseBody>(status: StatusCode, body: BodyMeta) -> ResponseMeta;
}

impl Attach for NoHeaders {
    fn meta<B: ResponseBody>(status: StatusCode, body: BodyMeta) -> ResponseMeta {
        ResponseMeta {
            status,
            headers: None,
            static_headers: StaticHeaders::EMPTY,
            body,
            annotations: Annotations::EMPTY,
            handed_over: TypeId::of::<B::Value>(),
            encode: encode_plain::<B>,
            bodyless: false,
            bodyless_value: None,
        }
    }
}

impl<H> Attach for H
where
    H: Type + Serialize + Send + 'static,
{
    fn meta<B: ResponseBody>(status: StatusCode, body: BodyMeta) -> ResponseMeta {
        ResponseMeta {
            status,
            headers: Some(Schema::of::<H>()),
            static_headers: StaticHeaders::EMPTY,
            body,
            annotations: Annotations::EMPTY,
            handed_over: TypeId::of::<WithHeaders<B::Value, H>>(),
            encode: encode_with_headers::<B, H>,
            bodyless: false,
            bodyless_value: None,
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
    /// A declaration with no annotations.
    const EMPTY: Self;

    /// The runtime metadata, including this value's annotations.
    fn meta(&self) -> ResponseMeta;
}

impl<S, B, H> Declare for Response<S, B, H>
where
    B: ResponseBody,
    S: StatusFor<B::Value> + 'static,
    H: Attach + 'static,
{
    const EMPTY: Self = Self::new();

    fn meta(&self) -> ResponseMeta {
        let meta = H::meta::<B>(S::status(), B::meta().with_content_type(self.content_type));
        ResponseMeta {
            annotations: self.annotations,
            static_headers: self.headers,
            bodyless: self.bodyless,
            bodyless_value: self.bodyless_value,
            ..meta
        }
    }
}

/// Any status code. `response::Of<B>` takes it from `B: HttpStatus`.
pub type Of<B, H = NoHeaders> = Response<status::Of, B, H>;
/// `101 Switching Protocols`, for a [`WebSocket`](crate::ws::WebSocket).
pub type SwitchingProtocols<B, H = NoHeaders> = Response<status::Code<101>, B, H>;
/// `200 OK`.
pub type Ok<B = (), H = NoHeaders> = Response<status::Code<200>, B, H>;
/// `201 Created`.
pub type Created<B = (), H = NoHeaders> = Response<status::Code<201>, B, H>;
/// `202 Accepted`.
pub type Accepted<B = (), H = NoHeaders> = Response<status::Code<202>, B, H>;
/// `204 No Content`. The body is never sent.
pub type NoContent<B = (), H = NoHeaders> = Response<status::Code<204>, B, H>;
/// `206 Partial Content`.
pub type PartialContent<B = (), H = NoHeaders> = Response<status::Code<206>, B, H>;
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

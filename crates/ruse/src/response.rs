use std::{any::Any, fmt, marker::PhantomData};

use http::StatusCode;
use serde::{Serialize, Serializer};
use specta::{Type, Types, datatype::DataType};

use crate::{
    annotation::{Annotation, Annotations},
    body::{BodyMeta, HeaderEncoder, ResponseMeta, StaticHeaders},
};

/// Gives a response body type its default status code.
///
/// [`Response::of`](crate::Response::of) uses it. An endpoint can override the
/// status with one of the named constructors or with
/// [`Response::status`](crate::Response::status).
///
/// ```ignore
/// impl HttpStatus for UserNotFound {
///     const STATUS: StatusCode = StatusCode::NOT_FOUND;
/// }
/// ```
pub trait HttpStatus {
    /// The status used when the type is declared with `Response::of`.
    const STATUS: StatusCode;
}

/// A typed response declaration.
///
/// A `Response<A>` says "this endpoint can respond with an `A` body and this
/// status". It is metadata only: it is constructed in `const` endpoint
/// definitions and never sent itself.
///
/// The status comes from `A: HttpStatus` with [`Response::of`], from a named
/// constructor such as [`Response::ok`], or from an explicit
/// [`Response::status`].
pub struct Response<A = ()> {
    status: StatusCode,
    body: BodyMeta,
    headers: Option<BodyMeta>,
    static_headers: StaticHeaders,
    header_encoder: HeaderEncoder,
    annotations: Annotations,
    _marker: PhantomData<fn() -> A>,
}

fn no_headers(_: &(dyn Any + Send)) -> Vec<(String, String)> {
    Vec::new()
}

fn encode_headers<A, H>(value: &(dyn Any + Send)) -> Vec<(String, String)>
where
    A: 'static,
    H: Serialize + 'static,
{
    match value.downcast_ref::<WithHeaders<A, H>>() {
        Some(WithHeaders(_, headers)) => crate::codec::header_pairs(headers),
        None => Vec::new(),
    }
}

impl Response<()> {
    /// Declares a response whose status comes from `A: HttpStatus`.
    pub const fn of<A>() -> Response<A>
    where
        A: HttpStatus + Type + Serialize + 'static,
    {
        Response::status(A::STATUS)
    }

    /// Declares a `200 OK` response.
    pub const fn ok<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::OK)
    }

    /// Declares a `201 Created` response.
    pub const fn created<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::CREATED)
    }

    /// Declares a `202 Accepted` response.
    pub const fn accepted<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::ACCEPTED)
    }

    /// Declares a `204 No Content` response.
    pub const fn no_content<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::NO_CONTENT)
    }

    /// Declares a `400 Bad Request` response.
    pub const fn bad_request<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::BAD_REQUEST)
    }

    /// Declares a `401 Unauthorized` response.
    pub const fn unauthorized<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::UNAUTHORIZED)
    }

    /// Declares a `403 Forbidden` response.
    pub const fn forbidden<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::FORBIDDEN)
    }

    /// Declares a `404 Not Found` response.
    pub const fn not_found<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::NOT_FOUND)
    }

    /// Declares a `409 Conflict` response.
    pub const fn conflict<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::CONFLICT)
    }

    /// Declares a `422 Unprocessable Entity` response.
    pub const fn unprocessable<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::UNPROCESSABLE_ENTITY)
    }

    /// Declares a `500 Internal Server Error` response.
    pub const fn internal_error<A>() -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response::status(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// Declares a response with an explicit status code.
    pub const fn status<A>(status: StatusCode) -> Response<A>
    where
        A: Type + Serialize + 'static,
    {
        Response {
            status,
            body: BodyMeta::encodable::<A>(),
            headers: None,
            static_headers: StaticHeaders::EMPTY,
            header_encoder: no_headers,
            annotations: Annotations::EMPTY,
            _marker: PhantomData,
        }
    }

    /// Declares a response whose body is raw bytes.
    ///
    /// Unlike the JSON constructors, `bytes` sends the value exactly as
    /// `AsRef<[u8]>` returns it, with `content_type` as the response's
    /// `Content-Type`. `String` is usually the body type.
    ///
    /// Typed headers are not supported together with a byte body, because
    /// [`headers`](Self::headers) encodes the body as JSON.
    pub const fn bytes<A>(status: StatusCode, content_type: &'static str) -> Response<A>
    where
        A: Type + AsRef<[u8]> + 'static,
    {
        Response {
            status,
            body: BodyMeta::bytes::<A>(content_type),
            headers: None,
            static_headers: StaticHeaders::EMPTY,
            header_encoder: no_headers,
            annotations: Annotations::EMPTY,
            _marker: PhantomData,
        }
    }
}

impl<A> Response<A> {
    /// Requires typed response headers.
    ///
    /// The body type becomes [`WithHeaders<A, H>`], so the handler has to
    /// supply both values.
    pub const fn headers<H>(self) -> Response<WithHeaders<A, H>>
    where
        A: Type + Serialize + 'static,
        H: Type + Serialize + 'static,
    {
        Response {
            status: self.status,
            body: BodyMeta::encodable::<WithHeaders<A, H>>(),
            headers: Some(BodyMeta::of::<H>()),
            static_headers: self.static_headers,
            header_encoder: encode_headers::<A, H>,
            annotations: self.annotations,
            _marker: PhantomData,
        }
    }

    /// Adds a response header with a fixed value.
    ///
    /// The header is sent alongside any typed headers declared with
    /// [`headers`](Self::headers). Up to 16 fixed headers can be declared on
    /// one response.
    #[must_use]
    pub const fn header(self, name: &'static str, value: &'static str) -> Self {
        Self {
            status: self.status,
            body: self.body,
            headers: self.headers,
            static_headers: self.static_headers.push(name, value),
            header_encoder: self.header_encoder,
            annotations: self.annotations,
            _marker: PhantomData,
        }
    }

    /// Attaches an annotation to this response.
    #[must_use]
    pub const fn annotate(self, annotation: Annotation) -> Self {
        Self {
            status: self.status,
            body: self.body,
            headers: self.headers,
            static_headers: self.static_headers,
            header_encoder: self.header_encoder,
            annotations: self.annotations.push(annotation),
            _marker: PhantomData,
        }
    }

    /// The runtime metadata of this declaration.
    pub(crate) const fn meta(&self) -> ResponseMeta {
        ResponseMeta {
            status: self.status,
            headers: self.headers,
            static_headers: self.static_headers,
            body: self.body,
            annotations: self.annotations,
            header_encoder: self.header_encoder,
        }
    }
}

impl<A> Copy for Response<A> {}

impl<A> Clone for Response<A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<A> fmt::Debug for Response<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("body", &self.body)
            .field("headers", &self.headers)
            .field("static_headers", &self.static_headers)
            .field("header_encoder", &self.header_encoder)
            .field("annotations", &self.annotations)
            .finish()
    }
}

/// A body together with the typed headers that go with it.
///
/// This is what [`Response::headers`] turns a body type into. Encoders send
/// the body as usual and take the headers from the second field.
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

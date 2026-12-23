//! Response declarations.
//!
//! A response is declared by its type, [`Response<S, B, H>`](Response): the
//! status `S` (see [`crate::status`]), the body `B` and the typed headers
//! `H`. The body picks the encoding too:
//!
//! | Body                         | The handler returns           |
//! |------------------------------|-------------------------------|
//! | `T` or [`Json<T>`](crate::Json) | `T`, as JSON             |
//! | [`Form<T>`](crate::Form), `Xml<T>`, [`Text`](crate::Text) | `T` / a `String` |
//! | [`Bytes<T>`](crate::Bytes)  | anything `Into<bytes::Bytes>` |
//! | [`Accepts<T, (Json, Xml)>`](crate::Accepts) | `T`, negotiated by `Accept` |
//! | [`Representations<(Json<A>, Yaml<B>)>`](crate::Representations) | [`Two::A(a)`](crate::one_of::Two) or `Two::B(b)`; see [`Request::negotiated`](crate::Request::negotiated) |
//! | [`Body`]                     | a streamed body               |
//! | [`Sse<T, E>`](crate::sse::Sse) | a stream of events          |
//! | [`WebSocket<In, Out>`](crate::ws::WebSocket) | an upgrade    |
//!
//! The aliases in this module name the common statuses, so
//! `response::Created<User, Location>` is `Response<status::Code<201>, User, Location>`.
//! [`Of<B>`] takes the status from the body's
//! [`HttpStatus`](crate::HttpStatus) impl instead, which suits error types
//! that always go with one status.
//!
//! Endpoints list their declarations in the `Out` and `Err` type parameters
//! of [`Endpoint`](crate::Endpoint): one declaration alone, or several in a
//! tuple. A handler returns one of them with
//! [`Responses::new`](crate::Responses::new) or
//! [`Errors::new`](crate::Errors::new), which only accept a value a
//! declaration takes. A `Response` value carries metadata that doesn't change
//! the handler's types (annotations, fixed headers and the content type),
//! passed to the endpoint with
//! [`Endpoint::responses`](crate::Endpoint::responses) and
//! [`Endpoint::errors`](crate::Endpoint::errors).
//!
//! # Examples
//!
//! A `POST` that answers `201` with a typed `Location` header, or `422`
//! with an error whose status comes from its [`HttpStatus`](crate::HttpStatus)
//! impl:
//!
//! ```
//! use ruse::{Endpoint, Errors, HttpStatus, Json, Responses, Router, StatusCode, WithHeaders, response, Input};
//! use ruse::client::{Args, ClientError};
//! use serde::{Deserialize, Serialize};
//! use specta::Type;
//!
//! #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
//! struct CreateUser { name: String }
//!
//! #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
//! struct User { id: u32, name: String }
//!
//! /// Typed response headers: each field is one header.
//! #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
//! struct Location { location: String }
//!
//! #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
//! struct InvalidName { message: String }
//!
//! impl HttpStatus for InvalidName {
//!     const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
//! }
//!
//! const CREATE_USER: Endpoint<
//!     Input<(), (), (), Json<CreateUser>>,
//!     response::Created<User, Location>,
//!     response::Of<InvalidName>,
//! > = Endpoint::post("createUser", "/users");
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(CREATE_USER.handle(|req| async move {
//!     if req.payload.name.is_empty() {
//!         return Err(Errors::new(InvalidName { message: "name is required".into() }));
//!     }
//!     let user = User { id: 1, name: req.payload.name };
//!     let location = Location { location: "/users/1".into() };
//!     Ok(Responses::new(WithHeaders(user, location)))
//! }));
//!
//! let client = ruse::test::client(router);
//! let args = Args::new((), (), (), CreateUser { name: "Ferris".into() });
//! let created = CREATE_USER.call(&client, args).await.unwrap();
//! let WithHeaders(user, location) = created.take::<WithHeaders<User, Location>, _>().unwrap();
//! assert_eq!(user.name, "Ferris");
//! assert_eq!(location.location, "/users/1");
//!
//! let args = Args::new((), (), (), CreateUser { name: String::new() });
//! let Err(ClientError::Declared(errors)) = CREATE_USER.call(&client, args).await else {
//!     panic!("expected the declared 422");
//! };
//! assert!(errors.is::<InvalidName, _>());
//! # }
//! ```

use std::{
    any::{Any, TypeId},
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
};

use http::{HeaderName, HeaderValue, StatusCode, header};
use serde::{Deserialize, Serialize, Serializer};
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
/// `S` is the status (a [`status::Code<N>`](crate::status::Code),
/// [`status::Of`] or your own
/// [`Status`](crate::status::Status)), `B` the body and `H` the typed
/// headers, [`NoHeaders`] by default. The handler supplies the body's value
/// type (`B` for plain JSON, `T` for [`Json<T>`](crate::Json), and
/// [`WithStatus`] for a [`Tagged`] body), or
/// [`WithHeaders`] with that value when the declaration has headers. The
/// body type also picks the encoding; see the [module docs](self).
///
/// Most declarations use the aliases in this module, such as
/// [`response::Ok<User>`](Ok) or [`response::Of<UserNotFound>`](Of), rather
/// than naming `Response` directly.
///
/// The type is the declaration. A value carries annotations, fixed headers
/// and the content type, and its type is usually inferred from the endpoint,
/// so it is written `Response::new()`:
///
/// ```
/// use ruse::{Endpoint, Response, response, Input};
/// use ruse_openapi::OpenAPI;
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct CreateUser { name: String }
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct User { id: u32, name: String }
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct Queued { job_id: u32 }
///
/// type CreateUserApi = Endpoint<
///     Input<(), (), (), ruse::Json<CreateUser>>,
///     (response::Created<User>, response::Accepted<Queued>),
/// >;
///
/// // One value per declaration, in the same order as the `Out` tuple.
/// pub const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users")
///     .responses((
///         Response::new().annotate(OpenAPI::Description("The new user")),
///         Response::new(),
///     ));
/// ```
///
/// # Compile errors
///
/// - `Out` and `Err` list declarations, not bodies: `Endpoint<Input, User>`
///   fails with "`User` is not a response declaration". Write
///   `response::Ok<User>`.
/// - [`response::Of<B>`](Of) needs `B: HttpStatus`; see [`Of`].
/// - A handler that returns a value no declaration takes fails with "`T` is
///   not a declared response or error of this endpoint"; see
///   [`Contains`](crate::Contains).
///
/// Router validation, not the compiler, rejects two declarations with the same
/// status ([`DuplicateStatus`](crate::ValidationErrorKind::DuplicateStatus))
/// or the same handed-over type
/// ([`DuplicateBody`](crate::ValidationErrorKind::DuplicateBody)). To use the
/// same body value type at several statuses, declare [`Tagged`] declarations
/// instead; their values are [`WithStatus`].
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
    /// Creates a declaration with no annotations, fixed headers or content
    /// type override.
    ///
    /// The type parameters are usually inferred from the endpoint the value
    /// is passed to. [`Default`] does the same, but isn't `const`.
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
    ///
    /// Annotations are metadata for exporters such as
    /// [`ruse-openapi`](https://docs.rs/ruse-openapi), for example
    /// `OpenAPI::Description`. They don't change what is sent.
    ///
    /// ```
    /// use ruse::{Endpoint, Response, response, Input};
    /// use ruse_openapi::OpenAPI;
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct User { id: u32 }
    ///
    /// const GET_USER: Endpoint<Input, response::Ok<User>> = Endpoint::get("getUser", "/me")
    ///     .responses(Response::new().annotate(OpenAPI::Description("The signed-in user")));
    /// ```
    #[must_use]
    pub const fn annotate(self, annotation: Annotation) -> Self {
        Self {
            annotations: self.annotations.push(annotation),
            ..self
        }
    }

    /// Adds a response header with a fixed value.
    ///
    /// The header is sent alongside any typed headers and is documented with
    /// the response. Up to 16 fixed headers can be declared on one response.
    /// Use [`WithHeaders`] for values the handler decides, and
    /// [`ResponseExt::header`](crate::ResponseExt::header) for headers that
    /// aren't part of the declaration.
    ///
    /// # Panics
    ///
    /// Panics, during `const` evaluation when used in a `const`, if more than
    /// 16 fixed headers are added.
    ///
    /// An invalid header name or value isn't rejected here; router validation
    /// reports it as
    /// [`ValidationErrorKind::InvalidHeader`](crate::ValidationErrorKind::InvalidHeader).
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Response, Responses, Router, client::Args, response, Input};
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct User { id: u32 }
    ///
    /// const GET_USER: Endpoint<Input, response::Ok<User>> = Endpoint::get("getUser", "/me")
    ///     .responses(Response::new().header("cache-control", "no-store"));
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(GET_USER.handle(|_req| async { Ok(Responses::new(User { id: 1 })) }));
    /// let client = ruse::test::client(router);
    /// let (_, parts) = GET_USER.call_with_raw(&client, Args::default()).await.unwrap();
    /// assert_eq!(parts.headers["cache-control"], "no-store");
    /// # }
    /// ```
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
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Response, Responses, Router, Text, client::Args, response, Input};
    ///
    /// const EXPORT: Endpoint<Input, response::Ok<Text>> = Endpoint::get("exportUsers", "/users.csv")
    ///     .responses(Response::new().content_type("text/csv"));
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new()
    ///     .with(EXPORT.handle(|_req| async { Ok(Responses::new("id,name\n1,Ferris\n".to_owned())) }));
    /// let client = ruse::test::client(router);
    /// let response = EXPORT.call_raw(&client, Args::default()).await.unwrap();
    /// assert_eq!(response.headers()["content-type"], "text/csv");
    /// # }
    /// ```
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
    /// makes the status reachable through a union. The value is not encoded,
    /// but typed headers still are. Use it for an error that carries no
    /// information a client needs, such as
    /// [`errors::NotFound::no_content()`](crate::errors::NotFound::no_content).
    ///
    /// Requiring `B: Default` restricts it to bodies the client can recreate
    /// from nothing, such as a unit error type: a client decoding the response
    /// gets `B::default()` back. A declaration with typed headers needs
    /// `H: Default` too, so the client can rebuild
    /// `WithHeaders(B::default(), H::default())`.
    ///
    /// A `204` or `304` response must either have a `()` body or be marked
    /// with this method; validation rejects a body type that would otherwise
    /// be silently dropped
    /// ([`BodylessStatus`](crate::ValidationErrorKind::BodylessStatus)).
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Errors, Responses, Router, errors, response, Input};
    /// use ruse::client::{Args, ClientError};
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct UserPath { id: u32 }
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct User { id: u32 }
    ///
    /// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<errors::NotFound>> =
    ///     Endpoint::get("getUser", "/users/:id").errors(errors::NotFound::no_content());
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(GET_USER.handle(|_req| async {
    ///     Err(Errors::new(errors::NotFound))
    /// }));
    /// let client = ruse::test::client(router);
    ///
    /// // On the wire the response is only the status.
    /// let response = GET_USER.call_raw(&client, Args::new(UserPath { id: 0 }, (), (), ruse::NoPayload)).await.unwrap();
    /// assert_eq!(response.status(), 404);
    /// assert!(response.headers().get("content-type").is_none());
    ///
    /// // The client recreates the declared value.
    /// let result = GET_USER.call(&client, Args::new(UserPath { id: 0 }, (), (), ruse::NoPayload)).await;
    /// let Err(ClientError::Declared(error)) = result else { panic!("expected a 404") };
    /// assert!(error.is::<errors::NotFound, _>());
    /// # }
    /// ```
    ///
    /// # Compile errors
    ///
    /// A body that isn't [`Default`] can't be recreated, so this fails with
    /// "the trait bound `Body: Default` is not satisfied". Derive `Default`,
    /// or keep the body:
    ///
    /// ```compile_fail,E0277
    /// use ruse::{Response, response, Input};
    ///
    /// #[derive(serde::Serialize, specta::Type)]
    /// struct Body { value: String }
    ///
    /// const RESPONSE: response::Ok<Body> = Response::new().no_content();
    /// ```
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
///
/// A declaration without headers takes the bare body, never
/// `WithHeaders(body, NoHeaders)`:
///
/// ```compile_fail,E0308
/// use ruse::{NoHeaders, Responses, WithHeaders, response, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
///
/// let _ = Responses::<response::Ok<User>>::new(WithHeaders(User { id: 1 }, NoHeaders));
/// ```
#[derive(Clone, Copy, Debug)]
pub struct NoHeaders;

/// A body together with the typed headers that go with it.
///
/// A response declared with headers, such as `response::Created<User,
/// Location>`, takes this as its value. The body is encoded as usual and the
/// headers come from the second field: a flat struct whose serialized field
/// names are the header names (write them lowercase, using
/// `#[serde(rename = "x-request-id")]` where needed) and whose values are
/// strings, numbers or booleans. An `Option` field that is `None` sends no header.
///
/// The client decodes the same type back, so the headers type also derives
/// `Deserialize` when the endpoint is called through
/// [`ruse::client`](crate::client).
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Responses, Router, WithHeaders, client::Args, response, Input};
/// use serde::{Deserialize, Serialize};
/// use specta::Type;
///
/// #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
/// struct User { id: u32 }
///
/// #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
/// struct RateLimit {
///     #[serde(rename = "x-rate-limit-remaining")]
///     remaining: u32,
/// }
///
/// const GET_USER: Endpoint<Input, response::Ok<User, RateLimit>> = Endpoint::get("getUser", "/me");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(GET_USER.handle(|_req| async {
///     Ok(Responses::new(WithHeaders(User { id: 1 }, RateLimit { remaining: 9 })))
/// }));
/// let client = ruse::test::client(router);
///
/// let (responses, parts) = GET_USER.call_with_raw(&client, Args::default()).await.unwrap();
/// assert_eq!(parts.headers["x-rate-limit-remaining"], "9");
/// let WithHeaders(user, limit) = responses.take::<WithHeaders<User, RateLimit>, _>().unwrap();
/// assert_eq!((user.id, limit.remaining), (1, 9));
/// # }
/// ```
///
/// # Compile errors
///
/// A declaration with headers doesn't take the bare body. Returning
/// `Responses::new(user)` fails with "`User` is not a declared response or
/// error of this endpoint"; wrap it as `WithHeaders(user, headers)`.
///
/// ```compile_fail
/// # use ruse::{Responses, response, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct Location { location: String }
/// let _ = Responses::<response::Created<User, Location>>::new(User { id: 1 });
/// ```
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

/// A body tagged with its response status type.
///
/// A response set matches values by their handed-over type: a body's value
/// type, or `WithHeaders<value, H>` with typed headers. Without a tag,
/// two declarations with the same handed-over type make
/// [`Responses::new`](crate::Responses::new) ambiguous and fail validation
/// with [`DuplicateBody`](crate::ValidationErrorKind::DuplicateBody).
/// `WithStatus<S, B>` wraps that handed-over type, keeping `B` on the
/// wire and in the schema while giving each declared status a distinct Rust
/// type. Use the [`response::Tagged`](Tagged) alias to declare it, build it
/// with [`WithStatus::new`](Self::new) and
/// [`Responses::new`](crate::Responses::new) or
/// [`Errors::new`](crate::Errors::new), and read it back with
/// `take_tagged` (for declarations without typed headers) or by taking
/// [`WithStatus`].
///
/// The handler and client value wraps `B`'s value type: for a plain JSON
/// type `T` or [`Json<T>`](crate::Json) it is `WithStatus<S, T>`; for
/// the default [`Text`](crate::Text) (`Text<String>`) it is
/// `WithStatus<S, String>`, and `Text<T>` wraps `T`; for
/// [`Body`] it is `WithStatus<S, Body>`. With typed headers wrap that
/// value using [`WithHeaders`], for example `WithHeaders<WithStatus<S, T>, H>`
/// for `Tagged<S, Json<T>, H>`.
/// The wrapper delegates encoding, decoding and metadata to `B`, so the
/// wire body and schema are identical to `B`'s, and
/// [`BodyMeta::value_type`](crate::BodyMeta::value_type) reports the underlying
/// value type. The status type `S` is not encoded in the body; it must match
/// the enclosing declaration's status, which
/// [`response::Tagged`](Tagged) enforces.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Errors, Input, WithStatus, response, status};
/// use serde::{Deserialize, Serialize};
/// use specta::Type;
///
/// #[derive(Debug, PartialEq, Deserialize, Serialize, Type)]
/// struct Problem {
///     detail: String,
/// }
///
/// type Api = Endpoint<
///     Input,
///     response::Ok<()>,
///     (
///         response::Tagged<status::Code<400>, Problem>,
///         response::Tagged<status::Code<404>, Problem>,
///     ),
/// >;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = ruse::Router::new().with(Api::get("get", "/get").handle(|_req| async {
///     Err(Errors::new(WithStatus::<status::Code<404>, _>::new(Problem {
///         detail: "missing".into(),
///     })))
/// }));
/// let client = ruse::test::client(router);
/// let Err(ruse::client::ClientError::Declared(errors)) = Api::get("get", "/get")
///     .call(&client, ruse::client::Args::default())
///     .await
/// else {
///     panic!("expected the declared 404");
/// };
/// let body = errors.take_tagged::<status::Code<404>, Problem, _>().unwrap();
/// assert_eq!(body.detail, "missing");
/// # }
/// ```
///
/// The status tag must match the enclosing declaration's status:
///
/// ```compile_fail
/// use ruse::{Endpoint, Input, Response, WithStatus, status};
///
/// type Wrong = Response<status::Code<200>, WithStatus<status::Code<404>, String>>;
/// const BAD: Endpoint<Input, Wrong> = Endpoint::get("bad", "/bad");
/// ```
///
/// A nested tag must match too:
///
/// ```compile_fail
/// use ruse::{Endpoint, Input, WithStatus, response, status};
///
/// type Nested = response::Tagged<status::Code<200>, WithStatus<status::Code<404>, String>>;
/// const BAD: Endpoint<Input, Nested> = Endpoint::get("bad", "/bad");
/// ```
pub struct WithStatus<S, B> {
    /// The body value.
    pub body: B,
    status: PhantomData<fn() -> S>,
}

impl<S, B> WithStatus<S, B> {
    /// Tags `body` with status `S`.
    pub const fn new(body: B) -> Self {
        Self {
            body,
            status: PhantomData,
        }
    }

    /// Returns the body, dropping the status tag.
    pub fn into_inner(self) -> B {
        self.body
    }
}

impl<S, B: Clone> Clone for WithStatus<S, B> {
    fn clone(&self) -> Self {
        Self::new(self.body.clone())
    }
}

impl<S, B: Copy> Copy for WithStatus<S, B> {}

impl<S, B: fmt::Debug> fmt::Debug for WithStatus<S, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WithStatus")
            .field("body", &self.body)
            .finish()
    }
}

impl<S, B: PartialEq> PartialEq for WithStatus<S, B> {
    fn eq(&self, other: &Self) -> bool {
        self.body == other.body
    }
}

impl<S, B: Eq> Eq for WithStatus<S, B> {}

impl<S, B: Hash> Hash for WithStatus<S, B> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.body.hash(state);
    }
}

impl<S, B: Default> Default for WithStatus<S, B> {
    fn default() -> Self {
        Self::new(B::default())
    }
}

impl<S, B: crate::HttpStatus> crate::HttpStatus for WithStatus<S, B> {
    const STATUS: StatusCode = B::STATUS;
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
    pub(crate) body: &'a BodyMeta,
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
    #[allow(clippy::box_collection)]
    pub(crate) headers: Option<Box<Vec<(HeaderName, HeaderValue)>>>,
    pub(crate) body: Body,
    pub(crate) upgrade: Option<Box<OnUpgrade>>,
}

impl Encoding {
    /// A body sent with `content_type`.
    #[inline(always)]
    pub(crate) fn new(content_type: Option<&'static str>, body: Body) -> Self {
        Self {
            content_type,
            body,
            ..Self::default()
        }
    }

    /// Adds a response header to the encoding.
    #[inline(always)]
    pub(crate) fn push_header(&mut self, name: HeaderName, value: HeaderValue) {
        self.headers
            .get_or_insert_with(|| Box::new(Vec::new()))
            .push((name, value));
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

/// A handed-over response value, either inline in an `Option` behind a
/// reference, or boxed by the erased union fallback.
pub(crate) enum ResponseInput<'a> {
    Inline(&'a mut dyn Any),
    Boxed(Box<dyn Any + Send>),
}

/// The erased function that encodes a handed-over value.
pub(crate) type ResponseEncoder =
    fn(ResponseInput<'_>, &EncodeCx<'_>, bool) -> Result<Encoding, EncodeError>;

/// A response body: a value and its encoding.
///
/// Implemented for serializable types (JSON), [`Encoded`] bodies, [`Body`],
/// [`Sse`](crate::sse::Sse) and [`WebSocket`](crate::ws::WebSocket). Users
/// never implement it by hand.
#[doc(hidden)]
pub trait ResponseBody: 'static {
    /// What the handler returns for this body.
    type Value: Send + 'static;

    /// The status tag of this body, if it is wrapped by [`WithStatus`]. Users
    /// never implement it by hand.
    #[doc(hidden)]
    type StatusTag: 'static;

    /// The body's runtime metadata.
    fn meta() -> BodyMeta;

    /// Encodes the handler's value.
    fn encode(value: Self::Value, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError>;

    /// Builds the value when the wire body is the unit body `()`.
    #[doc(hidden)]
    fn unit() -> Option<Self::Value> {
        let unit: Box<dyn Any> = Box::new(());
        unit.downcast::<Self::Value>().ok().map(|value| *value)
    }
}

/// A response body that is not tagged with a status. Users never name it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Untagged;

/// A response body tagged with status `S`. Users never name it.
#[doc(hidden)]
pub struct TaggedStatus<S>(PhantomData<fn() -> S>);

impl<S> fmt::Debug for TaggedStatus<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaggedStatus").finish()
    }
}

/// A response body's status tag matches its declaration's status.
///
/// Implemented for untagged bodies at any status and for [`WithStatus`] only
/// at its own status. Users never name it.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the response body is tagged with a different status than its declaration",
    label = "status mismatch",
    note = "use `response::Tagged<S, B>` so the body tag matches the declaration's status"
)]
pub trait MatchesStatus<S> {}

impl<S> MatchesStatus<S> for Untagged {}
impl<S> MatchesStatus<S> for TaggedStatus<S> {}

/// A body with no wrapper is JSON.
impl<T> ResponseBody for T
where
    T: Type + Serialize + Send + 'static,
{
    type Value = T;
    type StatusTag = Untagged;

    fn meta() -> BodyMeta {
        BodyMeta::new::<T>(
            Some(Schema::of::<T>()),
            &[codec::Json::MEDIA_TYPE],
            BodyKind::Encoded,
        )
    }

    #[inline]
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
    type StatusTag = Untagged;

    fn meta() -> BodyMeta {
        BodyMeta::new::<T>(Some(Schema::of::<T>()), C::MEDIA, BodyKind::Encoded)
    }

    #[inline]
    fn encode(value: T, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        let negotiated = C::MEDIA.len() > 1 && !cx.body.is_overridden_ref();
        let index = if negotiated {
            codec::negotiate(cx.body.media_ref(), cx.accept)
        } else {
            0
        };
        let body = C::encode(index, value).map_err(EncodeError::Failed)?;
        let mut encoding = Encoding::new(content_type(cx, index), Body::from(body));
        if negotiated {
            encoding.push_header(header::VARY, HeaderValue::from_static("accept"));
        }
        Ok(encoding)
    }
}

/// A streamed response body.
impl ResponseBody for Body {
    type Value = Self;
    type StatusTag = Untagged;

    fn meta() -> BodyMeta {
        BodyMeta::new::<Self>(None, &[codec::Binary::MEDIA_TYPE], BodyKind::Stream)
    }

    #[inline(always)]
    fn encode(value: Self, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        Ok(Encoding::new(content_type(cx, 0), value))
    }
}

impl<S: 'static, B: ResponseBody> ResponseBody for WithStatus<S, B>
where
    <B as ResponseBody>::StatusTag: MatchesStatus<S>,
{
    type Value = WithStatus<S, B::Value>;
    type StatusTag = TaggedStatus<S>;

    fn meta() -> BodyMeta {
        B::meta()
    }

    #[inline]
    fn encode(value: Self::Value, cx: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
        B::encode(value.body, cx)
    }

    fn unit() -> Option<Self::Value> {
        B::unit().map(WithStatus::new)
    }
}

/// The content type of the body's media type at `index`.
#[inline(always)]
pub(crate) fn content_type(cx: &EncodeCx<'_>, index: usize) -> Option<&'static str> {
    if index == 0 {
        cx.body.first_content_type()
    } else {
        cx.body.media_at(index).map(MediaType::content_type)
    }
}

#[inline]
fn take_inline<T: 'static>(slot: &mut dyn Any) -> T {
    slot.downcast_mut::<Option<T>>()
        .unwrap_or_else(|| panic!("the inline response slot has the declared type"))
        .take()
        .unwrap_or_else(|| panic!("the inline response slot still holds a value"))
}

#[inline]
fn take_boxed<T: 'static>(value: Box<dyn Any + Send>) -> T {
    *value
        .downcast::<T>()
        .unwrap_or_else(|_| panic!("the value's type matches its declaration"))
}

#[inline]
fn encode_plain<B: ResponseBody>(
    value: ResponseInput<'_>,
    cx: &EncodeCx<'_>,
    with_body: bool,
) -> Result<Encoding, EncodeError> {
    let value = match value {
        ResponseInput::Inline(slot) => take_inline::<B::Value>(slot),
        ResponseInput::Boxed(value) => take_boxed::<B::Value>(value),
    };
    if with_body {
        B::encode(value, cx)
    } else {
        Ok(Encoding::default())
    }
}

#[inline]
fn encode_with_headers<B, H>(
    value: ResponseInput<'_>,
    cx: &EncodeCx<'_>,
    with_body: bool,
) -> Result<Encoding, EncodeError>
where
    B: ResponseBody,
    H: Serialize + 'static,
{
    let value = match value {
        ResponseInput::Inline(slot) => take_inline::<WithHeaders<B::Value, H>>(slot),
        ResponseInput::Boxed(value) => take_boxed::<WithHeaders<B::Value, H>>(value),
    };
    let WithHeaders(value, headers) = value;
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
            encoding.push_header(name, value);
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
    /// The value the handler hands over for this header declaration.
    type Handed<B: ResponseBody>: Send + 'static;

    /// The runtime metadata of a response with this status and body.
    fn meta<B: ResponseBody>(status: StatusCode, body: BodyMeta) -> ResponseMeta;
}

impl Attach for NoHeaders {
    type Handed<B: ResponseBody> = B::Value;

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
    type Handed<B: ResponseBody> = WithHeaders<B::Value, H>;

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
    /// The value the handler hands over for this declaration.
    type Handed: Send + 'static;

    /// A declaration with no annotations.
    const EMPTY: Self;

    /// The runtime metadata, including this value's annotations.
    fn meta(&self) -> ResponseMeta;
}

impl<S, B, H> Declare for Response<S, B, H>
where
    B: ResponseBody,
    <B as ResponseBody>::StatusTag: MatchesStatus<S>,
    S: StatusFor<B::Value> + 'static,
    H: Attach + 'static,
{
    type Handed = <H as Attach>::Handed<B>;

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
///
/// Implement [`HttpStatus`](crate::HttpStatus) on a type that always goes
/// with the same status, usually an error, so endpoints don't repeat it. The
/// predefined [`errors`](crate::errors) types implement it.
///
/// ```
/// use ruse::{Endpoint, HttpStatus, StatusCode, response, Input};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
///
/// #[derive(serde::Serialize, specta::Type)]
/// struct UserNotFound { id: u32 }
///
/// impl HttpStatus for UserNotFound {
///     const STATUS: StatusCode = StatusCode::NOT_FOUND;
/// }
///
/// // Sent with `404`, from `UserNotFound`'s `HttpStatus` impl.
/// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
///     Endpoint::get("getUser", "/users/:id");
/// ```
///
/// # Compile errors
///
/// A body without an `HttpStatus` impl fails with "`Of` doesn't give a
/// status to a `User` response". Implement `HttpStatus`, or name the status
/// with an alias such as `response::NotFound<User>`:
///
/// ```compile_fail,E0277
/// # use ruse::{Endpoint, response, Input};
/// #[derive(serde::Serialize, specta::Type)]
/// struct User { id: u32 }
///
/// const GET_USER: Endpoint<Input, response::Of<User>> = Endpoint::get("getUser", "/users");
/// ```
pub type Of<B, H = NoHeaders> = Response<status::Of, B, H>;
/// A response whose body is tagged with its status type.
///
/// This lets the same body type `B` be declared at more than one status in
/// an endpoint's response set: `Tagged<Code<400>, Problem>` and
/// `Tagged<Code<409>, Problem>` hand over distinct value types while both
/// encode and document as `Problem`.
///
/// `B` is the normal body type position, such as a plain JSON type,
/// [`Json<T>`](crate::Json), [`Text`](crate::Text), [`Bytes`](crate::Bytes)
/// or [`Body`]. Build the handler value with [`WithStatus::new`](WithStatus::new)
/// and [`Responses::new`](crate::Responses::new) or
/// [`Errors::new`](crate::Errors::new), wrapping `B`'s value type (for example
/// `T` for `Json<T>`). Name the status when several tagged declarations
/// share a value type, e.g. `WithStatus::<Code<202>, _>::new(value)`; with
/// typed headers wrap it as
/// `WithHeaders(WithStatus::<Code<201>, _>::new(value), headers)`.
/// Read it back with `take_tagged` for a declaration without typed headers,
/// or take `WithHeaders<WithStatus<S, T>, H>` for a body like `Json<T>`
/// when `H` is not [`NoHeaders`].
///
/// The status tag must match the declaration's status; a mismatched
/// `Response<Code<200>, WithStatus<Code<404>, _>>` doesn't compile.
pub type Tagged<S, B, H = NoHeaders> = Response<S, WithStatus<S, B>, H>;
/// `101 Switching Protocols`, for a [`WebSocket`](crate::ws::WebSocket).
pub type SwitchingProtocols<B, H = NoHeaders> = Response<status::Code<101>, B, H>;
/// `200 OK`.
pub type Ok<B = (), H = NoHeaders> = Response<status::Code<200>, B, H>;
/// `201 Created`.
pub type Created<B = (), H = NoHeaders> = Response<status::Code<201>, B, H>;
/// `202 Accepted`.
pub type Accepted<B = (), H = NoHeaders> = Response<status::Code<202>, B, H>;
/// `204 No Content`. The body is never sent.
///
/// A body other than `()` needs [`Response::no_content`]; otherwise router
/// validation fails with
/// [`BodylessStatus`](crate::ValidationErrorKind::BodylessStatus). An
/// endpoint with no `Out` at all also answers `204`, with
/// [`Responses::empty`](crate::Responses::empty).
pub type NoContent<B = (), H = NoHeaders> = Response<status::Code<204>, B, H>;
/// `206 Partial Content`.
pub type PartialContent<B = (), H = NoHeaders> = Response<status::Code<206>, B, H>;
/// `304 Not Modified`. The body is never sent.
///
/// As with [`NoContent`], a body other than `()` needs
/// [`Response::no_content`].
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
/// `301 Moved Permanently`.
pub type MovedPermanently<B = (), H = NoHeaders> = Response<status::Code<301>, B, H>;
/// `302 Found`.
pub type Found<B = (), H = NoHeaders> = Response<status::Code<302>, B, H>;
/// `303 See Other`.
pub type SeeOther<B = (), H = NoHeaders> = Response<status::Code<303>, B, H>;
/// `307 Temporary Redirect`.
pub type TemporaryRedirect<B = (), H = NoHeaders> = Response<status::Code<307>, B, H>;
/// `308 Permanent Redirect`.
pub type PermanentRedirect<B = (), H = NoHeaders> = Response<status::Code<308>, B, H>;
/// `405 Method Not Allowed`.
pub type MethodNotAllowed<B = (), H = NoHeaders> = Response<status::Code<405>, B, H>;
/// `410 Gone`.
pub type Gone<B = (), H = NoHeaders> = Response<status::Code<410>, B, H>;
/// `413 Payload Too Large`.
pub type PayloadTooLarge<B = (), H = NoHeaders> = Response<status::Code<413>, B, H>;
/// `415 Unsupported Media Type`.
pub type UnsupportedMediaType<B = (), H = NoHeaders> = Response<status::Code<415>, B, H>;
/// `429 Too Many Requests`.
pub type TooManyRequests<B = (), H = NoHeaders> = Response<status::Code<429>, B, H>;
/// `502 Bad Gateway`.
pub type BadGateway<B = (), H = NoHeaders> = Response<status::Code<502>, B, H>;
/// `503 Service Unavailable`.
pub type ServiceUnavailable<B = (), H = NoHeaders> = Response<status::Code<503>, B, H>;
/// `504 Gateway Timeout`.
pub type GatewayTimeout<B = (), H = NoHeaders> = Response<status::Code<504>, B, H>;

/// The standard `Location` response header.
///
/// The field is named `location`, so it is sent and decoded as the
/// `Location` header. Use it with a redirect status in
/// [`response::Redirect`](Redirect), or with any other status that carries
/// a `Location` header.
///
/// [`Responses::redirect`](crate::Responses::redirect) and
/// [`Errors::redirect`](crate::Errors::redirect) only exist for a single
/// declaration whose status implements
/// [`RedirectStatus`](crate::status::RedirectStatus), so they cannot build a
/// non-redirect status. [`response::redirect`](redirect) only constructs the
/// value; [`Responses::new`](crate::Responses::new) and
/// [`Errors::new`](crate::Errors::new) still check it against the endpoint's
/// declared response set.
///
/// # Examples
///
/// ```
/// use ruse::{response, Endpoint, Input, Responses, Router, StatusCode};
///
/// const NEXT: Endpoint<Input, response::Redirect> = Endpoint::get("next", "/next");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(NEXT.handle(|_req| async {
///     Ok(Responses::redirect("/dashboard"))
/// }));
/// let response = router
///     .handle(http::Request::get("/next").body(ruse::Body::empty()).unwrap())
///     .await;
/// assert_eq!(response.status(), StatusCode::SEE_OTHER);
/// assert_eq!(response.headers()["location"], "/dashboard");
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Location {
    /// The URL to redirect to.
    pub location: String,
}

impl Location {
    /// Builds a `Location` header value.
    pub fn new(location: impl Into<String>) -> Self {
        Self {
            location: location.into(),
        }
    }
}

impl From<&str> for Location {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for Location {
    fn from(value: String) -> Self {
        Self { location: value }
    }
}

/// A redirect response with a typed [`Location`] header.
///
/// `STATUS` defaults to `303 See Other`, the redirect that turns a
/// `POST` into a `GET`. Name another redirect status, such as
/// `Redirect<302>` or `Found<(), Location>`, when the endpoint needs
/// it.
///
/// The body is `()`, so the response has no body or content type. For a
/// single untagged redirect declaration, return it with
/// [`Responses::redirect`](crate::Responses::redirect) or
/// [`Errors::redirect`](crate::Errors::redirect). In a tuple of several
/// declarations, return [`response::redirect`](redirect) with
/// [`Responses::new`](crate::Responses::new) or
/// [`Errors::new`](crate::Errors::new); that still checks the value
/// against the declared response set.
///
/// For a tagged redirect declaration (`Tagged<S, (), Location>`), build
/// its value as
/// `WithHeaders(WithStatus::<S, _>::new(()), Location::new(url))` and pass
/// it to `Responses::new` or `Errors::new`.
///
/// Only redirect statuses implement
/// [`RedirectStatus`](crate::status::RedirectStatus), so
/// [`Responses::redirect`](crate::Responses::redirect) and
/// [`Errors::redirect`](crate::Errors::redirect) reject a declaration such as
/// `Redirect<200>`. Every untagged redirect declaration has the same handed
/// value, `WithHeaders<(), Location>`, so a response set can contain only one
/// untagged redirect; use [`Tagged`] with `()` and [`Location`] to include
/// several redirect statuses in one set.
///
/// # Examples
///
/// ```
/// use ruse::{response, Endpoint, Responses, Router, client::Args, Input};
///
/// const NEXT: Endpoint<Input, response::Redirect> = Endpoint::get("next", "/next");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(NEXT.handle(|_req| async {
///     Ok(Responses::redirect("/dashboard"))
/// }));
/// let client = ruse::test::client(router);
/// let response = NEXT.call_raw(&client, Args::default()).await.unwrap();
/// assert_eq!(response.status(), 303);
/// assert_eq!(response.headers()["location"], "/dashboard");
/// # }
/// ```
pub type Redirect<const STATUS: u16 = 303> = Response<status::Code<STATUS>, (), Location>;

/// Builds the value a redirect declaration takes.
///
/// The value has a `()` body and a [`Location`] header. [`Responses::new`](crate::Responses::new)
/// and [`Errors::new`](crate::Errors::new) only accept it when the endpoint
/// declares a matching response, so the declaration still chooses the status
/// and a non-declared value is a compile error. Prefer
/// [`Responses::redirect`](crate::Responses::redirect) for a single untagged
/// redirect declaration; this value helper is for a redirect inside a tuple
/// or merged response set. It constructs a `Location` value for any
/// declared status; pairing it with a non-redirect declaration is still a
/// valid declaration but not a redirect. A tagged redirect declaration
/// (`Tagged<S, (), Location>`) takes
/// `WithHeaders(WithStatus::<S, _>::new(()), Location::new(url))` instead.
///
/// # Examples
///
/// ```
/// use ruse::{response, Input, Responses};
///
/// type Out = (response::Redirect, response::Ok<String>);
/// let response: Responses<Out> = Responses::new(response::redirect("/next"));
/// # let _ = response;
/// ```
pub fn redirect(location: impl Into<String>) -> WithHeaders<(), Location> {
    WithHeaders((), Location::new(location))
}

/// `500 Internal Server Error`.
pub type InternalServerError<B = (), H = NoHeaders> = Response<status::Code<500>, B, H>;

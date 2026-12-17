//! Typed unions over an endpoint's declared responses and errors.
//!
//! [`Responses<L>`] and [`Errors<L>`] only accept values that one of the
//! declarations in the tuple `L` takes. The check is the [`Contains`] trait,
//! implemented for each tuple position in the generated `tuples.rs` file.
//!
//! Both unions also carry extra headers that no declaration describes, added
//! with [`ResponseExt`], and either can hold a raw `http::Response` that
//! bypasses the schema with [`Responses::raw`] and [`Errors::raw`].
//!
//! A handler builds them; a client gets them back from
//! [`Endpoint::call`](crate::Endpoint::call) and reads the value with
//! `get`, `is` or `take`.

mod merge;
mod tuples;

pub use merge::Merge;

use std::{any::Any, fmt, future::Future, marker::PhantomData};

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};
use serde::Serialize;

use crate::{
    Result,
    body::Body,
    cookie::Cookie,
    encoded::Encoded,
    meta::ResponseMeta,
    response::{Declare, Response, WithHeaders},
};

/// The declaration at position `I` in the tuple `Self` takes values of type
/// `T`.
///
/// `Response<S, B>` takes `B`, so `response::Ok<User>` takes `User`.
/// `Response<S, B, H>` with headers takes `WithHeaders<B, H>`.
///
/// The implementations live in the generated `tuples.rs` file, two per
/// position (without and with headers) for tuples up to 16 elements. Each
/// matches the `Response` at its position directly, so checking a value
/// never has to resolve an associated type. `I` exists to make a type
/// declared twice ambiguous, not to identify the position at runtime.
///
/// `I` is a type rather than a number so a [`Merge`] of two sets can point
/// into either side: [`At<N>`] is position `N` of a tuple, and [`Left`] and
/// [`Right`] wrap an index into a merge's first or second set. It's always
/// inferred, so write `_`: `errors.take::<NotFound, _>()`.
///
/// Every method that accepts or reads a value, such as [`Responses::new`],
/// [`Errors::take`] and [`Declared::declared`], requires it. Users never
/// implement it by hand.
///
/// # Compile errors
///
/// A value no declaration takes fails with "`Other` is not a declared
/// response or error of this endpoint". Declare it, or return one of the
/// declared types:
///
/// ```compile_fail
/// # use ruse::{Responses, response};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// #[derive(serde::Serialize, specta::Type)]
/// struct Other;
///
/// let _ = Responses::<response::Ok<User>>::new(Other);
/// ```
///
/// A body type declared twice, such as `(response::Ok<User>,
/// response::Created<User>)`, makes the value ambiguous: "type annotations
/// needed … cannot infer type of the type parameter `I`". The status can't
/// be told apart from the value, so declare a distinct type for each status
/// (router validation also rejects this as
/// [`DuplicateBody`](crate::ValidationErrorKind::DuplicateBody)):
///
/// ```compile_fail,E0283
/// # use ruse::{Responses, response};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// type Out = (response::Ok<User>, response::Created<User>);
///
/// let _ = Responses::<Out>::new(User { id: 1 });
/// ```
#[diagnostic::on_unimplemented(
    message = "`{T}` is not a declared response or error of this endpoint",
    label = "not declared",
    note = "a response declared with headers takes `WithHeaders(body, headers)`"
)]
pub trait Contains<T, I> {}

/// The index of position `N` in a tuple of declarations. See [`Contains`].
#[derive(Debug)]
pub struct At<const N: usize>(());

/// An index `I` into a [`Merge`]'s first set. See [`Contains`].
pub struct Left<I>(PhantomData<fn() -> I>);

/// An index `I` into a [`Merge`]'s second set. See [`Contains`].
pub struct Right<I>(PhantomData<fn() -> I>);

impl<I> fmt::Debug for Left<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Left")
    }
}

impl<I> fmt::Debug for Right<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Right")
    }
}

/// A tuple of `Response` declarations.
///
/// The endpoint stores a value of the tuple, whose elements carry each
/// declaration's annotations. Implemented by the generated tuple file. Users
/// never implement it by hand.
#[doc(hidden)]
pub trait ResponseSet: Copy + 'static {
    /// The tuple with no annotations on any declaration.
    const EMPTY: Self;

    /// The runtime metadata of each declaration, in declaration order.
    fn metas(&self) -> Vec<ResponseMeta>;

    /// This set followed by `rest`; the unit set is the identity.
    #[doc(hidden)]
    /// This set followed by rest when this set is non-empty, otherwise rest.
    #[doc(hidden)]
    type WithRight<Rest: ResponseSet>: ResponseSet;

    /// Appends rest after this set, skipping an empty set on either side.
    #[doc(hidden)]
    fn append<Rest: ResponseSet>(self, rest: Rest) -> Self::WithRight<Rest>;

    /// left followed by this set, skipping an empty set on either side.
    #[doc(hidden)]
    type Joined<Left: ResponseSet>: ResponseSet;

    /// Joins left before this set, skipping an empty set on either side.
    #[doc(hidden)]
    fn joined_with<Left: ResponseSet>(self, left: Left) -> Self::Joined<Left>;
}

impl ResponseSet for () {
    const EMPTY: Self = ();

    fn metas(&self) -> Vec<ResponseMeta> {
        Vec::new()
    }

    type WithRight<Rest: ResponseSet> = Rest;

    fn append<Rest: ResponseSet>(self, rest: Rest) -> Rest {
        rest
    }

    type Joined<Left: ResponseSet> = Left;

    fn joined_with<Left: ResponseSet>(self, left: Left) -> Left {
        left
    }
}

// A single declaration doesn't need a one-element tuple, so
// `response::Ok<User>` works where `(response::Ok<User>,)` does. A
// `Response` is never a tuple, so these don't overlap the tuple impls.

impl<S, B, H> ResponseSet for Response<S, B, H>
where
    Self: Declare,
{
    const EMPTY: Self = <Self as Declare>::EMPTY;

    fn metas(&self) -> Vec<ResponseMeta> {
        vec![self.meta()]
    }

    type WithRight<Rest: ResponseSet> = Merge<Self, Rest>;

    fn append<Rest: ResponseSet>(self, rest: Rest) -> Self::WithRight<Rest> {
        Merge(self, rest)
    }

    type Joined<Left: ResponseSet> = <Left as ResponseSet>::WithRight<Self>;

    fn joined_with<Left: ResponseSet>(self, left: Left) -> Self::Joined<Left> {
        left.append(self)
    }
}

#[diagnostic::do_not_recommend]
impl<S, B> Contains<B, At<0>> for Response<S, B> {}

#[diagnostic::do_not_recommend]
impl<S, B, H: Serialize> Contains<WithHeaders<B, H>, At<0>> for Response<S, B, H> {}

#[diagnostic::do_not_recommend]
impl<S, C, B> Contains<B, At<0>> for Response<S, Encoded<C, B>> {}

#[diagnostic::do_not_recommend]
impl<S, C, B, H: Serialize> Contains<WithHeaders<B, H>, At<0>> for Response<S, Encoded<C, B>, H> {}

/// What [`DecodeResponses::decode`] returns: the declared value, or the body
/// back when no declaration matched.
#[doc(hidden)]
pub type DecodeOutput = (Option<Result<Box<dyn Any + Send>, String>>, Body);

/// Decodes a response into the value one of its declarations takes.
///
/// The client uses it to turn an HTTP response back into
/// [`Responses`] or [`Errors`]. Only declarations whose bodies can be
/// decoded implement it; a streaming or WebSocket body fails to compile
/// here, and raw responses are read with
/// [`Endpoint::call_raw`](crate::Endpoint::call_raw).
///
/// Implemented for a single [`Response`] and for each tuple length in the
/// generated `tuples.rs`. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the client can't decode the endpoint's responses",
    label = "not decodable",
    note = "streams, `Sse` and `WebSocket` responses are read with `Endpoint::call_raw`"
)]
pub trait DecodeResponses {
    /// Decodes the response with `status` into a boxed declaration value.
    ///
    /// `None` means no declaration has that status, and `body` is returned
    /// undecoded so the caller can try another union or report it.
    fn decode(
        &self,
        status: StatusCode,
        headers: &HeaderMap,
        body: Body,
    ) -> impl Future<Output = DecodeOutput> + Send;
}

/// A raw `http::Response` returned by a handler.
///
/// It bypasses the declared status, body and headers: the encoder sends it
/// as it is, apart from the extra headers added with [`ResponseExt`].
pub(crate) struct RawResponse(pub(crate) HttpResponse<Body>);

/// A union's value and the extra headers that go with it.
pub(crate) struct ResponseParts {
    /// The declared value, or a [`RawResponse`].
    pub(crate) value: ruse_inline::InlineAny,
    /// Headers added with [`ResponseExt`].
    pub(crate) headers: ExtraHeaders,
}

/// Headers added to a response that no declaration describes.
///
/// They are appended after the declaration's fixed and typed headers, so a
/// response can carry several `Set-Cookie` values.
#[derive(Debug, Default)]
pub(crate) struct ExtraHeaders(
    #[allow(clippy::box_collection)] Option<Box<Vec<(HeaderName, HeaderValue)>>>,
);

impl ExtraHeaders {
    /// No extra headers.
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self(None)
    }

    /// Appends `name: value`.
    #[inline]
    pub(crate) fn push(&mut self, name: HeaderName, value: HeaderValue) {
        self.0
            .get_or_insert_with(|| Box::new(Vec::new()))
            .push((name, value));
    }

    /// Whether there are no extra headers.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Appends every header to `headers`, in insertion order.
    #[inline]
    pub(crate) fn append_to(&self, headers: &mut HeaderMap) {
        if let Some(extra) = &self.0 {
            for (name, value) in extra.iter() {
                headers.append(name.clone(), value.clone());
            }
        }
    }
}

/// A successful response whose value one of the endpoint's declarations takes.
///
/// `L` is the endpoint's `Out`: one declaration or a tuple of them. A
/// handler returns `Ok(Responses::new(value))` in its
/// [`Reply`](crate::Reply), and the value's type picks the declaration, so
/// its status, encoding and headers. A client gets the same type back from
/// [`Endpoint::call`](crate::Endpoint::call).
///
/// A value is stored boxed; the encoder finds its declaration by `TypeId`.
/// A raw response bypasses that lookup, and extra headers can be added with
/// [`ResponseExt`].
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Path, ReplyOf, RequestOf, Responses, Router, client::Args, response};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct JobPath { id: u32 }
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Job { id: u32 }
///
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Pending { retry_after: u32 }
///
/// type GetJobApi = Endpoint<Path<JobPath>, (response::Ok<Job>, response::Accepted<Pending>)>;
/// const GET_JOB: GetJobApi = Endpoint::get("getJob", "/jobs/:id");
///
/// async fn get_job(req: RequestOf<GetJobApi>) -> ReplyOf<GetJobApi> {
///     if req.path.id == 0 {
///         return Ok(Responses::new(Pending { retry_after: 5 })); // 202
///     }
///     Ok(Responses::new(Job { id: req.path.id })) // 200
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let client = ruse::test::client(Router::new().with(GET_JOB.handle(get_job)));
///
/// let responses = GET_JOB.call(&client, Args::new(JobPath { id: 0 }, (), (), ruse::NoPayload)).await.unwrap();
/// assert!(responses.is::<Pending, _>());
/// assert_eq!(responses.get::<Job, _>(), None);
/// assert_eq!(responses.take::<Pending, _>().unwrap(), Pending { retry_after: 5 });
/// # }
/// ```
pub struct Responses<L> {
    parts: ResponseParts,
    _marker: PhantomData<fn() -> L>,
}

impl<L> Responses<L> {
    /// Wraps a declared response value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile; see [`Contains`]. A
    /// declaration with typed headers takes
    /// [`WithHeaders(body, headers)`](crate::WithHeaders), not the bare body.
    #[inline]
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::new(value),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// A raw response the schema doesn't describe.
    ///
    /// The encoder sends `response` unchanged, apart from the extra headers
    /// added with [`ResponseExt`]. Use it for a redirect, a proxy response or
    /// any other response whose shape isn't one of the endpoint's
    /// declarations. `OpenAPI` still documents only the declarations, and a
    /// typed client that gets a status no declaration covers returns
    /// [`ClientError::Unexpected`](crate::client::ClientError::Unexpected);
    /// read it with [`Endpoint::call_raw`](crate::Endpoint::call_raw).
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Responses, Router, client::Args};
    ///
    /// const OLD_DOCS: Endpoint = Endpoint::get("oldDocs", "/docs/v1");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(OLD_DOCS.handle(|_req| async {
    ///     let redirect = http::Response::builder()
    ///         .status(http::StatusCode::PERMANENT_REDIRECT)
    ///         .header(http::header::LOCATION, "/docs/v2")
    ///         .body(Body::empty())
    ///         .unwrap();
    ///     Ok(Responses::raw(redirect))
    /// }));
    /// let client = ruse::test::client(router);
    ///
    /// let response = OLD_DOCS.call_raw(&client, Args::default()).await.unwrap();
    /// assert_eq!(response.status(), 308);
    /// assert_eq!(response.headers()["location"], "/docs/v2");
    /// # }
    /// ```
    #[inline]
    pub fn raw(response: HttpResponse<Body>) -> Self {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::new(RawResponse(response)),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// The boxed value and extra headers.
    #[inline]
    pub(crate) fn into_parts(self) -> ResponseParts {
        self.parts
    }

    /// Wraps a value that was already boxed by a client decode.
    pub(crate) fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::from_boxed(value),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// Reads the declaration value of type `T`.
    ///
    /// Exactly one declaration in `L` must take `T`, so asking for a type
    /// that isn't declared fails to compile. The value is `None` when this
    /// response is one of the other declarations, or a raw response.
    ///
    /// `I` is always inferred: write `responses.get::<User, _>()`.
    #[inline]
    pub fn get<T: 'static, I>(&self) -> Option<&T>
    where
        L: Contains<T, I>,
    {
        self.parts.value.downcast_ref::<T>()
    }

    /// Whether this response is the declaration value of type `T`.
    ///
    /// Exactly one declaration in `L` must take `T`. Write
    /// `responses.is::<User, _>()`.
    #[inline]
    pub fn is<T: 'static, I>(&self) -> bool
    where
        L: Contains<T, I>,
    {
        self.parts.value.is::<T>()
    }

    /// Takes the declaration value of type `T`.
    ///
    /// Exactly one declaration in `L` must take `T`. The response itself
    /// comes back in the error when it is one of the other declarations, so it
    /// can still be read or returned. Extra headers added with
    /// [`ResponseExt`] are kept in that case and dropped on success.
    ///
    /// Chain `take` calls to handle each declaration in turn:
    ///
    /// ```
    /// use ruse::{Responses, response};
    /// # #[derive(serde::Serialize, specta::Type)]
    /// # struct Job { id: u32 }
    /// # #[derive(serde::Serialize, specta::Type)]
    /// # struct Pending { retry_after: u32 }
    ///
    /// let responses: Responses<(response::Ok<Job>, response::Accepted<Pending>)> =
    ///     Responses::new(Pending { retry_after: 5 });
    ///
    /// let message = match responses.take::<Job, _>() {
    ///     Ok(job) => format!("job {}", job.id),
    ///     Err(responses) => match responses.take::<Pending, _>() {
    ///         Ok(pending) => format!("retry in {}s", pending.retry_after),
    ///         Err(_) => unreachable!("every declaration was tried"),
    ///     },
    /// };
    /// assert_eq!(message, "retry in 5s");
    /// ```
    #[inline]
    pub fn take<T: 'static, I>(self) -> Result<T, Self>
    where
        L: Contains<T, I>,
    {
        let ResponseParts { value, headers } = self.parts;
        match value.downcast::<T>() {
            Ok(value) => Ok(value),
            Err(value) => Err(Self {
                parts: ResponseParts { value, headers },
                _marker: PhantomData,
            }),
        }
    }
}

impl Responses<()> {
    /// An empty response for an endpoint with no declared success bodies.
    ///
    /// An endpoint whose `Out` is `()` answers `204 No Content` with no
    /// body. Endpoints that declare responses use [`new`](Self::new) instead.
    ///
    /// ```
    /// use ruse::{Endpoint, Path, Responses, Router, client::Args};
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct UserPath { id: u32 }
    ///
    /// const DELETE_USER: Endpoint<Path<UserPath>> = Endpoint::delete("deleteUser", "/users/:id");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(DELETE_USER.handle(|_req| async { Ok(Responses::empty()) }));
    /// let client = ruse::test::client(router);
    /// let args = Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload);
    /// let response = DELETE_USER.call_raw(&client, args).await.unwrap();
    /// assert_eq!(response.status(), 204);
    /// # }
    /// ```
    #[inline]
    pub fn empty() -> Self {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::new(()),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }
}

impl<L> fmt::Debug for Responses<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Responses").finish_non_exhaustive()
    }
}

/// An error response whose value one of the endpoint's error declarations takes.
///
/// `L` is the endpoint's `Err`, merged with its middleware's errors by
/// [`ReplyOf`](crate::ReplyOf). A handler returns
/// `Err(Errors::new(error))`, or converts a `Result` with
/// [`Declared::declared`] so `?` works. A client gets it back inside
/// [`ClientError::Declared`](crate::client::ClientError::Declared).
///
/// A value is stored boxed; the encoder finds its declaration by `TypeId`.
/// A raw response bypasses that lookup, and extra headers can be added with
/// [`ResponseExt`].
///
/// `Errors<()>` has no declarations, so it can't be built with
/// [`new`](Self::new); it is the default error of [`Result`](crate::Result).
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Errors, HttpStatus, Path, Responses, Router, StatusCode, response};
/// use ruse::client::{Args, ClientError};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
///
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UserNotFound { id: u32 }
///
/// impl HttpStatus for UserNotFound {
///     const STATUS: StatusCode = StatusCode::NOT_FOUND;
/// }
///
/// const GET_USER: Endpoint<Path<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
///     Endpoint::get("getUser", "/users/:id");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(GET_USER.handle(|req| async move {
///     Err(Errors::new(UserNotFound { id: req.path.id }))
/// }));
/// let client = ruse::test::client(router);
///
/// let args = Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload);
/// match GET_USER.call(&client, args).await {
///     Err(ClientError::Declared(errors)) => {
///         assert_eq!(errors.take::<UserNotFound, _>().unwrap(), UserNotFound { id: 7 });
///     }
///     other => panic!("expected a 404, got {other:?}"),
/// }
/// # }
/// ```
pub struct Errors<L> {
    parts: ResponseParts,
    _marker: PhantomData<fn() -> L>,
}

impl<L> Errors<L> {
    /// Wraps a declared error value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile with "`T` is not a
    /// declared response or error of this endpoint"; see [`Contains`].
    #[inline]
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::new(value),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// A raw response the schema doesn't describe.
    ///
    /// Works like [`Responses::raw`], for the endpoint's errors. It is the
    /// way to send an error response that isn't declared, at the cost of the
    /// client seeing it as
    /// [`ClientError::Unexpected`](crate::client::ClientError::Unexpected).
    #[inline]
    pub fn raw(response: HttpResponse<Body>) -> Self {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::new(RawResponse(response)),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// The boxed value and extra headers.
    #[inline]
    pub(crate) fn into_parts(self) -> ResponseParts {
        self.parts
    }

    /// Wraps a value that was already boxed by a client decode.
    pub(crate) fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        Self {
            parts: ResponseParts {
                value: ruse_inline::InlineAny::from_boxed(value),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// Reads the declared error value of type `T`.
    ///
    /// Exactly one declaration in `L` must take `T`, so asking for a type
    /// that isn't declared fails to compile. The value is `None` when this
    /// error is one of the other declarations, or a raw response.
    ///
    /// `I` is always inferred: write `errors.get::<UserNotFound, _>()`.
    #[inline]
    pub fn get<T: 'static, I>(&self) -> Option<&T>
    where
        L: Contains<T, I>,
    {
        self.parts.value.downcast_ref::<T>()
    }

    /// Whether this error is the declared value of type `T`.
    ///
    /// Exactly one declaration in `L` must take `T`. Write
    /// `errors.is::<UserNotFound, _>()`.
    #[inline]
    pub fn is<T: 'static, I>(&self) -> bool
    where
        L: Contains<T, I>,
    {
        self.parts.value.is::<T>()
    }

    /// Takes the declared error value of type `T`.
    ///
    /// Exactly one declaration in `L` must take `T`. The error itself comes
    /// back in the error when it is one of the other declarations, so it can
    /// still be read or returned. See [`Responses::take`] for chaining.
    #[inline]
    pub fn take<T: 'static, I>(self) -> Result<T, Self>
    where
        L: Contains<T, I>,
    {
        let ResponseParts { value, headers } = self.parts;
        match value.downcast::<T>() {
            Ok(value) => Ok(value),
            Err(value) => Err(Self {
                parts: ResponseParts { value, headers },
                _marker: PhantomData,
            }),
        }
    }
}

impl<L> fmt::Debug for Errors<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Errors").finish_non_exhaustive()
    }
}

/// Converts a [`Result`]'s error into [`Errors<L>`] so `?` works in handlers.
///
/// Implemented for every `Result<T, E>`. The error type `E` must be one of
/// the endpoint's declared errors; otherwise the call fails to compile, as
/// with [`Errors::new`].
///
/// ```
/// use ruse::{Declared, Endpoint, HttpStatus, Path, ReplyOf, RequestOf, Responses, StatusCode, response};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct UserNotFound { id: u32 }
/// # impl HttpStatus for UserNotFound {
/// #     const STATUS: StatusCode = StatusCode::NOT_FOUND;
/// # }
///
/// type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>, response::Of<UserNotFound>>;
///
/// fn find_user(id: u32) -> Result<User, UserNotFound> {
///     if id == 0 { Err(UserNotFound { id }) } else { Ok(User { id }) }
/// }
///
/// async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
///     let user = find_user(req.path.id).declared()?;
///     Ok(Responses::new(user))
/// }
/// # const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");
/// # let _ = GET_USER.handle(get_user);
/// ```
pub trait Declared {
    /// The successful value.
    type Output;
    /// The plain error type.
    type Error: Send + 'static;

    /// Converts the error into the endpoint's declared error union.
    ///
    /// `L` and `I` are inferred from the handler's return type.
    fn declared<L, I>(self) -> Result<Self::Output, Errors<L>>
    where
        L: Contains<Self::Error, I>;
}

impl<T, E> Declared for Result<T, E>
where
    E: Send + 'static,
{
    type Output = T;
    type Error = E;

    fn declared<L, I>(self) -> Result<T, Errors<L>>
    where
        L: Contains<E, I>,
    {
        match self {
            Ok(value) => Ok(value),
            Err(error) => Err(Errors::new(error)),
        }
    }
}

/// Adds headers to a response that its declaration doesn't describe.
///
/// Implemented for [`Responses`] and [`Errors`]. The headers are appended
/// after the declaration's fixed and typed headers, and they also apply to a
/// raw response. Each call adds another header, so several `Set-Cookie`
/// values can be sent.
///
/// Use it for headers that vary per request and aren't worth documenting,
/// such as cookies or caching hints. Headers that are part of the API
/// contract belong in the declaration, as typed headers
/// ([`WithHeaders`](crate::WithHeaders)) or fixed ones
/// ([`Response::header`](crate::Response::header)), so they reach the
/// `OpenAPI` document and the client.
///
/// # Examples
///
/// ```
/// use http::{HeaderValue, header};
/// use ruse::{Cookie, Endpoint, ResponseExt, Responses, Router, client::Args, response};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
///
/// const SIGN_IN: Endpoint<(), response::Ok<User>> = Endpoint::post("signIn", "/session");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(SIGN_IN.handle(|_req| async {
///     Ok(Responses::new(User { id: 1 })
///         .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
///         .set_cookie(Cookie::new("session", "abc").http_only(true))
///         .set_cookie(Cookie::new("theme", "dark")))
/// }));
/// let client = ruse::test::client(router);
///
/// let (_, parts) = SIGN_IN.call_with_raw(&client, Args::default()).await.unwrap();
/// assert_eq!(parts.headers["cache-control"], "no-store");
/// let cookies: Vec<_> = parts.headers.get_all("set-cookie").iter().collect();
/// assert_eq!(cookies, ["session=abc; HttpOnly", "theme=dark"]);
/// # }
/// ```
pub trait ResponseExt: Sized {
    /// Appends a header.
    ///
    /// Earlier values for the same name are kept, so the response can carry
    /// the header several times.
    #[must_use]
    fn header(self, name: HeaderName, value: HeaderValue) -> Self;

    /// Appends a `Set-Cookie` header built from `cookie`.
    ///
    /// The same as `self.header(SET_COOKIE, cookie.to_header_value())`; see
    /// [`Cookie::to_header_value`].
    #[must_use]
    fn set_cookie(self, cookie: Cookie) -> Self;
}

macro_rules! impl_response_ext {
    ($union:ident) => {
        impl<L> ResponseExt for $union<L> {
            fn header(mut self, name: HeaderName, value: HeaderValue) -> Self {
                self.parts.headers.push(name, value);
                self
            }

            fn set_cookie(self, cookie: Cookie) -> Self {
                self.header(header::SET_COOKIE, cookie.to_header_value())
            }
        }
    };
}

impl_response_ext!(Responses);
impl_response_ext!(Errors);

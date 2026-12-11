//! Typed unions over an endpoint's declared responses and errors.
//!
//! [`Responses<L>`] and [`Errors<L>`] only accept values that one of the
//! declarations in the tuple `L` takes. The check is the [`Contains`] trait,
//! implemented for each tuple position in the generated `tuples.rs` file.
//!
//! Both unions also carry extra headers that no declaration describes, added
//! with [`ResponseExt`], and either can hold a raw `http::Response` that
//! bypasses the schema with [`Responses::raw`] and [`Errors::raw`].

mod tuples;

use std::{any::Any, fmt, marker::PhantomData};

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, header};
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
#[diagnostic::on_unimplemented(
    message = "`{T}` is not a declared response or error of this endpoint",
    label = "not declared",
    note = "a response declared with headers takes `WithHeaders(body, headers)`"
)]
pub trait Contains<T, const I: usize> {}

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
}

impl ResponseSet for () {
    const EMPTY: Self = ();

    fn metas(&self) -> Vec<ResponseMeta> {
        Vec::new()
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
}

#[diagnostic::do_not_recommend]
impl<S, B> Contains<B, 0> for Response<S, B> {}

#[diagnostic::do_not_recommend]
impl<S, B, H: Serialize> Contains<WithHeaders<B, H>, 0> for Response<S, B, H> {}

#[diagnostic::do_not_recommend]
impl<S, C, B> Contains<B, 0> for Response<S, Encoded<C, B>> {}

#[diagnostic::do_not_recommend]
impl<S, C, B, H: Serialize> Contains<WithHeaders<B, H>, 0> for Response<S, Encoded<C, B>, H> {}

/// A raw `http::Response` returned by a handler.
///
/// It bypasses the declared status, body and headers: the encoder sends it
/// as it is, apart from the extra headers added with [`ResponseExt`].
pub(crate) struct RawResponse(pub(crate) HttpResponse<Body>);

/// A union's value and the extra headers that go with it.
pub(crate) struct ResponseParts {
    /// The declared value, or a boxed [`RawResponse`].
    pub(crate) value: Box<dyn Any + Send>,
    /// Headers added with [`ResponseExt`].
    pub(crate) headers: ExtraHeaders,
}

/// Headers added to a response that no declaration describes.
///
/// They are appended after the declaration's fixed and typed headers, so a
/// response can carry several `Set-Cookie` values.
#[derive(Debug, Default)]
pub(crate) struct ExtraHeaders(Vec<(HeaderName, HeaderValue)>);

impl ExtraHeaders {
    /// No extra headers.
    pub(crate) const fn empty() -> Self {
        Self(Vec::new())
    }

    /// Appends `name: value`.
    pub(crate) fn push(&mut self, name: HeaderName, value: HeaderValue) {
        self.0.push((name, value));
    }

    /// Appends every header to `headers`, in insertion order.
    pub(crate) fn append_to(&self, headers: &mut HeaderMap) {
        for (name, value) in &self.0 {
            headers.append(name.clone(), value.clone());
        }
    }
}

/// A successful response whose value one of the endpoint's declarations takes.
///
/// A value is stored boxed; the encoder finds its declaration by `TypeId`.
/// A raw response bypasses that lookup, and extra headers can be added with
/// [`ResponseExt`].
pub struct Responses<L> {
    parts: ResponseParts,
    _marker: PhantomData<fn() -> L>,
}

impl<L> Responses<L> {
    /// Wraps a declared response value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile.
    pub fn new<T, const I: usize>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self {
            parts: ResponseParts {
                value: Box::new(value),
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
    /// declarations. `OpenAPI` still documents only the declarations.
    pub fn raw(response: HttpResponse<Body>) -> Self {
        Self {
            parts: ResponseParts {
                value: Box::new(RawResponse(response)),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// The boxed value and extra headers.
    pub(crate) fn into_parts(self) -> ResponseParts {
        self.parts
    }
}

impl Responses<()> {
    /// An empty response for an endpoint with no declared success bodies.
    pub fn empty() -> Self {
        Self {
            parts: ResponseParts {
                value: Box::new(()),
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
/// A value is stored boxed; the encoder finds its declaration by `TypeId`.
/// A raw response bypasses that lookup, and extra headers can be added with
/// [`ResponseExt`].
pub struct Errors<L> {
    parts: ResponseParts,
    _marker: PhantomData<fn() -> L>,
}

impl<L> Errors<L> {
    /// Wraps a declared error value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile.
    pub fn new<T, const I: usize>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self {
            parts: ResponseParts {
                value: Box::new(value),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// A raw response the schema doesn't describe.
    ///
    /// Works like [`Responses::raw`], for the endpoint's errors.
    pub fn raw(response: HttpResponse<Body>) -> Self {
        Self {
            parts: ResponseParts {
                value: Box::new(RawResponse(response)),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// The boxed value and extra headers.
    pub(crate) fn into_parts(self) -> ResponseParts {
        self.parts
    }
}

impl<L> fmt::Debug for Errors<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Errors").finish_non_exhaustive()
    }
}

/// Converts a [`Result`]'s error into [`Errors<L>`] so `?` works in handlers.
///
/// ```ignore
/// let user = find_user(req.path.id).declared()?;
/// ```
pub trait Declared {
    /// The successful value.
    type Output;
    /// The plain error type.
    type Error: Send + 'static;

    /// Converts the error into the endpoint's declared error union.
    fn declared<L, const I: usize>(self) -> Result<Self::Output, Errors<L>>
    where
        L: Contains<Self::Error, I>;
}

impl<T, E> Declared for Result<T, E>
where
    E: Send + 'static,
{
    type Output = T;
    type Error = E;

    fn declared<L, const I: usize>(self) -> Result<T, Errors<L>>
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
/// ```ignore
/// Ok(Responses::new(user)
///     .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
///     .set_cookie(Cookie::new("session", token).http_only(true)))
/// ```
pub trait ResponseExt: Sized {
    /// Appends a header.
    #[must_use]
    fn header(self, name: HeaderName, value: HeaderValue) -> Self;

    /// Appends a `Set-Cookie` header.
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

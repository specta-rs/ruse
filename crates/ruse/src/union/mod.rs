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

use std::{
    any::{Any, TypeId},
    fmt,
    future::Future,
    marker::PhantomData,
};

use http::{HeaderMap, HeaderName, HeaderValue, Response as HttpResponse, StatusCode, header};

use crate::{
    Result,
    body::Body,
    cookie::Cookie,
    meta::ResponseMeta,
    representations::Represented,
    response::{Declare, Location, Response, WithHeaders, WithStatus},
};

/// The declaration at position `I` in the tuple `Self` takes values of type
/// `T`.
///
/// `Response<S, B>` hands over the body's value type: `B` for plain
/// JSON, `T` for `Json<T>`, and `WithStatus<S, T>` for a
/// [`Tagged`](crate::response::Tagged) body. `Response<S, B, H>` with
/// headers hands over `WithHeaders<value, H>`.
///
/// The implementations live in `tuples.rs`, one per position for tuples up
/// to 16 elements, matching the value against the declaration's
/// [`Declare::Handed`](crate::response::Declare) type. `I` exists to make a
/// type declared twice ambiguous, not to identify the position at runtime.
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
/// # use ruse::{Responses, response, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// #[derive(serde::Serialize, specta::Type)]
/// struct Other;
///
/// let _ = Responses::<response::Ok<User>>::new(Other);
/// ```
///
/// The same handed-over type declared twice, such as `(response::Ok<User>,
/// response::Created<User>)`, makes the value ambiguous: "type annotations
/// needed … cannot infer type of the type parameter `I`". A declaration's
/// handed-over type is the body's value type (or `WithHeaders<value, H>`
/// with typed headers); different body declarations such as `Ok<Json<User>>`
/// and `Created<User>` still hand over the same `User`. Use
/// [`response::Tagged`](crate::response::Tagged) to distinguish statuses:
/// `Tagged<Code<200>, User>` and `Tagged<Code<201>, User>` hand over
/// distinct types. Without a tag, router validation rejects the duplicate as
/// [`DuplicateBody`](crate::ValidationErrorKind::DuplicateBody):
///
/// ```compile_fail,E0283
/// # use ruse::{Responses, response, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// type Out = (response::Ok<User>, response::Created<User>);
///
/// let _ = Responses::<Out>::new(User { id: 1 });
/// ```
#[diagnostic::on_unimplemented(
    message = "`{T}` is not a declared response or error of this endpoint",
    label = "not declared",
    note = "a response declared with headers takes `WithHeaders(body, headers)`; a Tagged body takes `WithStatus::<Status, _>::new(body)`"
)]
pub trait Contains<T, I> {
    #[doc(hidden)]
    fn store(value: T) -> <Self as ResponseStorage>::Storage
    where
        T: Send + 'static,
        Self: ResponseStorage,
    {
        <Self as ResponseStorage>::from_boxed(Box::new(value))
    }
}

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
pub trait ResponseSet: Copy + 'static + ResponseStorage {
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

impl ResponseStorage for () {
    type Storage = Option<Box<HttpResponse<Body>>>;

    fn raw(response: HttpResponse<Body>) -> Self::Storage {
        Some(Box::new(response))
    }

    fn from_boxed(_: Box<dyn Any + Send>) -> Self::Storage {
        None
    }

    fn encode(
        storage: Self::Storage,
        _: &[ResponseMeta],
        _: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body> {
        match storage {
            Some(raw) => *raw,
            None => crate::handler::status_response(fallback),
        }
    }

    fn get<T: 'static, I>(_: &Self::Storage) -> Option<&T>
    where
        Self: Contains<T, I>,
    {
        unreachable!("the empty response set has no values")
    }

    fn take<T: 'static, I>(_: Self::Storage) -> Result<T, Self::Storage>
    where
        Self: Contains<T, I>,
    {
        unreachable!("the empty response set has no values")
    }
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

impl<S, B, H> ResponseStorage for Response<S, B, H>
where
    Self: Declare,
{
    type Storage = SingleResponse<<Self as Declare>::Handed>;

    fn raw(response: HttpResponse<Body>) -> Self::Storage {
        SingleResponse::Raw(Box::new(response))
    }

    fn from_boxed(value: Box<dyn Any + Send>) -> Self::Storage {
        let value = value
            .downcast::<<Self as Declare>::Handed>()
            .unwrap_or_else(|_| panic!("the decoded value matches the single declaration"));
        SingleResponse::Value(Some(*value))
    }

    fn encode(
        storage: Self::Storage,
        metas: &[ResponseMeta],
        negotiation: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body> {
        match storage {
            SingleResponse::Raw(raw) => *raw,
            SingleResponse::Value(mut slot) => match metas.first() {
                Some(meta) => crate::handler::encode_meta(
                    meta,
                    crate::response::ResponseInput::Inline(&mut slot),
                    negotiation,
                ),
                None => crate::handler::status_response(fallback),
            },
        }
    }

    fn get<T: 'static, I>(storage: &Self::Storage) -> Option<&T>
    where
        Self: Contains<T, I>,
    {
        match storage {
            SingleResponse::Value(Some(value)) => (value as &dyn Any).downcast_ref::<T>(),
            SingleResponse::Value(None) | SingleResponse::Raw(_) => None,
        }
    }

    fn take<T: 'static, I>(storage: Self::Storage) -> Result<T, Self::Storage>
    where
        Self: Contains<T, I>,
    {
        match storage {
            SingleResponse::Value(Some(value)) => {
                let boxed: Box<dyn Any + Send> = Box::new(value);
                match boxed.downcast::<T>() {
                    Ok(value) => Ok(*value),
                    Err(boxed) => {
                        let value = boxed
                            .downcast::<<Self as Declare>::Handed>()
                            .unwrap_or_else(|_| panic!("the stored value matches the declaration"));
                        Err(SingleResponse::Value(Some(*value)))
                    }
                }
            }
            other => Err(other),
        }
    }
}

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

macro_rules! tuple_response_storage {
    ($(($($name:ident),+)),+ $(,)?) => {
        $(
            impl<$($name: Declare),+> ResponseStorage for ($($name,)+) {
                type Storage = ErasedResponse;

                fn raw(response: HttpResponse<Body>) -> Self::Storage {
                    ErasedResponse::raw(response)
                }

                fn from_boxed(value: Box<dyn Any + Send>) -> Self::Storage {
                    ErasedResponse::from_boxed(value)
                }

                fn encode(
                    storage: Self::Storage,
                    metas: &[ResponseMeta],
                    negotiation: Option<&crate::handler::Negotiation>,
                    fallback: StatusCode,
                ) -> HttpResponse<Body> {
                    ErasedResponse::encode(storage, metas, negotiation, fallback)
                }

                fn get<T: 'static, I>(storage: &Self::Storage) -> Option<&T>
                where
                    Self: Contains<T, I>,
                {
                    ErasedResponse::get(storage)
                }

                fn take<T: 'static, I>(storage: Self::Storage) -> Result<T, Self::Storage>
                where
                    Self: Contains<T, I>,
                {
                    ErasedResponse::take(storage)
                }
            }

        )+
    };
}

tuple_response_storage!(
    (A0),
    (A0, A1, A2),
    (A0, A1, A2, A3),
    (A0, A1, A2, A3, A4),
    (A0, A1, A2, A3, A4, A5),
    (A0, A1, A2, A3, A4, A5, A6),
    (A0, A1, A2, A3, A4, A5, A6, A7),
    (A0, A1, A2, A3, A4, A5, A6, A7, A8),
    (A0, A1, A2, A3, A4, A5, A6, A7, A8, A9),
    (A0, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10),
    (A0, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11),
    (A0, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12),
    (A0, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13),
    (
        A0, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14
    ),
    (
        A0, A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15
    )
);

impl<A: ResponseSet, B: ResponseSet> ResponseStorage for Merge<A, B> {
    type Storage = ErasedResponse;

    fn raw(response: HttpResponse<Body>) -> Self::Storage {
        ErasedResponse::raw(response)
    }

    fn from_boxed(value: Box<dyn Any + Send>) -> Self::Storage {
        ErasedResponse::from_boxed(value)
    }

    fn encode(
        storage: Self::Storage,
        metas: &[ResponseMeta],
        negotiation: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body> {
        ErasedResponse::encode(storage, metas, negotiation, fallback)
    }

    fn get<T: 'static, I>(storage: &Self::Storage) -> Option<&T>
    where
        Self: Contains<T, I>,
    {
        ErasedResponse::get(storage)
    }

    fn take<T: 'static, I>(storage: Self::Storage) -> Result<T, Self::Storage>
    where
        Self: Contains<T, I>,
    {
        ErasedResponse::take(storage)
    }
}

/// A two-declaration response union stored inline.
#[doc(hidden)]
pub enum TupleResponse<T0 = (), T1 = ()> {
    #[doc(hidden)]
    V0(Option<T0>),
    #[doc(hidden)]
    V1(Option<T1>),
    #[doc(hidden)]
    Raw(Box<HttpResponse<Body>>),
}

impl<T0, T1> fmt::Debug for TupleResponse<T0, T1> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TupleResponse").finish_non_exhaustive()
    }
}

#[inline]
fn encode_slot<T: Send + 'static>(
    mut slot: Option<T>,
    metas: &[ResponseMeta],
    negotiation: Option<&crate::handler::Negotiation>,
    fallback: StatusCode,
) -> HttpResponse<Body> {
    let Some(meta) = metas
        .iter()
        .find(|meta| meta.handed_over == TypeId::of::<T>())
    else {
        return crate::handler::status_response(fallback);
    };
    crate::handler::encode_meta(
        meta,
        crate::response::ResponseInput::Inline(&mut slot),
        negotiation,
    )
}

#[inline]
fn slot_ref<T: 'static, U: 'static>(slot: Option<&U>) -> Option<&T> {
    slot.and_then(|value| (value as &dyn Any).downcast_ref::<T>())
}

#[inline]
fn take_slot<T: 'static, U: Send + 'static>(slot: Option<U>) -> Result<T, Option<U>> {
    match slot {
        Some(value) => {
            let boxed: Box<dyn Any + Send> = Box::new(value);
            match boxed.downcast::<T>() {
                Ok(value) => Ok(*value),
                Err(boxed) => {
                    let value = boxed
                        .downcast::<U>()
                        .unwrap_or_else(|_| panic!("the stored value matches the declaration"));
                    Err(Some(*value))
                }
            }
        }
        None => Err(None),
    }
}

impl<T0: Send + 'static, T1: Send + 'static> TupleResponse<T0, T1> {
    fn raw(response: HttpResponse<Body>) -> Self {
        Self::Raw(Box::new(response))
    }

    fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        let type_id = value.as_ref().type_id();
        if type_id == TypeId::of::<T0>() {
            return Self::V0(Some(
                *value
                    .downcast::<T0>()
                    .unwrap_or_else(|_| unreachable!("the type id matched T0")),
            ));
        }
        if type_id == TypeId::of::<T1>() {
            return Self::V1(Some(
                *value
                    .downcast::<T1>()
                    .unwrap_or_else(|_| unreachable!("the type id matched T1")),
            ));
        }
        panic!("the decoded value matches a tuple declaration");
    }

    fn encode(
        self,
        metas: &[ResponseMeta],
        negotiation: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body> {
        match self {
            Self::V0(slot) => encode_slot(slot, metas, negotiation, fallback),
            Self::V1(slot) => encode_slot(slot, metas, negotiation, fallback),
            Self::Raw(raw) => *raw,
        }
    }

    fn get<T: 'static>(&self) -> Option<&T> {
        match self {
            Self::V0(slot) => slot_ref(slot.as_ref()),
            Self::V1(slot) => slot_ref(slot.as_ref()),
            Self::Raw(_) => None,
        }
    }

    fn take<T: 'static>(self) -> Result<T, Self> {
        match self {
            Self::V0(slot) => match take_slot::<T, T0>(slot) {
                Ok(value) => Ok(value),
                Err(slot) => Err(Self::V0(slot)),
            },
            Self::V1(slot) => match take_slot::<T, T1>(slot) {
                Ok(value) => Ok(value),
                Err(slot) => Err(Self::V1(slot)),
            },
            Self::Raw(raw) => Err(Self::Raw(raw)),
        }
    }
}

impl<A0: Declare, A1: Declare> ResponseStorage for (A0, A1) {
    type Storage = TupleResponse<<A0 as Declare>::Handed, <A1 as Declare>::Handed>;

    fn raw(response: HttpResponse<Body>) -> Self::Storage {
        TupleResponse::raw(response)
    }

    fn from_boxed(value: Box<dyn Any + Send>) -> Self::Storage {
        TupleResponse::from_boxed(value)
    }

    fn encode(
        storage: Self::Storage,
        metas: &[ResponseMeta],
        negotiation: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body> {
        storage.encode(metas, negotiation, fallback)
    }

    fn get<T: 'static, I>(storage: &Self::Storage) -> Option<&T>
    where
        Self: Contains<T, I>,
    {
        storage.get()
    }

    fn take<T: 'static, I>(storage: Self::Storage) -> Result<T, Self::Storage>
    where
        Self: Contains<T, I>,
    {
        storage.take()
    }
}

#[diagnostic::do_not_recommend]
impl<T, S, B, H> Contains<T, At<0>> for Response<S, B, H>
where
    Self: Declare<Handed = T> + ResponseStorage<Storage = SingleResponse<T>>,
    T: Send + 'static,
{
    fn store(value: T) -> <Self as ResponseStorage>::Storage {
        SingleResponse::Value(Some(value))
    }
}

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

/// A single declaration's stored value, or a raw response.
#[doc(hidden)]
pub enum SingleResponse<T> {
    #[doc(hidden)]
    Value(Option<T>),
    #[doc(hidden)]
    Raw(Box<HttpResponse<Body>>),
}

impl<T> fmt::Debug for SingleResponse<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SingleResponse").finish_non_exhaustive()
    }
}

/// A union's value erased behind a box, or a raw response.
#[doc(hidden)]
pub enum ErasedResponse {
    #[doc(hidden)]
    Value {
        type_id: TypeId,
        value: Box<dyn Any + Send>,
    },
    #[doc(hidden)]
    Raw(Box<HttpResponse<Body>>),
}

impl fmt::Debug for ErasedResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ErasedResponse").finish_non_exhaustive()
    }
}

impl ErasedResponse {
    fn raw(response: HttpResponse<Body>) -> Self {
        Self::Raw(Box::new(response))
    }

    fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        Self::Value {
            type_id: value.as_ref().type_id(),
            value,
        }
    }

    fn encode(
        storage: Self,
        metas: &[ResponseMeta],
        negotiation: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body> {
        match storage {
            Self::Raw(raw) => *raw,
            Self::Value { type_id, value } => {
                match metas.iter().find(|meta| meta.handed_over == type_id) {
                    Some(meta) => crate::handler::encode_meta(
                        meta,
                        crate::response::ResponseInput::Boxed(value),
                        negotiation,
                    ),
                    None => crate::handler::status_response(fallback),
                }
            }
        }
    }

    fn get<T: 'static>(&self) -> Option<&T> {
        match self {
            Self::Value { value, .. } => value.as_ref().downcast_ref::<T>(),
            Self::Raw(_) => None,
        }
    }

    fn take<T: 'static>(self) -> Result<T, Self> {
        match self {
            Self::Value { type_id, value } => match value.downcast::<T>() {
                Ok(value) => Ok(*value),
                Err(value) => Err(Self::Value { type_id, value }),
            },
            Self::Raw(raw) => Err(Self::Raw(raw)),
        }
    }
}

/// How a response set stores a declared value.
#[doc(hidden)]
pub trait ResponseStorage {
    #[doc(hidden)]
    type Storage;

    #[doc(hidden)]
    fn raw(response: HttpResponse<Body>) -> Self::Storage;

    #[doc(hidden)]
    fn from_boxed(value: Box<dyn Any + Send>) -> Self::Storage;

    #[doc(hidden)]
    fn encode(
        storage: Self::Storage,
        metas: &[ResponseMeta],
        negotiation: Option<&crate::handler::Negotiation>,
        fallback: StatusCode,
    ) -> HttpResponse<Body>;

    #[doc(hidden)]
    fn get<T: 'static, I>(storage: &Self::Storage) -> Option<&T>
    where
        Self: Contains<T, I>;

    #[doc(hidden)]
    fn take<T: 'static, I>(storage: Self::Storage) -> Result<T, Self::Storage>
    where
        Self: Contains<T, I>;
}

/// A union's value and the extra headers that go with it.
pub(crate) struct ResponseParts<S> {
    /// The declared value, or a raw response.
    pub(crate) value: S,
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
/// use ruse::{Endpoint, ReplyOf, RequestOf, Responses, Router, client::Args, response, Input};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct JobPath { id: u32 }
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Job { id: u32 }
///
/// #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
/// struct Pending { retry_after: u32 }
///
/// type GetJobApi = Endpoint<Input<JobPath>, (response::Ok<Job>, response::Accepted<Pending>)>;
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
pub struct Responses<L: ResponseSet> {
    parts: ResponseParts<<L as ResponseStorage>::Storage>,
    _marker: PhantomData<fn() -> L>,
}

impl<L: ResponseSet> Responses<L> {
    /// Wraps a declared response value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile; see [`Contains`]. A
    /// declaration with typed headers takes
    /// [`WithHeaders(body, headers)`](crate::WithHeaders), not the bare body.
    /// The body's value type is what it takes: `T` for `Json<T>`, or
    /// [`WithStatus`](crate::WithStatus) for a
    /// [`response::Tagged`](crate::response::Tagged) declaration.
    #[inline]
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self {
            parts: ResponseParts {
                value: <L as Contains<T, I>>::store(value),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// A raw response the schema doesn't describe.
    ///
    /// The encoder sends `response` unchanged, apart from the extra headers
    /// added with [`ResponseExt`]. This bypasses the typed contract: use a
    /// declared response whenever one fits, such as [`crate::response::Redirect`]
    /// for redirects, [`Json`](crate::Json) for JSON, [`Bytes`](crate::Bytes)
    /// for binary bodies or [`crate::response::NoContent`] for an empty
    /// response. Keep `raw` for a response whose status or shape really
    /// isn't known to the endpoint, such as a proxy.
    ///
    /// `OpenAPI` still documents only the declarations, and a typed client
    /// that gets a status no declaration covers returns
    /// [`ClientError::Unexpected`](crate::client::ClientError::Unexpected);
    /// read it with [`Endpoint::call_raw`](crate::Endpoint::call_raw).
    ///
    /// # Examples
    ///
    /// A proxy response with an upstream status and body:
    ///
    /// ```
    /// use ruse::{Body, Endpoint, Responses, Router, client::Args, Input, StatusCode};
    ///
    /// const PROXY: Endpoint<Input> = Endpoint::get("proxy", "/proxy");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(PROXY.handle(|_req| async {
    ///     let upstream = http::Response::builder()
    ///         .status(StatusCode::ACCEPTED)
    ///         .header(http::header::CONTENT_TYPE, "text/plain")
    ///         .body(Body::from("queued upstream"))
    ///         .unwrap();
    ///     Ok(Responses::raw(upstream))
    /// }));
    /// let client = ruse::test::client(router);
    ///
    /// let response = PROXY.call_raw(&client, Args::default()).await.unwrap();
    /// assert_eq!(response.status(), 202);
    /// assert_eq!(response.headers()["content-type"], "text/plain");
    /// # }
    /// ```
    #[inline]
    pub fn raw(response: HttpResponse<Body>) -> Self {
        Self {
            parts: ResponseParts {
                value: <L as ResponseStorage>::raw(response),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// The boxed value and extra headers.
    #[inline]
    pub(crate) fn into_parts(self) -> ResponseParts<<L as ResponseStorage>::Storage> {
        self.parts
    }

    /// Wraps a value that was already boxed by a client decode.
    pub(crate) fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        Self {
            parts: ResponseParts {
                value: <L as ResponseStorage>::from_boxed(value),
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
        <L as ResponseStorage>::get::<T, I>(&self.parts.value)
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
        <L as ResponseStorage>::get::<T, I>(&self.parts.value).is_some()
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
    /// use ruse::{Responses, response, Input};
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
        match <L as ResponseStorage>::take::<T, I>(value) {
            Ok(value) => Ok(value),
            Err(value) => Err(Self {
                parts: ResponseParts { value, headers },
                _marker: PhantomData,
            }),
        }
    }

    /// Takes a tagged response and returns its body.
    ///
    /// This is [`take`](Self::take) for a
    /// [`response::Tagged`](crate::response::Tagged) declaration without typed
    /// headers, dropping the status tag from the returned value. `B` is the
    /// body's value type: `T` for `Json<T>`, `String` for the default
    /// `Text`, [`bytes::Bytes`](crate::bytes::Bytes) for `Bytes`, and
    /// [`Body`](crate::Body) for `Body`. For a tagged declaration with
    /// headers, take `WithHeaders<WithStatus<S, B>, H>` with
    /// [`take`](Self::take) instead.
    #[inline]
    pub fn take_tagged<S, B, I>(self) -> Result<B, Self>
    where
        WithStatus<S, B>: 'static,
        L: Contains<WithStatus<S, B>, I>,
    {
        self.take::<WithStatus<S, B>, I>()
            .map(WithStatus::into_inner)
    }

    /// Takes the value of a [`Representations`](crate::Representations)
    /// response's entry for the codec `C`, or returns `self` unchanged when
    /// the response is another declaration or another entry.
    ///
    /// The value is the entry's own type: `B` for the `Yaml<B>` entry of
    /// `Representations<(Json<A>, Yaml<B>)>`. It's a `Result` even after
    /// [`Args::accept`](crate::client::Args::accept) asked for `C`, because
    /// the server may answer with another entry. `I` locates the entry and
    /// is inferred; write `_`. A codec no `Representations` declaration
    /// lists fails to compile. Declarations with typed headers aren't
    /// searched; [`take`](Self::take) their `WithHeaders` value instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Json, Representations, Responses, Router, Text, client::Args, codec, one_of::Two, response, Input};
    ///
    /// #[derive(Debug, serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct Greeting {
    ///     text: String,
    /// }
    ///
    /// const GREET: Endpoint<Input, response::Ok<Representations<(Json<Greeting>, Text)>>> =
    ///     Endpoint::get("greet", "/greet");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(GREET.handle(|_req| async {
    ///     Ok(Responses::new(Two::B("hello".to_owned())))
    /// }));
    /// let client = ruse::test::client(router);
    ///
    /// let reply = GREET.call(&client, Args::default().accept::<codec::Text>()).await.unwrap();
    /// // The server sent the text entry, so the JSON one isn't there.
    /// let reply = reply.take_representation::<codec::Json, _>().unwrap_err();
    /// assert_eq!(reply.take_representation::<codec::Text, _>().unwrap(), "hello");
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `self` when the response holds another declaration or entry.
    pub fn take_representation<C, I>(self) -> Result<<L as Represented<C, I>>::Picked, Self>
    where
        L: Represented<C, I>
            + Contains<<L as Represented<C, I>>::Handed, <L as Represented<C, I>>::Slot>,
    {
        let value =
            self.take::<<L as Represented<C, I>>::Handed, <L as Represented<C, I>>::Slot>()?;
        L::pick(value).map_err(Self::new::<_, <L as Represented<C, I>>::Slot>)
    }
}

impl Responses<()> {
    /// An empty response for an endpoint with no declared success bodies.
    ///
    /// An endpoint whose `Out` is `()` answers `204 No Content` with no
    /// body. Endpoints that declare responses use [`new`](Self::new) instead.
    ///
    /// ```
    /// use ruse::{Endpoint, Responses, Router, client::Args, Input};
    /// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// # struct UserPath { id: u32 }
    ///
    /// const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id");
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
                value: None,
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }
}

impl<S> Responses<Response<S, (), Location>>
where
    S: crate::status::RedirectStatus + 'static,
    Response<S, (), Location>: ResponseSet + Contains<WithHeaders<(), Location>, At<0>>,
{
    /// Builds a redirect reply with a [`Location`] header.
    ///
    /// The endpoint's single untagged redirect declaration
    /// ([`response::Redirect`](crate::response::Redirect)) or one of the
    /// redirect status aliases with [`Location`] chooses the status. The
    /// other redirect headers, such as cookies or `Cache-Control`, can be
    /// added with [`ResponseExt`].
    ///
    /// The helper is only available when the endpoint's response set is one
    /// untagged `Response<S, (), Location>` whose status implements
    /// [`RedirectStatus`](crate::status::RedirectStatus). A tuple response
    /// set uses [`Responses::new`] with [`response::redirect`](crate::response::redirect)
    /// instead, which still checks the value against the declarations. A single
    /// [`response::Tagged`](crate::response::Tagged) redirect uses
    /// `WithHeaders(WithStatus::<S, _>::new(()), Location::new(url))` with
    /// [`Responses::new`].
    ///
    /// A non-redirect declaration that happens to have a `Location` header
    /// is rejected:
    ///
    /// ```compile_fail
    /// use ruse::{response, Endpoint, Input, Responses};
    ///
    /// const NOT_A_REDIRECT: Endpoint<Input, response::Ok<(), response::Location>> =
    ///     Endpoint::get("notRedirect", "/not-redirect");
    ///
    /// fn handler(_req: ruse::RequestOf<NOT_A_REDIRECT>) -> ruse::ReplyOf<NOT_A_REDIRECT> {
    ///     Ok(Responses::redirect("/dashboard"))
    /// }
    /// ```
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{client::Args, response, Endpoint, Input, Responses, Router, StatusCode};
    ///
    /// const NEXT: Endpoint<Input, response::Found<(), response::Location>> =
    ///     Endpoint::get("next", "/next");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(NEXT.handle(|_req| async {
    ///     Ok(Responses::redirect("/dashboard"))
    /// }));
    /// let client = ruse::test::client(router);
    /// let response = NEXT.call_raw(&client, Args::default()).await.unwrap();
    /// assert_eq!(response.status(), StatusCode::FOUND);
    /// assert_eq!(response.headers()["location"], "/dashboard");
    /// # }
    /// ```
    #[inline]
    pub fn redirect(location: impl Into<String>) -> Self {
        Self::new(crate::response::redirect(location))
    }
}

impl<S> Errors<Response<S, (), Location>>
where
    S: crate::status::RedirectStatus + 'static,
    Response<S, (), Location>: ResponseSet + Contains<WithHeaders<(), Location>, At<0>>,
{
    /// Builds a declared redirect error reply with a [`Location`] header.
    ///
    /// Works like [`Responses::redirect`] when the endpoint's `Err` is a
    /// single untagged redirect declaration. In a tuple or merged error set, use
    /// [`Errors::new`] with [`response::redirect`](crate::response::redirect);
    /// a tagged redirect uses
    /// `WithHeaders(WithStatus::<S, _>::new(()), Location::new(url))`.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{client::Args, response, Endpoint, Errors, Input, Router};
    ///
    /// const RESTRICTED: Endpoint<Input, response::Ok<String>, response::Redirect> =
    ///     Endpoint::get("restricted", "/restricted");
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router = Router::new().with(RESTRICTED.handle(|_req| async {
    ///     Err(Errors::redirect("/login"))
    /// }));
    /// let client = ruse::test::client(router);
    /// let response = RESTRICTED.call_raw(&client, Args::default()).await.unwrap();
    /// assert_eq!(response.status(), 303);
    /// assert_eq!(response.headers()["location"], "/login");
    /// # }
    /// ```
    #[inline]
    pub fn redirect(location: impl Into<String>) -> Self {
        Self::new(crate::response::redirect(location))
    }
}

impl<L: ResponseSet> fmt::Debug for Responses<L> {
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
/// use ruse::{Endpoint, Errors, HttpStatus, Responses, Router, StatusCode, response, Input};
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
/// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>> =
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
pub struct Errors<L: ResponseSet> {
    parts: ResponseParts<<L as ResponseStorage>::Storage>,
    _marker: PhantomData<fn() -> L>,
}

impl<L: ResponseSet> Errors<L> {
    /// Wraps a declared error value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile with "`T` is not a
    /// declared response or error of this endpoint"; see [`Contains`].
    /// A [`response::Tagged`](crate::response::Tagged) declaration takes
    /// [`WithStatus`](crate::WithStatus).
    #[inline]
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self {
            parts: ResponseParts {
                value: <L as Contains<T, I>>::store(value),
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
                value: <L as ResponseStorage>::raw(response),
                headers: ExtraHeaders::empty(),
            },
            _marker: PhantomData,
        }
    }

    /// The boxed value and extra headers.
    #[inline]
    pub(crate) fn into_parts(self) -> ResponseParts<<L as ResponseStorage>::Storage> {
        self.parts
    }

    /// Wraps a value that was already boxed by a client decode.
    pub(crate) fn from_boxed(value: Box<dyn Any + Send>) -> Self {
        Self {
            parts: ResponseParts {
                value: <L as ResponseStorage>::from_boxed(value),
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
        <L as ResponseStorage>::get::<T, I>(&self.parts.value)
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
        <L as ResponseStorage>::get::<T, I>(&self.parts.value).is_some()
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
        match <L as ResponseStorage>::take::<T, I>(value) {
            Ok(value) => Ok(value),
            Err(value) => Err(Self {
                parts: ResponseParts { value, headers },
                _marker: PhantomData,
            }),
        }
    }

    /// Takes a tagged error and returns its body.
    ///
    /// This is [`take`](Self::take) for a
    /// [`response::Tagged`](crate::response::Tagged) declaration without typed
    /// headers, dropping the status tag from the returned value. `B` is the
    /// body's value type: `T` for `Json<T>`, `String` for the default
    /// `Text`, [`bytes::Bytes`](crate::bytes::Bytes) for `Bytes`, and
    /// [`Body`](crate::Body) for `Body`. For a tagged declaration with
    /// headers, take `WithHeaders<WithStatus<S, B>, H>` with
    /// [`take`](Self::take) instead.
    #[inline]
    pub fn take_tagged<S, B, I>(self) -> Result<B, Self>
    where
        WithStatus<S, B>: 'static,
        L: Contains<WithStatus<S, B>, I>,
    {
        self.take::<WithStatus<S, B>, I>()
            .map(WithStatus::into_inner)
    }
}

impl<L: ResponseSet> fmt::Debug for Errors<L> {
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
/// use ruse::{Declared, Endpoint, HttpStatus, ReplyOf, RequestOf, Responses, StatusCode, response, Input};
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
/// type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>, response::Of<UserNotFound>>;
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
        L: Contains<Self::Error, I> + ResponseSet;
}

impl<T, E> Declared for Result<T, E>
where
    E: Send + 'static,
{
    type Output = T;
    type Error = E;

    fn declared<L, I>(self) -> Result<T, Errors<L>>
    where
        L: Contains<E, I> + ResponseSet,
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
/// use ruse::{Cookie, Endpoint, ResponseExt, Responses, Router, client::Args, response, Input};
/// # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
///
/// const SIGN_IN: Endpoint<Input, response::Ok<User>> = Endpoint::post("signIn", "/session");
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
        impl<L: ResponseSet> ResponseExt for $union<L> {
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

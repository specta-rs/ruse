//! Input parts: the request's path, query, headers and payload as separate,
//! order-free types.
//!
//! An endpoint's `In` can be a single part or a tuple of parts, so only the
//! parts the endpoint has are written, in any order:
//!
//! ```ignore
//! Endpoint<Path<UserPath>, ..>
//! Endpoint<(Path<UserPath>, Headers<CommonHeaders>), ..>
//! Endpoint<(Query<Search>, Json<CreateUser>), ..>
//! Endpoint<Form<Signup>, ..>
//! Endpoint<(), ..>                // no input at all
//! ```
//!
//! A payload is any payload type ([`Json<T>`](crate::Json),
//! [`Form<T>`](crate::Form), [`Body`], [`Multipart<T>`](crate::Multipart),
//! [`OneOf`](crate::OneOf), ..). A plain `T` isn't a part; write `Json<T>`.
//!
//! Declaring a part twice fails to compile.
//
// How it works: every part maps each of the four slots to `Unset` or
// `Set<T>`, and a tuple merges its parts slot by slot. `Merge` is only
// implemented when at most one side is `Set`, so a duplicate part has no
// impl. The merged slots are then resolved to the types `Request` exposes,
// with `()` (or `NoPayload`) for an unset slot.

use std::{fmt, marker::PhantomData};

use serde::de::DeserializeOwned;
use specta::Type;

use crate::{
    body::Body,
    encoded::Encoded,
    input::{InputMeta, InputType, NoPayload, PayloadPart, declared},
    payload::PayloadOptions,
};

macro_rules! part {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        pub struct $name<T>(PhantomData<fn() -> T>);

        impl<T> fmt::Debug for $name<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    };
}

part! {
    /// The path parameters, decoded into `T`.
    ///
    /// `T`'s fields name the route's `:params`. The handler reads `req.path`.
    Path
}

part! {
    /// The query string, decoded into `T`. The handler reads `req.query`.
    Query
}

part! {
    /// Typed request headers, decoded into `T`. The handler reads
    /// `req.headers`. Header names are matched lowercase.
    Headers
}

/// A slot no part has filled.
#[doc(hidden)]
#[derive(Debug)]
pub struct Unset;

/// A slot filled with `T`.
#[doc(hidden)]
#[derive(Debug)]
pub struct Set<T>(PhantomData<fn() -> T>);

/// One or more input parts, as the four slots they fill.
///
/// Implemented by [`Path`], [`Query`], [`Headers`], every payload type, `()`
/// and tuples of up to four parts. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an input part",
    label = "not an input part",
    note = "an endpoint's input lists parts: `Path<T>`, `Query<T>`, `Headers<T>` or a payload such as `Json<T>`, `Form<T>` or `Body`",
    note = "several parts go in a tuple, such as `(Path<UserPath>, Json<CreateUser>)`"
)]
pub trait InputParts {
    /// `Unset` or `Set<T>`.
    type Path;
    /// `Unset` or `Set<T>`.
    type Query;
    /// `Unset` or `Set<T>`.
    type Headers;
    /// `Unset` or `Set<T>`.
    type Payload;
}

/// Combines a slot from two parts. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the endpoint's input declares the same part twice",
    label = "declared twice",
    note = "an input takes at most one `Path`, `Query`, `Headers` and payload"
)]
pub trait Merge<Rhs> {
    /// The combined slot.
    type Output;
}

#[diagnostic::do_not_recommend]
impl Merge<Unset> for Unset {
    type Output = Unset;
}

#[diagnostic::do_not_recommend]
impl<T> Merge<Unset> for Set<T> {
    type Output = Set<T>;
}

#[diagnostic::do_not_recommend]
impl<T> Merge<Set<T>> for Unset {
    type Output = Set<T>;
}

/// Resolves a slot to its type, `D` when it's unset. Users never implement it
/// by hand.
#[doc(hidden)]
pub trait Slot<D> {
    /// The slot's type.
    type Type;
}

impl<D> Slot<D> for Unset {
    type Type = D;
}

impl<T, D> Slot<D> for Set<T> {
    type Type = T;
}

impl InputParts for () {
    type Path = Unset;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> InputParts for Path<T> {
    type Path = Set<T>;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> InputParts for Query<T> {
    type Path = Unset;
    type Query = Set<T>;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> InputParts for Headers<T> {
    type Path = Unset;
    type Query = Unset;
    type Headers = Set<T>;
    type Payload = Unset;
}

/// Implements [`InputParts`] for a payload type.
macro_rules! payload_part {
    ([$($generics:tt)*] $ty:ty) => {
        impl<$($generics)*> $crate::parts::InputParts for $ty {
            type Path = $crate::parts::Unset;
            type Query = $crate::parts::Unset;
            type Headers = $crate::parts::Unset;
            type Payload = $crate::parts::Set<Self>;
        }
    };
}
pub(crate) use payload_part;

payload_part!([C, T] Encoded<C, T>);
payload_part!([] Body);

// Each tuple merges its parts' slots left to right.

impl<A: InputParts> InputParts for (A,) {
    type Path = A::Path;
    type Query = A::Query;
    type Headers = A::Headers;
    type Payload = A::Payload;
}

impl<A: InputParts, B: InputParts> InputParts for (A, B)
where
    A::Path: Merge<B::Path>,
    A::Query: Merge<B::Query>,
    A::Headers: Merge<B::Headers>,
    A::Payload: Merge<B::Payload>,
{
    type Path = <A::Path as Merge<B::Path>>::Output;
    type Query = <A::Query as Merge<B::Query>>::Output;
    type Headers = <A::Headers as Merge<B::Headers>>::Output;
    type Payload = <A::Payload as Merge<B::Payload>>::Output;
}

impl<A: InputParts, B: InputParts, C: InputParts> InputParts for (A, B, C)
where
    A::Path: Merge<B::Path>,
    <A::Path as Merge<B::Path>>::Output: Merge<C::Path>,
    A::Query: Merge<B::Query>,
    <A::Query as Merge<B::Query>>::Output: Merge<C::Query>,
    A::Headers: Merge<B::Headers>,
    <A::Headers as Merge<B::Headers>>::Output: Merge<C::Headers>,
    A::Payload: Merge<B::Payload>,
    <A::Payload as Merge<B::Payload>>::Output: Merge<C::Payload>,
{
    type Path = <<A::Path as Merge<B::Path>>::Output as Merge<C::Path>>::Output;
    type Query = <<A::Query as Merge<B::Query>>::Output as Merge<C::Query>>::Output;
    type Headers = <<A::Headers as Merge<B::Headers>>::Output as Merge<C::Headers>>::Output;
    type Payload = <<A::Payload as Merge<B::Payload>>::Output as Merge<C::Payload>>::Output;
}

impl<A: InputParts, B: InputParts, C: InputParts, D: InputParts> InputParts for (A, B, C, D)
where
    A::Path: Merge<B::Path>,
    <A::Path as Merge<B::Path>>::Output: Merge<C::Path>,
    <<A::Path as Merge<B::Path>>::Output as Merge<C::Path>>::Output: Merge<D::Path>,
    A::Query: Merge<B::Query>,
    <A::Query as Merge<B::Query>>::Output: Merge<C::Query>,
    <<A::Query as Merge<B::Query>>::Output as Merge<C::Query>>::Output: Merge<D::Query>,
    A::Headers: Merge<B::Headers>,
    <A::Headers as Merge<B::Headers>>::Output: Merge<C::Headers>,
    <<A::Headers as Merge<B::Headers>>::Output as Merge<C::Headers>>::Output: Merge<D::Headers>,
    A::Payload: Merge<B::Payload>,
    <A::Payload as Merge<B::Payload>>::Output: Merge<C::Payload>,
    <<A::Payload as Merge<B::Payload>>::Output as Merge<C::Payload>>::Output: Merge<D::Payload>,
{
    type Path =
        <<<A::Path as Merge<B::Path>>::Output as Merge<C::Path>>::Output as Merge<D::Path>>::Output;
    type Query = <<<A::Query as Merge<B::Query>>::Output as Merge<C::Query>>::Output as Merge<
        D::Query,
    >>::Output;
    type Headers =
        <<<A::Headers as Merge<B::Headers>>::Output as Merge<C::Headers>>::Output as Merge<
            D::Headers,
        >>::Output;
    type Payload =
        <<<A::Payload as Merge<B::Payload>>::Output as Merge<C::Payload>>::Output as Merge<
            D::Payload,
        >>::Output;
}

/// Anything built from parts is an input.
impl<I> InputType for I
where
    I: InputParts,
    I::Path: Slot<()>,
    I::Query: Slot<()>,
    I::Headers: Slot<()>,
    I::Payload: Slot<NoPayload>,
    <I::Path as Slot<()>>::Type: DeserializeOwned + Send + Type + 'static,
    <I::Query as Slot<()>>::Type: DeserializeOwned + Send + Type + 'static,
    <I::Headers as Slot<()>>::Type: DeserializeOwned + Send + Type + 'static,
    <I::Payload as Slot<NoPayload>>::Type: PayloadPart,
{
    type Path = <I::Path as Slot<()>>::Type;
    type Query = <I::Query as Slot<()>>::Type;
    type Headers = <I::Headers as Slot<()>>::Type;
    type Payload = <I::Payload as Slot<NoPayload>>::Type;

    fn metadata(payload: PayloadOptions) -> InputMeta {
        InputMeta {
            path: declared::<Self::Path>(),
            query: declared::<Self::Query>(),
            headers: declared::<Self::Headers>(),
            payload: <Self::Payload as PayloadPart>::meta(payload),
        }
    }
}

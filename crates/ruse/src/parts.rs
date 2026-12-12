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
//! [`OneOf`](crate::OneOf), [`Raw<P>`](crate::Raw), ..). A plain `T` isn't a
//! part; write `Json<T>`.
//!
//! Declaring a part twice fails to compile.
//
// How it works: every part maps each of the four slots to `Unset` or
// `Set<T>`, and a tuple merges its parts slot by slot. Each slot's merge
// trait is only implemented when at most one side is `Set`, so a duplicate
// part has no impl. The merged slots are then resolved to the types `Request` exposes,
// with `()` (or `NoPayload`) for an unset slot.

use std::{fmt, marker::PhantomData};

use serde::de::DeserializeOwned;
use specta::Type;

use crate::{
    body::Body,
    encoded::Encoded,
    input::{InputMeta, InputType, NoPayload, PayloadPart},
    meta::Schema,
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

/// Keeps the traits below closed: every impl lives in this crate, so a new
/// part kind (a new slot) can be added without breaking anyone.
pub(crate) mod sealed {
    pub trait Sealed {}
}

use sealed::Sealed;

impl Sealed for Unset {}
impl<T> Sealed for Set<T> {}

/// One or more input parts, as the four slots they fill.
///
/// Implemented by [`Path`], [`Query`], [`Headers`], every payload type, `()`
/// and tuples of up to four parts, which may nest. It is sealed.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an input part",
    label = "not an input part",
    note = "an endpoint's input lists parts: `Path<T>`, `Query<T>`, `Headers<T>` or a payload such as `Json<T>`, `Form<T>` or `Body`",
    note = "several parts go in a tuple, such as `(Path<UserPath>, Json<CreateUser>)`"
)]
pub trait InputParts: Sealed {
    /// `Unset` or `Set<T>`.
    type Path;
    /// `Unset` or `Set<T>`.
    type Query;
    /// `Unset` or `Set<T>`.
    type Headers;
    /// `Unset` or `Set<T>`.
    type Payload;
}

// One merge trait per slot, so a duplicate names the part that's repeated.
macro_rules! merge {
    ($trait:ident, $message:literal) => {
        /// Combines one slot from two parts. Sealed.
        #[doc(hidden)]
        #[diagnostic::on_unimplemented(
                    message = $message,
                    label = "declared twice",
                    note = "an input takes at most one `Path`, `Query`, `Headers` and payload"
                )]
        pub trait $trait<Rhs>: Sealed {
            /// The combined slot.
            type Output;
        }

        #[diagnostic::do_not_recommend]
        impl $trait<Unset> for Unset {
            type Output = Unset;
        }

        #[diagnostic::do_not_recommend]
        impl<T> $trait<Unset> for Set<T> {
            type Output = Set<T>;
        }

        #[diagnostic::do_not_recommend]
        impl<T> $trait<Set<T>> for Unset {
            type Output = Set<T>;
        }
    };
}

merge!(MergePath, "the endpoint's input declares `Path` twice");
merge!(MergeQuery, "the endpoint's input declares `Query` twice");
merge!(
    MergeHeaders,
    "the endpoint's input declares `Headers` twice"
);
merge!(
    MergePayload,
    "the endpoint's input declares a payload twice"
);

/// Resolves a slot to its type, `D` when it's unset. Sealed.
#[doc(hidden)]
pub trait Slot<D>: Sealed {
    /// The slot's type.
    type Type;
    /// Whether a part filled the slot. A filled slot is declared even when its
    /// type is `()`, so `Path<()>` fails validation like any non-struct path
    /// rather than vanishing.
    const DECLARED: bool;
}

impl<D> Slot<D> for Unset {
    type Type = D;
    const DECLARED: bool = false;
}

impl<T, D> Slot<D> for Set<T> {
    type Type = T;
    const DECLARED: bool = true;
}

impl Sealed for () {}
impl InputParts for () {
    type Path = Unset;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> Sealed for Path<T> {}
impl<T> InputParts for Path<T> {
    type Path = Set<T>;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> Sealed for Query<T> {}
impl<T> InputParts for Query<T> {
    type Path = Unset;
    type Query = Set<T>;
    type Headers = Unset;
    type Payload = Unset;
}

impl<T> Sealed for Headers<T> {}
impl<T> InputParts for Headers<T> {
    type Path = Unset;
    type Query = Unset;
    type Headers = Set<T>;
    type Payload = Unset;
}

/// Implements [`InputParts`] for a payload type.
macro_rules! payload_part {
    ([$($generics:tt)*] $ty:ty) => {
        impl<$($generics)*> $crate::parts::sealed::Sealed for $ty {}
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

// Each tuple merges its parts' slots left to right. A part can itself be a
// tuple, so shared parts can live in an alias: `(Common, Json<T>)`.

impl<A> Sealed for (A,) {}
impl<A: InputParts> InputParts for (A,) {
    type Path = A::Path;
    type Query = A::Query;
    type Headers = A::Headers;
    type Payload = A::Payload;
}

impl<A, B> Sealed for (A, B) {}
impl<A: InputParts, B: InputParts> InputParts for (A, B)
where
    A::Path: MergePath<B::Path>,
    A::Query: MergeQuery<B::Query>,
    A::Headers: MergeHeaders<B::Headers>,
    A::Payload: MergePayload<B::Payload>,
{
    type Path = <A::Path as MergePath<B::Path>>::Output;
    type Query = <A::Query as MergeQuery<B::Query>>::Output;
    type Headers = <A::Headers as MergeHeaders<B::Headers>>::Output;
    type Payload = <A::Payload as MergePayload<B::Payload>>::Output;
}

impl<A, B, C> Sealed for (A, B, C) {}
impl<A: InputParts, B: InputParts, C: InputParts> InputParts for (A, B, C)
where
    A::Path: MergePath<B::Path>,
    <A::Path as MergePath<B::Path>>::Output: MergePath<C::Path>,
    A::Query: MergeQuery<B::Query>,
    <A::Query as MergeQuery<B::Query>>::Output: MergeQuery<C::Query>,
    A::Headers: MergeHeaders<B::Headers>,
    <A::Headers as MergeHeaders<B::Headers>>::Output: MergeHeaders<C::Headers>,
    A::Payload: MergePayload<B::Payload>,
    <A::Payload as MergePayload<B::Payload>>::Output: MergePayload<C::Payload>,
{
    type Path = <<A::Path as MergePath<B::Path>>::Output as MergePath<C::Path>>::Output;
    type Query = <<A::Query as MergeQuery<B::Query>>::Output as MergeQuery<C::Query>>::Output;
    type Headers =
        <<A::Headers as MergeHeaders<B::Headers>>::Output as MergeHeaders<C::Headers>>::Output;
    type Payload =
        <<A::Payload as MergePayload<B::Payload>>::Output as MergePayload<C::Payload>>::Output;
}

impl<A, B, C, D> Sealed for (A, B, C, D) {}
impl<A: InputParts, B: InputParts, C: InputParts, D: InputParts> InputParts for (A, B, C, D)
where
    A::Path: MergePath<B::Path>,
    <A::Path as MergePath<B::Path>>::Output: MergePath<C::Path>,
    <<A::Path as MergePath<B::Path>>::Output as MergePath<C::Path>>::Output: MergePath<D::Path>,
    A::Query: MergeQuery<B::Query>,
    <A::Query as MergeQuery<B::Query>>::Output: MergeQuery<C::Query>,
    <<A::Query as MergeQuery<B::Query>>::Output as MergeQuery<C::Query>>::Output:
        MergeQuery<D::Query>,
    A::Headers: MergeHeaders<B::Headers>,
    <A::Headers as MergeHeaders<B::Headers>>::Output: MergeHeaders<C::Headers>,
    <<A::Headers as MergeHeaders<B::Headers>>::Output as MergeHeaders<C::Headers>>::Output:
        MergeHeaders<D::Headers>,
    A::Payload: MergePayload<B::Payload>,
    <A::Payload as MergePayload<B::Payload>>::Output: MergePayload<C::Payload>,
    <<A::Payload as MergePayload<B::Payload>>::Output as MergePayload<C::Payload>>::Output:
        MergePayload<D::Payload>,
{
    type Path =
        <<<A::Path as MergePath<B::Path>>::Output as MergePath<C::Path>>::Output as MergePath<
            D::Path,
        >>::Output;
    type Query = <<<A::Query as MergeQuery<B::Query>>::Output as MergeQuery<C::Query>>::Output as MergeQuery<D::Query>>::Output;
    type Headers = <<<A::Headers as MergeHeaders<B::Headers>>::Output as MergeHeaders<C::Headers>>::Output as MergeHeaders<D::Headers>>::Output;
    type Payload = <<<A::Payload as MergePayload<B::Payload>>::Output as MergePayload<C::Payload>>::Output as MergePayload<D::Payload>>::Output;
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
            path: <I::Path as Slot<()>>::DECLARED.then(Schema::of::<Self::Path>),
            query: <I::Query as Slot<()>>::DECLARED.then(Schema::of::<Self::Query>),
            headers: <I::Headers as Slot<()>>::DECLARED.then(Schema::of::<Self::Headers>),
            payload: <Self::Payload as PayloadPart>::meta(payload),
            raw: <Self::Payload as PayloadPart>::RAW,
        }
    }
}

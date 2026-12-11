//! Typed unions over an endpoint's declared responses and errors.
//!
//! [`Responses<L>`] and [`Errors<L>`] only accept values that one of the
//! declarations in the tuple `L` takes. The check is the [`Contains`] trait,
//! implemented once per tuple position in the generated `tuples.rs` file.

mod tuples;

use std::{any::Any, fmt, marker::PhantomData};

use crate::{Result, body::ResponseMeta};

/// Marks position `0` in a declared tuple.
#[derive(Clone, Copy, Debug)]
pub struct Here;

/// Marks a position after another marker.
///
/// `There<Here>` is position `1`, `There<There<Here>>` is position `2`, and
/// so on.
#[derive(Clone, Copy, Debug)]
pub struct There<I>(PhantomData<I>);

/// The declaration at the position marked by `I` in the tuple `Self` takes
/// values of type `T`.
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
pub trait Contains<T, I> {}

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

/// The type-erased storage shared by [`Responses`] and [`Errors`].
struct Union {
    value: Box<dyn Any + Send>,
}

impl Union {
    fn new(value: Box<dyn Any + Send>) -> Self {
        Self { value }
    }
}

/// A successful response whose value one of the endpoint's declarations takes.
///
/// A value is stored boxed; the encoder finds its declaration by `TypeId`.
pub struct Responses<L>(Union, PhantomData<fn() -> L>);

impl<L> Responses<L> {
    /// Wraps a declared response value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile.
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self(Union::new(Box::new(value)), PhantomData)
    }

    /// The boxed value.
    pub(crate) fn into_parts(self) -> Box<dyn Any + Send> {
        self.0.value
    }
}

impl Responses<()> {
    /// An empty response for an endpoint with no declared success bodies.
    pub fn empty() -> Self {
        Self(Union::new(Box::new(())), PhantomData)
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
pub struct Errors<L>(Union, PhantomData<fn() -> L>);

impl<L> Errors<L> {
    /// Wraps a declared error value.
    ///
    /// Exactly one declaration in `L` must take `T`. A type that isn't
    /// declared, or is declared twice, fails to compile.
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
    {
        Self(Union::new(Box::new(value)), PhantomData)
    }

    /// The boxed value.
    pub(crate) fn into_parts(self) -> Box<dyn Any + Send> {
        self.0.value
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

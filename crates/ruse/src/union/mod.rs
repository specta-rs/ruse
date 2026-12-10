//! Typed unions over an endpoint's declared responses and errors.
//!
//! [`Responses<L>`] and [`Errors<L>`] only accept values whose type appears in
//! the declared tuple `L`. The check is the [`Contains`] trait, implemented
//! once per tuple position in the generated `tuples.rs` file.

mod tuples;

use std::{any::Any, fmt, marker::PhantomData};

use crate::Result;

/// Marks position `0` in a declared tuple.
#[derive(Clone, Copy, Debug)]
pub struct Here;

/// Marks a position after another marker.
///
/// `There<Here>` is position `1`, `There<There<Here>>` is position `2`, and
/// so on.
#[derive(Clone, Copy, Debug)]
pub struct There<I>(PhantomData<I>);

/// `T` appears in the tuple `Self` at the position named by `I`.
///
/// The implementations live in the generated `tuples.rs` file, one per
/// position for tuples up to 16 elements.
pub trait Contains<T, I> {}

/// The numeric value of a position marker.
#[doc(hidden)]
pub trait Index {
    /// The zero-based position.
    const INDEX: usize;
}

impl Index for Here {
    const INDEX: usize = 0;
}

impl<I: Index> Index for There<I> {
    const INDEX: usize = I::INDEX + 1;
}

/// A successful response whose body is one of the endpoint's declared types.
///
/// A value is stored boxed together with its declared position, so the encoder
/// can find the status, headers and encoding for it.
pub struct Responses<L> {
    #[allow(dead_code)] // read by the encoder
    value: Box<dyn Any + Send>,
    index: usize,
    _marker: PhantomData<fn() -> L>,
}

impl<L> Responses<L> {
    /// Wraps a declared response body.
    ///
    /// The body type must appear in `L` exactly once. A type that isn't
    /// declared, or is declared twice, fails to compile.
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
        I: Index,
    {
        Self {
            value: Box::new(value),
            index: I::INDEX,
            _marker: PhantomData,
        }
    }

    /// The value and its declared position.
    #[allow(dead_code)] // used by the encoder
    pub(crate) fn into_parts(self) -> (Box<dyn Any + Send>, usize) {
        (self.value, self.index)
    }
}

impl Responses<()> {
    /// An empty response for an endpoint with no declared success bodies.
    pub fn empty() -> Self {
        Self {
            value: Box::new(()),
            index: 0,
            _marker: PhantomData,
        }
    }
}

impl<L> fmt::Debug for Responses<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Responses")
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

/// An error response whose body is one of the endpoint's declared error types.
///
/// A value is stored boxed together with its declared position, so the encoder
/// can find the status, headers and encoding for it.
pub struct Errors<L> {
    #[allow(dead_code)] // read by the encoder
    value: Box<dyn Any + Send>,
    index: usize,
    _marker: PhantomData<fn() -> L>,
}

impl<L> Errors<L> {
    /// Wraps a declared error body.
    ///
    /// The body type must appear in `L` exactly once. A type that isn't
    /// declared, or is declared twice, fails to compile.
    pub fn new<T, I>(value: T) -> Self
    where
        T: Send + 'static,
        L: Contains<T, I>,
        I: Index,
    {
        Self {
            value: Box::new(value),
            index: I::INDEX,
            _marker: PhantomData,
        }
    }

    /// The value and its declared position.
    #[allow(dead_code)] // used by the encoder
    pub(crate) fn into_parts(self) -> (Box<dyn Any + Send>, usize) {
        (self.value, self.index)
    }
}

impl<L> fmt::Debug for Errors<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Errors")
            .field("index", &self.index)
            .finish_non_exhaustive()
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
        L: Contains<Self::Error, I>,
        I: Index;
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
        I: Index,
    {
        match self {
            Ok(value) => Ok(value),
            Err(error) => Err(Errors::new(error)),
        }
    }
}

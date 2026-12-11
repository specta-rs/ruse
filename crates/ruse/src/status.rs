//! Response status codes as types.
//!
//! A response's status is part of its type, `Response<S, B, H>`, so the
//! endpoint type alone says which status each body is sent with. `S` is one
//! of:
//!
//! - [`Code<N>`], a literal status code such as `Code<201>`;
//! - [`Of`], which takes the status from the body's [`HttpStatus`] impl;
//! - your own type implementing [`Status`].
//!
//! Most endpoints use the aliases in [`response`](crate::response) instead,
//! such as `response::Created<User>`.

use http::StatusCode;

/// Gives a body type its default status code.
///
/// [`response::Of<B>`](crate::response::Of) uses it, so a type that is always
/// sent with the same status doesn't have to repeat it on every endpoint.
///
/// ```ignore
/// impl HttpStatus for UserNotFound {
///     const STATUS: StatusCode = StatusCode::NOT_FOUND;
/// }
/// ```
pub trait HttpStatus {
    /// The status used when the type is declared with `response::Of`.
    const STATUS: StatusCode;
}

/// A status type: a type that stands for one status code.
///
/// Implement it to name a status the [`response`](crate::response) aliases
/// don't cover. Because `CODE` is a [`StatusCode`], an invalid code is
/// rejected by `cargo check`:
///
/// ```ignore
/// struct Teapot;
///
/// impl Status for Teapot {
///     const CODE: StatusCode = StatusCode::IM_A_TEAPOT;
/// }
///
/// type Brewing = Response<Teapot, Tea>;
/// ```
pub trait Status {
    /// The status code.
    const CODE: StatusCode;
}

/// A literal status code.
///
/// `N` must be between 100 and 999. Because `N` is a const generic, an
/// invalid value only fails `cargo build`, not `cargo check`; implement
/// [`Status`] on your own type to have `cargo check` catch it.
#[derive(Clone, Copy, Debug)]
pub struct Code<const N: u16>;

impl<const N: u16> Status for Code<N> {
    const CODE: StatusCode = match StatusCode::from_u16(N) {
        Ok(code) => code,
        Err(_) => panic!("a status code must be between 100 and 999"),
    };
}

/// The status comes from the body's [`HttpStatus`] impl.
#[derive(Clone, Copy, Debug)]
pub struct Of;

/// Resolves the status code for a response whose body is `B`.
///
/// Implemented for every [`Status`] and for [`Of`]. Users never implement it
/// by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't give a status to a `{B}` response",
    label = "no status for `{B}`",
    note = "`status::Of` takes the status from `{B}`'s `HttpStatus` impl; implement it, or name the status as in `response::NotFound<{B}>`",
    note = "any other status type implements `status::Status`"
)]
pub trait StatusFor<B> {
    /// The status code.
    fn status() -> StatusCode;
}

impl<S: Status, B> StatusFor<B> for S {
    fn status() -> StatusCode {
        S::CODE
    }
}

impl<B: HttpStatus> StatusFor<B> for Of {
    fn status() -> StatusCode {
        B::STATUS
    }
}

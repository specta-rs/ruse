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
//! such as `response::Created<User>`, which is
//! `Response<status::Code<201>, User>`.
//!
//! ```
//! use ruse::{Response, response, status, Input};
//! # #[derive(serde::Serialize, specta::Type)]
//! # struct User { id: u32 }
//!
//! // The same declaration, written three ways.
//! type A = response::Created<User>;
//! type B = Response<status::Code<201>, User>;
//! const C: A = Response::<status::Code<201>, User>::new();
//! # let _: B = C;
//! ```

use http::StatusCode;

/// Gives a body type its default status code.
///
/// [`response::Of<B>`](crate::response::Of) uses it, so a type that is always
/// sent with the same status doesn't have to repeat it on every endpoint.
/// [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error) and
/// [`Router::on_decode_error`](crate::Router::on_decode_error) also use it
/// to pick the replacement's status. The predefined [`errors`](crate::errors)
/// types implement it.
///
/// It is only a default: the same type can still be declared with another
/// status, as in `response::Conflict<UserNotFound>`.
///
/// ```
/// use ruse::{Endpoint, HttpStatus, StatusCode, response, Input};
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
/// const GET_USER: Endpoint<Input, response::Ok<User>, response::Of<UserNotFound>> =
///     Endpoint::get("getUser", "/users/me");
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
/// ```
/// use ruse::{Endpoint, Response, StatusCode, status::Status, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct Tea { kind: String }
///
/// struct Teapot;
///
/// impl Status for Teapot {
///     const CODE: StatusCode = StatusCode::IM_A_TEAPOT;
/// }
///
/// type Brewing = Response<Teapot, Tea>;
///
/// const BREW: Endpoint<Input, Brewing> = Endpoint::post("brew", "/coffee");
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
///
/// ```
/// use ruse::{Endpoint, Response, status, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct Report { id: u32 }
///
/// // `207 Multi-Status` has no alias in `ruse::response`.
/// const SYNC: Endpoint<Input, Response<status::Code<207>, Report>> = Endpoint::post("sync", "/sync");
/// ```
///
/// An out-of-range code fails to build:
///
/// ```compile_fail,E0080
/// use ruse::status::{Code, Status};
///
/// let _ = <Code<1000> as Status>::CODE;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Code<const N: u16>;

impl<const N: u16> Status for Code<N> {
    const CODE: StatusCode = match StatusCode::from_u16(N) {
        Ok(code) => code,
        Err(_) => panic!("a status code must be between 100 and 999"),
    };
}

mod redirect_sealed {
    pub trait Sealed {}
    impl Sealed for super::Code<301> {}
    impl Sealed for super::Code<302> {}
    impl Sealed for super::Code<303> {}
    impl Sealed for super::Code<307> {}
    impl Sealed for super::Code<308> {}
}

/// A standard HTTP status code that redirects to another URL.
///
/// Implemented for `301`, `302`, `303`, `307` and `308`. The redirect
/// helpers, [`Responses::redirect`](crate::Responses::redirect) and
/// [`Errors::redirect`](crate::Errors::redirect), require it, so they are
/// only available for those statuses. The trait is sealed: a custom
/// [`Status`] type with a redirect code can still declare
/// `Response<MyStatus, (), response::Location>` and return it with
/// [`Responses::new`](crate::Responses::new) or
/// [`Errors::new`](crate::Errors::new), but it can't use the redirect
/// helpers or the [`response::Redirect`](crate::response::Redirect) alias,
/// which names `status::Code<303>`.
///
/// ```
/// use ruse::status::{Code, RedirectStatus};
///
/// fn assert_redirect<S: RedirectStatus>() {}
/// assert_redirect::<Code<303>>();
/// ```
///
/// The seal rejects a custom non-redirect status:
///
/// ```compile_fail
/// use ruse::StatusCode;
/// use ruse::status::{RedirectStatus, Status};
///
/// struct OkStatus;
/// impl Status for OkStatus {
///     const CODE: StatusCode = StatusCode::OK;
/// }
/// impl RedirectStatus for OkStatus {}
/// ```
pub trait RedirectStatus: Status + redirect_sealed::Sealed {}

impl RedirectStatus for Code<301> {}
impl RedirectStatus for Code<302> {}
impl RedirectStatus for Code<303> {}
impl RedirectStatus for Code<307> {}
impl RedirectStatus for Code<308> {}

/// The status comes from the body's [`HttpStatus`] impl.
///
/// Used through the [`response::Of<B>`](crate::response::Of) alias, which
/// documents the compile error for a body without an `HttpStatus` impl.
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

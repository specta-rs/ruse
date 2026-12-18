//! Replacing the default `400 DecodeError` response.
//!
//! A request that fails to decode is answered with
//! [`DecodeError`](crate::DecodeError) and status `400`. An endpoint or
//! router can replace that response with its own type through
//! [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error) and
//! [`Router::on_decode_error`](crate::Router::on_decode_error), usually with
//! a `422` validation error.
//!
//! Only the `400` decode failures are replaced. `413` (payload too large)
//! and `415` (unsupported media type) are decided before the request is
//! decoded and stay as they are.
//!
//! The replacement must be declared in the `Err` of every endpoint it applies
//! to, so a client recognises it as an ordinary declared error; router
//! validation rejects an endpoint that doesn't
//! ([`UndeclaredDecodeError`](crate::ValidationErrorKind::UndeclaredDecodeError)).

use http::{HeaderValue, Response as HttpResponse, StatusCode, header};
use serde::Serialize;
use specta::Type;

use crate::{
    codec::{self, Codec, DecodeError, Json},
    meta::{BodyKind, BodyMeta, Schema},
    status::HttpStatus,
};

/// A decode failure response that replaces the default `400 DecodeError`.
///
/// Build one with [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error)
/// or [`Router::on_decode_error`](crate::Router::on_decode_error). The type
/// `T` is converted from the [`DecodeError`] and encoded as JSON with its
/// own [`HttpStatus`] status. A `204` or `304` status is sent with no body and
/// no content type. Only the `400` decode failures are replaced; `413` and
/// `415` are decided before decoding and stay as they are.
///
/// Every endpoint the replacement applies to must declare it in its `Err`,
/// such as `response::Of<ValidationError>`, so a client recognises it as an
/// ordinary declared error. Router validation otherwise fails with
/// [`UndeclaredDecodeError`](crate::ValidationErrorKind::UndeclaredDecodeError).
///
/// The metadata is available for exporters such as
/// [`ruse-openapi`](https://docs.rs/ruse-openapi) through
/// [`DecodeErrorResponse::status`], [`DecodeErrorResponse::body`] and
/// [`DecodeErrorResponse::has_body`]. Read the one that applies to an
/// endpoint with [`Router::on_decode_error_for`](crate::Router::on_decode_error_for)
/// or [`ErasedEndpoint::on_decode_error`](crate::ErasedEndpoint::on_decode_error).
///
/// If `T` fails to serialize, the response is an empty `500`.
///
/// # Examples
///
/// ```
/// use ruse::{DecodeError, DecodeLocation, Endpoint, HttpStatus, Responses, Router, StatusCode, response, Input};
/// use serde::{Deserialize, Serialize};
/// use specta::Type;
///
/// #[derive(Deserialize, Type)]
/// struct UserPath { id: u32 }
///
/// #[derive(Deserialize, Serialize, Type)]
/// struct User { id: u32 }
///
/// #[derive(Deserialize, Serialize, Type)]
/// struct ValidationError { message: String, location: DecodeLocation }
///
/// impl HttpStatus for ValidationError {
///     const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
/// }
///
/// impl From<DecodeError> for ValidationError {
///     fn from(error: DecodeError) -> Self {
///         Self { message: error.message, location: error.location }
///     }
/// }
///
/// // The replacement is declared like any other error.
/// const GET_USER: Endpoint<Input<UserPath>, response::Ok<User>, response::Of<ValidationError>> =
///     Endpoint::get("getUser", "/users/:id");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new()
///     .with(GET_USER.handle(|req| async move { Ok(Responses::new(User { id: req.path.id })) }))
///     .on_decode_error::<ValidationError>();
/// router.validate().unwrap();
///
/// let replacement = router.on_decode_error_for(&router.endpoints()[0]).unwrap();
/// assert_eq!(replacement.status(), StatusCode::UNPROCESSABLE_ENTITY);
/// assert!(replacement.has_body());
///
/// // `abc` isn't a `u32`, so the path fails to decode.
/// let request = http::Request::get("/users/abc").body(ruse::Body::empty()).unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
/// assert_eq!(response.headers()["content-type"], "application/json");
/// # }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct DecodeErrorResponse {
    status: StatusCode,
    body: BodyMeta,
    encode: fn(&DecodeError) -> HttpResponse<crate::Body>,
}

impl DecodeErrorResponse {
    /// Creates the replacement for the type `T`.
    ///
    /// This stays `const` so an endpoint's `on_decode_error` is usable in a
    /// `const` endpoint definition. The metadata is built from `T`'s type
    /// parameters without calling any runtime trait method.
    pub(crate) const fn new<T>() -> Self
    where
        T: From<DecodeError> + Serialize + Type + HttpStatus + Send + 'static,
    {
        Self {
            status: T::STATUS,
            body: BodyMeta::new::<T>(
                Some(Schema::of::<T>()),
                &[Json::MEDIA_TYPE],
                BodyKind::Encoded,
            ),
            encode: encode_value::<T>,
        }
    }

    /// The status the replacement is sent with, from `T`'s
    /// [`HttpStatus`] impl.
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// The replacement's body metadata: `T`'s schema, always encoded as
    /// JSON.
    pub const fn body(&self) -> BodyMeta {
        self.body
    }

    /// Whether the replacement carries a body.
    ///
    /// `204` and `304` responses never do, whatever the type.
    pub const fn has_body(&self) -> bool {
        self.status.as_u16() != 204 && self.status.as_u16() != 304
    }

    /// The response for `error`.
    pub(crate) fn response(&self, error: &DecodeError) -> HttpResponse<crate::Body> {
        (self.encode)(error)
    }
}

/// Encodes a replacement value as JSON.
///
/// A `204` or `304` status is sent with no body and no content type, matching
/// [`DecodeErrorResponse::has_body`] and what exporters document.
fn encode_value<T>(error: &DecodeError) -> HttpResponse<crate::Body>
where
    T: From<DecodeError> + Serialize + HttpStatus + 'static,
{
    let value = T::from(error.clone());
    if matches!(T::STATUS, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED) {
        let mut response = HttpResponse::new(crate::Body::empty());
        *response.status_mut() = T::STATUS;
        response
    } else if let Ok(body) = codec::to_json(&value) {
        let mut response = HttpResponse::new(crate::Body::from(body));
        *response.status_mut() = T::STATUS;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        response
    } else {
        let mut response = HttpResponse::new(crate::Body::empty());
        *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        response
    }
}

/// The replacement that applies while decoding one request.
#[derive(Clone, Debug, Default)]
pub(crate) struct DecodeErrors(Option<std::sync::Arc<DecodeErrorResponse>>);

impl DecodeErrors {
    /// No replacement, or the one that applies.
    #[inline]
    pub(crate) fn new(replacement: Option<std::sync::Arc<DecodeErrorResponse>>) -> Self {
        Self(replacement)
    }

    /// The response for a decode failure.
    pub(crate) fn response(&self, error: &DecodeError) -> HttpResponse<crate::Body> {
        match &self.0 {
            Some(replacement) => replacement.response(error),
            None => default_response(error),
        }
    }
}

/// The `400` response used when nothing replaces it.
fn default_response(error: &DecodeError) -> HttpResponse<crate::Body> {
    let mut response =
        HttpResponse::new(crate::Body::from(codec::to_json(error).unwrap_or_default()));
    *response.status_mut() = StatusCode::BAD_REQUEST;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

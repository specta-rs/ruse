//! The predefined error types.
//!
//! Each type is a unit struct that is sent as an Effect-style tagged object,
//! such as `{"_tag":"NotFound"}`, with the matching status. Use it as an
//! ordinary error body:
//!
//! ```
//! use ruse::{Endpoint, Errors, ReplyOf, RequestOf, Responses, Router, errors, response, Input};
//! use ruse::client::{Args, ClientError};
//! # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! # struct UserPath { id: u32 }
//! # #[derive(Debug, serde::Deserialize, serde::Serialize, specta::Type)]
//! # struct User { id: u32 }
//!
//! type GetUserApi = Endpoint<
//!     Input<UserPath>,
//!     response::Ok<User>,
//!     (response::Of<errors::NotFound>, response::Of<errors::Forbidden>),
//! >;
//!
//! const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id")
//!     // The 404 has no body; the 403 is sent as `{"_tag":"Forbidden"}`.
//!     .errors((errors::NotFound::no_content(), ruse::Response::new()));
//!
//! async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
//!     match req.path.id {
//!         0 => Err(Errors::new(errors::NotFound)),
//!         1 => Err(Errors::new(errors::Forbidden)),
//!         id => Ok(Responses::new(User { id })),
//!     }
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let client = ruse::test::client(Router::new().with(GET_USER.handle(get_user)));
//! let args = Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload);
//! let Err(ClientError::Declared(error)) = GET_USER.call(&client, args).await else {
//!     panic!("expected a declared error");
//! };
//! assert!(error.is::<errors::Forbidden, _>());
//! # }
//! ```
//!
//! [`NotFound::no_content()`] declares the error without a body, so the
//! response is just the status.
//!
//! On the wire each type is a JSON object with one `_tag` field, matching
//! Effect's tagged errors, and its JSON Schema is that exact object. Any other
//! field is ignored when decoding:
//!
//! ```
//! use ruse::errors;
//!
//! assert_eq!(serde_json::to_string(&errors::NotFound).unwrap(), r#"{"_tag":"NotFound"}"#);
//! let error: errors::Conflict = serde_json::from_str(r#"{"_tag":"Conflict"}"#).unwrap();
//! assert_eq!(error, errors::Conflict);
//! assert!(serde_json::from_str::<errors::Conflict>(r#"{"_tag":"NotFound"}"#).is_err());
//! ```
//!
//! The status aliases in [`ruse::response`](crate::response) have the same
//! names (`response::NotFound`, `response::Unauthorized`, ..) but they name
//! a status, not a body. The types here are bodies, used as
//! `response::Of<errors::NotFound>` or passed to `Errors::new`.
//!
//! Every type converts from [`DecodeError`], so it can also replace the
//! default `400` with
//! [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error); the
//! message is dropped. For an error with fields, define your own type with an
//! [`HttpStatus`] impl.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeStruct};
use specta::{
    Type, Types,
    datatype::{DataType, Enum, Field, Struct, Variant},
};

use crate::{DecodeError, HttpStatus, response::Response, status};
use http::StatusCode;

/// Defines one predefined error type.
macro_rules! error {
    (
        $(#[$meta:meta])*
        $name:ident, $status:expr
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub struct $name;

        impl HttpStatus for $name {
            const STATUS: StatusCode = $status;
        }

        /// Converts a decode failure so the type can replace the default
        /// `400 DecodeError` with
        /// [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error).
        ///
        /// The tag carries no message, so the details are dropped. Use a
        /// struct that keeps them when the client needs them.
        impl From<DecodeError> for $name {
            fn from(_: DecodeError) -> Self {
                Self
            }
        }

        impl $name {
            /// Declares this error with no body.
            ///
            /// The response is just the status: no body and no content type.
            /// The handler still returns the value with
            /// [`Errors::new`](crate::Errors::new), so the status stays
            /// reachable through the endpoint's error union.
            pub const fn no_content() -> Response<status::Of, Self> {
                Response::new().no_content()
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut state = serializer.serialize_struct(stringify!($name), 1)?;
                state.serialize_field("_tag", stringify!($name))?;
                state.end()
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Tagged;

                impl<'de> de::Visitor<'de> for Tagged {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        write!(f, "the object {{\"_tag\": \"{}\"}}", stringify!($name))
                    }

                    fn visit_map<A: de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut tag: Option<String> = None;
                        while let Some(key) = map.next_key::<String>()? {
                            if key == "_tag" {
                                if tag.is_some() {
                                    return Err(de::Error::duplicate_field("_tag"));
                                }
                                tag = Some(map.next_value()?);
                            } else {
                                map.next_value::<de::IgnoredAny>()?;
                            }
                        }
                        match tag.as_deref() {
                            Some(value) if value == stringify!($name) => Ok($name),
                            Some(value) => Err(de::Error::custom(format!(
                                "expected `_tag` to be \"{}\", found \"{value}\"",
                                stringify!($name)
                            ))),
                            None => Err(de::Error::missing_field("_tag")),
                        }
                    }
                }

                deserializer.deserialize_struct(stringify!($name), &["_tag"], Tagged)
            }
        }

        impl Type for $name {
            fn definition(_types: &mut Types) -> DataType {
                // The JSON Schema must be the exact tagged object:
                // `{"_tag": "NotFound"}`. A single-variant unit enum renders
                // as the string constant the tag must equal.
                let mut tag = Enum::default();
                tag.variants
                    .push((stringify!($name).into(), Variant::unit()));
                Struct::named()
                    .field(
                        "_tag",
                        Field::new(DataType::Enum(tag)).docs("The error's tag."),
                    )
                    .build()
            }
        }
    };
}

error! {
    /// `400 Bad Request`: the request is malformed.
    ///
    /// Unlike [`response::BadRequest`](crate::response::BadRequest), this is
    /// a body, sent as `{"_tag":"BadRequest"}`.
    BadRequest, StatusCode::BAD_REQUEST
}

error! {
    /// `401 Unauthorized`: the request has no valid credentials.
    ///
    /// Unlike [`response::Unauthorized`](crate::response::Unauthorized),
    /// this is a body, sent as `{"_tag":"Unauthorized"}`.
    Unauthorized, StatusCode::UNAUTHORIZED
}

error! {
    /// `403 Forbidden`: the credentials are valid but not allowed.
    ///
    /// Unlike [`response::Forbidden`](crate::response::Forbidden), this is a
    /// body, sent as `{"_tag":"Forbidden"}`.
    Forbidden, StatusCode::FORBIDDEN
}

error! {
    /// `404 Not Found`: the resource doesn't exist.
    ///
    /// Unlike [`response::NotFound`](crate::response::NotFound), this is a
    /// body, sent as `{"_tag":"NotFound"}`.
    NotFound, StatusCode::NOT_FOUND
}

error! {
    /// `405 Method Not Allowed`: the resource exists but not for this method.
    ///
    /// The router answers an unknown method with `405` by itself, including an
    /// `Allow` header. This body is for a handler that makes the same
    /// decision.
    MethodNotAllowed, StatusCode::METHOD_NOT_ALLOWED
}

error! {
    /// `406 Not Acceptable`: none of the request's `Accept` media types is
    /// available.
    ///
    /// Ruse's content negotiation falls back to the first media type instead
    /// of answering `406`; this body is for a handler that negotiates itself.
    NotAcceptable, StatusCode::NOT_ACCEPTABLE
}

error! {
    /// `408 Request Timeout`: the client took too long.
    RequestTimeout, StatusCode::REQUEST_TIMEOUT
}

error! {
    /// `409 Conflict`: the request conflicts with the resource's state.
    ///
    /// Unlike [`response::Conflict`](crate::response::Conflict), this is a
    /// body, sent as `{"_tag":"Conflict"}`.
    Conflict, StatusCode::CONFLICT
}

error! {
    /// `410 Gone`: the resource existed and is permanently unavailable.
    Gone, StatusCode::GONE
}

error! {
    /// `422 Unprocessable Entity`: the request is well-formed but invalid.
    ///
    /// Unlike
    /// [`response::UnprocessableEntity`](crate::response::UnprocessableEntity),
    /// this is a body, sent as `{"_tag":"UnprocessableEntity"}`.
    UnprocessableEntity, StatusCode::UNPROCESSABLE_ENTITY
}

error! {
    /// `500 Internal Server Error`: the handler failed.
    ///
    /// Unlike
    /// [`response::InternalServerError`](crate::response::InternalServerError),
    /// this is a body, sent as `{"_tag":"InternalServerError"}`.
    InternalServerError, StatusCode::INTERNAL_SERVER_ERROR
}

error! {
    /// `501 Not Implemented`: the method isn't supported.
    NotImplemented, StatusCode::NOT_IMPLEMENTED
}

error! {
    /// `503 Service Unavailable`: the server is temporarily unavailable.
    ServiceUnavailable, StatusCode::SERVICE_UNAVAILABLE
}

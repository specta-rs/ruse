//! Client failures.

use std::fmt;

use bytes::Bytes;
use http::{HeaderMap, StatusCode};

use crate::{DecodeError, body::BoxError};

/// Why a client call failed.
///
/// A response with a declared error is [`Declared`](Self::Declared);
/// everything else that stops a call from returning the endpoint's typed
/// result is one of the other variants.
pub enum ClientError<E> {
    /// The server returned one of the endpoint's declared errors.
    Declared(E),
    /// The server answered `400` with its default [`DecodeError`] body, so
    /// the request couldn't be decoded.
    ///
    /// A declared `400` error wins when its body decodes. When a declared
    /// `400` error exists but its body doesn't decode, the client tries the
    /// default `DecodeError` next and reports it here.
    ///
    /// An endpoint that replaces the decode error with
    /// [`Endpoint::on_decode_error`](crate::Endpoint::on_decode_error) must
    /// declare the replacement, so it comes back as
    /// [`Declared`](Self::Declared) instead.
    DecodeFailed(DecodeError),
    /// The server answered with a status no declaration covers.
    Unexpected {
        /// The status the server sent.
        status: StatusCode,
        /// The response headers.
        headers: HeaderMap,
        /// The response body.
        body: Bytes,
    },
    /// A buffered response body is larger than the client's
    /// [`max_response_size`](crate::client::Client::max_response_size).
    ///
    /// A streamed [`Body`](crate::Body) response isn't reported here: it's
    /// handed over with the limit applied, so reading past it fails instead.
    TooLarge {
        /// The limit the response exceeded, in bytes.
        limit: usize,
    },
    /// The transport failed, such as a connection error or a body that
    /// failed while being read.
    Transport(BoxError),
    /// The arguments couldn't be encoded into a request.
    Encode(String),
    /// A declared response couldn't be decoded.
    Decode(String),
    /// The endpoint isn't part of the client's [`Routes`](crate::client::Routes),
    /// or it is mounted more than once and the client can't choose.
    Route(String),
}

impl<E> fmt::Debug for ClientError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declared(_) => f.write_str("Declared(..)"),
            Self::DecodeFailed(error) => f.debug_tuple("DecodeFailed").field(error).finish(),
            Self::Unexpected {
                status,
                headers,
                body,
            } => f
                .debug_struct("Unexpected")
                .field("status", status)
                .field("headers", headers)
                .field("body", &body.len())
                .finish(),
            Self::TooLarge { limit } => f.debug_struct("TooLarge").field("limit", limit).finish(),
            Self::Transport(error) => f.debug_tuple("Transport").field(error).finish(),
            Self::Encode(message) => f.debug_tuple("Encode").field(message).finish(),
            Self::Decode(message) => f.debug_tuple("Decode").field(message).finish(),
            Self::Route(message) => f.debug_tuple("Route").field(message).finish(),
        }
    }
}

impl<E> fmt::Display for ClientError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Declared(_) => f.write_str("the server returned a declared error"),
            Self::DecodeFailed(error) => {
                write!(f, "the server couldn't decode the request: {error}")
            }
            Self::Unexpected { status, .. } => {
                write!(f, "the server answered with the undeclared status {status}")
            }
            Self::TooLarge { limit } => {
                write!(f, "the response is larger than the {limit} byte limit")
            }
            Self::Transport(error) => write!(f, "the transport failed: {error}"),
            Self::Encode(message) => write!(f, "the request couldn't be encoded: {message}"),
            Self::Decode(message) => write!(f, "the response couldn't be decoded: {message}"),
            Self::Route(message) => write!(f, "the route couldn't be resolved: {message}"),
        }
    }
}

impl<E> std::error::Error for ClientError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::DecodeFailed(error) => Some(error),
            Self::Transport(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// A failure while building or sending a request, before it's decoded.
pub(crate) enum RequestError {
    /// The client has no route for the endpoint, or it is ambiguous.
    Route(String),
    /// The arguments couldn't be encoded.
    Encode(String),
    /// The transport failed.
    Transport(BoxError),
}

impl From<String> for RequestError {
    fn from(message: String) -> Self {
        Self::Encode(message)
    }
}

impl<E> From<RequestError> for ClientError<E> {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::Route(message) => Self::Route(message),
            RequestError::Encode(message) => Self::Encode(message),
            RequestError::Transport(error) => Self::Transport(error),
        }
    }
}

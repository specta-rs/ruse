//! Decoding a response back into a declared value.

use std::{
    any::{Any, TypeId},
    future::Future,
};

use bytes::Bytes;
use http::{HeaderMap, StatusCode, header};
use serde::{Serialize, de::DeserializeOwned};
use specta::Type;

use crate::{
    DecodeError,
    body::{Body, CollectError},
    client::ClientError,
    codec::{self, DecodeSet, EncodeSet},
    encoded::Encoded,
    meta::BodyMeta,
    response::{
        Declare, MatchesStatus, NoHeaders, Response, ResponseBody, WithHeaders, WithStatus,
    },
    union::{DecodeOutput, DecodeResponses, Errors, ResponseSet, Responses},
};

/// Decodes a declared response body.
///
/// Implemented for plain values (JSON), [`Encoded`] codecs that can decode,
/// and [`Body`]. Streams, [`Sse`](crate::sse::Sse)s and
/// [`WebSocket`](crate::ws::WebSocket)s aren't supported: they're read through
/// [`Endpoint::call_raw`](crate::Endpoint::call_raw). Users never implement it
/// by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the client can't decode `{Self}` from a response",
    label = "no client decoder",
    note = "buffered bodies, `Json`, `Form`, `Text`, `Bytes`, `Xml` and `Accepts` are decoded",
    note = "streams, `Sse` and `WebSocket` responses are read with `Endpoint::call_raw`"
)]
pub trait DecodeBody: ResponseBody {
    /// Decodes the response body.
    fn decode(
        meta: BodyMeta,
        content_type: Option<&str>,
        body: Body,
    ) -> impl Future<Output = Result<Self::Value, String>> + Send;
}

impl<T> DecodeBody for T
where
    T: DeserializeOwned + Type + Serialize + Send + 'static,
{
    async fn decode(_: BodyMeta, _: Option<&str>, body: Body) -> Result<Self::Value, String> {
        let bytes = body.collect().await.map_err(|error| error.to_string())?;
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())
    }
}

impl<C, T> DecodeBody for Encoded<C, T>
where
    C: DecodeSet<T> + EncodeSet<T>,
    T: Type + Send + 'static,
{
    async fn decode(
        _: BodyMeta,
        content_type: Option<&str>,
        body: Body,
    ) -> Result<Self::Value, String> {
        let bytes = body.collect().await.map_err(|error| error.to_string())?;
        let index = content_type
            .and_then(|content_type| {
                C::MEDIA
                    .iter()
                    .position(|media| codec::media_matches(media.content_type(), content_type))
            })
            .unwrap_or(0);
        C::decode(index, bytes)
    }
}

impl DecodeBody for Body {
    fn decode(
        _: BodyMeta,
        _: Option<&str>,
        body: Body,
    ) -> impl Future<Output = Result<Self::Value, String>> + Send {
        std::future::ready(Ok(body))
    }
}

impl<S: 'static, B> DecodeBody for WithStatus<S, B>
where
    B: DecodeBody,
    <B as ResponseBody>::StatusTag: MatchesStatus<S>,
{
    async fn decode(
        meta: BodyMeta,
        content_type: Option<&str>,
        body: Body,
    ) -> Result<Self::Value, String> {
        B::decode(meta, content_type, body)
            .await
            .map(WithStatus::new)
    }
}

/// Turns a declaration's typed headers back into the handler's value.
///
/// Implemented for [`NoHeaders`] and for a serializable headers type. Users
/// never implement it by hand.
///
/// Response headers are decoded with the server's own rule, so a list header
/// such as `x-tag: a, b` decodes as two values: repeated lines are combined
/// and a list field splits on `,`.
#[doc(hidden)]
pub trait DecodeHeaders<B: ResponseBody>: Sized {
    /// The value the union hands the caller.
    type Value: Send + 'static;

    /// Decodes the response's typed headers.
    fn decode(headers: &HeaderMap) -> Result<Self, String>;

    /// Puts the body and headers back together.
    fn wrap(value: B::Value, headers: Self) -> Self::Value;

    /// Takes the body value out of a
    /// [`no_content`](crate::Response::no_content) declaration's default, so
    /// the response's real headers can replace the default ones.
    fn body_from_default(default: Box<dyn Any + Send>) -> Result<B::Value, String>;
}

impl<B: ResponseBody> DecodeHeaders<B> for NoHeaders {
    type Value = B::Value;

    fn decode(_: &HeaderMap) -> Result<Self, String> {
        Ok(Self)
    }

    fn wrap(value: B::Value, _: Self) -> Self::Value {
        value
    }

    fn body_from_default(default: Box<dyn Any + Send>) -> Result<B::Value, String> {
        default
            .downcast::<B::Value>()
            .map(|value| *value)
            .map_err(|_| "the declaration's default value has the wrong type".to_owned())
    }
}

impl<B, H> DecodeHeaders<B> for H
where
    B: ResponseBody,
    H: DeserializeOwned + Serialize + Type + Send + 'static,
{
    type Value = WithHeaders<B::Value, H>;

    fn decode(headers: &HeaderMap) -> Result<Self, String> {
        codec::from_headers(headers)
    }

    fn wrap(value: B::Value, headers: Self) -> Self::Value {
        WithHeaders(value, headers)
    }

    fn body_from_default(default: Box<dyn Any + Send>) -> Result<B::Value, String> {
        default
            .downcast::<WithHeaders<B::Value, H>>()
            .map(|value| value.0)
            .map_err(|_| "the declaration's default value has the wrong type".to_owned())
    }
}

/// Builds the value of a declaration that carries no body.
///
/// The body is `()` or, for a
/// [`no_content`](crate::Response::no_content) declaration, `B::default()`;
/// the typed headers are decoded from the response rather than defaulted.
fn decode_bodyless<B, H>(
    declaration: &impl Declare,
    headers: &HeaderMap,
) -> Result<Box<dyn Any + Send>, String>
where
    B: DecodeBody,
    H: DecodeHeaders<B>,
{
    let meta = declaration.meta();
    let value = if meta.body.value_type() == TypeId::of::<()>() {
        <B as ResponseBody>::unit()
            .ok_or_else(|| "the declaration's body type isn't `()`".to_owned())?
    } else if let Some(default) = meta.bodyless_value {
        H::body_from_default(default())?
    } else {
        return Err("the declaration has no body, and its value can't be recreated".to_owned());
    };
    let headers = H::decode(headers)?;
    Ok(Box::new(H::wrap(value, headers)))
}

/// Decodes one declaration, including a bodyless one.
///
/// Users never implement it by hand.
#[doc(hidden)]
pub trait DecodeDeclaration: Declare {
    /// Decodes the response's body and typed headers.
    fn decode(
        &self,
        headers: &HeaderMap,
        body: Body,
    ) -> impl Future<Output = Result<Box<dyn Any + Send>, String>> + Send;
}

impl<S, B, H> DecodeDeclaration for Response<S, B, H>
where
    Self: Declare,
    B: DecodeBody,
    H: DecodeHeaders<B>,
{
    async fn decode(&self, headers: &HeaderMap, body: Body) -> Result<Box<dyn Any + Send>, String> {
        let meta = self.meta();
        if !meta.has_body() {
            return decode_bodyless::<B, H>(self, headers);
        }
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        let value = B::decode(meta.body, content_type, body).await?;
        let headers = H::decode(headers)?;
        Ok(Box::new(H::wrap(value, headers)))
    }
}

/// Decodes a declaration that has no body, such as every `HEAD` response.
///
/// A response to `HEAD` never carries a body, whatever its declaration says,
/// so the client builds the declared value the way it builds a bodyless one
/// instead of trying to decode an empty body. The typed headers are still
/// decoded from the response. Users never implement it by hand.
#[doc(hidden)]
pub trait DecodeBodyless {
    /// Decodes the declaration whose status is `status`, or `None` when no
    /// declaration matches it.
    fn decode_bodyless(
        &self,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Option<Result<Box<dyn Any + Send>, String>>;
}

impl DecodeBodyless for () {
    fn decode_bodyless(
        &self,
        _: StatusCode,
        _: &HeaderMap,
    ) -> Option<Result<Box<dyn Any + Send>, String>> {
        None
    }
}

impl<S, B, H> DecodeBodyless for Response<S, B, H>
where
    Self: Declare,
    B: DecodeBody,
    H: DecodeHeaders<B>,
{
    fn decode_bodyless(
        &self,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Option<Result<Box<dyn Any + Send>, String>> {
        (self.meta().status() == status).then(|| decode_bodyless::<B, H>(self, headers))
    }
}

macro_rules! decode_bodyless_tuples {
    ($(($($name:ident $index:tt),+);)+) => {$(
        impl<$($name),+> DecodeBodyless for ($($name,)+)
        where
            $($name: Declare + DecodeBodyless),+
        {
            fn decode_bodyless(
                &self,
                status: StatusCode,
                headers: &HeaderMap,
            ) -> Option<Result<Box<dyn Any + Send>, String>> {
                $(
                    if self.$index.meta().status() == status {
                        return self.$index.decode_bodyless(status, headers);
                    }
                )+
                None
            }
        }
    )+};
}

decode_bodyless_tuples! {
    (A0 0);
    (A0 0, A1 1);
    (A0 0, A1 1, A2 2);
    (A0 0, A1 1, A2 2, A3 3);
    (A0 0, A1 1, A2 2, A3 3, A4 4);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12, A13 13);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12, A13 13, A14 14);
    (A0 0, A1 1, A2 2, A3 3, A4 4, A5 5, A6 6, A7 7, A8 8, A9 9, A10 10, A11 11, A12 12, A13 13, A14 14, A15 15);
}

impl<S, B, H> DecodeResponses for Response<S, B, H>
where
    Self: Declare + DecodeDeclaration,
{
    async fn decode(&self, status: StatusCode, headers: &HeaderMap, body: Body) -> DecodeOutput {
        if self.meta().status() == status {
            (
                Some(DecodeDeclaration::decode(self, headers, body).await),
                Body::empty(),
            )
        } else {
            (None, body)
        }
    }
}

impl DecodeResponses for () {
    fn decode(
        &self,
        _: StatusCode,
        _: &HeaderMap,
        body: Body,
    ) -> impl Future<Output = DecodeOutput> + Send {
        std::future::ready((None, body))
    }
}

/// Decodes a response into the endpoint's typed result.
///
/// A `HEAD` response is decoded as bodyless. A `400` keeps its bytes so a
/// declared `400` error that doesn't decode can fall back to the default
/// [`DecodeError`] and report [`ClientError::DecodeFailed`]. `limit` is the
/// client's response size limit: a buffered body larger than it is
/// [`ClientError::TooLarge`], and a streamed [`Body`] response is handed back
/// with the limit applied.
pub(crate) async fn decode_response<Out, Err>(
    responses: Out,
    errors: Err,
    status: StatusCode,
    headers: &HeaderMap,
    body: Body,
    head: bool,
    limit: Option<usize>,
) -> Result<Responses<Out>, ClientError<Errors<Err>>>
where
    Out: ResponseSet + DecodeResponses + DecodeBodyless,
    Err: ResponseSet + DecodeResponses + DecodeBodyless,
{
    let response_metas = responses.metas();
    let error_metas = errors.metas();

    if head {
        if let Some(decoded) = DecodeBodyless::decode_bodyless(&responses, status, headers) {
            return match decoded {
                Ok(value) => Ok(Responses::from_boxed(value)),
                Err(error) => Err(ClientError::Decode(format!(
                    "the declared {status} response has no body to decode: {error}"
                ))),
            };
        }
        if let Some(decoded) = DecodeBodyless::decode_bodyless(&errors, status, headers) {
            return match decoded {
                Ok(value) => Err(ClientError::Declared(Errors::from_boxed(value))),
                Err(error) => Err(ClientError::Decode(format!(
                    "the declared {status} error has no body to decode: {error}"
                ))),
            };
        }
        // An endpoint with no success declarations answers 204 with no body.
        if response_metas.is_empty() && status == StatusCode::NO_CONTENT {
            return Ok(Responses::from_boxed(Box::new(())));
        }
        return Err(ClientError::Unexpected {
            status,
            headers: headers.clone(),
            body: Bytes::new(),
        });
    }

    // A streamed `Body` response is handed over as it arrives, so the limit
    // is applied to the body itself. Every other declaration is buffered by
    // its decoder, so read it here first, where the limit can be reported as
    // `TooLarge` rather than as a decode error.
    let matched = response_metas
        .iter()
        .chain(error_metas.iter())
        .find(|meta| meta.status() == status);
    let streamed = matched.is_some_and(|meta| meta.body().value_type() == TypeId::of::<Body>());
    // A bodyless declaration ignores the body, so it isn't read.
    let bodyless = matched.is_some_and(|meta| !meta.has_body());

    // A 400 can carry the default `DecodeError` even when a declared 400
    // error doesn't decode, so keep its bytes for the fallback.
    let (body, buffered) = if status == StatusCode::BAD_REQUEST {
        let bytes = read_body(body, limit).await?;
        (Body::from(bytes.clone()), Some(bytes))
    } else if streamed {
        (limited(body, limit), None)
    } else if bodyless {
        (body, None)
    } else {
        (Body::from(read_body(body, limit).await?), None)
    };

    let (decoded, body) = responses.decode(status, headers, body).await;
    match decoded {
        Some(Ok(value)) => return Ok(Responses::from_boxed(value)),
        Some(Err(error)) => {
            return Err(ClientError::Decode(format!(
                "the declared {status} response couldn't be decoded: {error}"
            )));
        }
        None => {}
    }

    let (decoded, body) = errors.decode(status, headers, body).await;
    match decoded {
        Some(Ok(value)) => return Err(ClientError::Declared(Errors::from_boxed(value))),
        Some(Err(error)) => {
            if let Some(error) = decode_error(buffered.as_ref()) {
                return Err(ClientError::DecodeFailed(error));
            }
            return Err(ClientError::Decode(format!(
                "the declared {status} error couldn't be decoded: {error}"
            )));
        }
        None => {}
    }

    // An endpoint with no success declarations answers 204 with no body.
    if response_metas.is_empty() && status == StatusCode::NO_CONTENT {
        return Ok(Responses::from_boxed(Box::new(())));
    }

    if let Some(error) = decode_error(buffered.as_ref()) {
        return Err(ClientError::DecodeFailed(error));
    }
    let bytes = match buffered {
        Some(bytes) => bytes,
        None => read_body(body, limit).await?,
    };
    Err(ClientError::Unexpected {
        status,
        headers: headers.clone(),
        body: bytes,
    })
}

/// Reads `body`, enforcing the client's response size limit.
async fn read_body<E>(body: Body, limit: Option<usize>) -> Result<Bytes, ClientError<E>> {
    match body.collect_limited(limit.map(|limit| limit as u64)).await {
        Ok(bytes) => Ok(bytes),
        // `collect_limited` only reports `TooLarge` when it has a limit.
        Err(CollectError::TooLarge) => Err(ClientError::TooLarge {
            limit: limit.expect("a body without a limit cannot be too large"),
        }),
        Err(CollectError::Read(error)) => Err(ClientError::Decode(error.to_string())),
    }
}

/// Applies the response size limit to a body the caller reads itself.
fn limited(body: Body, limit: Option<usize>) -> Body {
    match limit {
        Some(limit) => body.limited(limit as u64),
        None => body,
    }
}

/// Parses the default `400 DecodeError` body, when it was buffered.
fn decode_error(buffered: Option<&Bytes>) -> Option<DecodeError> {
    buffered.and_then(|bytes| serde_json::from_slice(bytes).ok())
}

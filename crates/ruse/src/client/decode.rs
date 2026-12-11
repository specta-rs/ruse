//! Decoding a response back into a declared value.

use std::{any::Any, future::Future};

use http::{HeaderMap, StatusCode, header};
use serde::{Serialize, de::DeserializeOwned};
use specta::Type;

use crate::{
    DecodeError,
    body::Body,
    client::ClientError,
    codec::{self, DecodeSet, EncodeSet},
    encoded::Encoded,
    meta::BodyMeta,
    response::{Declare, NoHeaders, Response, ResponseBody, WithHeaders},
    union::{DecodeOutput, DecodeResponses, Errors, ResponseSet, Responses},
};

/// Decodes a declared response body.
///
/// Implemented for plain values (JSON), [`Encoded`] codecs that can decode,
/// and [`Body`]. Streams, `Sse`s and `WebSocket`s aren't supported: they're
/// read through [`Endpoint::call_raw`](crate::Endpoint::call_raw). Users never
/// implement it by hand.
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

/// Turns a declaration's typed headers back into the handler's value.
///
/// Implemented for [`NoHeaders`] and for a serializable headers type. Users
/// never implement it by hand.
#[doc(hidden)]
pub trait DecodeHeaders<B: ResponseBody>: Sized {
    /// The value the union hands the caller.
    type Value: Send + 'static;

    /// Decodes the response's typed headers.
    fn decode(headers: &HeaderMap) -> Result<Self, String>;

    /// Puts the body and headers back together.
    fn wrap(value: B::Value, headers: Self) -> Self::Value;
}

impl<B: ResponseBody> DecodeHeaders<B> for NoHeaders {
    type Value = B::Value;

    fn decode(_: &HeaderMap) -> Result<Self, String> {
        Ok(Self)
    }

    fn wrap(value: B::Value, _: Self) -> Self::Value {
        value
    }
}

impl<B, H> DecodeHeaders<B> for H
where
    B: ResponseBody,
    H: DeserializeOwned + Serialize + Type + Send + 'static,
{
    type Value = WithHeaders<B::Value, H>;

    fn decode(headers: &HeaderMap) -> Result<Self, String> {
        let pairs = headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    value.to_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        codec::from_pairs(pairs)
    }

    fn wrap(value: B::Value, headers: Self) -> Self::Value {
        WithHeaders(value, headers)
    }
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
            if let Some(default) = meta.bodyless_value {
                return Ok(default());
            }
            if meta.body.value_type() == std::any::TypeId::of::<()>() {
                return Ok(Box::new(()));
            }
            return Err("the declaration has no body and its value can't be recreated".into());
        }
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        let value = B::decode(meta.body, content_type, body).await?;
        let headers = H::decode(headers)?;
        Ok(Box::new(H::wrap(value, headers)))
    }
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
pub(crate) async fn decode_response<Out, Err>(
    responses: Out,
    errors: Err,
    status: StatusCode,
    headers: &HeaderMap,
    body: Body,
) -> Result<Responses<Out>, ClientError<Errors<Err>>>
where
    Out: ResponseSet + DecodeResponses,
    Err: ResponseSet + DecodeResponses,
{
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
            return Err(ClientError::Decode(format!(
                "the declared {status} error couldn't be decoded: {error}"
            )));
        }
        None => {}
    }

    // An endpoint with no success declarations answers 204 with no body.
    if responses.metas().is_empty() && status == StatusCode::NO_CONTENT {
        return Ok(Responses::from_boxed(Box::new(())));
    }

    let bytes = body
        .collect()
        .await
        .map_err(|error| ClientError::Decode(error.to_string()))?;
    if status == StatusCode::BAD_REQUEST
        && let Ok(error) = serde_json::from_slice::<DecodeError>(&bytes)
    {
        return Err(ClientError::DecodeFailed(error));
    }
    Err(ClientError::Unexpected {
        status,
        headers: headers.clone(),
        body: bytes,
    })
}

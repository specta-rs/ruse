//! The arguments a client call takes.

use std::fmt;

use serde::Serialize;
use specta::Type;

use crate::{
    body::Body,
    codec::{self, Codec, DecodeSet, EncodeSet},
    encoded::Encoded,
    input::{NoPayload, PayloadPart},
    meta::MediaType,
};

/// The arguments of a call, in the same shape as
/// [`Request`](crate::Request).
///
/// Each field has the type the endpoint declares, and parts the endpoint
/// doesn't have are `()` (or [`NoPayload`] for the payload):
///
/// ```ignore
/// type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>>;
///
/// let args = Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload);
/// let responses = GET_USER.call(&client, args).await?;
/// ```
///
/// [`Args::default`] works when every part is `Default`.
pub struct Args<In: crate::InputType> {
    /// The path parameters.
    pub path: In::Path,
    /// The query parameters.
    pub query: In::Query,
    /// The typed request headers.
    pub headers: In::Headers,
    /// The payload, as the handler would read it.
    pub payload: <In::Payload as PayloadPart>::Value,
}

impl<In: crate::InputType> Args<In> {
    /// Builds the arguments for one call.
    ///
    /// The parts are positional, matching the endpoint's input: path, query,
    /// headers and payload.
    pub fn new(
        path: In::Path,
        query: In::Query,
        headers: In::Headers,
        payload: <In::Payload as PayloadPart>::Value,
    ) -> Self {
        Self {
            path,
            query,
            headers,
            payload,
        }
    }
}

impl<In: crate::InputType> Default for Args<In>
where
    In::Path: Default,
    In::Query: Default,
    In::Headers: Default,
    <In::Payload as PayloadPart>::Value: Default,
{
    fn default() -> Self {
        Self {
            path: In::Path::default(),
            query: In::Query::default(),
            headers: In::Headers::default(),
            payload: <In::Payload as PayloadPart>::Value::default(),
        }
    }
}

impl<In: crate::InputType> fmt::Debug for Args<In> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Args").finish_non_exhaustive()
    }
}

/// Keeps [`ClientPayload`] closed: every impl lives in this crate, so a new
/// payload kind can be added without a user impl.
pub(crate) mod sealed {
    /// Implemented for the payload kinds the client can encode.
    pub trait Sealed {}
}

use sealed::Sealed;

/// Encodes a payload as a request body.
///
/// Implemented for the payload kinds the client can send: a plain value
/// (JSON), [`Json`](crate::Json), [`Form`](crate::Form), [`Text`](crate::Text),
/// [`Bytes`](crate::Bytes), [`Xml`](crate::Xml), [`Accepts`](crate::Accepts)
/// and [`Body`](crate::Body). [`NoPayload`] sends no body.
///
/// `Multipart`, `MultipartStream` and `OneOf` payloads have no client
/// encoder yet; using them here is a compile error. Users never implement
/// this trait by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the client can't encode `{Self}` as a request payload",
    label = "no client encoder",
    note = "supported payloads are a plain value (JSON), `Json`, `Form`, `Text`, `Bytes`, `Xml`, `Accepts` and `Body`",
    note = "`Multipart`, `MultipartStream` and `OneOf` payloads have no client encoder yet; send them with `Transport` directly"
)]
pub trait ClientPayload: PayloadPart + Sealed {
    /// Encodes the handler-side value into a body and its content type.
    ///
    /// The endpoint's [`Payload::content_type`](crate::Payload::content_type)
    /// override is passed in and wins over the codec's own content type.
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String>;
}

impl Sealed for NoPayload {}

impl ClientPayload for NoPayload {
    fn encode(
        _: Self::Value,
        _: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        Ok((Body::empty(), None))
    }
}

#[diagnostic::do_not_recommend]
impl<T> Sealed for T where T: Serialize + PayloadPart<Value = T> + Send + 'static {}

#[diagnostic::do_not_recommend]
impl<T> ClientPayload for T
where
    T: Serialize + PayloadPart<Value = T> + Send + 'static,
{
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
        Ok((
            Body::from(bytes),
            Some(content_type.unwrap_or_else(|| codec::Json::MEDIA_TYPE.content_type())),
        ))
    }
}

impl<C, T> Sealed for Encoded<C, T>
where
    C: DecodeSet<T> + EncodeSet<T>,
    T: Type + Send + 'static,
{
}

impl<C, T> ClientPayload for Encoded<C, T>
where
    C: DecodeSet<T> + EncodeSet<T>,
    T: Type + Send + 'static,
{
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        let bytes = C::encode(0, value).map_err(|error| error.to_string())?;
        Ok((
            Body::from(bytes),
            Some(content_type.unwrap_or_else(first_media::<C>)),
        ))
    }
}

impl Sealed for Body {}

impl ClientPayload for Body {
    fn encode(
        value: Self::Value,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<&'static str>), String> {
        Ok((value, content_type))
    }
}

/// The first media type of an encoded payload, as its content type.
fn first_media<C: codec::Codecs>() -> &'static str {
    C::MEDIA
        .first()
        .map_or("application/octet-stream", |media| {
            MediaType::content_type(*media)
        })
}

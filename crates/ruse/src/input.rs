use std::{future::Future, marker::PhantomData};

use bytes::Bytes;
use http::HeaderValue;
use serde::de::DeserializeOwned;
use specta::Type;

use crate::{
    body::{Body, BoxError, CollectError},
    codec::{self, Codec, DecodeSet, Decoder},
    encoded::Encoded,
    meta::{BodyKind, BodyMeta, Format, PayloadMeta, Schema},
    payload::{Limits, PayloadOptions},
};

/// The runtime metadata of an [`Input`]'s four parts.
#[derive(Clone, Copy, Debug)]
pub struct InputMeta {
    pub(crate) path: Option<Schema>,
    pub(crate) query: Option<Schema>,
    pub(crate) headers: Option<Schema>,
    pub(crate) payload: Option<PayloadMeta>,
}

impl InputMeta {
    /// The path parameters, if the endpoint declares them.
    pub const fn path(self) -> Option<Schema> {
        self.path
    }

    /// The query parameters, if the endpoint declares them.
    pub const fn query(self) -> Option<Schema> {
        self.query
    }

    /// The typed headers, if the endpoint declares them.
    pub const fn headers(self) -> Option<Schema> {
        self.headers
    }

    /// The payload, if the endpoint declares one.
    pub const fn payload(self) -> Option<PayloadMeta> {
        self.payload
    }
}

/// The typed parts an endpoint accepts.
///
/// The defaults are "no path parameters, no query, no typed headers and no
/// payload". A `()` path, query or headers part is not declared. The payload
/// defaults to [`NoPayload`] instead, because `()` is a valid JSON payload
/// (`null`) and the endpoint needs to tell the two apart to reject
/// annotations on a payload it doesn't have.
///
/// The payload slot picks the encoding as well as the type:
///
/// | Payload                     | `req.payload`               |
/// |-----------------------------|-----------------------------|
/// | `T` or `Json<T>`            | `T`, from JSON              |
/// | `Form<T>`, `Xml<T>`         | `T`                         |
/// | `Accepts<T, (Json, Form)>`  | `T`, from either            |
/// | `Text`, `Bytes`             | `String`, `bytes::Bytes`    |
/// | [`Body`]                    | the body, as it arrives     |
/// | `Multipart<T>`              | `T`, from a buffered form   |
/// | `MultipartStream<T>`        | the parts, as they arrive   |
///
/// `Input` is only ever used as a type; it has no values.
pub struct Input<Path = (), Query = (), Headers = (), Payload = NoPayload> {
    #[allow(clippy::type_complexity)]
    _marker: PhantomData<fn() -> (Path, Query, Headers, Payload)>,
}

/// The payload of an endpoint that doesn't take one.
///
/// This is the default last parameter of [`Input`], and what the handler
/// receives in [`Request::payload`](crate::Request) for such an endpoint. The
/// request body is never read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NoPayload;

/// How a payload is decoded. Users never build it.
#[doc(hidden)]
#[derive(Debug)]
pub struct DecodeCx {
    /// The matched alternative of a `OneOf` payload; `0` otherwise.
    pub(crate) alternative: usize,
    /// The index of the matched media type in that body's metadata.
    pub(crate) index: usize,
    pub(crate) limits: Limits,
    #[cfg_attr(not(feature = "multipart"), allow(dead_code))]
    pub(crate) content_type: Option<HeaderValue>,
}

/// Why a payload could not be decoded. Users never build it.
#[doc(hidden)]
#[derive(Debug)]
pub enum PayloadError {
    /// The body exceeded a limit: `413`.
    TooLarge,
    /// The body could not be decoded: `400`.
    Decode(String),
    /// The body failed while being read: `400`.
    Read(BoxError),
}

impl From<CollectError> for PayloadError {
    fn from(error: CollectError) -> Self {
        match error {
            CollectError::TooLarge => Self::TooLarge,
            CollectError::Read(error) => Self::Read(error),
        }
    }
}

/// Reads a buffered payload within its limit.
pub(crate) async fn buffer(body: Body, limits: Limits) -> Result<Bytes, PayloadError> {
    Ok(body.collect_limited(Some(limits.buffered())).await?)
}

/// The payload metadata for `body` with the declaration's options applied.
pub(crate) const fn payload_meta(body: BodyMeta, options: &PayloadOptions) -> PayloadMeta {
    PayloadMeta {
        body: body.with_content_type(options.content_type),
        alternatives: &[],
        annotations: options.annotations,
        limits: options.limits,
    }
}

/// An [`Input`]'s payload slot.
///
/// Users never implement it by hand.
#[doc(hidden)]
pub trait PayloadPart: Sized + 'static {
    /// What the handler receives.
    type Value: Send + 'static;

    /// The payload's metadata, or `None` for [`NoPayload`].
    fn meta(options: PayloadOptions) -> Option<PayloadMeta>;

    /// Decodes the request body.
    fn decode(
        body: Body,
        cx: DecodeCx,
    ) -> impl Future<Output = Result<Self::Value, PayloadError>> + Send;
}

/// A payload that can be one alternative of a [`OneOf`](crate::OneOf).
///
/// Every payload type except [`NoPayload`] and `OneOf` itself. Users never
/// implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be an alternative of a `OneOf` payload",
    note = "alternatives are payload types such as `Json<T>`, `Form<T>` or `Multipart<T>`"
)]
pub trait Alternative: PayloadPart {
    /// The body's metadata, without the declaration's options.
    const BODY: BodyMeta;
}

impl PayloadPart for NoPayload {
    type Value = Self;

    fn meta(_: PayloadOptions) -> Option<PayloadMeta> {
        None
    }

    fn decode(_: Body, _: DecodeCx) -> impl Future<Output = Result<Self, PayloadError>> + Send {
        std::future::ready(Ok(Self))
    }
}

/// A payload with no wrapper is JSON.
impl<T> PayloadPart for T
where
    T: DeserializeOwned + Type + Send + 'static,
{
    type Value = T;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(Self::BODY, &options))
    }

    async fn decode(body: Body, cx: DecodeCx) -> Result<T, PayloadError> {
        let bytes = buffer(body, cx.limits).await?;
        <codec::Json as Decoder<T>>::decode(bytes).map_err(PayloadError::Decode)
    }
}

impl<T> Alternative for T
where
    T: DeserializeOwned + Type + Send + 'static,
{
    const BODY: BodyMeta = BodyMeta::new::<T>(
        Some(Schema::of::<T>()),
        &[codec::Json::MEDIA_TYPE],
        BodyKind::Encoded,
    );
}

impl<C, T> PayloadPart for Encoded<C, T>
where
    C: DecodeSet<T>,
    T: Type + Send + 'static,
{
    type Value = T;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(Self::BODY, &options))
    }

    async fn decode(body: Body, cx: DecodeCx) -> Result<T, PayloadError> {
        let bytes = buffer(body, cx.limits).await?;
        C::decode(cx.index, bytes).map_err(PayloadError::Decode)
    }
}

impl<C, T> Alternative for Encoded<C, T>
where
    C: DecodeSet<T>,
    T: Type + Send + 'static,
{
    const BODY: BodyMeta = BodyMeta::new::<T>(Some(Schema::of::<T>()), C::MEDIA, BodyKind::Encoded);
}

/// A streamed payload: the handler reads the body as it arrives.
impl PayloadPart for Body {
    type Value = Self;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(Self::BODY, &options))
    }

    fn decode(body: Body, cx: DecodeCx) -> impl Future<Output = Result<Self, PayloadError>> + Send {
        std::future::ready(Ok(match cx.limits.max_size() {
            Some(limit) => body.limited(limit),
            None => body,
        }))
    }
}

impl Alternative for Body {
    const BODY: BodyMeta =
        BodyMeta::new::<Self>(None, &[codec::Binary::MEDIA_TYPE], BodyKind::Stream);
}

/// Picks the alternative and media type a request's `Content-Type` selects.
///
/// A stream or binary payload without a declared content type accepts
/// anything. In a `OneOf` it is the fallback when no other alternative
/// matches the content type exactly.
pub(crate) fn match_media(
    payload: &PayloadMeta,
    content_type: Option<&HeaderValue>,
) -> Option<(usize, usize)> {
    let accepts_anything = |body: BodyMeta| {
        !body.is_overridden()
            && (matches!(body.kind(), BodyKind::Stream)
                || body
                    .media()
                    .next()
                    .is_some_and(|media| media.format() == Format::Binary))
    };
    let content_type = content_type.and_then(|value| value.to_str().ok());
    if let Some(content_type) = content_type {
        for (alternative, body) in payload.bodies().enumerate() {
            if let Some(index) = body
                .media()
                .position(|media| codec::media_matches(media.content_type(), content_type))
            {
                return Some((alternative, index));
            }
        }
    }
    payload
        .bodies()
        .position(accepts_anything)
        .map(|alternative| (alternative, 0))
}

/// A declared payload type, which [`Endpoint::payload`](crate::Endpoint::payload)
/// can annotate.
///
/// Every payload type is one except [`NoPayload`]. Users never implement it
/// by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "this endpoint has no payload to annotate",
    label = "the endpoint's payload is `{Self}`",
    note = "declare the payload in the endpoint's `Input`, for example `Input<(), (), (), CreateUser>`"
)]
pub trait DeclaredPayload {}

// `do_not_recommend` reports a missing payload as `NoPayload: DeclaredPayload`,
// with the message above, rather than as each bound `NoPayload` lacks.
#[diagnostic::do_not_recommend]
impl<T: DeserializeOwned + Type> DeclaredPayload for T {}

#[diagnostic::do_not_recommend]
impl<C, T> DeclaredPayload for Encoded<C, T> {}

#[diagnostic::do_not_recommend]
impl DeclaredPayload for Body {}

/// `T`'s schema, or `None` when `T` is `()` and the part isn't declared.
fn declared<T: Type + 'static>() -> Option<Schema> {
    (std::any::TypeId::of::<T>() != std::any::TypeId::of::<()>()).then(Schema::of::<T>)
}

/// Exposes an [`Input`]'s part types and runtime metadata.
///
/// This is how [`Request`](crate::Request) names the decoded values. Users
/// never implement it by hand.
///
/// Path, query and header parts are decoded with serde, so a type that
/// doesn't implement `Deserialize` fails to compile when the endpoint is
/// handled.
#[doc(hidden)]
pub trait InputType {
    /// The decoded path type.
    type Path: DeserializeOwned + Send;
    /// The decoded query type.
    type Query: DeserializeOwned + Send;
    /// The decoded headers type.
    type Headers: DeserializeOwned + Send;
    /// The payload declaration.
    type Payload: PayloadPart;

    /// The runtime metadata of every part, with the payload's options.
    fn metadata(payload: PayloadOptions) -> InputMeta;
}

impl<P, Q, H, B> InputType for Input<P, Q, H, B>
where
    P: DeserializeOwned + Send + Type + 'static,
    Q: DeserializeOwned + Send + Type + 'static,
    H: DeserializeOwned + Send + Type + 'static,
    B: PayloadPart,
{
    type Path = P;
    type Query = Q;
    type Headers = H;
    type Payload = B;

    fn metadata(payload: PayloadOptions) -> InputMeta {
        InputMeta {
            path: declared::<P>(),
            query: declared::<Q>(),
            headers: declared::<H>(),
            payload: B::meta(payload),
        }
    }
}

impl<Path, Query, Headers, Payload> std::fmt::Debug for Input<Path, Query, Headers, Payload> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input").finish_non_exhaustive()
    }
}

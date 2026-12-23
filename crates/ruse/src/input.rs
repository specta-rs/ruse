use std::{
    any::{Any, TypeId},
    future::Future,
    marker::PhantomData,
};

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

/// The runtime metadata of an endpoint's four input parts.
///
/// [`ErasedEndpoint::input`](crate::ErasedEndpoint::input) returns it.
/// Exporters such as [`ruse-openapi`](https://docs.rs/ruse-openapi) read it
/// to document the path, query, headers and payload without knowing the
/// endpoint's types. A part the endpoint doesn't declare is `None`.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, Responses, response, Input};
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct UserPath {
///     id: u32,
/// }
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct UpdateUser {
///     name: String,
/// }
///
/// const UPDATE_USER: Endpoint<Input<UserPath, (), (), Json<UpdateUser>>, response::NoContent> =
///     Endpoint::put("updateUser", "/users/:id");
///
/// let endpoint = UPDATE_USER.handle(|_req| async { Ok(Responses::new(())) });
/// let input = endpoint.input();
/// assert!(input.path().is_some());
/// assert!(input.query().is_none());
/// assert!(input.headers().is_none());
/// let payload = input.payload().unwrap();
/// assert_eq!(payload.body().media().next().unwrap().content_type(), "application/json");
/// assert!(!input.raw());
/// ```
#[derive(Clone, Copy, Debug)]
pub struct InputMeta {
    pub(crate) path: Option<Schema>,
    pub(crate) query: Option<Schema>,
    pub(crate) headers: Option<Schema>,
    pub(crate) payload: Option<PayloadMeta>,
    pub(crate) raw: bool,
}

impl InputMeta {
    /// The schema of the path parameters, if the endpoint declares
    /// path type, `P` in [`Input`].
    pub const fn path(self) -> Option<Schema> {
        self.path
    }

    /// The schema of the query parameters, if the endpoint declares
    /// query type, `Q` in [`Input`].
    pub const fn query(self) -> Option<Schema> {
        self.query
    }

    /// The schema of the typed headers, if the endpoint declares
    /// headers type, `H` in [`Input`].
    pub const fn headers(self) -> Option<Schema> {
        self.headers
    }

    /// The payload's metadata, if the endpoint declares one.
    ///
    /// `None` for an endpoint whose payload is [`NoPayload`].
    pub const fn payload(self) -> Option<PayloadMeta> {
        self.payload
    }

    /// The path schema, by reference.
    #[inline]
    pub(crate) const fn path_ref(&self) -> Option<&Schema> {
        self.path.as_ref()
    }

    /// The query schema, by reference.
    #[inline]
    pub(crate) const fn query_ref(&self) -> Option<&Schema> {
        self.query.as_ref()
    }

    /// The headers schema, by reference.
    #[inline]
    pub(crate) const fn headers_ref(&self) -> Option<&Schema> {
        self.headers.as_ref()
    }

    /// The payload metadata, by reference.
    #[inline]
    pub(crate) const fn payload_ref(&self) -> Option<&PayloadMeta> {
        self.payload.as_ref()
    }

    /// Whether the payload is a [`Raw`] one, handed to the handler undecoded.
    ///
    /// [`payload`](Self::payload) still describes the declared payload, so
    /// documentation is unchanged; only the server skips decoding.
    pub const fn raw(self) -> bool {
        self.raw
    }
}

/// The payload of an endpoint that doesn't take one.
///
/// This is the payload of an input without one, and what the handler
/// receives in [`Request::payload`](crate::Request) for such an endpoint. The
/// request body is never read, and the request's `Content-Type` is never
/// checked.
///
/// It is never written in an endpoint's type: leave the payload out of the
/// input instead. A client call passes it as the payload argument of
/// [`Args::new`](crate::client::Args::new).
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, NoPayload, Responses, Router, client::Args, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct UserPath {
///     id: u32,
/// }
///
/// const GET_USER_NAME: Endpoint<Input<UserPath>, response::Ok<String>> =
///     Endpoint::get("getUserName", "/users/:id/name");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(GET_USER_NAME.handle(|req| async move {
///     let NoPayload = req.payload;
///     Ok(Responses::new(format!("user {}", req.path.id)))
/// }));
///
/// let client = ruse::test::client(router);
/// let args = Args::new(UserPath { id: 7 }, (), (), NoPayload);
/// let reply = GET_USER_NAME.call(&client, args).await.unwrap();
/// assert_eq!(reply.take::<String, _>().unwrap(), "user 7");
/// # }
/// ```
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
    /// The content types each `multipart` file field accepts.
    #[cfg_attr(not(feature = "multipart"), allow(dead_code))]
    pub(crate) file_types: crate::payload::FileContentTypes,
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
    /// A part of the body has a content type the payload doesn't accept:
    /// `415`.
    #[cfg_attr(not(feature = "multipart"), allow(dead_code))]
    UnsupportedMediaType,
}

impl From<CollectError> for PayloadError {
    fn from(error: CollectError) -> Self {
        match error {
            CollectError::TooLarge => Self::TooLarge,
            CollectError::Read(error) => Self::Read(error),
        }
    }
}

/// The payload metadata for `body` with the declaration's options applied.
pub(crate) const fn payload_meta(body: BodyMeta, options: &PayloadOptions) -> PayloadMeta {
    PayloadMeta {
        body: body.with_content_type(options.content_type),
        alternatives: &[],
        annotations: options.annotations,
        limits: options.limits,
        file_types: options.file_types,
    }
}

/// An input's payload slot.
///
/// Users never implement it by hand.
#[doc(hidden)]
pub trait PayloadPart: Sized + 'static {
    /// What the handler receives.
    type Value: Send + 'static;

    /// Whether the body is handed over undecoded.
    ///
    /// A raw payload never checks the request's `Content-Type` and never
    /// answers `413` or `415`, because it reads the body itself.
    const RAW: bool = false;

    /// Whether the endpoint takes no payload at all.
    const NO_PAYLOAD: bool = false;

    /// Whether decoding needs the request's `Content-Type` header.
    const NEEDS_CONTENT_TYPE: bool = false;

    /// Whether a buffered body can be decoded without an await.
    const BUFFERED: bool = false;

    /// The payload value when `NO_PAYLOAD` is true.
    fn no_payload() -> Option<Self::Value> {
        None
    }

    /// Decodes a buffered body synchronously, when supported.
    fn decode_buffered(
        _body: &mut Body,
        _cx: DecodeCx,
    ) -> Option<Result<Self::Value, PayloadError>> {
        None
    }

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
/// Every payload type except [`NoPayload`], [`Raw`] and `OneOf` itself:
/// a plain `T`, [`Encoded`](crate::Encoded) bodies such as
/// [`Json`](crate::Json) and [`Form`](crate::Form), [`Body`],
/// [`Multipart`](crate::Multipart) and
/// [`MultipartStream`](crate::MultipartStream). Users never implement it by
/// hand.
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

    const NO_PAYLOAD: bool = true;

    fn no_payload() -> Option<Self> {
        Some(Self)
    }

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

    const BUFFERED: bool = true;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(Self::BODY, &options))
    }

    fn decode_buffered(body: &mut Body, cx: DecodeCx) -> Option<Result<T, PayloadError>> {
        let bytes = body.take_full()?;
        if bytes.len() as u64 > cx.limits.buffered() {
            return Some(Err(PayloadError::TooLarge));
        }
        Some(<codec::Json as Decoder<T>>::decode(bytes).map_err(PayloadError::Decode))
    }

    async fn decode(body: Body, cx: DecodeCx) -> Result<T, PayloadError> {
        let limit = cx.limits.buffered();
        let bytes = match body.try_into_full() {
            Ok(bytes) if bytes.len() as u64 > limit => return Err(PayloadError::TooLarge),
            Ok(bytes) => bytes,
            Err(body) => Box::pin(body.collect_limited(Some(limit))).await?,
        };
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

    const BUFFERED: bool = true;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(Self::BODY, &options))
    }

    fn decode_buffered(body: &mut Body, cx: DecodeCx) -> Option<Result<T, PayloadError>> {
        let bytes = body.take_full()?;
        if bytes.len() as u64 > cx.limits.buffered() {
            return Some(Err(PayloadError::TooLarge));
        }
        Some(C::decode(cx.index, bytes).map_err(PayloadError::Decode))
    }

    async fn decode(body: Body, cx: DecodeCx) -> Result<T, PayloadError> {
        let limit = cx.limits.buffered();
        let bytes = match body.try_into_full() {
            Ok(bytes) if bytes.len() as u64 > limit => return Err(PayloadError::TooLarge),
            Ok(bytes) => bytes,
            Err(body) => Box::pin(body.collect_limited(Some(limit))).await?,
        };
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

/// A payload the handler reads itself.
///
/// `Raw<P>` documents the payload as `P` — its schema, media type and
/// annotations still reach `OpenAPI` and the clients — but hands the body to
/// the handler undecoded, as a streamable [`Body`] in
/// [`Request::payload`](crate::Request). The `Content-Type` is never checked,
/// so the server never answers `415` for it. As with a streamed [`Body`],
/// there is no default size limit; one set with
/// [`Payload::max_size`](crate::Payload::max_size) makes reading past it
/// fail with an error the handler sees, rather than a `413`.
///
/// Use it for a webhook whose body is verified from its signature, a proxy, or
/// a body in a format Ruse doesn't know. Path, query and headers are decoded
/// as usual, and [`Request::raw`](crate::Request::raw) reaches the request's
/// untyped headers.
///
/// # Examples
///
/// ```
/// use ruse::{Body, Endpoint, Json, Raw, Responses, Router, Text, response, Input};
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct Webhook {
///     event: String,
/// }
///
/// const WEBHOOK: Endpoint<Input<(), (), (), Raw<Json<Webhook>>>, response::Ok<Text>> =
///     Endpoint::post("webhook", "/webhooks/github");
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(WEBHOOK.handle(|req| async move {
///     let signed = req.raw().headers.contains_key("x-hub-signature-256");
///     let body: Body = req.payload;
///     let bytes = body.collect().await.unwrap_or_default();
///     // Verify the signature over `bytes` here, then decode them.
///     Ok(Responses::new(format!("{} bytes, signed: {signed}", bytes.len())))
/// }));
///
/// // Any content type is accepted; the body arrives as it was sent.
/// let request = http::Request::post("/webhooks/github")
///     .header("content-type", "text/plain")
///     .header("x-hub-signature-256", "sha256=...")
///     .body(Body::from(r#"{"event":"push"}"#))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), 200);
/// assert_eq!(response.into_body().collect().await.unwrap(), "16 bytes, signed: true");
/// # }
/// ```
pub struct Raw<P>(PhantomData<fn() -> P>);

impl<P> std::fmt::Debug for Raw<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Raw")
    }
}

impl<P: PayloadPart> PayloadPart for Raw<P> {
    type Value = Body;

    const RAW: bool = true;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        P::meta(options)
    }

    /// Like a streamed [`Body`], only an explicit
    /// [`Payload::max_size`](crate::Payload::max_size) limits the body.
    fn decode(
        body: Body,
        cx: DecodeCx,
    ) -> impl Future<Output = Result<Self::Value, PayloadError>> + Send {
        std::future::ready(Ok(match cx.limits.max_size() {
            Some(limit) => body.limited(limit),
            None => body,
        }))
    }
}

/// Picks the alternative and media type a request's `Content-Type` selects.
///
/// A stream or binary payload without a declared content type accepts
/// anything. In a `OneOf` it is the fallback when no other alternative
/// matches the content type exactly.
#[inline(always)]
pub(crate) fn match_media(
    payload: &PayloadMeta,
    content_type: Option<&HeaderValue>,
) -> Option<(usize, usize)> {
    let accepts_anything = |body: &BodyMeta| {
        !body.is_overridden_ref()
            && (matches!(body.kind_ref(), BodyKind::Stream)
                || body
                    .first_media()
                    .is_some_and(|media| media.format() == Format::Binary))
    };
    let content_type = content_type.and_then(|value| value.to_str().ok());
    if let Some(content_type) = content_type {
        if payload.alternatives.is_empty() {
            let body = &payload.body;
            if body.is_overridden_ref() {
                if let Some(media) = body.first_media()
                    && codec::media_matches(media.content_type(), content_type)
                {
                    return Some((0, 0));
                }
            } else {
                for (index, media) in body.declared_media().iter().enumerate() {
                    if codec::media_matches(media.content_type(), content_type) {
                        return Some((0, index));
                    }
                }
            }
        } else {
            for (alternative, body) in payload.alternatives.iter().enumerate() {
                if let Some(index) = body
                    .media_ref()
                    .position(|media| codec::media_matches(media.content_type(), content_type))
                {
                    return Some((alternative, index));
                }
            }
        }
    }
    payload
        .bodies_ref()
        .position(accepts_anything)
        .map(|alternative| (alternative, 0))
}

/// An endpoint's request parts, by position: path `P`, query `Q`, headers
/// `H` and payload `B`.
///
/// A part the endpoint doesn't declare is `()` (or [`NoPayload`] for the
/// payload), so `Input` alone takes nothing. Write it as the first type
/// parameter of [`Endpoint`](crate::Endpoint):
///
/// ```
/// use ruse::{Endpoint, Input, Json};
/// # #[derive(serde::Deserialize, specta::Type)]
/// # struct UserPath { id: u32 }
/// # #[derive(serde::Deserialize, specta::Type)]
/// # struct UpdateUser { name: String }
///
/// const UPDATE_USER: Endpoint<Input<UserPath, (), (), Json<UpdateUser>>> =
///     Endpoint::put("updateUser", "/users/:id");
/// ```
///
/// `P`, `Q` and `H` are flat structs decoded from strings; `()` is
/// reserved for "not declared". The payload type picks the encoding as well
/// as the type, as listed on [`Endpoint`](crate::Endpoint).
#[allow(clippy::type_complexity)]
pub struct Input<P = (), Q = (), H = (), B = NoPayload>(PhantomData<fn() -> (P, Q, H, B)>);

impl<P, Q, H, B> std::fmt::Debug for Input<P, Q, H, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Input")
    }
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
    note = "declare the payload in the endpoint's input, for example `Endpoint<Input<(), (), (), Json<CreateUser>>, ..>`"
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

impl<P: PayloadPart> DeclaredPayload for Raw<P> {}

/// Exposes an input's part types and runtime metadata.
///
/// This is how [`Request`](crate::Request) and
/// [`Args`](crate::client::Args) name the decoded values. It is only
/// implemented for [`Input`]. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an endpoint input",
    label = "expected `Input<Path, Query, Headers, Payload>`"
)]
pub trait InputType: 'static {
    /// The decoded path type.
    type Path: DeserializeOwned + Send + 'static;
    /// The decoded query type.
    type Query: DeserializeOwned + Send + 'static;
    /// The decoded headers type.
    type Headers: DeserializeOwned + Send + 'static;
    /// The payload declaration.
    type Payload: PayloadPart;

    /// The runtime metadata of every part, with the payload's options.
    fn metadata(payload: PayloadOptions) -> InputMeta;

    /// The empty path value when the input doesn't declare a path.
    #[doc(hidden)]
    fn empty_path() -> Option<Self::Path> {
        unit()
    }

    /// The empty query value when the input doesn't declare a query.
    #[doc(hidden)]
    fn empty_query() -> Option<Self::Query> {
        unit()
    }

    /// The empty headers value when the input doesn't declare headers.
    #[doc(hidden)]
    fn empty_headers() -> Option<Self::Headers> {
        unit()
    }
}

/// `()` as a `T`, when `T` is `()`: an undeclared part.
fn unit<T: 'static>() -> Option<T> {
    let mut unit = Some(());
    (&mut unit as &mut dyn Any)
        .downcast_mut::<Option<T>>()
        .and_then(Option::take)
}

/// Whether `T` is `()`, an undeclared part. It compiles to a constant.
#[inline(always)]
pub(crate) fn is_unit<T: 'static>() -> bool {
    TypeId::of::<T>() == TypeId::of::<()>()
}

/// The schema of a declared part, or `None` for `()`.
fn declared<T: Type + 'static>() -> Option<Schema> {
    (!is_unit::<T>()).then(Schema::of::<T>)
}

impl<P, Q, H, B> InputType for Input<P, Q, H, B>
where
    P: DeserializeOwned + Type + Send + 'static,
    Q: DeserializeOwned + Type + Send + 'static,
    H: DeserializeOwned + Type + Send + 'static,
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
            raw: B::RAW,
        }
    }
}

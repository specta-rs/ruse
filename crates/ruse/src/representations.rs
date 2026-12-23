//! Responses that come in several representations, each with its own type.
//!
//! [`Accepts<T, (Json, Yaml)>`](crate::Accepts) sends one value in whichever
//! codec the client's `Accept` header prefers. That only works when every
//! representation is the same type. A resource whose YAML form is a pruned
//! projection of its JSON form, or whose CSV export has different columns,
//! needs one type per representation instead: that is
//! [`Representations`].
//!
//! ```
//! use ruse::{Endpoint, Json, ReplyOf, RequestOf, Representations, Responses, Router, Text, one_of::Two, response, Input};
//! use ruse::client::Args;
//!
//! #[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize, specta::Type)]
//! struct Report {
//!     title: String,
//!     rows: Vec<u32>,
//! }
//!
//! type ReportBody = Representations<(Json<Report>, Text)>;
//! type GetReportApi = Endpoint<Input, response::Ok<ReportBody>>;
//! const GET_REPORT: GetReportApi = Endpoint::get("getReport", "/report");
//!
//! async fn get_report(req: RequestOf<GetReportApi>) -> ReplyOf<GetReportApi> {
//!     let report = Report { title: "Weekly".into(), rows: vec![1, 2, 3] };
//!     // Ask which representation the `Accept` header picked, then build it.
//!     match req.negotiated::<ReportBody>().index() {
//!         0 => Ok(Responses::new(Two::A(report))),
//!         _ => Ok(Responses::new(Two::B(format!("{}: {:?}", report.title, report.rows)))),
//!     }
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(GET_REPORT.handle(get_report));
//! router.validate().unwrap();
//!
//! let request = http::Request::get("/report")
//!     .header("accept", "text/plain")
//!     .body(ruse::Body::empty())
//!     .unwrap();
//! let response = router.handle(request).await;
//! assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
//! assert_eq!(response.headers()["vary"], "accept");
//! assert_eq!(response.into_body().collect().await.unwrap(), "Weekly: [1, 2, 3]");
//!
//! // The typed client asks for one representation and decodes whichever came back.
//! let client = ruse::test::client(router);
//! let reply = GET_REPORT.call(&client, Args::default().accept::<ruse::codec::Json>()).await.unwrap();
//! let report = reply.take_representation::<ruse::codec::Json, _>().unwrap();
//! assert_eq!(report.rows, [1, 2, 3]);
//! # }
//! ```
//!
//! # Choosing the representation
//!
//! The handler picks the representation by the variant it hands over:
//! [`Two::A`] is the first entry, [`Two::B`] the second, and so on, with
//! [`Three`], [`Four`] and [`Five`] for longer lists. The response is sent
//! with that entry's content type and `Vary: Accept`, at the declaration's
//! status.
//!
//! [`Request::negotiated`](crate::Request::negotiated) reads the request's
//! `Accept` header with the same rules [`Accepts`](crate::Accepts) uses:
//! the highest `q` value wins, ties go to the earlier entry, and with no
//! usable `Accept` header, or nothing matching, the first entry is chosen.
//! Ruse never answers `406 Not Acceptable`. Handing over a different
//! variant than the one negotiated is allowed; the server has the last word,
//! and the `Content-Type` tells the client what it got.
//!
//! There is no query-string selector such as `?format=yaml`: `Accept` is
//! HTTP's mechanism for this, every HTTP client can set it, and the typed
//! client sets it for you.
//!
//! # Validation and documentation
//!
//! Every entry is a body with one codec: a plain type (JSON), or
//! [`Json<T>`](crate::Json), [`Text`](crate::Text),
//! [`Bytes`](crate::Bytes), [`Form<T>`](crate::Form), `Xml<T>`,
//! `Yaml<T>`, or an [`Encoded`] with your own codec. Router validation
//! rejects an entry another one before it already matches, such as two
//! JSON entries, or `application/json` listed before
//! `application/problem+json`
//! ([`AmbiguousRepresentation`](crate::ValidationErrorKind::AmbiguousRepresentation)),
//! and a [`Response::content_type`](crate::Response::content_type) override,
//! which would hide which entry was sent
//! ([`UnsupportedBody`](crate::ValidationErrorKind::UnsupportedBody)).
//!
//! [`BodyMeta::representations`](crate::BodyMeta::representations) lists the
//! entries, so `ruse-openapi` documents one `content` entry per media type,
//! each with its own schema.
//!
//! # On the client
//!
//! A typed client call decodes the body by its `Content-Type` into the same
//! enum the handler returned. By default the request's `Accept` lists every
//! declared media type, so the server's first choice wins;
//! [`Args::accept`](crate::client::Args::accept) asks for one codec, and
//! fails to compile when no response declares it.
//! [`Responses::take_representation`](crate::Responses::take_representation)
//! takes the value out by codec. It still returns a `Result`, because the
//! server may answer with another representation.

use std::{convert::Infallible, fmt, marker::PhantomData};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, header};
use serde::{Serialize, de::DeserializeOwned};
use specta::Type;

use crate::{
    body::{Body, BoxError},
    client::decode::DecodeBody,
    codec::{self, Codec, Codecs, Decoder, Encoder},
    encoded::Encoded,
    meta::{BodyKind, BodyMeta, MediaType, Schema},
    one_of::{Five, Four, Three, Two},
    response::{
        EncodeCx, EncodeError, Encoding, NoHeaders, Response, ResponseBody, Untagged, WithStatus,
    },
    union::At,
};

/// A response body that is one of several representations, each with its
/// own type and codec.
///
/// `L` is a tuple of two to five bodies with one codec each, such as
/// `(Json<Config>, Yaml<PrunedConfig>)`. The handler hands over [`Two`],
/// [`Three`], [`Four`] or [`Five`], with one variant per entry in the same
/// order, and the variant picks the codec. It only appears in endpoint types
/// and can't be constructed. See the [module docs](self).
///
/// Use [`Accepts`](crate::Accepts) instead when every representation is the
/// same type.
pub struct Representations<L> {
    never: Infallible,
    _marker: PhantomData<fn() -> L>,
}

impl<L> fmt::Debug for Representations<L> {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.never {}
    }
}

/// One entry of a [`Representations`] body: a body with a single codec.
///
/// Implemented for plain JSON types and for [`Encoded`] bodies whose codec
/// is one [`Codec`]. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be an entry of `Representations`",
    label = "not a body with one codec",
    note = "entries are bodies with a single codec, such as `Json<T>`, `Yaml<T>`, `Xml<T>`, `Text` or a plain JSON type",
    note = "to send one type in several codecs, use `Accepts<T, (Json, Yaml)>` instead"
)]
pub trait Representation: 'static {
    /// What the handler hands over for this entry.
    type Value: Send + 'static;
    /// The entry's codec.
    type Codec: Codec;
    /// The entry's metadata, with its one media type and schema.
    const BODY: BodyMeta;

    /// Encodes the handler's value.
    ///
    /// # Errors
    ///
    /// Returns the codec's error when the value can't be encoded.
    fn encode(value: Self::Value) -> Result<Bytes, BoxError>;
}

/// An entry of a [`Representations`] body that a client can decode. Users
/// never implement it by hand.
#[doc(hidden)]
pub trait DecodeRepresentation: Representation {
    /// Decodes the entry from a buffered response body.
    ///
    /// # Errors
    ///
    /// Returns the codec's message when `body` isn't a valid value.
    fn decode(body: Bytes) -> Result<Self::Value, String>;
}

/// A plain type is JSON.
impl<T> Representation for T
where
    T: Type + Serialize + Send + 'static,
{
    type Value = T;
    type Codec = codec::Json;
    const BODY: BodyMeta = BodyMeta::new::<T>(
        Some(Schema::of::<T>()),
        <codec::Json as Codecs>::MEDIA,
        BodyKind::Encoded,
    );

    fn encode(value: T) -> Result<Bytes, BoxError> {
        codec::to_json(&value)
    }
}

impl<T> DecodeRepresentation for T
where
    T: Type + Serialize + DeserializeOwned + Send + 'static,
{
    fn decode(body: Bytes) -> Result<T, String> {
        <codec::Json as Decoder<T>>::decode(body)
    }
}

impl<C, T> Representation for Encoded<C, T>
where
    C: Codec + Encoder<T>,
    T: Type + Send + 'static,
{
    type Value = T;
    type Codec = C;
    const BODY: BodyMeta = BodyMeta::new::<T>(
        Some(Schema::of::<T>()),
        <C as Codecs>::MEDIA,
        BodyKind::Encoded,
    );

    fn encode(value: T) -> Result<Bytes, BoxError> {
        C::encode(value)
    }
}

impl<C, T> DecodeRepresentation for Encoded<C, T>
where
    C: Codec + Encoder<T> + Decoder<T>,
    T: Type + Send + 'static,
{
    fn decode(body: Bytes) -> Result<T, String> {
        C::decode(body)
    }
}

/// A set of media types a request's `Accept` header can pick from: a
/// [`Codec`], a tuple of codecs, or a [`Representations`] body. Users never
/// implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a set of codecs to negotiate between",
    note = "name a codec tuple such as `(codec::Json, codec::Yaml)`, or the `Representations` body itself"
)]
pub trait Negotiable: 'static {
    /// The media types, in preference order.
    const MEDIA: &'static [MediaType];
}

impl<C: Codecs> Negotiable for C {
    const MEDIA: &'static [MediaType] = C::MEDIA;
}

/// `C` is the codec at index `I` of `Self`, a codec, a tuple of codecs or a
/// [`Representations`] body.
///
/// `I` is inferred; write `_` for it. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{C}` isn't one of the codecs of `{Self}`",
    label = "codec not declared",
    note = "name one of the codecs the body lists"
)]
pub trait HasCodec<C, I> {
    /// The codec's position.
    const INDEX: usize;
}

impl<C: Codec> HasCodec<C, At<0>> for C {
    const INDEX: usize = 0;
}

/// Picks one entry's value out of a [`Representations`] body's value, by
/// codec. Users never implement it by hand.
#[doc(hidden)]
pub trait Pick<C, I>: ResponseBody {
    /// The entry's value.
    type Picked;

    /// Returns the entry's value.
    ///
    /// # Errors
    ///
    /// Returns `value` back when it holds another entry.
    fn pick(value: Self::Value) -> Result<Self::Picked, Self::Value>;
}

/// The representation a request's `Accept` header selects.
///
/// `C` is the set to choose from: a tuple of codecs such as
/// `(codec::Json, codec::Yaml)`, or a [`Representations`] body, whose
/// entries' codecs are used. Naming the endpoint's own response body keeps
/// the two in step. Read it in a handler with
/// [`Request::negotiated`](crate::Request::negotiated), or anywhere else
/// with [`Negotiated::from_headers`].
///
/// The choice follows the rules response encoding uses for
/// [`Accepts`](crate::Accepts): the highest `q` value wins, ties go to the
/// earlier entry, and with no usable `Accept` header, or nothing matching,
/// it is the first entry.
///
/// # Examples
///
/// ```
/// use ruse::{Negotiated, codec};
///
/// let mut headers = http::HeaderMap::new();
/// headers.insert("accept", "text/plain;q=0.5, application/json".parse().unwrap());
/// let negotiated = Negotiated::<(codec::Text, codec::Json)>::from_headers(&headers);
/// assert_eq!(negotiated.index(), 1);
/// assert!(negotiated.is::<codec::Json, _>());
/// assert_eq!(negotiated.media_type().content_type(), "application/json");
///
/// // No `Accept` header: the first entry.
/// let negotiated = Negotiated::<(codec::Text, codec::Json)>::from_headers(&http::HeaderMap::new());
/// assert!(negotiated.is::<codec::Text, _>());
/// ```
pub struct Negotiated<C> {
    index: usize,
    _marker: PhantomData<fn() -> C>,
}

impl<C> Clone for Negotiated<C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C> Copy for Negotiated<C> {}

impl<C> PartialEq for Negotiated<C> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}

impl<C> Eq for Negotiated<C> {}

impl<C: Negotiable> fmt::Debug for Negotiated<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Negotiated")
            .field("index", &self.index)
            .field("media_type", &self.media_type().content_type())
            .finish()
    }
}

impl<C: Negotiable> Negotiated<C> {
    /// The representation an `Accept` header value selects.
    pub fn from_accept(accept: Option<&HeaderValue>) -> Self {
        Self {
            index: codec::negotiate(C::MEDIA.iter().copied(), accept),
            _marker: PhantomData,
        }
    }

    /// The representation a request's headers select.
    pub fn from_headers(headers: &HeaderMap) -> Self {
        Self::from_accept(headers.get(header::ACCEPT))
    }

    /// The selected entry's position, starting at `0`: the variant to hand
    /// over, `0` for [`Two::A`], `1` for [`Two::B`] and so on.
    pub const fn index(self) -> usize {
        self.index
    }

    /// The selected entry's media type.
    pub fn media_type(self) -> MediaType {
        C::MEDIA[self.index]
    }

    /// Whether the selected entry uses the codec `X`.
    ///
    /// `I` is inferred; write `_`. Naming a codec `C` doesn't list fails
    /// to compile.
    pub fn is<X, I>(self) -> bool
    where
        C: HasCodec<X, I>,
    {
        self.index == <C as HasCodec<X, I>>::INDEX
    }
}

macro_rules! codec_positions {
    ($([$($all:ident)+] $name:ident $index:tt;)+) => {$(
        impl<$($all: Codec),+> HasCodec<$name, At<$index>> for ($($all,)+) {
            const INDEX: usize = $index;
        }
    )+};
}

codec_positions! {
    [A0 A1] A0 0;
    [A0 A1] A1 1;
    [A0 A1 A2] A0 0;
    [A0 A1 A2] A1 1;
    [A0 A1 A2] A2 2;
    [A0 A1 A2 A3] A0 0;
    [A0 A1 A2 A3] A1 1;
    [A0 A1 A2 A3] A2 2;
    [A0 A1 A2 A3] A3 3;
    [A0 A1 A2 A3 A4] A0 0;
    [A0 A1 A2 A3 A4] A1 1;
    [A0 A1 A2 A3 A4] A2 2;
    [A0 A1 A2 A3 A4] A3 3;
    [A0 A1 A2 A3 A4] A4 4;
}

macro_rules! representations {
    ($($value:ident: $($entry:ident $index:tt),+;)+) => {$(
        impl<$($entry: Representation),+> Representations<($($entry,)+)> {
            const BODIES: &'static [BodyMeta] = &[$($entry::BODY),+];
            const MEDIA: &'static [MediaType] =
                &[$(<<$entry as Representation>::Codec as Codec>::MEDIA_TYPE),+];
        }

        impl<$($entry: Representation),+> Negotiable for Representations<($($entry,)+)> {
            const MEDIA: &'static [MediaType] = Self::MEDIA;
        }

        impl<$($entry: Representation),+> ResponseBody for Representations<($($entry,)+)> {
            type Value = $value<$($entry::Value),+>;
            type StatusTag = Untagged;

            fn meta() -> BodyMeta {
                BodyMeta::new::<Self::Value>(Self::BODIES[0].schema(), Self::MEDIA, BodyKind::Encoded)
                    .with_representations(Self::BODIES)
            }

            fn encode(value: Self::Value, _: &EncodeCx<'_>) -> Result<Encoding, EncodeError> {
                let (index, body) = match value {
                    $($value::$entry(value) => ($index, $entry::encode(value)),)+
                };
                let body = body.map_err(EncodeError::Failed)?;
                let mut encoding =
                    Encoding::new(Some(Self::MEDIA[index].content_type()), Body::from(body));
                encoding.push_header(header::VARY, HeaderValue::from_static("accept"));
                Ok(encoding)
            }
        }

        impl<$($entry: DecodeRepresentation),+> DecodeBody for Representations<($($entry,)+)> {
            async fn decode(
                _: BodyMeta,
                content_type: Option<&str>,
                body: Body,
            ) -> Result<Self::Value, String> {
                let index = content_type.and_then(|content_type| {
                    Self::MEDIA
                        .iter()
                        .position(|media| codec::media_matches(media.content_type(), content_type))
                });
                let bytes = body.collect().await.map_err(|error| error.to_string())?;
                match index {
                    $(Some($index) => $entry::decode(bytes).map($value::$entry),)+
                    _ => Err(format!(
                        "the response's content type {content_type:?} is none of the declared representations"
                    )),
                }
            }
        }
    )+};
}

representations! {
    Two: A 0, B 1;
    Three: A 0, B 1, C 2;
    Four: A 0, B 1, C 2, D 3;
    Five: A 0, B 1, C 2, D 3, E 4;
}

macro_rules! entry_positions {
    ($($value:ident [$($all:ident)+] $name:ident $index:tt;)+) => {$(
        impl<$($all: Representation),+> HasCodec<<$name as Representation>::Codec, At<$index>>
            for Representations<($($all,)+)>
        {
            const INDEX: usize = $index;
        }

        impl<$($all: Representation),+> Pick<<$name as Representation>::Codec, At<$index>>
            for Representations<($($all,)+)>
        {
            type Picked = <$name as Representation>::Value;

            #[allow(unreachable_patterns)]
            fn pick(value: Self::Value) -> Result<Self::Picked, Self::Value> {
                match value {
                    $value::$name(value) => Ok(value),
                    other => Err(other),
                }
            }
        }
    )+};
}

entry_positions! {
    Two [A B] A 0;
    Two [A B] B 1;
    Three [A B C] A 0;
    Three [A B C] B 1;
    Three [A B C] C 2;
    Four [A B C D] A 0;
    Four [A B C D] B 1;
    Four [A B C D] C 2;
    Four [A B C D] D 3;
    Five [A B C D E] A 0;
    Five [A B C D E] B 1;
    Five [A B C D E] C 2;
    Five [A B C D E] D 3;
    Five [A B C D E] E 4;
}

/// The response body `Self` can be sent with the codec `C`, at index `I`.
///
/// Implemented for plain JSON types, [`Encoded`] bodies (including
/// [`Accepts`](crate::Accepts)), [`Representations`] and their
/// [`WithStatus`] tags. Users never implement it by hand.
#[doc(hidden)]
pub trait Offers<C, I> {}

impl<T> Offers<codec::Json, At<0>> for T where T: Type + Serialize + Send + 'static {}

impl<Cs, T, C, I> Offers<C, I> for Encoded<Cs, T> where Cs: HasCodec<C, I> {}

impl<L, C, I> Offers<C, I> for Representations<L> where Self: HasCodec<C, I> {}

impl<S, B, C, I> Offers<C, I> for WithStatus<S, B> where B: Offers<C, I> {}

/// One of the declarations in `Self` has a body that can be sent with the
/// codec `C`. `I` locates it and is inferred.
///
/// The bound [`Args::accept`](crate::client::Args::accept) puts on a call.
/// Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "none of the endpoint's responses can be sent as `{C}`",
    label = "`{C}` isn't a declared codec",
    note = "`Args::accept` only takes a codec one of the endpoint's success responses lists, through `Json`, `Accepts` or `Representations`"
)]
pub trait DeclaresCodec<C, I> {}

impl<S, B, H, C, I> DeclaresCodec<C, I> for Response<S, B, H> where B: Offers<C, I> {}

macro_rules! declares_codec {
    ($([$($all:ident)+] $name:ident $index:tt;)+) => {$(
        impl<$($all,)+ C, I> DeclaresCodec<C, (At<$index>, I)> for ($($all,)+)
        where
            $name: DeclaresCodec<C, I>,
        {
        }
    )+};
}

declares_codec! {
    [A0] A0 0;
    [A0 A1] A0 0;
    [A0 A1] A1 1;
    [A0 A1 A2] A0 0;
    [A0 A1 A2] A1 1;
    [A0 A1 A2] A2 2;
    [A0 A1 A2 A3] A0 0;
    [A0 A1 A2 A3] A1 1;
    [A0 A1 A2 A3] A2 2;
    [A0 A1 A2 A3] A3 3;
    [A0 A1 A2 A3 A4] A0 0;
    [A0 A1 A2 A3 A4] A1 1;
    [A0 A1 A2 A3 A4] A2 2;
    [A0 A1 A2 A3 A4] A3 3;
    [A0 A1 A2 A3 A4] A4 4;
    [A0 A1 A2 A3 A4 A5] A0 0;
    [A0 A1 A2 A3 A4 A5] A1 1;
    [A0 A1 A2 A3 A4 A5] A2 2;
    [A0 A1 A2 A3 A4 A5] A3 3;
    [A0 A1 A2 A3 A4 A5] A4 4;
    [A0 A1 A2 A3 A4 A5] A5 5;
    [A0 A1 A2 A3 A4 A5 A6] A0 0;
    [A0 A1 A2 A3 A4 A5 A6] A1 1;
    [A0 A1 A2 A3 A4 A5 A6] A2 2;
    [A0 A1 A2 A3 A4 A5 A6] A3 3;
    [A0 A1 A2 A3 A4 A5 A6] A4 4;
    [A0 A1 A2 A3 A4 A5 A6] A5 5;
    [A0 A1 A2 A3 A4 A5 A6] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A14 14;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A14 14;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A15 15;
}

/// One of the declarations in `Self` is a [`Representations`] body with an
/// entry for the codec `C`. `I` locates it and is inferred.
///
/// The bound
/// [`Responses::take_representation`](crate::Responses::take_representation)
/// puts on the response set. Only declarations without typed headers take
/// part. Users never implement it by hand.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "none of the endpoint's responses has a `{C}` representation",
    label = "no `Representations` entry for `{C}`",
    note = "`take_representation` reads a `Representations` body declared without typed headers; use `take` for other bodies"
)]
pub trait Represented<C, I> {
    /// The handed-over value of the declaration.
    type Handed: Send + 'static;
    /// The declaration's position in the set, for [`Contains`](crate::Contains).
    type Slot;
    /// The entry's value.
    type Picked;

    /// Returns the entry's value.
    ///
    /// # Errors
    ///
    /// Returns `value` back when it holds another entry.
    fn pick(value: Self::Handed) -> Result<Self::Picked, Self::Handed>;
}

impl<S, L, C, I> Represented<C, I> for Response<S, Representations<L>, NoHeaders>
where
    Representations<L>: Pick<C, I>,
{
    type Handed = <Representations<L> as ResponseBody>::Value;
    type Slot = At<0>;
    type Picked = <Representations<L> as Pick<C, I>>::Picked;

    fn pick(value: Self::Handed) -> Result<Self::Picked, Self::Handed> {
        <Representations<L> as Pick<C, I>>::pick(value)
    }
}

macro_rules! represented {
    ($([$($all:ident)+] $name:ident $index:tt;)+) => {$(
        impl<$($all,)+ C, I> Represented<C, (At<$index>, I)> for ($($all,)+)
        where
            $name: Represented<C, I>,
        {
            type Handed = <$name as Represented<C, I>>::Handed;
            type Slot = At<$index>;
            type Picked = <$name as Represented<C, I>>::Picked;

            fn pick(value: Self::Handed) -> Result<Self::Picked, Self::Handed> {
                <$name as Represented<C, I>>::pick(value)
            }
        }
    )+};
}

represented! {
    [A0] A0 0;
    [A0 A1] A0 0;
    [A0 A1] A1 1;
    [A0 A1 A2] A0 0;
    [A0 A1 A2] A1 1;
    [A0 A1 A2] A2 2;
    [A0 A1 A2 A3] A0 0;
    [A0 A1 A2 A3] A1 1;
    [A0 A1 A2 A3] A2 2;
    [A0 A1 A2 A3] A3 3;
    [A0 A1 A2 A3 A4] A0 0;
    [A0 A1 A2 A3 A4] A1 1;
    [A0 A1 A2 A3 A4] A2 2;
    [A0 A1 A2 A3 A4] A3 3;
    [A0 A1 A2 A3 A4] A4 4;
    [A0 A1 A2 A3 A4 A5] A0 0;
    [A0 A1 A2 A3 A4 A5] A1 1;
    [A0 A1 A2 A3 A4 A5] A2 2;
    [A0 A1 A2 A3 A4 A5] A3 3;
    [A0 A1 A2 A3 A4 A5] A4 4;
    [A0 A1 A2 A3 A4 A5] A5 5;
    [A0 A1 A2 A3 A4 A5 A6] A0 0;
    [A0 A1 A2 A3 A4 A5 A6] A1 1;
    [A0 A1 A2 A3 A4 A5 A6] A2 2;
    [A0 A1 A2 A3 A4 A5 A6] A3 3;
    [A0 A1 A2 A3 A4 A5 A6] A4 4;
    [A0 A1 A2 A3 A4 A5 A6] A5 5;
    [A0 A1 A2 A3 A4 A5 A6] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14] A14 14;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A0 0;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A1 1;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A2 2;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A3 3;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A4 4;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A5 5;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A6 6;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A7 7;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A8 8;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A9 9;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A10 10;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A11 11;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A12 12;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A13 13;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A14 14;
    [A0 A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15] A15 15;
}

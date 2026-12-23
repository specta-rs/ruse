//! Payloads that can be one of several types.
//!
//! [`OneOf`] lists alternative payloads, each with its own type and
//! encoding. The request's `Content-Type` picks one, and the handler
//! receives a positional enum ([`Two`], [`Three`] or [`Four`]):
//!
//! ```
//! use ruse::{Endpoint, Json, OneOf, ReplyOf, RequestOf, Responses, Router, Text, one_of::Two, response, Input};
//! # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! # struct NewPost { title: String, body: String }
//! # #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! # struct Post { title: String }
//!
//! type CreatePostApi = Endpoint<Input<(), (), (), OneOf<(Json<NewPost>, Text)>>, response::Created<Post>>;
//! const CREATE_POST: CreatePostApi = Endpoint::post("createPost", "/posts");
//!
//! async fn create_post(req: RequestOf<CreatePostApi>) -> ReplyOf<CreatePostApi> {
//!     let title = match req.payload {
//!         // `Content-Type: application/json`
//!         Two::A(post) => post.title,
//!         // `Content-Type: text/plain`: the first line is the title.
//!         Two::B(text) => text.lines().next().unwrap_or_default().to_owned(),
//!     };
//!     Ok(Responses::new(Post { title }))
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(CREATE_POST.handle(create_post));
//! router.validate().unwrap();
//!
//! let request = http::Request::post("/posts")
//!     .header("content-type", "text/plain")
//!     .body(ruse::Body::from("Hello\nFirst post"))
//!     .unwrap();
//! let response = router.handle(request).await;
//! assert_eq!(response.status(), 201);
//! let body = response.into_body().collect().await.unwrap();
//! assert_eq!(&body[..], br#"{"title":"Hello"}"#);
//!
//! // A content type no alternative accepts is `415 Unsupported Media Type`.
//! let request = http::Request::post("/posts")
//!     .header("content-type", "image/png")
//!     .body(ruse::Body::empty())
//!     .unwrap();
//! assert_eq!(router.handle(request).await.status(), 415);
//! # }
//! ```
//!
//! Use [`Accepts`](crate::Accepts) instead when every content type decodes
//! into the same type. The endpoint's [`Payload`](crate::Payload) limits apply
//! to every alternative; a content type set there is ignored, so set it on
//! the alternatives' codecs instead.
//!
//! Each alternative must accept different content types; router validation
//! rejects an overlap such as two JSON bodies
//! ([`AmbiguousPayload`](crate::ValidationErrorKind::AmbiguousPayload)).
//! The typed [`client`](crate::client) can't send a `OneOf` payload yet;
//! send the request through its transport directly.

use std::{convert::Infallible, fmt, marker::PhantomData};

use crate::{
    body::Body,
    input::{Alternative, DeclaredPayload, DecodeCx, PayloadError, PayloadPart},
    meta::{BodyMeta, PayloadMeta},
    payload::PayloadOptions,
};

/// A payload that is one of the alternatives in the tuple `L`.
///
/// It only appears in endpoint types and can't be constructed; the handler
/// receives [`Two`], [`Three`] or [`Four`] as `req.payload`, with one
/// variant per alternative in the same order. `L` is a tuple of two to four
/// payload types such as [`Json<T>`](crate::Json), [`Form<T>`](crate::Form),
/// [`Text`](crate::Text), [`Bytes`](crate::Bytes) or
/// [`Multipart<T>`](crate::Multipart). See the [module docs](self).
pub struct OneOf<L> {
    never: Infallible,
    _marker: PhantomData<fn() -> L>,
}

impl<L> fmt::Debug for OneOf<L> {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.never {}
    }
}

#[diagnostic::do_not_recommend]
impl<L> DeclaredPayload for OneOf<L> {}

/// One of two payloads: the value of a `OneOf<(A, B)>` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Two<A, B> {
    /// The first alternative.
    A(A),
    /// The second alternative.
    B(B),
}

/// One of three payloads: the value of a `OneOf<(A, B, C)>` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Three<A, B, C> {
    /// The first alternative.
    A(A),
    /// The second alternative.
    B(B),
    /// The third alternative.
    C(C),
}

/// One of four payloads: the value of a `OneOf<(A, B, C, D)>` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Four<A, B, C, D> {
    /// The first alternative.
    A(A),
    /// The second alternative.
    B(B),
    /// The third alternative.
    C(C),
    /// The fourth alternative.
    D(D),
}

/// One of five values: the value of a five-entry
/// [`Representations`](crate::Representations) response.
///
/// A [`OneOf`] payload has at most four alternatives, so only
/// `Representations` uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Five<A, B, C, D, E> {
    /// The first entry.
    A(A),
    /// The second entry.
    B(B),
    /// The third entry.
    C(C),
    /// The fourth entry.
    D(D),
    /// The fifth entry.
    E(E),
}

macro_rules! one_of {
    ($($value:ident: $($alternative:ident $index:tt),+;)+) => {$(
        impl<$($alternative: Alternative),+> OneOf<($($alternative,)+)> {
            const BODIES: &'static [BodyMeta] = &[$($alternative::BODY),+];
        }

        impl<$($alternative: Alternative),+> PayloadPart for OneOf<($($alternative,)+)> {
            type Value = $value<$($alternative::Value),+>;

            const NEEDS_CONTENT_TYPE: bool = true;

            fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
                Some(PayloadMeta {
                    body: Self::BODIES[0],
                    alternatives: Self::BODIES,
                    annotations: options.annotations,
                    limits: options.limits,
                    file_types: options.file_types,
                })
            }

            async fn decode(body: Body, cx: DecodeCx) -> Result<Self::Value, PayloadError> {
                match cx.alternative {
                    $($index => $alternative::decode(body, cx).await.map($value::$alternative),)+
                    _ => Err(PayloadError::Decode("no payload alternative matched".into())),
                }
            }
        }
    )+};
}

one_of! {
    Two: A 0, B 1;
    Three: A 0, B 1, C 2;
    Four: A 0, B 1, C 2, D 3;
}

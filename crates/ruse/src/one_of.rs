//! Payloads that can be one of several types.
//!
//! [`OneOf`] lists alternative payloads, each with its own type and
//! encoding. The request's `Content-Type` picks one, and the handler
//! receives a positional enum ([`Two`], [`Three`] or [`Four`]):
//!
//! ```ignore
//! type CreatePostApi = Endpoint<
//!     OneOf<(Json<NewPost>, Multipart<PostWithImage>)>,
//!     response::Created<Post>,
//! >;
//!
//! async fn create_post(req: RequestOf<CreatePostApi>) -> ReplyOf<CreatePostApi> {
//!     let post = match req.payload {
//!         Two::A(post) => save(post),
//!         Two::B(upload) => save_with_image(upload),
//!     };
//!     Ok(Responses::new(post))
//! }
//! ```
//!
//! Use [`Accepts`](crate::Accepts) instead when every content type decodes
//! into the same type. The endpoint's [`Payload`](crate::Payload) limits apply
//! to every alternative; a content type set there is ignored, so set it on
//! the alternatives' codecs instead.

use std::{convert::Infallible, fmt, marker::PhantomData};

use crate::{
    body::Body,
    input::{Alternative, DeclaredPayload, DecodeCx, PayloadError, PayloadPart},
    meta::{BodyMeta, PayloadMeta},
    payload::PayloadOptions,
};

/// A payload that is one of the alternatives in the tuple `L`.
///
/// It only appears in endpoint types; the handler receives [`Two`],
/// [`Three`] or [`Four`].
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

crate::parts::payload_part!([L] OneOf<L>);

/// One of two payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Two<A, B> {
    /// The first alternative.
    A(A),
    /// The second alternative.
    B(B),
}

/// One of three payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Three<A, B, C> {
    /// The first alternative.
    A(A),
    /// The second alternative.
    B(B),
    /// The third alternative.
    C(C),
}

/// One of four payloads.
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

macro_rules! one_of {
    ($($value:ident: $($alternative:ident $index:tt),+;)+) => {$(
        impl<$($alternative: Alternative),+> OneOf<($($alternative,)+)> {
            const BODIES: &'static [BodyMeta] = &[$($alternative::BODY),+];
        }

        impl<$($alternative: Alternative),+> PayloadPart for OneOf<($($alternative,)+)> {
            type Value = $value<$($alternative::Value),+>;

            fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
                Some(PayloadMeta {
                    body: Self::BODIES[0],
                    alternatives: Self::BODIES,
                    annotations: options.annotations,
                    limits: options.limits,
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

//! Body types that pick a codec.

use std::{convert::Infallible, fmt, marker::PhantomData};

use crate::codec;

/// A body of type `T` encoded with the codec `C`.
///
/// It only appears in endpoint types; the handler reads and returns the plain
/// `T`. `C` is a [`Codec`](codec::Codec), or a tuple of them to accept and
/// produce several content types. Most endpoints use an alias instead:
/// [`Json`], [`Form`], [`Text`], [`Bytes`], `Xml` and [`Accepts`].
///
/// ```ignore
/// type Api = Endpoint<
///     Input<(), (), (), Form<CreateUser>>,        // req.payload: CreateUser
///     (response::Ok<Encoded<MsgPack, User>>,),    // Responses::new(user)
/// >;
/// ```
///
/// It has no values, so a handler can't return one by mistake.
pub struct Encoded<C, T> {
    never: Infallible,
    _marker: PhantomData<fn() -> (C, T)>,
}

impl<C, T> fmt::Debug for Encoded<C, T> {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.never {}
    }
}

/// A JSON body. A body type with no wrapper is JSON too; this spells it out.
pub type Json<T> = Encoded<codec::Json, T>;

/// An `application/x-www-form-urlencoded` body.
pub type Form<T> = Encoded<codec::Form, T>;

/// An `application/xml` body.
#[cfg(feature = "xml")]
pub type Xml<T> = Encoded<codec::Xml, T>;

/// A `text/plain` body. The handler reads and returns a `String` unless `T`
/// says otherwise.
pub type Text<T = String> = Encoded<codec::Text, T>;

/// A buffered binary body, sent as it is.
///
/// The handler reads and returns [`bytes::Bytes`] unless `T` says
/// otherwise; any `T: Into<bytes::Bytes>` is sent without copying.
/// For bodies too large to buffer, use [`Body`](crate::Body).
pub type Bytes<T = bytes::Bytes> = Encoded<codec::Binary, T>;

/// One type accepted and sent as several content types.
///
/// A payload is decoded with the codec matching the request's
/// `Content-Type`. A response is encoded with the codec the request's
/// `Accept` header prefers, or the first one, and gets `Vary: Accept`.
///
/// ```ignore
/// Input<(), (), (), Accepts<CreateUser, (codec::Json, codec::Form)>>
/// ```
pub type Accepts<T, C> = Encoded<C, T>;

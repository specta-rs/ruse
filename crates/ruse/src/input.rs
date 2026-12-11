use std::{any::TypeId, marker::PhantomData};

use serde::de::DeserializeOwned;
use specta::Type;

use crate::{
    annotation::Annotations,
    body::{BodyMeta, PayloadMeta},
};

/// The runtime metadata of an [`Input`]'s four parts.
#[derive(Clone, Copy, Debug)]
pub struct InputMeta {
    pub(crate) path: Option<BodyMeta>,
    pub(crate) query: Option<BodyMeta>,
    pub(crate) headers: Option<BodyMeta>,
    pub(crate) payload: Option<PayloadMeta>,
}

impl InputMeta {
    /// The path parameters, if the endpoint declares them.
    pub const fn path(self) -> Option<BodyMeta> {
        self.path
    }

    /// The query parameters, if the endpoint declares them.
    pub const fn query(self) -> Option<BodyMeta> {
        self.query
    }

    /// The typed headers, if the endpoint declares them.
    pub const fn headers(self) -> Option<BodyMeta> {
        self.headers
    }

    /// The JSON payload, if the endpoint declares one.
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
/// annotations on a payload it doesn't have. The endpoint and its handler share
/// one type alias:
///
/// ```ignore
/// type GetUserIn = Input<UserPath, (), CommonHeaders>;
/// ```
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
/// request body is ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NoPayload;

/// An [`Input`]'s payload slot: [`NoPayload`], or a JSON payload type.
///
/// Users never implement it by hand.
#[doc(hidden)]
pub trait PayloadPart: Send + Sized + 'static {
    /// The payload's metadata, or `None` for [`NoPayload`].
    fn meta(annotations: Annotations) -> Option<PayloadMeta>;

    /// Decodes the request body.
    fn decode(body: &[u8]) -> Result<Self, String>;
}

impl PayloadPart for NoPayload {
    fn meta(_: Annotations) -> Option<PayloadMeta> {
        None
    }

    fn decode(_: &[u8]) -> Result<Self, String> {
        Ok(Self)
    }
}

impl<T> PayloadPart for T
where
    T: DeserializeOwned + Type + Send + 'static,
{
    fn meta(annotations: Annotations) -> Option<PayloadMeta> {
        Some(PayloadMeta::new::<T>(annotations))
    }

    fn decode(body: &[u8]) -> Result<Self, String> {
        crate::codec::from_json(body)
    }
}

/// A declared payload type, which [`Endpoint::payload`](crate::Endpoint::payload)
/// can annotate.
///
/// Every JSON payload type is one; [`NoPayload`] isn't. Users never implement
/// it by hand.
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

/// `T`'s metadata, or `None` when `T` is `()` and the part isn't declared.
fn declared<T: Type + 'static>() -> Option<BodyMeta> {
    (TypeId::of::<T>() != TypeId::of::<()>()).then(BodyMeta::of::<T>)
}

/// Exposes an [`Input`]'s part types and runtime metadata.
///
/// This is how [`Request`](crate::Request) names the decoded values. Users
/// never implement it by hand.
///
/// Every part is decoded with serde, so a type that doesn't implement
/// `Deserialize` fails to compile when the endpoint is handled.
#[doc(hidden)]
pub trait InputType {
    /// The decoded path type.
    type Path: DeserializeOwned + Send;
    /// The decoded query type.
    type Query: DeserializeOwned + Send;
    /// The decoded headers type.
    type Headers: DeserializeOwned + Send;
    /// The decoded payload type.
    type Payload: PayloadPart;

    /// The runtime metadata of every part, with the payload's annotations.
    fn metadata(payload: Annotations) -> InputMeta;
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

    fn metadata(payload: Annotations) -> InputMeta {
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

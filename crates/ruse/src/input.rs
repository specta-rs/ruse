use std::marker::PhantomData;

use serde::de::DeserializeOwned;
use specta::Type;

use crate::body::{BodyMeta, PayloadMeta};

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
/// payload". Each `const fn` builder method on [`Endpoint`](crate::Endpoint)
/// fills in one slot, which is why the endpoint and its handler can share one
/// type alias:
///
/// ```ignore
/// type GetUserIn = Input<UserPath, (), CommonHeaders>;
/// ```
///
/// `Input` is a value only so it can carry runtime metadata; users never
/// construct it.
pub struct Input<Path = (), Query = (), Headers = (), Payload = ()> {
    path: Option<BodyMeta>,
    query: Option<BodyMeta>,
    headers: Option<BodyMeta>,
    payload: Option<PayloadMeta>,
    #[allow(clippy::type_complexity)]
    _marker: PhantomData<fn() -> (Path, Query, Headers, Payload)>,
}

impl Input<(), (), (), ()> {
    /// An input with no parts.
    pub(crate) const EMPTY: Self = Self {
        path: None,
        query: None,
        headers: None,
        payload: None,
        _marker: PhantomData,
    };
}

impl<P, Q, H, B> Input<P, Q, H, B> {
    /// The runtime metadata of every part.
    pub(crate) const fn parts(&self) -> InputMeta {
        InputMeta {
            path: self.path,
            query: self.query,
            headers: self.headers,
            payload: self.payload,
        }
    }
}

impl<Q, H, B> Input<(), Q, H, B> {
    /// Sets the path type.
    pub(crate) const fn with_path<P: Type + 'static>(self) -> Input<P, Q, H, B> {
        Input {
            path: Some(BodyMeta::of::<P>()),
            query: self.query,
            headers: self.headers,
            payload: self.payload,
            _marker: PhantomData,
        }
    }
}

impl<P, H, B> Input<P, (), H, B> {
    /// Sets the query type.
    pub(crate) const fn with_query<Q: Type + 'static>(self) -> Input<P, Q, H, B> {
        Input {
            path: self.path,
            query: Some(BodyMeta::of::<Q>()),
            headers: self.headers,
            payload: self.payload,
            _marker: PhantomData,
        }
    }
}

impl<P, Q, B> Input<P, Q, (), B> {
    /// Sets the typed headers.
    pub(crate) const fn with_headers<H: Type + 'static>(self) -> Input<P, Q, H, B> {
        Input {
            path: self.path,
            query: self.query,
            headers: Some(BodyMeta::of::<H>()),
            payload: self.payload,
            _marker: PhantomData,
        }
    }
}

impl<P, Q, H> Input<P, Q, H, ()> {
    /// Sets the payload type and its metadata.
    #[allow(clippy::large_types_passed_by_value)]
    pub(crate) const fn with_payload<B>(self, payload: PayloadMeta) -> Input<P, Q, H, B> {
        Input {
            path: self.path,
            query: self.query,
            headers: self.headers,
            payload: Some(payload),
            _marker: PhantomData,
        }
    }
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
    type Payload: DeserializeOwned + Send;

    /// The runtime metadata of every part.
    fn metadata(&self) -> InputMeta;
}

impl<P, Q, H, B> InputType for Input<P, Q, H, B>
where
    P: DeserializeOwned + Send,
    Q: DeserializeOwned + Send,
    H: DeserializeOwned + Send,
    B: DeserializeOwned + Send,
{
    type Path = P;
    type Query = Q;
    type Headers = H;
    type Payload = B;

    fn metadata(&self) -> InputMeta {
        self.parts()
    }
}

impl<Path, Query, Headers, Payload> Copy for Input<Path, Query, Headers, Payload> {}

impl<Path, Query, Headers, Payload> Clone for Input<Path, Query, Headers, Payload> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Path, Query, Headers, Payload> std::fmt::Debug for Input<Path, Query, Headers, Payload> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.parts().fmt(f)
    }
}

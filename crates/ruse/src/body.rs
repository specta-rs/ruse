use std::{any::Any, any::TypeId, fmt};

use http::StatusCode;
use serde::Serialize;
use specta::{Type, Types, datatype::DataType};

use crate::annotation::Annotations;

/// Serializes a body value with its concrete type recovered from `Any`.
fn encode_json<T: Serialize + 'static>(
    value: &(dyn Any + Send),
) -> Result<Vec<u8>, serde_json::Error> {
    let value = value
        .downcast_ref::<T>()
        .expect("response body type matches its declaration");
    serde_json::to_vec(value)
}

/// Copies a body value's bytes with its concrete type recovered from `Any`.
#[allow(clippy::unnecessary_wraps)] // Matches the erased encoder signature.
fn encode_bytes<T: AsRef<[u8]> + 'static>(
    value: &(dyn Any + Send),
) -> Result<Vec<u8>, serde_json::Error> {
    let value = value
        .downcast_ref::<T>()
        .expect("response body type matches its declaration");
    Ok(value.as_ref().to_vec())
}

/// The erased function that serializes a response body.
type BodyEncoder = fn(&(dyn Any + Send)) -> Result<Vec<u8>, serde_json::Error>;

/// The content type of JSON bodies.
const JSON_CONTENT_TYPE: &str = "application/json";

/// The erased function that serializes a response's typed headers.
pub(crate) type HeaderEncoder = fn(&(dyn Any + Send)) -> Vec<(String, String)>;

/// The maximum number of fixed response headers one declaration can carry.
const STATIC_HEADER_CAPACITY: usize = 16;

/// A fixed-capacity list of response headers with static values.
///
/// The fixed capacity is what keeps [`StaticHeaders::push`] usable in a
/// `const fn`.
#[derive(Clone, Copy)]
pub(crate) struct StaticHeaders {
    items: [Option<(&'static str, &'static str)>; STATIC_HEADER_CAPACITY],
    len: usize,
}

impl StaticHeaders {
    /// No headers.
    pub(crate) const EMPTY: Self = Self {
        items: [None; STATIC_HEADER_CAPACITY],
        len: 0,
    };

    /// Returns a new list with `name: value` appended.
    pub(crate) const fn push(self, name: &'static str, value: &'static str) -> Self {
        let mut items = self.items;
        items[self.len] = Some((name, value));
        Self {
            items,
            len: self.len + 1,
        }
    }

    /// Iterates over the headers in insertion order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        self.items[..self.len].iter().filter_map(|header| *header)
    }

    /// Consumes the list and iterates over its headers.
    pub(crate) fn into_iter(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.items.into_iter().take(self.len).flatten()
    }
}

impl fmt::Debug for StaticHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// The runtime identity and `specta` definition of a body type.
///
/// This is the type-erased part of a body: the type itself lives in the
/// endpoint's type parameters, while this value is stored in the endpoint so
/// validators and exporters can reach it without knowing the type.
///
/// Response bodies also carry an encoder, because the runtime has to turn a
/// union's boxed value back into JSON.
#[derive(Clone, Copy)]
pub struct BodyMeta {
    type_id: TypeId,
    definition: fn(&mut Types) -> DataType,
    register: fn(Types) -> Types,
    encode: Option<BodyEncoder>,
    content_type: &'static str,
}

impl BodyMeta {
    /// Captures `T`'s identity and `specta` definition.
    ///
    /// The result has no encoder; use it for request parts and for metadata
    /// that is never serialized.
    pub const fn of<T: Type + 'static>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            definition: <T as Type>::definition,
            register: Types::register::<T>,
            encode: None,
            content_type: JSON_CONTENT_TYPE,
        }
    }

    /// Captures `T`'s identity, definition and JSON encoder.
    pub(crate) const fn encodable<T: Type + Serialize + 'static>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            definition: <T as Type>::definition,
            register: Types::register::<T>,
            encode: Some(encode_json::<T>),
            content_type: JSON_CONTENT_TYPE,
        }
    }

    /// Captures `T`'s identity, definition and byte encoder.
    ///
    /// The body is served as-is with `content_type`, so `T` has to expose
    /// its bytes.
    pub(crate) const fn bytes<T: Type + AsRef<[u8]> + 'static>(content_type: &'static str) -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            definition: <T as Type>::definition,
            register: Types::register::<T>,
            encode: Some(encode_bytes::<T>),
            content_type,
        }
    }

    /// The [`TypeId`] of the body type.
    pub const fn type_id(self) -> TypeId {
        self.type_id
    }

    /// The content type the body is served with.
    pub const fn content_type(self) -> &'static str {
        self.content_type
    }

    /// Builds the body type's `specta` definition.
    pub fn data_type(self, types: &mut Types) -> DataType {
        (self.definition)(types)
    }

    /// Registers the body type and its dependencies as roots of `types`.
    ///
    /// Exporters need the root: a generic instantiation like `Page<User>` is
    /// only materialised when something concrete reaches it from a root.
    pub fn register(self, types: &mut Types) {
        let registered = (self.register)(Types::default());
        types.extend(&registered);
    }

    /// Encodes a boxed value of this type as JSON.
    pub(crate) fn encode(
        self,
        value: &(dyn Any + Send),
    ) -> Option<Result<Vec<u8>, serde_json::Error>> {
        self.encode.map(|encode| encode(value))
    }
}

impl fmt::Debug for BodyMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BodyMeta")
            .field("type_id", &self.type_id)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

/// Runtime metadata for a request payload.
///
/// Only payloads can carry annotations, so this is the one part that stores
/// them. Keeping them out of the other parts keeps their metadata small.
#[derive(Clone, Copy, Debug)]
pub struct PayloadMeta {
    body: BodyMeta,
    annotations: Annotations,
}

impl PayloadMeta {
    /// A JSON payload of type `T`.
    pub(crate) const fn of<T: Type + 'static>() -> Self {
        Self {
            body: BodyMeta::of::<T>(),
            annotations: Annotations::EMPTY,
        }
    }

    /// Returns a copy with `annotation` appended.
    pub(crate) const fn annotate(self, annotation: crate::Annotation) -> Self {
        Self {
            body: self.body,
            annotations: self.annotations.push(annotation),
        }
    }

    /// The payload's body type.
    pub const fn body(self) -> BodyMeta {
        self.body
    }

    /// The payload's annotations.
    pub const fn annotations(self) -> Annotations {
        self.annotations
    }
}

/// The runtime metadata of one declared response or error.
#[derive(Clone, Copy, Debug)]
pub struct ResponseMeta {
    pub(crate) status: StatusCode,
    pub(crate) headers: Option<BodyMeta>,
    pub(crate) static_headers: StaticHeaders,
    pub(crate) body: BodyMeta,
    pub(crate) annotations: Annotations,
    pub(crate) header_encoder: HeaderEncoder,
}

impl ResponseMeta {
    /// The response's status code.
    pub const fn status(self) -> StatusCode {
        self.status
    }

    /// The response's typed headers, if it declares any.
    pub const fn headers(self) -> Option<BodyMeta> {
        self.headers
    }

    /// The response's fixed headers, in declaration order.
    pub fn static_headers(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.static_headers.into_iter()
    }

    /// The response's body type.
    pub const fn body(self) -> BodyMeta {
        self.body
    }

    /// The response's annotations.
    pub const fn annotations(self) -> Annotations {
        self.annotations
    }

    /// Whether the response carries a JSON body.
    ///
    /// `204` and `304` responses never do, and neither does a `()` body.
    pub fn has_body(self) -> bool {
        self.status != StatusCode::NO_CONTENT
            && self.status != StatusCode::NOT_MODIFIED
            && self.body.type_id() != TypeId::of::<()>()
    }
}

/// Maps a tuple of response body types to the tuple of declarations for those
/// bodies.
///
/// Implemented by the generated tuple file. Users never implement it by hand.
#[doc(hidden)]
pub trait BodyList {
    /// The tuple of [`Response`](crate::Response) declarations matching these
    /// bodies.
    type Responses: ResponseList + Copy;
}

impl BodyList for () {
    type Responses = ();
}

/// Maps a tuple of [`Response`](crate::Response) declarations to the tuple of
/// body types they declare.
///
/// Implemented by the generated tuple file. Users never implement it by hand.
#[doc(hidden)]
pub trait ResponseList {
    /// The tuple of body types.
    type Bodies: BodyList;

    /// The runtime metadata of each declaration, in declaration order.
    fn metas(&self) -> Vec<ResponseMeta>;
}

impl ResponseList for () {
    type Bodies = ();

    fn metas(&self) -> Vec<ResponseMeta> {
        Vec::new()
    }
}

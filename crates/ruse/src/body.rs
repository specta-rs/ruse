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

/// The erased function that serializes a response body.
type BodyEncoder = fn(&(dyn Any + Send)) -> Result<Vec<u8>, serde_json::Error>;

/// The erased function that serializes a response's typed headers.
pub(crate) type HeaderEncoder = fn(&(dyn Any + Send)) -> Vec<(String, String)>;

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
        }
    }

    /// Captures `T`'s identity, definition and JSON encoder.
    pub(crate) const fn encodable<T: Type + Serialize + 'static>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            definition: <T as Type>::definition,
            register: Types::register::<T>,
            encode: Some(encode_json::<T>),
        }
    }

    /// The [`TypeId`] of the body type.
    pub const fn type_id(self) -> TypeId {
        self.type_id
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
            .finish_non_exhaustive()
    }
}

/// Runtime metadata for one request or response part.
///
/// A part is absent when it has no body type, which is how an endpoint with no
/// path, query or headers is represented.
#[derive(Clone, Copy, Debug)]
pub struct PartMeta {
    body: Option<BodyMeta>,
}

impl PartMeta {
    /// An absent part.
    pub(crate) const NONE: Self = Self { body: None };

    /// A part with the body type `T`.
    pub(crate) const fn of<T: Type + 'static>() -> Self {
        Self {
            body: Some(BodyMeta::of::<T>()),
        }
    }

    /// The part's body type, if it has one.
    pub const fn body(self) -> Option<BodyMeta> {
        self.body
    }
}

/// Runtime metadata for a request payload.
///
/// Only payloads can carry annotations, so this is the one part that stores
/// them. Keeping them off [`PartMeta`] keeps the metadata for a request's
/// path, query and headers small.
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
    pub(crate) headers: PartMeta,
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
    pub const fn headers(self) -> PartMeta {
        self.headers
    }

    /// The response's body type.
    pub const fn body(self) -> BodyMeta {
        self.body
    }

    /// The response's annotations.
    pub const fn annotations(self) -> Annotations {
        self.annotations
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

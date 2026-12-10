use std::{any::TypeId, fmt};

use http::StatusCode;
use specta::{Type, Types, datatype::DataType};

use crate::annotation::Annotations;

/// The runtime identity and `specta` definition of a body type.
///
/// This is the type-erased part of a body: the type itself lives in the
/// endpoint's type parameters, while this value is stored in the endpoint so
/// validators and exporters can reach it without knowing the type.
#[derive(Clone, Copy)]
pub struct BodyMeta {
    type_id: TypeId,
    definition: fn(&mut Types) -> DataType,
}

impl BodyMeta {
    /// Captures `T`'s identity and `specta` definition.
    pub const fn of<T: Type + 'static>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            definition: <T as Type>::definition,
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
/// path, query, headers or payload is represented.
#[derive(Clone, Copy, Debug)]
pub struct PartMeta {
    body: Option<BodyMeta>,
    annotations: Annotations,
}

impl PartMeta {
    /// An absent part.
    pub(crate) const NONE: Self = Self {
        body: None,
        annotations: Annotations::EMPTY,
    };

    /// A part with the body type `T`.
    pub(crate) const fn of<T: Type + 'static>() -> Self {
        Self {
            body: Some(BodyMeta::of::<T>()),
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

    /// The part's body type, if it has one.
    #[allow(dead_code)] // used by validation and OpenAPI generation
    pub(crate) const fn body(self) -> Option<BodyMeta> {
        self.body
    }

    /// The part's annotations.
    #[allow(dead_code)] // used by validation and OpenAPI generation
    pub(crate) const fn annotations(self) -> Annotations {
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

    /// The body types in declaration order.
    const BODIES: &'static [BodyMeta];
}

impl BodyList for () {
    type Responses = ();

    const BODIES: &'static [BodyMeta] = &[];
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

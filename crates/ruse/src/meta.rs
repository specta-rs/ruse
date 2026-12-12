//! The runtime metadata of request parts, payloads and responses.
//!
//! An endpoint's types live in its type parameters; this is the type-erased
//! copy that validation, routing and exporters such as `ruse-openapi` read.

use std::{
    any::{Any, TypeId},
    fmt,
};

use http::StatusCode;
use specta::{Type, Types, datatype::DataType};

use crate::{annotation::Annotations, payload::Limits, response::ResponseEncoder};

/// A type's identity and `specta` definition.
#[derive(Clone, Copy)]
pub struct Schema {
    type_id: TypeId,
    definition: fn(&mut Types) -> DataType,
    register: fn(Types) -> Types,
}

impl Schema {
    /// Captures `T`'s identity and definition.
    pub const fn of<T: Type + 'static>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            definition: <T as Type>::definition,
            register: Types::register::<T>,
        }
    }

    /// The [`TypeId`] of the type.
    pub const fn type_id(self) -> TypeId {
        self.type_id
    }

    /// Builds the type's `specta` definition.
    pub fn data_type(self, types: &mut Types) -> DataType {
        (self.definition)(types)
    }

    /// Registers the type and its dependencies as roots of `types`.
    ///
    /// Exporters need the root: a generic instantiation like `Page<User>` is
    /// only materialised when something concrete reaches it from a root.
    pub fn register(self, types: &mut Types) {
        let registered = (self.register)(Types::default());
        types.extend(&registered);
    }
}

impl fmt::Debug for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Schema")
            .field("type_id", &self.type_id)
            .finish_non_exhaustive()
    }
}

/// How a media type's bytes relate to the body's schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// The bytes encode a value of the schema, as JSON, XML or a form.
    Structured,
    /// The bytes are text.
    Text,
    /// The bytes are opaque.
    Binary,
}

/// A content type a body is sent or accepted as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MediaType {
    content_type: &'static str,
    format: Format,
}

impl MediaType {
    /// A content type and the format of its bytes.
    pub const fn new(content_type: &'static str, format: Format) -> Self {
        Self {
            content_type,
            format,
        }
    }

    /// The full content type, including parameters such as `charset`.
    pub const fn content_type(self) -> &'static str {
        self.content_type
    }

    /// How the bytes relate to the schema.
    pub const fn format(self) -> Format {
        self.format
    }
}

/// What a payload or response body is, beyond its media types.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum BodyKind {
    /// A value encoded with one of the body's media types.
    Encoded,
    /// A stream of raw bytes, [`Body`](crate::Body).
    Stream,
    /// Server-sent events, [`Sse`](crate::sse::Sse). The body's schema is
    /// each event's data.
    EventStream {
        /// The typed failure sent as the stream's last event, if any.
        failure: Option<Schema>,
    },
    /// A `multipart/form-data` payload. The body's schema describes the
    /// form's fields.
    Multipart {
        /// Whether the handler reads the parts as they arrive.
        streamed: bool,
    },
    /// A WebSocket, [`WebSocket`](crate::ws::WebSocket). The body's schema is
    /// the messages the client sends.
    WebSocket {
        /// The messages the server sends.
        outgoing: Schema,
    },
}

impl BodyKind {
    /// Whether the body is produced or consumed incrementally.
    pub const fn is_streaming(self) -> bool {
        !matches!(self, Self::Encoded | Self::Multipart { streamed: false })
    }
}

/// The runtime metadata of a payload or response body.
#[derive(Clone, Copy)]
pub struct BodyMeta {
    value_type: TypeId,
    schema: Option<Schema>,
    media: &'static [MediaType],
    content_type: Option<&'static str>,
    kind: BodyKind,
}

impl BodyMeta {
    /// A body whose handler-side value is `V`.
    pub(crate) const fn new<V: 'static>(
        schema: Option<Schema>,
        media: &'static [MediaType],
        kind: BodyKind,
    ) -> Self {
        Self {
            value_type: TypeId::of::<V>(),
            schema,
            media,
            content_type: None,
            kind,
        }
    }

    /// The [`TypeId`] of the value the handler receives or returns.
    ///
    /// This is the encoded type, not the declaration: `Xml<User>` and plain
    /// `User` both have `User`'s.
    pub const fn value_type(self) -> TypeId {
        self.value_type
    }

    /// The schema of the encoded value, if the body has one.
    pub const fn schema(self) -> Option<Schema> {
        self.schema
    }

    /// What the body is.
    pub const fn kind(self) -> BodyKind {
        self.kind
    }

    /// The media types the body is sent or accepted as, in preference order.
    ///
    /// A content type set on the declaration replaces them all.
    pub fn media(self) -> impl Iterator<Item = MediaType> {
        let format = self
            .media
            .first()
            .map_or(Format::Binary, |media| media.format());
        let overridden = self
            .content_type
            .map(|content_type| MediaType::new(content_type, format));
        let declared: &'static [MediaType] = if self.content_type.is_some() {
            &[]
        } else {
            self.media
        };
        overridden.into_iter().chain(declared.iter().copied())
    }

    /// The media type at `index` of [`BodyMeta::media`].
    pub(crate) fn media_at(self, index: usize) -> Option<MediaType> {
        self.media().nth(index)
    }

    /// Returns a copy that is sent or accepted as `content_type` only.
    pub(crate) const fn with_content_type(self, content_type: Option<&'static str>) -> Self {
        match content_type {
            Some(content_type) => Self {
                content_type: Some(content_type),
                ..self
            },
            None => self,
        }
    }

    /// Whether a declared content type replaced the body's own.
    ///
    /// The override changes only the `Content-Type` a body is sent or
    /// accepted as: the value is still encoded and decoded with the body's
    /// first codec, whose media types [`BodyMeta::codec_media`] lists.
    pub const fn is_overridden(self) -> bool {
        self.content_type.is_some()
    }

    /// The media types of the body's own codecs, ignoring any content type
    /// set on the declaration.
    ///
    /// Exporters that pick a codec, such as `ruse-typescript`, read this so
    /// an override is used as a header rather than mistaken for a codec.
    pub fn codec_media(self) -> impl Iterator<Item = MediaType> {
        self.media.iter().copied()
    }
}

impl fmt::Debug for BodyMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BodyMeta")
            .field("media", &self.media().collect::<Vec<_>>())
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Runtime metadata for a request payload.
#[derive(Clone, Copy, Debug)]
pub struct PayloadMeta {
    pub(crate) body: BodyMeta,
    /// Every alternative of a `OneOf` payload; empty otherwise.
    pub(crate) alternatives: &'static [BodyMeta],
    pub(crate) annotations: Annotations,
    pub(crate) limits: Limits,
}

impl PayloadMeta {
    /// The payload's body, or the first alternative of a
    /// [`OneOf`](crate::OneOf) payload.
    pub const fn body(self) -> BodyMeta {
        self.body
    }

    /// Every body the payload accepts: the one body, or each alternative of
    /// a [`OneOf`](crate::OneOf) payload in declaration order.
    pub fn bodies(self) -> impl Iterator<Item = BodyMeta> {
        let single = self.alternatives.is_empty().then_some(self.body);
        single.into_iter().chain(self.alternatives.iter().copied())
    }

    /// The payload's annotations.
    pub const fn annotations(self) -> Annotations {
        self.annotations
    }

    /// The payload's size limits.
    pub const fn limits(self) -> Limits {
        self.limits
    }
}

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

/// The runtime metadata of one declared response or error.
#[derive(Clone, Copy)]
pub struct ResponseMeta {
    pub(crate) status: StatusCode,
    pub(crate) headers: Option<Schema>,
    pub(crate) static_headers: StaticHeaders,
    pub(crate) body: BodyMeta,
    pub(crate) annotations: Annotations,
    /// The type the handler hands over: the body's value, or
    /// `WithHeaders<value, H>`.
    pub(crate) handed_over: TypeId,
    pub(crate) encode: ResponseEncoder,
    /// Set by `Response::no_content`: the status is sent with no body and no
    /// content type.
    pub(crate) bodyless: bool,
    /// Builds the value for a bodyless declaration, when it can be recreated.
    pub(crate) bodyless_value: Option<fn() -> Box<dyn Any + Send>>,
}

impl ResponseMeta {
    /// The response's status code.
    pub const fn status(self) -> StatusCode {
        self.status
    }

    /// The response's typed headers, if it declares any.
    pub const fn headers(self) -> Option<Schema> {
        self.headers
    }

    /// The response's fixed headers, in declaration order.
    pub fn static_headers(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.static_headers.into_iter()
    }

    /// The response's body.
    pub const fn body(self) -> BodyMeta {
        self.body
    }

    /// The response's annotations.
    pub const fn annotations(self) -> Annotations {
        self.annotations
    }

    /// Whether the response carries a body.
    ///
    /// `204` and `304` responses never do, and neither does a `()` body, a
    /// WebSocket upgrade or a declaration built with
    /// [`Response::no_content`](crate::Response::no_content).
    pub fn has_body(self) -> bool {
        !self.bodyless
            && self.status != StatusCode::NO_CONTENT
            && self.status != StatusCode::NOT_MODIFIED
            && self.body.value_type() != TypeId::of::<()>()
            && !matches!(self.body.kind(), BodyKind::WebSocket { .. })
    }
}

impl fmt::Debug for ResponseMeta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponseMeta")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("static_headers", &self.static_headers)
            .field("body", &self.body)
            .field("annotations", &self.annotations)
            .finish_non_exhaustive()
    }
}

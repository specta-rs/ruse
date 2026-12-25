//! The runtime metadata of request parts, payloads and responses.
//!
//! An endpoint's types live in its type parameters; this is the type-erased
//! copy that validation, routing and exporters such as `ruse-openapi` read.
//!
//! Reach it from a handled endpoint: [`ErasedEndpoint::input`](crate::ErasedEndpoint::input)
//! for the request parts and payload, and
//! [`ErasedEndpoint::responses`](crate::ErasedEndpoint::responses) and
//! [`errors`](crate::ErasedEndpoint::errors) for the declared responses.

use std::{
    any::{Any, TypeId},
    fmt,
};

use http::StatusCode;
use specta::{Type, Types, datatype::DataType};

use crate::{annotation::Annotations, payload::Limits, response::ResponseEncoder};

/// A type's identity and [`specta`](https://docs.rs/specta) definition.
///
/// Every declared part, body and header type is carried as one, so an
/// exporter can build the type's schema without naming it.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use ruse::Schema;
///
/// #[derive(specta::Type)]
/// struct User {
///     id: u32,
/// }
///
/// let schema = Schema::of::<User>();
/// assert_eq!(schema.type_id(), TypeId::of::<User>());
///
/// let mut types = specta::Types::default();
/// schema.register(&mut types);
/// let _definition = schema.data_type(&mut types);
/// ```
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
    ///
    /// Named types it refers to are added to `types`.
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
///
/// Exporters use it to describe a body: a structured body is documented with
/// its schema, a binary one as opaque bytes. It also picks text or binary
/// frames for a [`WebSocket`](crate::ws::WebSocket) codec, and a binary
/// payload without a declared content type accepts any `Content-Type`.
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
///
/// A [`Codec`](crate::codec::Codec) declares one as its
/// [`MEDIA_TYPE`](crate::codec::Codec::MEDIA_TYPE), and
/// [`BodyMeta::media`] lists a body's.
///
/// ```
/// use ruse::{Format, MediaType, Input};
///
/// const CSV: MediaType = MediaType::new("text/csv; charset=utf-8", Format::Text);
/// assert_eq!(CSV.content_type(), "text/csv; charset=utf-8");
/// assert_eq!(CSV.format(), Format::Text);
/// ```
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
///
/// New kinds may be added, so match it with a wildcard arm.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum BodyKind {
    /// A value encoded with one of the body's media types: a plain body,
    /// [`Encoded`](crate::Encoded) and its aliases.
    Encoded,
    /// A stream of raw bytes, [`Body`](crate::Body).
    Stream,
    /// Server-sent events, [`Sse`](crate::sse::Sse). The body's schema is
    /// each event's data.
    EventStream {
        /// The typed failure sent as the stream's last event, if any.
        failure: Option<Schema>,
    },
    /// A `multipart/form-data` payload,
    /// [`Multipart`](crate::Multipart) or
    /// [`MultipartStream`](crate::MultipartStream). The body's schema
    /// describes the form's fields.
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
    ///
    /// True for everything except [`Encoded`](Self::Encoded) and a buffered
    /// [`Multipart`](Self::Multipart).
    pub const fn is_streaming(self) -> bool {
        !matches!(self, Self::Encoded | Self::Multipart { streamed: false })
    }
}

/// The runtime metadata of a payload or response body.
///
/// Read it from [`PayloadMeta::body`] or [`ResponseMeta::body`].
///
/// # Examples
///
/// ```
/// use ruse::{Accepts, BodyKind, Endpoint, Responses, codec, response, Input};
///
/// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
/// struct User {
///     id: u32,
/// }
///
/// const GET_USER: Endpoint<Input, response::Ok<Accepts<User, (codec::Json, codec::Form)>>> =
///     Endpoint::get("getUser", "/me");
///
/// let endpoint = GET_USER.handle(|_req| async { Ok(Responses::new(User { id: 1 })) });
/// let body = endpoint.responses()[0].body();
/// assert!(matches!(body.kind(), BodyKind::Encoded));
/// assert_eq!(body.value_type(), std::any::TypeId::of::<User>());
/// let media: Vec<_> = body.media().map(|media| media.content_type()).collect();
/// assert_eq!(media, ["application/json", "application/x-www-form-urlencoded"]);
/// ```
#[derive(Clone, Copy)]
pub struct BodyMeta {
    value_type: TypeId,
    schema: Option<Schema>,
    media: &'static [MediaType],
    content_type: Option<&'static str>,
    kind: BodyKind,
    representations: &'static [BodyMeta],
}

impl BodyMeta {
    /// A body whose handler-side value is `V`.
    #[inline]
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
            representations: &[],
        }
    }

    /// Returns a copy whose value is one of `representations`.
    #[inline]
    pub(crate) const fn with_representations(self, representations: &'static [BodyMeta]) -> Self {
        Self {
            representations,
            ..self
        }
    }

    /// Each representation of a
    /// [`Representations`](crate::Representations) body, in declaration
    /// order; empty for every other body.
    ///
    /// Each one has a single media type and its own
    /// [`schema`](Self::schema), so an exporter documents one `content`
    /// entry per media type with that representation's schema. The body
    /// itself lists every representation's media type in
    /// [`media`](Self::media) and reports the first one's schema, so an
    /// exporter that doesn't know about representations still documents the
    /// first one correctly.
    ///
    /// ```
    /// use ruse::{Endpoint, Json, Representations, Responses, Text, one_of::Two, response, Input};
    ///
    /// #[derive(serde::Serialize, specta::Type)]
    /// struct Config {
    ///     name: String,
    /// }
    ///
    /// const GET_CONFIG: Endpoint<Input, response::Ok<Representations<(Json<Config>, Text)>>> =
    ///     Endpoint::get("getConfig", "/config");
    ///
    /// let endpoint = GET_CONFIG.handle(|_req| async { Ok(Responses::new(Two::B("name: api".to_owned()))) });
    /// let body = endpoint.responses()[0].body();
    /// let media: Vec<_> = body
    ///     .representations()
    ///     .map(|representation| representation.media().next().unwrap().content_type())
    ///     .collect();
    /// assert_eq!(media, ["application/json", "text/plain; charset=utf-8"]);
    /// ```
    pub fn representations(self) -> impl Iterator<Item = BodyMeta> {
        self.representations.iter().copied()
    }

    /// Whether the body is a [`Representations`](crate::Representations).
    #[inline(always)]
    pub(crate) const fn has_representations(&self) -> bool {
        !self.representations.is_empty()
    }

    /// The [`TypeId`] of the underlying encoded body value.
    ///
    /// This is not the declaration or wrappers: `Xml<User>`, `Json<User>`,
    /// plain `User` and `WithStatus<S, User>` all report `User`'s.
    pub const fn value_type(self) -> TypeId {
        self.value_type
    }

    /// The schema of the encoded value, if the body has one.
    pub const fn schema(self) -> Option<Schema> {
        self.schema
    }

    /// What the body is.
    #[inline(always)]
    pub const fn kind(self) -> BodyKind {
        self.kind
    }

    /// What the body is, without copying the metadata.
    #[inline(always)]
    pub(crate) const fn kind_ref(&self) -> BodyKind {
        self.kind
    }

    /// The media types the body is sent or accepted as, in preference order.
    ///
    /// A content type set on the declaration, with
    /// [`Payload::content_type`](crate::Payload::content_type) or
    /// [`Response::content_type`](crate::Response::content_type), replaces
    /// them all; [`codec_media`](Self::codec_media) still lists the codecs'.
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

    /// The media types the body is sent or accepted as, borrowed.
    #[inline]
    pub(crate) fn media_ref(&self) -> impl Iterator<Item = MediaType> + 'static {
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
    #[inline(always)]
    pub(crate) fn media_at(&self, index: usize) -> Option<MediaType> {
        if index == 0 {
            return self.first_media();
        }
        if self.content_type.is_some() {
            self.media.get(index - 1).copied()
        } else {
            self.media.get(index).copied()
        }
    }

    /// The first media type's content type, without building a `MediaType`.
    #[inline(always)]
    pub(crate) fn first_content_type(&self) -> Option<&'static str> {
        match self.content_type {
            Some(content_type) => Some(content_type),
            None => self.media.first().map(|media| media.content_type()),
        }
    }

    /// The first media type, without building the `media` iterator.
    #[inline(always)]
    pub(crate) fn first_media(&self) -> Option<MediaType> {
        let format = self
            .media
            .first()
            .map_or(Format::Binary, |media| media.format());
        match self.content_type {
            Some(content_type) => Some(MediaType::new(content_type, format)),
            None => self.media.first().copied(),
        }
    }

    /// The body's declared media types, ignoring a content type override.
    #[inline(always)]
    pub(crate) fn declared_media(&self) -> &'static [MediaType] {
        self.media
    }

    /// Returns a copy that is sent or accepted as `content_type` only.
    #[inline]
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
    #[inline]
    pub const fn is_overridden(self) -> bool {
        self.content_type.is_some()
    }

    /// Whether a declared content type replaced the body's own, by reference.
    #[inline(always)]
    pub(crate) const fn is_overridden_ref(&self) -> bool {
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
///
/// [`InputMeta::payload`](crate::InputMeta::payload) returns it, with the
/// options [`Payload`](crate::Payload) set on the endpoint.
#[derive(Clone, Copy, Debug)]
pub struct PayloadMeta {
    pub(crate) body: BodyMeta,
    /// Every alternative of a `OneOf` payload; empty otherwise.
    pub(crate) alternatives: &'static [BodyMeta],
    pub(crate) annotations: Annotations,
    pub(crate) limits: Limits,
    pub(crate) file_types: crate::payload::FileContentTypes,
}

impl PayloadMeta {
    /// The payload's body, or the first alternative of a
    /// [`OneOf`](crate::OneOf) payload.
    #[inline]
    pub const fn body(self) -> BodyMeta {
        self.body
    }

    /// Every body the payload accepts: the one body, or each alternative of
    /// a [`OneOf`](crate::OneOf) payload in declaration order.
    pub fn bodies(self) -> impl Iterator<Item = BodyMeta> {
        let single = self.alternatives.is_empty().then_some(self.body);
        single.into_iter().chain(self.alternatives.iter().copied())
    }

    /// The payload's annotations, set with
    /// [`Payload::annotate`](crate::Payload::annotate).
    pub const fn annotations(self) -> Annotations {
        self.annotations
    }

    /// The payload's size limits, set with [`Payload`](crate::Payload).
    pub const fn limits(self) -> Limits {
        self.limits
    }

    /// The content types each `multipart` file field accepts, set with
    /// [`Payload::file_content_types`](crate::Payload::file_content_types).
    /// Empty when no field is restricted.
    pub const fn file_content_types(self) -> crate::payload::FileContentTypes {
        self.file_types
    }

    /// The allowed file content types, by reference.
    #[inline(always)]
    pub(crate) const fn file_types_ref(&self) -> crate::payload::FileContentTypes {
        self.file_types
    }

    /// The payload's size limits, by reference.
    #[inline(always)]
    pub(crate) const fn limits_ref(&self) -> Limits {
        self.limits
    }

    /// Every body the payload accepts, by reference.
    #[inline(always)]
    pub(crate) fn bodies_ref(&self) -> impl Iterator<Item = &BodyMeta> {
        let single = self.alternatives.is_empty().then_some(&self.body);
        single.into_iter().chain(self.alternatives.iter())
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

    /// How many fixed headers there are.
    pub(crate) const fn len(&self) -> usize {
        self.len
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
///
/// [`ErasedEndpoint::responses`](crate::ErasedEndpoint::responses) and
/// [`ErasedEndpoint::errors`](crate::ErasedEndpoint::errors) return them in
/// declaration order.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Response, Responses, Text, response, Input};
///
/// const EXPORT: Endpoint<Input, response::Ok<Text>> = Endpoint::get("export", "/export.csv")
///     .responses(
///         Response::new()
///             .content_type("text/csv")
///             .header("content-disposition", "attachment"),
///     );
///
/// let endpoint = EXPORT.handle(|_req| async { Ok(Responses::new(String::new())) });
/// let ok = endpoint.responses()[0];
/// assert_eq!(ok.status(), 200);
/// assert!(ok.has_body());
/// assert_eq!(ok.body().media().next().unwrap().content_type(), "text/csv");
/// assert_eq!(ok.static_headers().collect::<Vec<_>>(), [("content-disposition", "attachment")]);
/// ```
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
    #[inline]
    pub const fn status(self) -> StatusCode {
        self.status
    }

    /// The schema of the response's typed headers, if it declares any.
    pub const fn headers(self) -> Option<Schema> {
        self.headers
    }

    /// The response's fixed headers, set with
    /// [`Response::header`](crate::Response::header), in declaration order.
    pub fn static_headers(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.static_headers.into_iter()
    }

    /// The response's body.
    #[inline]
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
    #[inline(always)]
    pub fn has_body(self) -> bool {
        self.has_body_ref()
    }

    /// Whether the response carries a body, without copying the metadata.
    #[inline(always)]
    pub(crate) fn has_body_ref(&self) -> bool {
        !self.bodyless
            && self.status != StatusCode::NO_CONTENT
            && self.status != StatusCode::NOT_MODIFIED
            && self.body.value_type != TypeId::of::<()>()
            && !matches!(self.body.kind, BodyKind::WebSocket { .. })
    }

    /// The response's body, by reference.
    #[inline(always)]
    pub(crate) const fn body_ref(&self) -> &BodyMeta {
        &self.body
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

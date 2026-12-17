//! `multipart/form-data` payloads.
//!
//! [`Multipart<T>`] reads the whole form into memory and decodes it into `T`
//! with serde, the same way a query string is decoded. A [`File`] field takes
//! an uploaded file, and `Option<File>` and `Vec<File>` work as usual. As in
//! a query string, a list field with no parts is an empty list, since a
//! browser sends no part at all for an empty file input:
//!
//! ```
//! use ruse::{Body, Endpoint, File, Multipart, Responses, Router, response};
//!
//! #[derive(serde::Deserialize, specta::Type)]
//! struct Upload {
//!     title: String,
//!     avatar: File,
//!     // No `attachments` parts decodes as an empty list.
//!     attachments: Vec<File>,
//! }
//!
//! const UPLOAD: Endpoint<Multipart<Upload>, response::Created<String>> =
//!     Endpoint::post("upload", "/uploads");
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(UPLOAD.handle(|req| async move {
//!     let Upload { title, avatar, attachments } = req.payload;
//!     let name = avatar.file_name().unwrap_or("unnamed");
//!     Ok(Responses::new(format!("{title}: {name}, {} bytes, {} more", avatar.len(), attachments.len())))
//! }));
//!
//! // A form with a text field and one file, as a browser would send it.
//! # const FORM: &str = "--XYZ\r\n\
//! #     Content-Disposition: form-data; name=\"title\"\r\n\r\n\
//! #     Holiday\r\n\
//! #     --XYZ\r\n\
//! #     Content-Disposition: form-data; name=\"avatar\"; filename=\"me.png\"\r\n\
//! #     Content-Type: image/png\r\n\r\n\
//! #     PNGDATA\r\n\
//! #     --XYZ--\r\n";
//! let request = http::Request::post("/uploads")
//!     .header("content-type", "multipart/form-data; boundary=XYZ")
//!     .body(Body::from(FORM))
//!     .unwrap();
//! let response = router.handle(request).await;
//! assert_eq!(response.status(), 201);
//! let body = response.into_body().collect().await.unwrap();
//! assert_eq!(body, r#""Holiday: me.png, 7 bytes, 0 more""#);
//! # }
//! ```
//!
//! [`MultipartStream<T>`] hands the handler the [`Parts`] as they arrive
//! instead, so files of any size can be streamed to storage. `T` then only
//! documents the form.
//!
//! # Status codes
//!
//! - `415 Unsupported Media Type` when the request isn't
//!   `multipart/form-data`.
//! - `413 Payload Too Large` when a limit is exceeded. The whole body is
//!   limited to [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE) for a buffered
//!   form, and unlimited for a streamed one, unless the endpoint's
//!   [`Payload`](crate::Payload) says otherwise. Parts, text fields and files
//!   can be limited too with [`Payload::max_parts`](crate::Payload::max_parts),
//!   [`max_field_size`](crate::Payload::max_field_size) and
//!   [`max_file_size`](crate::Payload::max_file_size). A streamed form
//!   reports them as [`MultipartError::TooLarge`] while the handler reads it
//!   instead.
//! - `400 Bad Request` with a [`DecodeError`](crate::DecodeError) when the
//!   `boundary` is missing, the form is malformed, or a buffered form doesn't
//!   decode into `T`: a missing field, a text field where a [`File`] is
//!   expected or the other way round, or two files for a single `File`.
//!
//! The client in [`client`](crate::client) can't send multipart payloads
//! yet; test them through [`Router::handle`](crate::Router::handle).
//!
//! # Feature flags
//!
//! Only available with the `multipart` feature, which is on by default.

mod de;

use std::{convert::Infallible, fmt, future::Future, marker::PhantomData};

use bytes::{Bytes, BytesMut};
use http::HeaderMap;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use specta::{Type, Types, datatype::DataType};

use crate::input::Alternative;
use crate::{
    body::{Body, BoxError, LengthLimitError},
    input::{DeclaredPayload, DecodeCx, PayloadError, PayloadPart, payload_meta},
    meta::{BodyKind, BodyMeta, Format, MediaType, PayloadMeta, Schema},
    payload::{Limits, PayloadOptions},
};

/// The media type of a multipart form.
const MEDIA: &[MediaType] = &[MediaType::new("multipart/form-data", Format::Structured)];

/// A buffered `multipart/form-data` payload decoded into `T`.
///
/// The handler receives the `T`. It only appears in endpoint types and has
/// no values.
///
/// The whole form is read into memory, within
/// [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE) unless
/// [`Payload::max_size`](crate::Payload::max_size) says otherwise, then
/// decoded with serde. Text fields follow the query string's rules: a
/// repeated field fills a `Vec`, an absent list is empty, an absent `Option`
/// is `None`, and scalars are parsed from their text. A
/// part with a file name is a file, and decodes into a [`File`],
/// `Option<File>` or `Vec<File>` field.
///
/// See the [module](self) for an example and the status codes it answers
/// with, and [`MultipartStream`] for forms too large to buffer.
pub struct Multipart<T> {
    never: Infallible,
    _marker: PhantomData<fn() -> T>,
}

/// A streamed `multipart/form-data` payload, documented as `T`.
///
/// The handler receives [`Parts`] and reads each one as it arrives, so a
/// file of any size can be written to storage without being held in memory.
/// `T` is never decoded; it only describes the form to exporters, so it
/// needs [`specta::Type`](https://docs.rs/specta) but not `Deserialize`.
///
/// The body has no size limit unless
/// [`Payload::max_size`](crate::Payload::max_size) sets one. A missing
/// boundary is answered with `400` before the handler runs; any later
/// failure, including an exceeded limit, is a [`MultipartError`] from
/// [`Parts::next_part`] or [`Part::chunk`].
///
/// # Examples
///
/// ```
/// use ruse::{Body, Endpoint, File, MultipartStream, Payload, Responses, Router, response};
///
/// /// Only documents the form: the handler reads the parts itself.
/// #[derive(specta::Type)]
/// # #[allow(dead_code)]
/// struct Video {
///     title: String,
///     video: File,
/// }
///
/// const VIDEO: Endpoint<MultipartStream<Video>, response::Created<u64>> =
///     Endpoint::post("uploadVideo", "/videos").payload(Payload::new().max_size(1 << 30));
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new().with(VIDEO.handle(|req| async move {
///     let mut parts = req.payload;
///     let mut bytes = 0;
///     while let Ok(Some(mut part)) = parts.next_part().await {
///         if part.file_name().is_none() {
///             continue; // A text field, such as `title`.
///         }
///         while let Ok(Some(chunk)) = part.chunk().await {
///             // Write each chunk to storage here.
///             bytes += chunk.len() as u64;
///         }
///     }
///     Ok(Responses::new(bytes))
/// }));
///
/// # const FORM: &str = "--XYZ\r\n\
/// #     Content-Disposition: form-data; name=\"title\"\r\n\r\n\
/// #     Holiday\r\n\
/// #     --XYZ\r\n\
/// #     Content-Disposition: form-data; name=\"avatar\"; filename=\"me.png\"\r\n\
/// #     Content-Type: image/png\r\n\r\n\
/// #     PNGDATA\r\n\
/// #     --XYZ--\r\n";
/// let request = http::Request::post("/videos")
///     .header("content-type", "multipart/form-data; boundary=XYZ")
///     .body(Body::from(FORM))
///     .unwrap();
/// let response = router.handle(request).await;
/// assert_eq!(response.status(), 201);
/// assert_eq!(response.into_body().collect().await.unwrap(), "7");
/// # }
/// ```
pub struct MultipartStream<T> {
    never: Infallible,
    _marker: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for Multipart<T> {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.never {}
    }
}

impl<T> fmt::Debug for MultipartStream<T> {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.never {}
    }
}

impl<T> PayloadPart for Multipart<T>
where
    T: DeserializeOwned + Type + Send + 'static,
{
    type Value = T;

    const NEEDS_CONTENT_TYPE: bool = true;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(<Self as Alternative>::BODY, &options))
    }

    async fn decode(body: Body, cx: DecodeCx) -> Result<T, PayloadError> {
        let limit = cx.limits.buffered();
        if body.size_hint().lower() > limit {
            return Err(PayloadError::TooLarge);
        }
        let body = body.limited(limit);
        let mut parts = Parts::new(body, &cx)?;
        let mut fields = Vec::new();
        while let Some(part) = parts.next_part().await? {
            let name = part.name().unwrap_or_default().to_owned();
            let value = if part.file_name().is_some() {
                let file_name = part.file_name().map(str::to_owned);
                let content_type = part.content_type().map(str::to_owned);
                de::Value::File(File {
                    file_name,
                    content_type,
                    bytes: part.bytes().await?,
                })
            } else {
                de::Value::Text(part.text().await?)
            };
            fields.push((name, value));
        }
        de::from_fields(fields, Schema::of::<T>()).map_err(PayloadError::Decode)
    }
}

impl<T> PayloadPart for MultipartStream<T>
where
    T: Type + 'static,
{
    type Value = Parts;

    const NEEDS_CONTENT_TYPE: bool = true;

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(<Self as Alternative>::BODY, &options))
    }

    fn decode(
        body: Body,
        cx: DecodeCx,
    ) -> impl Future<Output = Result<Parts, PayloadError>> + Send {
        let body = match cx.limits.max_size() {
            Some(limit) => body.limited(limit),
            None => body,
        };
        std::future::ready(Parts::new(body, &cx))
    }
}

impl<T> Alternative for Multipart<T>
where
    T: DeserializeOwned + Type + Send + 'static,
{
    const BODY: BodyMeta = BodyMeta::new::<T>(
        Some(Schema::of::<T>()),
        MEDIA,
        BodyKind::Multipart { streamed: false },
    );
}

impl<T> Alternative for MultipartStream<T>
where
    T: Type + 'static,
{
    const BODY: BodyMeta = BodyMeta::new::<Parts>(
        Some(Schema::of::<T>()),
        MEDIA,
        BodyKind::Multipart { streamed: true },
    );
}

#[diagnostic::do_not_recommend]
impl<T> DeclaredPayload for Multipart<T> {}

#[diagnostic::do_not_recommend]
impl<T> DeclaredPayload for MultipartStream<T> {}

crate::parts::payload_part!([T] Multipart<T>);
crate::parts::payload_part!([T] MultipartStream<T>);

/// An uploaded file, held in memory.
///
/// Declare it as a field of a [`Multipart`] payload's type; `Option<File>`
/// and `Vec<File>` work too. It is documented as a binary string. A `File`
/// can only be decoded from a multipart payload, so it doesn't belong in a
/// JSON body, a query or a [`MultipartStream`] (where it only documents the
/// form).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_field_names)]
pub struct File {
    file_name: Option<String>,
    content_type: Option<String>,
    bytes: Bytes,
}

impl File {
    /// The file name the client sent.
    ///
    /// It comes straight from the request: never use it as a path without
    /// sanitising it.
    pub fn file_name(&self) -> Option<&str> {
        self.file_name.as_deref()
    }

    /// The content type the client sent, such as `image/png`, without
    /// parameters.
    ///
    /// It is whatever the client claimed: check the bytes before trusting it.
    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    /// The file's contents.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// The file's size in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the file is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The file's contents, without copying.
    pub fn into_bytes(self) -> Bytes {
        self.bytes
    }
}

/// How the multipart deserializer hands over a file.
const FILE_TOKEN: &str = "$ruse::multipart::File";

impl<'de> Deserialize<'de> for File {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_newtype_struct(FILE_TOKEN, de::FileVisitor)
    }
}

/// The schema `ruse-openapi` documents as a binary file.
#[derive(serde::Serialize, Type)]
#[serde(rename = "File")]
struct FileSchema(String);

impl Type for File {
    fn definition(types: &mut Types) -> DataType {
        FileSchema::definition(types)
    }
}

/// The parts of a streamed multipart payload, in the order they arrive.
///
/// The handler of a [`MultipartStream`] endpoint receives it as
/// `req.payload`. Each part must be read, or dropped, before asking for the
/// next. See [`MultipartStream`] for an example.
pub struct Parts {
    inner: multer::Multipart<'static>,
    limits: Limits,
    count: usize,
}

impl Parts {
    fn new(body: Body, cx: &DecodeCx) -> Result<Self, PayloadError> {
        let content_type = cx
            .content_type
            .as_ref()
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let boundary = multer::parse_boundary(content_type)
            .map_err(|error| PayloadError::Decode(error.to_string()))?;
        Ok(Self {
            inner: multer::Multipart::new(body, boundary),
            limits: cx.limits,
            count: 0,
        })
    }

    /// The next part, or `None` after the last one.
    ///
    /// # Errors
    ///
    /// [`MultipartError::TooLarge`] when the form has more parts than
    /// [`Payload::max_parts`](crate::Payload::max_parts) allows or exceeds
    /// its size limit, and [`MultipartError::Invalid`] when it is malformed
    /// or the body fails.
    pub async fn next_part(&mut self) -> Result<Option<Part>, MultipartError> {
        let Some(field) = self
            .inner
            .next_field()
            .await
            .map_err(MultipartError::from)?
        else {
            return Ok(None);
        };
        self.count = self.count.checked_add(1).ok_or(MultipartError::TooLarge)?;
        if self.limits.max_parts().is_some_and(|max| self.count > max) {
            return Err(MultipartError::TooLarge);
        }
        let limit = if field.file_name().is_some() {
            self.limits.max_file_size()
        } else {
            self.limits.max_field_size()
        };
        Ok(Some(Part {
            field,
            limit,
            read: 0,
        }))
    }
}

impl fmt::Debug for Parts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Parts")
            .field("limits", &self.limits)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

/// One part of a multipart form: a text field or a file.
///
/// [`Parts::next_part`] returns it. A part with a
/// [`file_name`](Self::file_name) is a file, limited by
/// [`Payload::max_file_size`](crate::Payload::max_file_size); any other part
/// is a text field, limited by
/// [`Payload::max_field_size`](crate::Payload::max_field_size).
pub struct Part {
    field: multer::Field<'static>,
    limit: Option<u64>,
    read: u64,
}

impl Part {
    /// The field's name, from its `Content-Disposition`.
    pub fn name(&self) -> Option<&str> {
        self.field.name()
    }

    /// The file name, for a file part.
    ///
    /// It comes straight from the request: never use it as a path without
    /// sanitising it.
    pub fn file_name(&self) -> Option<&str> {
        self.field.file_name()
    }

    /// The part's content type without parameters, such as `image/png`.
    pub fn content_type(&self) -> Option<&str> {
        #[allow(clippy::redundant_closure_for_method_calls)] // `mime` isn't a direct dependency.
        self.field.content_type().map(|mime| mime.essence_str())
    }

    /// The part's own headers.
    pub fn headers(&self) -> &HeaderMap {
        self.field.headers()
    }

    /// The next chunk of the part's contents, as it arrives. `None` once
    /// the part ends.
    ///
    /// # Errors
    ///
    /// [`MultipartError::TooLarge`] once the part or the form exceeds its
    /// limit, and [`MultipartError::Invalid`] when the form is malformed or
    /// the body fails.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, MultipartError> {
        let chunk = self.field.chunk().await.map_err(MultipartError::from)?;
        if let Some(chunk) = &chunk {
            self.read = self
                .read
                .checked_add(chunk.len() as u64)
                .ok_or(MultipartError::TooLarge)?;
            if self.limit.is_some_and(|limit| self.read > limit) {
                return Err(MultipartError::TooLarge);
            }
        }
        Ok(chunk)
    }

    /// Reads the whole part into memory.
    ///
    /// # Errors
    ///
    /// As [`chunk`](Self::chunk).
    pub async fn bytes(mut self) -> Result<Bytes, MultipartError> {
        let Some(first) = self.chunk().await? else {
            return Ok(Bytes::new());
        };
        let Some(second) = self.chunk().await? else {
            return Ok(first);
        };
        let capacity = first
            .len()
            .checked_add(second.len())
            .ok_or(MultipartError::TooLarge)?;
        let mut buffer = BytesMut::with_capacity(capacity);
        buffer.extend_from_slice(&first);
        buffer.extend_from_slice(&second);
        drop(first);
        drop(second);
        while let Some(chunk) = self.chunk().await? {
            buffer.extend_from_slice(&chunk);
        }
        Ok(buffer.freeze())
    }

    /// Reads the whole part as UTF-8 text.
    ///
    /// # Errors
    ///
    /// As [`chunk`](Self::chunk), and [`MultipartError::Invalid`] when the
    /// part isn't UTF-8.
    pub async fn text(self) -> Result<String, MultipartError> {
        let bytes = self.bytes().await?;
        String::from_utf8(Vec::from(bytes)).map_err(|error| MultipartError::Invalid(error.into()))
    }
}

impl fmt::Debug for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Part")
            .field("name", &self.name())
            .field("file_name", &self.file_name())
            .field("content_type", &self.content_type())
            .finish_non_exhaustive()
    }
}

/// A multipart form that couldn't be read.
///
/// A streamed form's [`Parts`] and [`Part`] return it. For a buffered
/// [`Multipart`] payload the server answers it for you: `413` for
/// [`TooLarge`](Self::TooLarge) and `400` for [`Invalid`](Self::Invalid).
#[derive(Debug)]
#[non_exhaustive]
pub enum MultipartError {
    /// The form, a part or the number of parts exceeded its limit.
    TooLarge,
    /// The form is malformed or its body failed.
    Invalid(BoxError),
}

impl From<multer::Error> for MultipartError {
    fn from(error: multer::Error) -> Self {
        match error {
            multer::Error::StreamReadFailed(error) if error.is::<LengthLimitError>() => {
                Self::TooLarge
            }
            multer::Error::FieldSizeExceeded { .. } | multer::Error::StreamSizeExceeded { .. } => {
                Self::TooLarge
            }
            error => Self::Invalid(error.into()),
        }
    }
}

impl From<MultipartError> for PayloadError {
    fn from(error: MultipartError) -> Self {
        match error {
            MultipartError::TooLarge => Self::TooLarge,
            MultipartError::Invalid(error) => Self::Decode(error.to_string()),
        }
    }
}

impl fmt::Display for MultipartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the multipart form is larger than its limit"),
            Self::Invalid(error) => write!(f, "invalid multipart form: {error}"),
        }
    }
}

impl std::error::Error for MultipartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooLarge => None,
            Self::Invalid(error) => Some(&**error),
        }
    }
}

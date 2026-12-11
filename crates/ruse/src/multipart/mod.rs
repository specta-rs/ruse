//! `multipart/form-data` payloads.
//!
//! [`Multipart<T>`] reads the whole form into memory and decodes it into `T`
//! with serde, the same way a query string is decoded. A [`File`] field takes
//! an uploaded file, and `Option<File>` and `Vec<File>` work as usual:
//!
//! ```ignore
//! #[derive(Deserialize, Type)]
//! struct Upload {
//!     title: String,
//!     avatar: File,
//!     attachments: Vec<File>,
//! }
//!
//! type UploadApi = Endpoint<Multipart<Upload>, response::Created>;
//! ```
//!
//! [`MultipartStream<T>`] hands the handler the [`Parts`] as they arrive
//! instead, so files of any size can be streamed to storage. `T` then only
//! documents the form.
//!
//! The whole body is limited to [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE)
//! for a buffered form, and unlimited for a streamed one, unless the
//! endpoint's [`Payload`](crate::Payload) says otherwise. Parts, text fields
//! and files can be limited too; any limit answers `413`.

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
/// The handler receives the `T`. It only appears in endpoint types.
pub struct Multipart<T> {
    never: Infallible,
    _marker: PhantomData<fn() -> T>,
}

/// A streamed `multipart/form-data` payload, documented as `T`.
///
/// The handler receives [`Parts`] and reads each one as it arrives.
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

    fn meta(options: PayloadOptions) -> Option<PayloadMeta> {
        Some(payload_meta(<Self as Alternative>::BODY, &options))
    }

    async fn decode(body: Body, cx: DecodeCx) -> Result<T, PayloadError> {
        let body = body.limited(cx.limits.buffered());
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
        de::from_fields(fields).map_err(PayloadError::Decode)
    }
}

impl<T> PayloadPart for MultipartStream<T>
where
    T: Type + 'static,
{
    type Value = Parts;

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

    /// The content type the client sent, such as `image/png`.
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
/// Each part must be read, or dropped, before asking for the next.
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
    pub async fn next_part(&mut self) -> Result<Option<Part>, MultipartError> {
        let Some(field) = self
            .inner
            .next_field()
            .await
            .map_err(MultipartError::from)?
        else {
            return Ok(None);
        };
        self.count += 1;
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
pub struct Part {
    field: multer::Field<'static>,
    limit: Option<u64>,
    read: u64,
}

impl Part {
    /// The field's name.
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

    /// The next chunk of the part's contents, as it arrives.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, MultipartError> {
        let chunk = self.field.chunk().await.map_err(MultipartError::from)?;
        if let Some(chunk) = &chunk {
            self.read += chunk.len() as u64;
            if self.limit.is_some_and(|limit| self.read > limit) {
                return Err(MultipartError::TooLarge);
            }
        }
        Ok(chunk)
    }

    /// Reads the whole part into memory.
    pub async fn bytes(mut self) -> Result<Bytes, MultipartError> {
        let Some(first) = self.chunk().await? else {
            return Ok(Bytes::new());
        };
        let Some(second) = self.chunk().await? else {
            return Ok(first);
        };
        let mut buffer = BytesMut::with_capacity(first.len() + second.len());
        buffer.extend_from_slice(&first);
        buffer.extend_from_slice(&second);
        while let Some(chunk) = self.chunk().await? {
            buffer.extend_from_slice(&chunk);
        }
        Ok(buffer.freeze())
    }

    /// Reads the whole part as UTF-8 text.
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

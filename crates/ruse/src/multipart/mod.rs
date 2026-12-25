//! `multipart/form-data` payloads.
//!
//! [`Multipart<T>`] reads the whole form into memory and decodes it into `T`
//! with serde, the same way a query string is decoded. A [`File`] field takes
//! an uploaded file, and `Option<File>` and `Vec<File>` work as usual. As in
//! a query string, a list field with no parts is an empty list, since a
//! browser sends no part at all for an empty file input:
//!
//! ```
//! use ruse::{Body, Endpoint, File, Multipart, Responses, Router, response, Input};
//!
//! #[derive(serde::Deserialize, specta::Type)]
//! struct Upload {
//!     title: String,
//!     avatar: File,
//!     // No `attachments` parts decodes as an empty list.
//!     attachments: Vec<File>,
//! }
//!
//! const UPLOAD: Endpoint<Input<(), (), (), Multipart<Upload>>, response::Created<String>> =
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
//! # Buffered or streamed
//!
//! Pick [`Multipart`] when the whole form fits comfortably in memory:
//! avatars, attachments, imports of a few megabytes. The handler gets a
//! decoded `T` and every limit is enforced before it runs. Pick
//! [`MultipartStream`] when a file can be large, and write each
//! [`Part::chunk`] to storage as it arrives. Its limits are only checked
//! while the handler reads, so it sees them as errors.
//!
//! For files too large to pass through the server at all, see
//! [Uploading straight to storage](#uploading-straight-to-storage).
//!
//! # Status codes
//!
//! - `415 Unsupported Media Type` when the request isn't
//!   `multipart/form-data`, or a file's content type isn't one
//!   [`Payload::file_content_types`](crate::Payload::file_content_types)
//!   allows for its field.
//! - `413 Payload Too Large` when a limit is exceeded. The whole body is
//!   limited to [`DEFAULT_MAX_SIZE`](crate::DEFAULT_MAX_SIZE) for a buffered
//!   form, and unlimited for a streamed one, unless the endpoint's
//!   [`Payload`](crate::Payload) says otherwise. Parts, text fields and files
//!   can be limited too with [`Payload::max_parts`](crate::Payload::max_parts),
//!   [`max_field_size`](crate::Payload::max_field_size) and
//!   [`max_file_size`](crate::Payload::max_file_size).
//! - `400 Bad Request` with a [`DecodeError`](crate::DecodeError) when the
//!   `boundary` is missing, the form is malformed, or a buffered form doesn't
//!   decode into `T`: a missing field, a text field where a [`File`] is
//!   expected or the other way round, or two files for a single `File`.
//!
//! A streamed form only has its `Content-Type` and `boundary` checked before
//! the handler runs. It reports the rest as a [`MultipartError`] from
//! [`Parts::next_part`] or [`Part::chunk`].
//!
//! # Allowed file types
//!
//! [`Payload::file_content_types`](crate::Payload::file_content_types) lists
//! the media types each file field accepts, such as
//! `&[("avatar", &["image/png", "image/jpeg"])]`. A file with another type is
//! answered with `415` before the handler runs, and `ruse-openapi` documents
//! the list as the form's `encoding`. The type is the client's claim, so it
//! keeps honest clients right but doesn't prove what the bytes are: sniff
//! the bytes before trusting them, for example before serving an upload
//! back to a browser.
//!
//! # Untrusted file names
//!
//! [`File::file_name`] and [`Part::file_name`] are whatever the client
//! sent. They can contain `..`, `/`, `\`, control characters or a name
//! that already exists. Never join one onto a path: store the file under a
//! name you generate, such as a UUID or a content hash, and keep the client's
//! name as data if you need to show it.
//!
//! # Sending a form from the client
//!
//! When `T` is also `Serialize`, [`Endpoint::call`](crate::Endpoint::call)
//! sends a `Multipart<T>` payload, through [`test::client`](crate::test::client)
//! or `ruse-client`. Each field of `T` becomes one part per value: a
//! [`File`] becomes a file part, built with [`File::new`]; a scalar becomes
//! a text part; a `Vec` repeats the field; and a `None` sends nothing.
//! Nested structs and maps can't be sent as fields. The boundary is
//! generated per request and never appears in the form's contents.
//!
//! ```
//! use ruse::{Endpoint, File, Input, Multipart, Responses, Router, client::Args, response};
//!
//! #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! struct Upload {
//!     title: String,
//!     attachments: Vec<File>,
//! }
//!
//! const UPLOAD: Endpoint<Input<(), (), (), Multipart<Upload>>, response::Created<String>> =
//!     Endpoint::post("upload", "/uploads");
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let router = Router::new().with(UPLOAD.handle(|req| async move {
//!     let names: Vec<_> = req.payload.attachments.iter().filter_map(File::file_name).collect();
//!     Ok(Responses::new(format!("{}: {}", req.payload.title, names.join(", "))))
//! }));
//! let client = ruse::test::client(router);
//!
//! let upload = Upload {
//!     title: "Holiday".to_owned(),
//!     attachments: vec![
//!         File::new("beach.jpg", "image/jpeg", &b"..."[..]),
//!         File::new("notes.txt", "text/plain", "sunny"),
//!     ],
//! };
//! let message = UPLOAD.call(&client, Args::new((), (), (), upload)).await.unwrap();
//! assert_eq!(message.take::<String, _>().unwrap(), "Holiday: beach.jpg, notes.txt");
//! # }
//! ```
//!
//! The client can't send a [`MultipartStream`] payload: using one with
//! `Endpoint::call` fails to compile. Declare the form's type with
//! `Serialize` and send it through a `Multipart` endpoint of the same
//! shape, or build the request yourself and send it through the client's
//! [`Transport`](crate::client::Transport).
//!
//! # Uploading straight to storage
//!
//! A large file shouldn't pass through the API server at all. With S3 or a
//! compatible store, the server hands out presigned URLs and the client
//! uploads to the store directly:
//!
//! 1. The client calls a JSON endpoint describing each file, such as its
//!    size and SHA-256. The server checks the caller may upload, skips files
//!    it already has, and answers with a presigned `PUT` URL per file, plus
//!    any headers the client must send with it. For files above the store's
//!    single-request limit, it starts a multipart upload instead and answers
//!    with the part size and an opaque upload id; a second endpoint presigns
//!    each part's URL on request.
//! 2. The client `PUT`s the bytes to those URLs, outside the API.
//! 3. The client calls a "complete" endpoint with the upload id and the
//!    parts' `ETag`s, which finishes the multipart upload and records the
//!    file. An "abort" endpoint cleans up an upload the client gives up on.
//!
//! Sign the upload id (or keep it server-side) so a client can't complete
//! an upload it didn't start, and bind the presigned URL to the expected size
//! and checksum so the store rejects other bytes. Ruse only types the JSON
//! endpoints; the uploads themselves never reach it.
//!
//! When the store can't presign, such as a local disk in development, point
//! the client at a raw upload endpoint instead (see below), so the client
//! code has one path with two possible URLs.
//!
//! # Raw uploads without a form
//!
//! A client that controls the request, such as a CLI or another service, can
//! send a file as the whole body instead of a form. Declare [`Body`] as the
//! payload: the handler reads it as a stream, with no limit unless
//! [`Payload::max_size`](crate::Payload::max_size) sets one, and
//! [`Payload::content_type`](crate::Payload::content_type) restricts the
//! content type it accepts. Put the file's metadata in the path, query or
//! headers. The typed client sends a `Body` payload as is.
//!
//! ```
//! use ruse::{Body, Endpoint, Input, Payload, Responses, response};
//!
//! #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
//! struct BlobPath {
//!     sha256: String,
//! }
//!
//! const PUT_BLOB: Endpoint<Input<BlobPath, (), (), Body>, response::NoContent> =
//!     Endpoint::put("putBlob", "/blobs/:sha256").payload(Payload::new().max_size(1 << 30));
//!
//! let endpoint = PUT_BLOB.handle(|req| async move {
//!     let mut body = req.payload;
//!     while let Some(Ok(chunk)) = body.chunk().await {
//!         // Hash the chunk and write it to storage, then compare the hash
//!         // with `req.path.sha256` once the body ends.
//!         let _ = chunk;
//!     }
//!     Ok(Responses::new(()))
//! });
//! # let _ = endpoint;
//! ```
//!
//! # Feature flags
//!
//! Only available with the `multipart` feature, which is on by default.

mod de;
pub(crate) mod ser;

use std::{borrow::Cow, convert::Infallible, fmt, future::Future, marker::PhantomData};

use bytes::{Bytes, BytesMut};
use http::HeaderMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use specta::{Type, Types, datatype::DataType};

use crate::input::Alternative;
use crate::{
    body::{Body, BoxError, LengthLimitError},
    input::{DeclaredPayload, DecodeCx, PayloadError, PayloadPart, payload_meta},
    meta::{BodyKind, BodyMeta, Format, MediaType, PayloadMeta, Schema},
    payload::{FileContentTypes, Limits, PayloadOptions},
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
/// use ruse::{Body, Endpoint, File, MultipartStream, Payload, Responses, Router, response, Input};
///
/// /// Only documents the form: the handler reads the parts itself.
/// #[derive(specta::Type)]
/// # #[allow(dead_code)]
/// struct Video {
///     title: String,
///     video: File,
/// }
///
/// const VIDEO: Endpoint<Input<(), (), (), MultipartStream<Video>>, response::Created<u64>> =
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

impl<T> crate::client::args::sealed::Sealed for Multipart<T> where
    T: Serialize + DeserializeOwned + Type + Send + 'static
{
}

/// Sends the form as `multipart/form-data`: each field of `T` becomes one
/// part per value, a [`File`] a file part. See [`Multipart`].
impl<T> crate::client::ClientPayload for Multipart<T>
where
    T: Serialize + DeserializeOwned + Type + Send + 'static,
{
    fn encode(
        value: T,
        content_type: Option<&'static str>,
    ) -> Result<(Body, Option<Cow<'static, str>>), String> {
        let (bytes, boundary) = ser::to_form(&value)?;
        let media = content_type.unwrap_or("multipart/form-data");
        Ok((
            Body::from(bytes),
            Some(Cow::Owned(format!("{media}; boundary={boundary}"))),
        ))
    }
}

/// An uploaded file, held in memory.
///
/// Declare it as a field of a [`Multipart`] payload's type; `Option<File>`
/// and `Vec<File>` work too. It is documented as a binary string. A `File`
/// can only be decoded from, and serialized into, a multipart payload, so it
/// doesn't belong in a JSON body, a query or a [`MultipartStream`] (where it
/// only documents the form). Build one with [`File::new`] to send it from a
/// client.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_field_names)]
pub struct File {
    file_name: Option<String>,
    content_type: Option<String>,
    bytes: Bytes,
}

impl File {
    /// A file to send in a [`Multipart`] payload from a client.
    ///
    /// `file_name` and `content_type` become the part's `filename` and
    /// `Content-Type`, such as `"avatar.png"` and `"image/png"`. The server
    /// reads them back with [`file_name`](Self::file_name) and
    /// [`content_type`](Self::content_type).
    ///
    /// ```
    /// let file = ruse::File::new("notes.txt", "text/plain", "hello");
    /// assert_eq!(file.file_name(), Some("notes.txt"));
    /// assert_eq!(file.content_type(), Some("text/plain"));
    /// assert_eq!(file.len(), 5);
    /// ```
    pub fn new(
        file_name: impl Into<String>,
        content_type: impl Into<String>,
        bytes: impl Into<Bytes>,
    ) -> Self {
        Self {
            file_name: Some(file_name.into()),
            content_type: Some(content_type.into()),
            bytes: bytes.into(),
        }
    }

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

/// Hands the file to a [`Multipart`] payload's encoder.
///
/// A `File` is a part of a form, so serializing it with anything else, such
/// as `serde_json`, is an error.
impl Serialize for File {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !ser::stash(self) {
            return Err(serde::ser::Error::custom(
                "a `File` can only be serialized into a multipart payload",
            ));
        }
        serializer.serialize_newtype_struct(FILE_TOKEN, &())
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
    file_types: FileContentTypes,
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
            file_types: cx.file_types,
            count: 0,
        })
    }

    /// The next part, or `None` after the last one.
    ///
    /// # Errors
    ///
    /// [`MultipartError::TooLarge`] when the form has more parts than
    /// [`Payload::max_parts`](crate::Payload::max_parts) allows or exceeds
    /// its size limit, [`MultipartError::UnsupportedMediaType`] when a file
    /// has a content type
    /// [`Payload::file_content_types`](crate::Payload::file_content_types)
    /// doesn't allow, and [`MultipartError::Invalid`] when it is malformed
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
        if field.file_name().is_some() {
            check_content_type(self.file_types, &field)?;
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

/// Rejects a file whose content type its field doesn't allow.
fn check_content_type(
    file_types: FileContentTypes,
    field: &multer::Field<'static>,
) -> Result<(), MultipartError> {
    let Some(name) = field.name() else {
        return Ok(());
    };
    let Some((_, allowed)) = file_types.iter().rev().find(|(field, _)| *field == name) else {
        return Ok(());
    };
    #[allow(clippy::redundant_closure_for_method_calls)] // `mime` isn't a direct dependency.
    let content_type = field.content_type().map(|mime| mime.essence_str());
    if content_type_allowed(allowed, content_type) {
        Ok(())
    } else {
        Err(MultipartError::UnsupportedMediaType {
            field: name.to_owned(),
            content_type: content_type.map(str::to_owned),
        })
    }
}

/// Whether `content_type` matches one of `allowed`.
///
/// An allowed entry is a media type (`image/png`), a family (`image/*`) or
/// `*/*`. Only `*/*` accepts a part without a content type.
fn content_type_allowed(allowed: &[&str], content_type: Option<&str>) -> bool {
    fn essence(value: &str) -> &str {
        value.split(';').next().unwrap_or_default().trim()
    }
    let content_type = content_type.map(essence);
    allowed
        .iter()
        .map(|allowed| essence(allowed))
        .any(|allowed| {
            if allowed == "*/*" {
                return true;
            }
            let Some(content_type) = content_type else {
                return false;
            };
            match allowed.strip_suffix("/*") {
                Some(family) => content_type
                    .split_once('/')
                    .is_some_and(|(kind, _)| kind.eq_ignore_ascii_case(family)),
                None => content_type.eq_ignore_ascii_case(allowed),
            }
        })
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
/// [`TooLarge`](Self::TooLarge), `415` for
/// [`UnsupportedMediaType`](Self::UnsupportedMediaType) and `400` for
/// [`Invalid`](Self::Invalid).
#[derive(Debug)]
#[non_exhaustive]
pub enum MultipartError {
    /// The form, a part or the number of parts exceeded its limit.
    TooLarge,
    /// A file's content type isn't one
    /// [`Payload::file_content_types`](crate::Payload::file_content_types)
    /// allows for its field.
    UnsupportedMediaType {
        /// The field the file was sent in.
        field: String,
        /// The content type the client sent, if any.
        content_type: Option<String>,
    },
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
            MultipartError::UnsupportedMediaType { .. } => Self::UnsupportedMediaType,
            MultipartError::Invalid(error) => Self::Decode(error.to_string()),
        }
    }
}

impl fmt::Display for MultipartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the multipart form is larger than its limit"),
            Self::UnsupportedMediaType {
                field,
                content_type: Some(content_type),
            } => write!(
                f,
                "the file in `{field}` has the unsupported content type `{content_type}`"
            ),
            Self::UnsupportedMediaType {
                field,
                content_type: None,
            } => write!(f, "the file in `{field}` has no content type"),
            Self::Invalid(error) => write!(f, "invalid multipart form: {error}"),
        }
    }
}

impl std::error::Error for MultipartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooLarge | Self::UnsupportedMediaType { .. } => None,
            Self::Invalid(error) => Some(&**error),
        }
    }
}

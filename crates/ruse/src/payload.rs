use std::marker::PhantomData;

use crate::annotation::{Annotation, Annotations};

/// The buffered payload limit when a declaration doesn't set one: 2 MiB.
///
/// It applies to every payload that is read into memory before the handler
/// runs: plain and [`Json`](crate::Json) bodies, [`Form`](crate::Form),
/// [`Text`](crate::Text), [`Bytes`](crate::Bytes), `Xml`,
/// [`Accepts`](crate::Accepts) and a buffered
/// [`Multipart`](crate::Multipart). A larger request is answered with
/// `413 Payload Too Large` and the handler never runs. Streamed payloads
/// ([`Body`](crate::Body), [`MultipartStream`](crate::MultipartStream))
/// and [`Raw`](crate::Raw) ones have no default limit.
///
/// Raise or lower it per endpoint with [`Payload::max_size`].
///
/// ```
/// assert_eq!(ruse::DEFAULT_MAX_SIZE, 2 * 1024 * 1024);
/// ```
pub const DEFAULT_MAX_SIZE: u64 = 2 * 1024 * 1024;

/// Size limits for a payload.
///
/// Set them through [`Payload`] on [`Endpoint::payload`](crate::Endpoint::payload);
/// read them back from [`PayloadMeta::limits`](crate::PayloadMeta::limits).
/// A request that exceeds one is answered with `413 Payload Too Large`, or,
/// for a streamed payload, fails while the handler reads it.
///
/// Every limit is `None` unless set. An unset [`max_size`](Self::max_size)
/// still means [`DEFAULT_MAX_SIZE`] for a buffered payload; the
/// `multipart` limits have no default.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, Payload, Responses, response, Input};
/// # #[derive(serde::Deserialize, specta::Type)]
/// # struct CreateUser { name: String }
///
/// const CREATE_USER: Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created> =
///     Endpoint::post("createUser", "/users").payload(Payload::new().max_size(64 * 1024));
///
/// let endpoint = CREATE_USER.handle(|_req| async { Ok(Responses::new(())) });
/// let limits = endpoint.input().payload().unwrap().limits();
/// assert_eq!(limits.max_size(), Some(64 * 1024));
/// assert_eq!(limits.max_parts(), None);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_field_names)]
pub struct Limits {
    pub(crate) max_size: Option<u64>,
    pub(crate) max_parts: Option<usize>,
    pub(crate) max_field_size: Option<u64>,
    pub(crate) max_file_size: Option<u64>,
}

impl Limits {
    /// No limits set; buffered payloads still get [`DEFAULT_MAX_SIZE`].
    ///
    /// This is also [`Limits::default`].
    pub const NONE: Self = Self {
        max_size: None,
        max_parts: None,
        max_field_size: None,
        max_file_size: None,
    };

    /// The whole body's limit in bytes, if one is set.
    ///
    /// `None` means [`DEFAULT_MAX_SIZE`] for a buffered payload and no
    /// limit for a streamed one.
    pub const fn max_size(self) -> Option<u64> {
        self.max_size
    }

    /// The most parts a `multipart` form may have, if a limit is set.
    pub const fn max_parts(self) -> Option<usize> {
        self.max_parts
    }

    /// The largest `multipart` text field in bytes, if a limit is set.
    pub const fn max_field_size(self) -> Option<u64> {
        self.max_field_size
    }

    /// The largest `multipart` file in bytes, if a limit is set.
    pub const fn max_file_size(self) -> Option<u64> {
        self.max_file_size
    }

    /// The limit of a payload that is read into memory.
    pub(crate) const fn buffered(self) -> u64 {
        match self.max_size {
            Some(limit) => limit,
            None => DEFAULT_MAX_SIZE,
        }
    }
}

/// The options [`Payload`] carries into an endpoint. Users never build it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PayloadOptions {
    pub(crate) annotations: Annotations,
    pub(crate) content_type: Option<&'static str>,
    pub(crate) limits: Limits,
    pub(crate) file_types: FileContentTypes,
}

impl PayloadOptions {
    pub(crate) const EMPTY: Self = Self {
        annotations: Annotations::EMPTY,
        content_type: None,
        limits: Limits::NONE,
        file_types: &[],
    };
}

/// The content types each `multipart` file field accepts, as set with
/// [`Payload::file_content_types`]: pairs of a field name and its allowed
/// media types.
pub type FileContentTypes = &'static [(&'static str, &'static [&'static str])];

/// Options for an endpoint's payload: annotations, content type and limits.
///
/// The payload type is declared by the endpoint's input;
/// this value only carries options into
/// [`Endpoint::payload`](crate::Endpoint::payload), and `B` is inferred from
/// the endpoint. The handler receives the decoded value in
/// [`Request::payload`](crate::Request).
///
/// Every method is a `const fn`, so the options are part of the endpoint's
/// `const` definition. An endpoint without a payload has nothing to
/// annotate, and calling [`Endpoint::payload`](crate::Endpoint::payload) on
/// it fails to compile.
///
/// # Examples
///
/// A request over a limit is answered with `413` before the handler runs:
///
/// ```
/// use ruse::{Body, Endpoint, Payload, Responses, Router, Text, response, Input};
///
/// const NOTE: Endpoint<Input<(), (), (), Text>, response::Ok<Text>> =
///     Endpoint::post("note", "/notes").payload(Payload::new().max_size(8));
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let router = Router::new()
///     .with(NOTE.handle(|req| async move { Ok(Responses::new(req.payload)) }));
///
/// let send = |text: &'static str| {
///     let request = http::Request::post("/notes")
///         .header("content-type", "text/plain")
///         .body(Body::from(text))
///         .unwrap();
///     router.handle(request)
/// };
/// assert_eq!(send("short").await.status(), 200);
/// assert_eq!(send("far too long").await.status(), 413);
/// # }
/// ```
///
/// A multipart upload usually sets several limits at once:
///
/// ```
/// use ruse::{Endpoint, File, Multipart, Payload, response, Input};
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct Upload {
///     title: String,
///     attachments: Vec<File>,
/// }
///
/// const UPLOAD: Endpoint<Input<(), (), (), Multipart<Upload>>, response::Created> =
///     Endpoint::post("upload", "/uploads").payload(
///         Payload::new()
///             .max_size(100 * 1024 * 1024)
///             .max_parts(4)
///             .max_file_size(25 * 1024 * 1024),
///     );
/// ```
pub struct Payload<B> {
    options: PayloadOptions,
    _marker: PhantomData<fn() -> B>,
}

impl<B> Payload<B> {
    /// No annotations, the codec's own content type and the default limits.
    pub const fn new() -> Self {
        Self {
            options: PayloadOptions::EMPTY,
            _marker: PhantomData,
        }
    }

    /// Attaches an annotation to the payload.
    ///
    /// Annotations are metadata for exporters such as
    /// [`ruse-openapi`](https://docs.rs/ruse-openapi); they don't change how
    /// the payload is decoded. See [`Annotation`].
    #[must_use]
    pub const fn annotate(mut self, annotation: Annotation) -> Self {
        self.options.annotations = self.options.annotations.push(annotation);
        self
    }

    /// Accepts `content_type` instead of the codec's own.
    ///
    /// The body is still decoded with the payload's codec; only the
    /// `Content-Type` the request must carry (and the one documented and sent
    /// by clients) changes. A request with another content type is answered
    /// with `415 Unsupported Media Type`.
    ///
    /// A binary payload ([`Bytes`](crate::Bytes), [`Body`](crate::Body))
    /// accepts any content type until one is set here.
    ///
    /// ```
    /// use ruse::{Body, Bytes, Endpoint, Payload, Responses, Router, response, Input};
    ///
    /// const SET_AVATAR: Endpoint<Input<(), (), (), Bytes>, response::NoContent> =
    ///     Endpoint::put("setAvatar", "/avatar").payload(Payload::new().content_type("image/png"));
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router =
    ///     Router::new().with(SET_AVATAR.handle(|_req| async { Ok(Responses::new(())) }));
    ///
    /// let send = |content_type: &'static str| {
    ///     let request = http::Request::put("/avatar")
    ///         .header("content-type", content_type)
    ///         .body(Body::from(&b"\x89PNG"[..]))
    ///         .unwrap();
    ///     router.handle(request)
    /// };
    /// assert_eq!(send("image/png").await.status(), 204);
    /// assert_eq!(send("image/jpeg").await.status(), 415);
    /// # }
    /// ```
    #[must_use]
    pub const fn content_type(mut self, content_type: &'static str) -> Self {
        self.options.content_type = Some(content_type);
        self
    }

    /// Limits the whole request body to `bytes`.
    ///
    /// Buffered payloads default to [`DEFAULT_MAX_SIZE`] and are answered
    /// with `413` when they exceed it. A streamed payload has no limit unless
    /// one is set here, and fails mid-stream when it's exceeded: the next
    /// [`Body::chunk`](crate::Body::chunk) or
    /// [`Part::chunk`](crate::multipart::Part::chunk) returns an error. A [`Raw`](crate::Raw) payload is limited the same
    /// way.
    #[must_use]
    pub const fn max_size(mut self, bytes: u64) -> Self {
        self.options.limits.max_size = Some(bytes);
        self
    }

    /// Limits a `multipart` payload to `parts` parts.
    ///
    /// Only [`Multipart`](crate::Multipart) and
    /// [`MultipartStream`](crate::MultipartStream) read it. Exceeding it is
    /// `413` for a buffered form, and a
    /// [`MultipartError::TooLarge`](crate::multipart::MultipartError::TooLarge)
    /// from [`Parts::next_part`](crate::multipart::Parts::next_part) for a
    /// streamed one.
    #[must_use]
    pub const fn max_parts(mut self, parts: usize) -> Self {
        self.options.limits.max_parts = Some(parts);
        self
    }

    /// Limits each `multipart` text field (a part without a file name) to
    /// `bytes`.
    ///
    /// Exceeding it behaves like [`max_parts`](Self::max_parts).
    #[must_use]
    pub const fn max_field_size(mut self, bytes: u64) -> Self {
        self.options.limits.max_field_size = Some(bytes);
        self
    }

    /// Limits each `multipart` file (a part with a file name) to `bytes`.
    ///
    /// Exceeding it behaves like [`max_parts`](Self::max_parts).
    #[must_use]
    pub const fn max_file_size(mut self, bytes: u64) -> Self {
        self.options.limits.max_file_size = Some(bytes);
        self
    }

    /// Restricts the content types of `multipart` file fields.
    ///
    /// Each entry names a field of the form type and the media types its
    /// files may have, such as `("avatar", &["image/png", "image/jpeg"])`.
    /// A media type may end in `/*` to accept a whole family (`image/*`),
    /// and `*/*` accepts anything, including a file sent without a
    /// `Content-Type`. Matching ignores case and parameters. A field that
    /// isn't listed accepts any content type.
    ///
    /// A file with another content type is answered with
    /// `415 Unsupported Media Type` before the handler runs, the same as a
    /// request whose own `Content-Type` doesn't match. A streamed form
    /// reports it as
    /// [`MultipartError::UnsupportedMediaType`](crate::multipart::MultipartError::UnsupportedMediaType)
    /// from [`Parts::next_part`](crate::multipart::Parts::next_part) instead.
    ///
    /// The content type is whatever the client claimed, so this keeps honest
    /// clients on the documented path; it doesn't prove what the bytes are.
    /// Check the bytes before trusting them. Exporters document the list as
    /// the form's `encoding`, and [`Router::validate`](crate::Router::validate)
    /// rejects a field the form type doesn't have.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, File, Multipart, Payload, Responses, Router, response, Input};
    ///
    /// #[derive(serde::Deserialize, serde::Serialize, specta::Type)]
    /// struct Avatar {
    ///     avatar: File,
    /// }
    ///
    /// const SET_AVATAR: Endpoint<Input<(), (), (), Multipart<Avatar>>, response::NoContent> =
    ///     Endpoint::put("setAvatar", "/avatar").payload(
    ///         Payload::new().file_content_types(&[("avatar", &["image/png", "image/jpeg"])]),
    ///     );
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let router =
    ///     Router::new().with(SET_AVATAR.handle(|_req| async { Ok(Responses::new(())) }));
    /// let client = ruse::test::client(router);
    ///
    /// let send = |content_type: &'static str| {
    ///     let avatar = File::new("me", content_type, &b"..."[..]);
    ///     SET_AVATAR.call(&client, ruse::client::Args::new((), (), (), Avatar { avatar }))
    /// };
    /// assert!(send("image/png").await.is_ok());
    /// let error = send("image/gif").await.unwrap_err();
    /// assert!(matches!(
    ///     error,
    ///     ruse::client::ClientError::Unexpected { status, .. } if status == 415
    /// ));
    /// # }
    /// ```
    #[must_use]
    pub const fn file_content_types(mut self, fields: FileContentTypes) -> Self {
        self.options.file_types = fields;
        self
    }

    /// The options set so far.
    pub(crate) const fn options(&self) -> PayloadOptions {
        self.options
    }
}

impl<B> Default for Payload<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B> Copy for Payload<B> {}

impl<B> Clone for Payload<B> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<B> std::fmt::Debug for Payload<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Payload")
            .field("options", &self.options)
            .finish()
    }
}

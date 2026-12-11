use std::marker::PhantomData;

use crate::annotation::{Annotation, Annotations};

/// The buffered payload limit when a declaration doesn't set one: 2 MiB.
pub const DEFAULT_MAX_SIZE: u64 = 2 * 1024 * 1024;

/// Size limits for a payload.
///
/// Set them through [`Payload`]. A request that exceeds one is answered with
/// `413 Payload Too Large`.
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
    pub const NONE: Self = Self {
        max_size: None,
        max_parts: None,
        max_field_size: None,
        max_file_size: None,
    };

    /// The whole body's limit, if one is set.
    pub const fn max_size(self) -> Option<u64> {
        self.max_size
    }

    /// The most `multipart` parts, if a limit is set.
    pub const fn max_parts(self) -> Option<usize> {
        self.max_parts
    }

    /// The largest `multipart` text field, if a limit is set.
    pub const fn max_field_size(self) -> Option<u64> {
        self.max_field_size
    }

    /// The largest `multipart` file, if a limit is set.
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
}

impl PayloadOptions {
    pub(crate) const EMPTY: Self = Self {
        annotations: Annotations::EMPTY,
        content_type: None,
        limits: Limits::NONE,
    };
}

/// Options for an endpoint's payload: annotations, content type and limits.
///
/// The payload type is declared by the endpoint's [`Input`](crate::Input);
/// this value only carries options into
/// [`Endpoint::payload`](crate::Endpoint::payload), and `B` is inferred from
/// the endpoint. The handler receives the decoded value in
/// [`Request::payload`](crate::Request).
///
/// ```ignore
/// .payload(Payload::new().max_size(100 * 1024 * 1024).max_parts(4))
/// ```
pub struct Payload<B> {
    options: PayloadOptions,
    _marker: PhantomData<fn() -> B>,
}

impl<B> Payload<B> {
    /// No annotations and the default limits.
    pub const fn new() -> Self {
        Self {
            options: PayloadOptions::EMPTY,
            _marker: PhantomData,
        }
    }

    /// Attaches an annotation to the payload.
    #[must_use]
    pub const fn annotate(mut self, annotation: Annotation) -> Self {
        self.options.annotations = self.options.annotations.push(annotation);
        self
    }

    /// Accepts `content_type` instead of the codec's own.
    ///
    /// A binary payload accepts any content type until one is set here.
    #[must_use]
    pub const fn content_type(mut self, content_type: &'static str) -> Self {
        self.options.content_type = Some(content_type);
        self
    }

    /// Limits the whole request body to `bytes`.
    ///
    /// Buffered payloads default to [`DEFAULT_MAX_SIZE`]. A streamed
    /// payload has no limit unless one is set here, and fails mid-stream
    /// when it's exceeded.
    #[must_use]
    pub const fn max_size(mut self, bytes: u64) -> Self {
        self.options.limits.max_size = Some(bytes);
        self
    }

    /// Limits a `multipart` payload to `parts` parts.
    #[must_use]
    pub const fn max_parts(mut self, parts: usize) -> Self {
        self.options.limits.max_parts = Some(parts);
        self
    }

    /// Limits each `multipart` text field to `bytes`.
    #[must_use]
    pub const fn max_field_size(mut self, bytes: u64) -> Self {
        self.options.limits.max_field_size = Some(bytes);
        self
    }

    /// Limits each `multipart` file to `bytes`.
    #[must_use]
    pub const fn max_file_size(mut self, bytes: u64) -> Self {
        self.options.limits.max_file_size = Some(bytes);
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

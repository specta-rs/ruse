use std::marker::PhantomData;

use specta::Type;

use crate::{annotation::Annotation, body::PayloadMeta};

/// A request payload declaration.
///
/// [`Payload::json`] declares a JSON body. The payload is metadata only; the
/// handler receives the decoded value in
/// [`Request::payload`](crate::Request).
pub struct Payload<B = ()> {
    meta: PayloadMeta,
    _marker: PhantomData<fn() -> B>,
}

impl Payload<()> {
    /// Declares a JSON payload decoded into `B`.
    pub const fn json<B: Type + 'static>() -> Payload<B> {
        Payload {
            meta: PayloadMeta::of::<B>(),
            _marker: PhantomData,
        }
    }
}

impl<B> Payload<B> {
    /// Attaches an annotation to this payload.
    #[must_use]
    pub const fn annotate(self, annotation: Annotation) -> Self {
        Self {
            meta: self.meta.annotate(annotation),
            _marker: PhantomData,
        }
    }

    /// The payload's runtime metadata.
    pub(crate) const fn meta(&self) -> PayloadMeta {
        self.meta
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
        f.debug_struct("Payload").field("meta", &self.meta).finish()
    }
}

use std::marker::PhantomData;

use crate::annotation::{Annotation, Annotations};

/// Annotations for an endpoint's payload.
///
/// The payload type is declared by the endpoint's [`Input`](crate::Input);
/// this value only carries annotations into
/// [`Endpoint::payload`](crate::Endpoint::payload), and `B` is inferred from
/// the endpoint. The handler receives the decoded value in
/// [`Request::payload`](crate::Request).
pub struct Payload<B> {
    annotations: Annotations,
    _marker: PhantomData<fn() -> B>,
}

impl<B> Payload<B> {
    /// No annotations.
    pub const fn new() -> Self {
        Self {
            annotations: Annotations::EMPTY,
            _marker: PhantomData,
        }
    }

    /// Attaches an annotation to the payload.
    #[must_use]
    pub const fn annotate(self, annotation: Annotation) -> Self {
        Self {
            annotations: self.annotations.push(annotation),
            _marker: PhantomData,
        }
    }

    /// The annotations attached so far.
    pub(crate) const fn annotations(&self) -> Annotations {
        self.annotations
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
            .field("annotations", &self.annotations)
            .finish()
    }
}

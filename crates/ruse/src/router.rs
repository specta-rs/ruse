use crate::ErasedEndpoint;

/// A collection of endpoints.
///
/// This is the MVP router stub: it stores endpoints so they can be added with
/// [`Router::with`]. Matching, validation and serving are implemented in the
/// next step.
#[derive(Debug, Default)]
pub struct Router {
    #[allow(dead_code)]
    endpoints: Vec<ErasedEndpoint>,
}

impl Router {
    /// Creates an empty router.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an endpoint.
    #[must_use]
    pub fn with(mut self, endpoint: ErasedEndpoint) -> Self {
        self.endpoints.push(endpoint);
        self
    }
}

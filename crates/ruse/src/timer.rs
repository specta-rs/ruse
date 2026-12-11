//! Sleeping, as the runtime provides it.

use std::{fmt, future::Future, pin::Pin, sync::Arc, time::Duration};

type Sleep = dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

/// The runtime's timer, for features that need to wait without blocking,
/// such as [`Sse::keep_alive`](crate::Sse::keep_alive).
///
/// The core has no runtime, so adapters insert one into each request's
/// extensions; `ruse-hyper` uses Tokio's and `ruse-workers` the Workers
/// runtime's. Insert one yourself when driving
/// [`Router::handle`](crate::Router::handle) directly:
///
/// ```ignore
/// request.extensions_mut().insert(Timer::new(tokio::time::sleep));
/// ```
#[derive(Clone)]
pub struct Timer(Arc<Sleep>);

impl Timer {
    /// A timer whose `sleep` waits for the given duration.
    pub fn new<F, Fut>(sleep: F) -> Self
    where
        F: Fn(Duration) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self(Arc::new(move |duration| Box::pin(sleep(duration))))
    }

    /// A future that completes after `duration`.
    pub fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        (self.0)(duration)
    }
}

impl fmt::Debug for Timer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Timer").finish_non_exhaustive()
    }
}

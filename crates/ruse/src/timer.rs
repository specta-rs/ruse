//! Sleeping, as the runtime provides it.

use std::{fmt, future::Future, pin::Pin, sync::Arc, time::Duration};

type Sleep = dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

/// The runtime's timer, for features that need to wait without blocking,
/// such as [`Sse::keep_alive`](crate::Sse::keep_alive).
///
/// The core has no runtime, so adapters insert one into each request's
/// extensions; `ruse-hyper` uses Tokio's and `ruse-workers` the Workers
/// runtime's. Insert one yourself when driving
/// [`Router::handle`](crate::Router::handle) directly. Without one, a
/// feature that needs to wait does without: an SSE stream sends no
/// keep-alive comments.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use ruse::{Body, Timer};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let timer = Timer::new(tokio::time::sleep);
///
/// let mut request = http::Request::get("/events").body(Body::empty()).unwrap();
/// request.extensions_mut().insert(timer.clone());
///
/// timer.sleep(Duration::from_millis(1)).await;
/// # }
/// ```
#[derive(Clone)]
pub struct Timer(Arc<Sleep>);

impl Timer {
    /// Creates a timer from the runtime's sleep function, such as
    /// [`tokio::time::sleep`](https://docs.rs/tokio/latest/tokio/time/fn.sleep.html).
    pub fn new<F, Fut>(sleep: F) -> Self
    where
        F: Fn(Duration) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self(Arc::new(move |duration| Box::pin(sleep(duration))))
    }

    /// Returns a future that completes after `duration`.
    pub fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        (self.0)(duration)
    }
}

impl fmt::Debug for Timer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Timer").finish_non_exhaustive()
    }
}

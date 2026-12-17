//! Running work outside the response future.

use std::{fmt, future::Future, pin::Pin, sync::Arc};

/// A future a [`Spawner`] runs to completion on its runtime.
type Detached = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

type Spawn = dyn Fn(Detached) + Send + Sync;

/// The runtime's task spawner, for features that must outlive the response,
/// such as [`Endpoint::uninterruptible`](crate::Endpoint::uninterruptible).
///
/// The core has no runtime, so adapters insert one into each request's
/// extensions; `ruse-hyper` spawns a Tokio task and `ruse-workers` extends the
/// fetch event's lifetime with the Workers context. Insert one yourself when
/// driving [`Router::handle`](crate::Router::handle) directly.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use ruse::{Body, Endpoint, Responses, Router, Spawner};
/// use tokio::sync::Notify;
///
/// const CHARGE: Endpoint = Endpoint::post("charge", "/charge").uninterruptible();
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let charged = Arc::new(Notify::new());
/// let notify = Arc::clone(&charged);
/// let router = Router::new().with(CHARGE.handle(move |_req| {
///     let notify = Arc::clone(&notify);
///     async move {
///         tokio::task::yield_now().await;
///         notify.notify_one();
///         Ok(Responses::empty())
///     }
/// }));
///
/// let mut request = http::Request::post("/charge").body(Body::empty()).unwrap();
/// request.extensions_mut().insert(Spawner::new(|future| {
///     tokio::spawn(future);
/// }));
///
/// // Start the request, then drop it as an adapter does when the client
/// // disconnects.
/// let mut response = Box::pin(router.handle(request));
/// let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
/// assert!(response.as_mut().poll(&mut cx).is_pending());
/// drop(response);
///
/// // The spawned handler still runs to completion.
/// charged.notified().await;
/// # }
/// ```
///
/// Without a spawner an uninterruptible endpoint still runs, but inline: the
/// adapter's runtime is free to drop it when the client disconnects, so only
/// an adapter that provides a spawner can keep it alive.
#[derive(Clone)]
pub struct Spawner(Arc<Spawn>);

impl Spawner {
    /// Creates a spawner whose `spawn` runs the given future on the runtime.
    ///
    /// The future has already been boxed and doesn't need to be awaited by
    /// the caller. Dropping the runtime's task handle must not cancel the
    /// task for uninterruptible endpoints to mean anything.
    pub fn new<F>(spawn: F) -> Self
    where
        F: Fn(Pin<Box<dyn Future<Output = ()> + Send + 'static>>) + Send + Sync + 'static,
    {
        Self(Arc::new(spawn))
    }

    /// Runs `future` on the runtime without waiting for it.
    pub fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
        (self.0)(future);
    }
}

impl fmt::Debug for Spawner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spawner").finish_non_exhaustive()
    }
}

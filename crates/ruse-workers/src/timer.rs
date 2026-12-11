//! The Workers runtime's timer, for features such as `Sse::keep_alive`.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use ruse::Timer;
use worker::{Delay, send::SendWrapper};

/// A [`Delay`], which the single-threaded runtime never moves between
/// threads, marked `Send` so the router can hold it.
struct SendDelay(SendWrapper<Pin<Box<Delay>>>);

impl Future for SendDelay {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.get_mut().0.as_mut().poll(cx)
    }
}

pub(crate) fn timer() -> Timer {
    Timer::new(|duration: Duration| SendDelay(SendWrapper::new(Box::pin(Delay::from(duration)))))
}

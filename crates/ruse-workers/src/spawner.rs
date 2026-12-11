//! The Workers runtime's task spawner, for `Endpoint::uninterruptible`.

use ruse::Spawner;
use worker::{
    Context,
    wasm_bindgen::{JsCast, JsValue},
    worker_sys,
};

/// A spawner that extends the fetch event's lifetime with the Workers context.
///
/// `Context::wait_until` is the Workers way to keep work going after the
/// response: the runtime holds the event open until the future completes,
/// whether or not the client is still connected. The context is cloned into
/// the closure because [`App::handle`](crate::App::handle) only borrows it.
pub(crate) fn spawner(context: &Context) -> Spawner {
    // `worker::Context` isn't `Clone`, but its JavaScript object is. Rebuild
    // the wrapper from an owned `JsValue`.
    let inner: worker_sys::Context = JsValue::from(context.as_ref()).unchecked_into();
    let context = Context::new(inner);
    Spawner::new(move |future| context.wait_until(future))
}

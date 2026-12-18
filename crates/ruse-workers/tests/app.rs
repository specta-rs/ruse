//! Validation at the Worker boundary and the lazy builder's public signature.

use ruse::{Endpoint, Input, Request, Responses, Result, Router};

async fn ok(_request: Request<Input>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

fn ping(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<Input>::get(id, path).handle(ok)
}

#[test]
fn accepts_a_valid_router() {
    let router = Router::new().with(ping("ping", "/ping"));
    ruse_workers::App::new(router).unwrap();
}

#[test]
fn rejects_an_invalid_router_before_serving() {
    let router = Router::new()
        .with(ping("first", "/same"))
        .with(ping("second", "/same"));
    assert!(ruse_workers::App::new(router).is_err());
}

/// Compiles [`ruse_workers::App::lazy`] with a `!Send` build future.
///
/// A native test can't construct a `worker::Env`, so the build itself is
/// exercised by the crate's unit tests; this pins the public signature,
/// including the absence of a `Send` bound that would reject a builder using
/// Worker bindings.
#[allow(dead_code)]
fn lazy_signature() -> ruse_workers::App {
    ruse_workers::App::lazy(|_env: worker::Env| async move {
        // The `Rc` is alive across the await, which makes the future `!Send`.
        let marker = std::rc::Rc::new(());
        std::future::ready(()).await;
        drop(marker);
        Router::new().with(ping("ping", "/ping"))
    })
}

/// Compiles [`ruse_workers::App::handle`] handing each request its `Env`
/// and `Context`.
#[allow(dead_code)]
async fn handle_signature(
    app: &ruse_workers::App,
    request: worker::HttpRequest,
    env: &worker::Env,
    context: &worker::Context,
) -> worker::Result<ruse_workers::HttpResponse> {
    app.handle(request, env, context).await
}

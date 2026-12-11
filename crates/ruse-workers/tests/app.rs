//! Validation at the Worker boundary and lazy router construction.

use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
};

use ruse::{Endpoint, Request, Responses, Result, Router, ValidationErrorKind};

async fn ok(_request: Request<()>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

fn ping(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<()>::get(id, path).handle(ok)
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

/// Polls a future that is ready immediately, which every router build here
/// is.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the router build is ready without a runtime"),
    }
}

static BUILDS: AtomicUsize = AtomicUsize::new(0);

#[test]
fn lazy_builds_the_router_once_and_shares_it() {
    let app = ruse_workers::App::lazy(|| async {
        BUILDS.fetch_add(1, Ordering::Relaxed);
        Router::new().with(ping("ping", "/ping"))
    });

    let first = block_on(app.router()).unwrap();
    let second = block_on(app.router()).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(BUILDS.load(Ordering::Relaxed), 1);
}

#[test]
fn lazy_reports_an_invalid_router_once() {
    let app = ruse_workers::App::lazy(|| async {
        Router::new()
            .with(ping("first", "/same"))
            .with(ping("second", "/same"))
    });

    let error = block_on(app.router()).unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::DuplicateRoute);
    // The invalid build is remembered rather than retried.
    assert!(block_on(app.router()).is_err());
}

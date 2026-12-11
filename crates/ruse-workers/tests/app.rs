//! Validation at the Worker boundary.

use ruse::{Endpoint, Input, Request, Responses, Result, Router};

async fn ok(_request: Request<Input>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn accepts_a_valid_router() {
    let router = Router::new().with(Endpoint::<Input>::get("ping", "/ping").handle(ok));
    ruse_workers::App::new(router).unwrap();
}

#[test]
fn rejects_an_invalid_router_before_serving() {
    let router = Router::new()
        .with(Endpoint::<Input>::get("first", "/same").handle(ok))
        .with(Endpoint::<Input>::get("second", "/same").handle(ok));
    assert!(ruse_workers::App::new(router).is_err());
}

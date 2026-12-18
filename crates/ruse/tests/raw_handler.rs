//! Raw handlers return an HTTP response directly without the typed reply wrappers.

use ruse::{
    Body, Endpoint, Input, Json, Method, Provide, RequestOf, Responses, Router, State, StatusCode,
    With, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct ItemPath {
    id: u32,
}

#[derive(Serialize, Deserialize, Type)]
struct Item {
    id: u32,
}

#[derive(Clone)]
struct Prefix(&'static str);

type GetApi = Endpoint<Input<ItemPath>, response::Ok<Body>>;
type PatchApi = Endpoint<
    Input<ItemPath, (), (), Json<Item>>,
    response::Ok<Body>,
    (),
    With<(), (Provide<Prefix>,)>,
>;

const GET: GetApi = Endpoint::get("getItem", "/items/:id");
const PATCH: PatchApi = Endpoint::post("patchItem", "/items/:id");

#[tokio::test]
async fn raw_handler_gets_typed_input_and_returns_any_status() {
    let router = Router::new().with(GET.handle_raw(|req: RequestOf<GetApi>| async move {
        let body = format!("item {}: {}", req.path.id, req.raw().method);
        http::Response::builder()
            .status(if req.path.id == 0 {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            })
            .header("x-raw", "yes")
            .body(Body::from(body))
            .unwrap()
    }));

    let response = router
        .handle(http::Request::get("/items/7").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-raw"], "yes");
    assert_eq!(response.into_body().collect().await.unwrap(), "item 7: GET");

    let response = router
        .handle(http::Request::get("/items/0").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn raw_handler_with_supplies_middleware_state_and_reads_payload() {
    let router = Router::new().with(PATCH.handle_raw_with(
        (State(Prefix("ok")),),
        |req: ruse::Request<Input<ItemPath, (), (), Json<Item>>, _>| async move {
            let prefix: &Prefix = req.provided.get();
            http::Response::builder()
                .status(StatusCode::CREATED)
                .body(Body::from(format!(
                    "{}: item {} ({})",
                    prefix.0, req.path.id, req.payload.id
                )))
                .unwrap()
        },
    ));

    let response = router
        .handle(
            http::Request::post("/items/3")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"id":3}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.into_body().collect().await.unwrap(),
        "ok: item 3 (3)"
    );
}

#[test]
fn raw_handler_is_a_regular_endpoint() {
    let endpoint =
        GET.handle_raw(|_req: RequestOf<GetApi>| async { http::Response::new(Body::from("raw")) });
    assert!(!endpoint.is_raw());
    assert_eq!(endpoint.method(), Method::Get);
    assert_eq!(endpoint.path(), "/items/:id");
    let _ = Responses::<()>::empty();
}

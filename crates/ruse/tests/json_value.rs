//! JSON responses decoded as `serde_json::Value`.

use ruse::{Endpoint, Input, Json, Responses, Router, client::Args, response};
use serde_json::{Value, json};

type Api = Endpoint<Input, response::Ok<Json<Value>>>;
const GET: Api = Endpoint::get("getJson", "/json");

#[tokio::test]
async fn json_value_round_trips_through_the_typed_client() {
    let router =
        Router::new().with(GET.handle(|_req| async { Ok(Responses::new(json!({"answer": 42}))) }));
    let client = ruse::test::client(router);

    let response = GET.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(
        response.into_body().collect().await.unwrap(),
        r#"{"answer":42}"#
    );

    let value = GET
        .call(&client, Args::default())
        .await
        .unwrap()
        .take::<Value, _>()
        .unwrap();
    assert_eq!(value, json!({"answer": 42}));
}

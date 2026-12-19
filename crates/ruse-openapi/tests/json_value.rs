//! `Json<serde_json::Value>` documents an arbitrary JSON response.

use ruse::{Endpoint, Input, Json, Responses, Router, response};
use ruse_openapi::{Info, generate};
use serde_json::{Value, json};

type Api = Endpoint<Input, response::Ok<Json<Value>>>;
const GET: Api = Endpoint::get("getJson", "/json");

#[test]
fn json_value_documents_application_json() {
    let router =
        Router::new().with(GET.handle(|_req| async { Ok(Responses::new(json!({"answer": 42}))) }));
    let spec = generate(&router, Info::new("JSON", "1.0"))
        .unwrap()
        .into_value();
    let response = &spec["paths"]["/json"]["get"]["responses"]["200"];
    assert!(response["content"]["application/json"]["schema"].is_object());
    assert!(spec["components"]["schemas"]["Value"].is_object());
}

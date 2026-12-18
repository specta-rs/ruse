//! Component names for generic instantiations.

use ruse::{Endpoint, Input, Request, Responses, Router, response};
use ruse_openapi::{Info, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

fn spec(router: &Router) -> serde_json::Value {
    generate(router, Info::new("Names", "0.1.0"))
        .unwrap()
        .into_value()
}

#[derive(Deserialize, Serialize, Type)]
struct Item {
    id: u32,
}

#[derive(Deserialize, Serialize, Type)]
struct Env<T> {
    data: T,
}

type ItemApi = Endpoint<Input, (response::Ok<Env<Vec<Item>>>,)>;
type StringApi = Endpoint<Input, (response::Ok<Env<Vec<String>>>,)>;

async fn item_handler(
    _request: Request<Input>,
) -> ruse::Result<Responses<(response::Ok<Env<Vec<Item>>>,)>> {
    Ok(Responses::new(Env { data: Vec::new() }))
}

async fn string_handler(
    _request: Request<Input>,
) -> ruse::Result<Responses<(response::Ok<Env<Vec<String>>>,)>> {
    Ok(Responses::new(Env { data: Vec::new() }))
}

// ---------------------------------------------------------------------------
// Regression: a generic argument that is itself a wrapper (`Vec<Item>`) is an
// inline named reference. The definition key named the wrapper instead of its
// argument, so `Env<Vec<Item>>` and `Env<Vec<String>>` both keyed as
// `Env<Vec>` and the exporter failed with a duplicate definition name.
// ---------------------------------------------------------------------------

#[test]
fn distinct_generic_instantiations_are_both_documented() {
    let router = Router::new()
        .with(ItemApi::get("item", "/item").handle(item_handler))
        .with(StringApi::get("string", "/string").handle(string_handler));
    let document = spec(&router);

    let item = &document["paths"]["/item"]["get"]["responses"]["200"]["content"]["application/json"]
        ["schema"];
    let string = &document["paths"]["/string"]["get"]["responses"]["200"]["content"]["application/json"]
        ["schema"];
    assert_ne!(
        item, string,
        "the two instantiations must not share one component: {document}"
    );
    let schemas = &document["components"]["schemas"];
    // The wrapper's argument names the instantiation: `Item` is a declaration
    // and `String` inlines to `str`.
    assert_eq!(
        schemas["Env_Array_Item_"]["properties"]["data"]["items"]["$ref"],
        "#/components/schemas/Item"
    );
    assert_eq!(
        schemas["Env_Array_str_"]["properties"]["data"]["items"],
        serde_json::json!({"type": "string"})
    );
}

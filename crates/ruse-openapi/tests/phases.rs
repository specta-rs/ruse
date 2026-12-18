//! Request and response schemas use the serde shape for their direction.
//!
//! A type whose serialized and deserialized shapes differ is documented twice
//! when both directions are used: `<name>_Serialize` for responses and
//! `<name>_Deserialize` for requests. When only one direction is used, that
//! component keeps the type's plain name.

use ruse::{Endpoint, Input, Json, Request, Responses, Router, StatusCode, response};
use ruse_openapi::{Info, generate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

fn spec(router: &Router) -> Value {
    generate(router, Info::new("Phases", "0.1.0"))
        .unwrap()
        .into_value()
}

// ---------------------------------------------------------------------------
// Regression: a field with `skip_serializing_if` is optional when serializing
// but still required when deserializing. The document used the unified serde
// shape, so the query parameter and the request body field were documented as
// optional while the router answered 400 for a request missing them.
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize, Type)]
struct SkipQuery {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

#[derive(Deserialize, Serialize, Type)]
struct SkipBody {
    #[serde(skip_serializing_if = "String::is_empty")]
    name: String,
}

type SkipBodyApi = Endpoint<Input<(), (), (), Json<SkipBody>>, ()>;

async fn query_handler(_request: Request<Input<(), SkipQuery>>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn body_handler(
    _request: Request<Input<(), (), (), Json<SkipBody>>>,
) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

#[tokio::test]
async fn a_field_skipped_on_serialization_is_still_required_as_input() {
    let router = Router::new()
        .with(Endpoint::<Input<(), SkipQuery>>::get("skip", "/skip").handle(query_handler))
        .with(SkipBodyApi::post("body", "/body").handle(body_handler));
    let document = spec(&router);

    assert_eq!(
        document["paths"]["/skip"]["get"]["parameters"][0]["required"], true,
        "the query parameter is rejected when absent: {document}"
    );
    // The only phase used is deserialize, so the component keeps the plain
    // name.
    assert_eq!(
        document["components"]["schemas"]["SkipBody"]["required"],
        json!(["name"]),
        "the request body rejects an empty object: {document}"
    );

    let request = http::Request::builder()
        .uri("/skip")
        .body(ruse::Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(request).await.status(),
        StatusCode::BAD_REQUEST,
        "the router rejects the request the document says is valid"
    );
}

// ---------------------------------------------------------------------------
// A type used in both directions keeps one component per direction when the
// shapes differ. The response shape omits the field from `required`; the
// request shape requires it.
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize, Type)]
struct Both {
    #[serde(skip_serializing_if = "String::is_empty")]
    name: String,
}

type BothApi = Endpoint<Input<(), (), (), Json<Both>>, (response::Ok<Both>,)>;

async fn both_handler(
    _request: Request<Input<(), (), (), Json<Both>>>,
) -> ruse::Result<Responses<(response::Ok<Both>,)>> {
    Ok(Responses::new(Both {
        name: String::new(),
    }))
}

#[test]
fn a_type_used_in_both_directions_gets_one_component_per_shape() {
    let router = Router::new().with(BothApi::post("both", "/both").handle(both_handler));
    let document = spec(&router);
    let schemas = &document["components"]["schemas"];

    assert!(schemas["Both"].is_null(), "{document}");
    assert_eq!(
        document["paths"]["/both"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/Both_Deserialize"
    );
    assert_eq!(
        document["paths"]["/both"]["post"]["responses"]["200"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/Both_Serialize"
    );
    assert_eq!(schemas["Both_Deserialize"]["required"], json!(["name"]));
    assert!(
        schemas["Both_Serialize"].get("required").is_none(),
        "the response omits an empty name: {document}"
    );
}

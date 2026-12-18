//! Raw payloads are documented from their declared types.
//!
//! `Raw<P>` documents `P` and hands the body over undecoded, so `OpenAPI`
//! documents the declared payload, its media type and its schema just as for
//! a typed endpoint. It does not document `413` or `415`: a raw handler
//! receives the body before any content-type or size check.

use ruse::{Endpoint, Input, Json, Raw, Request, RequestOf, Responses, Result, Router, response};
use ruse_openapi::{Info, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct Upload {
    name: String,
}

#[derive(Serialize, Type)]
struct Answer {
    bytes: u64,
}

type RawApi = Endpoint<Input<(), (), (), Raw<Json<Upload>>>, response::Ok<Answer>>;
type TypedApi = Endpoint<Input<(), (), (), Json<Upload>>, response::Ok<Answer>>;

async fn raw(request: RequestOf<RawApi>) -> Result<Responses<response::Ok<Answer>>> {
    let body = request.payload.collect().await.unwrap();
    Ok(Responses::new(Answer {
        bytes: body.len() as u64,
    }))
}

async fn typed(
    _request: Request<Input<(), (), (), Json<Upload>>>,
) -> Result<Responses<response::Ok<Answer>>> {
    Ok(Responses::new(Answer { bytes: 0 }))
}

#[test]
fn a_raw_handler_is_documented_like_a_typed_one_without_the_body_checks() {
    let raw_router = Router::new().with(RawApi::post("upload", "/upload").handle(raw));
    let typed_router = Router::new().with(TypedApi::post("upload", "/upload").handle(typed));

    let raw_spec = generate(&raw_router, Info::new("Raw", "1.0"))
        .unwrap()
        .into_value();
    let typed_spec = generate(&typed_router, Info::new("Raw", "1.0"))
        .unwrap()
        .into_value();

    let raw_operation = &raw_spec["paths"]["/upload"]["post"];
    let typed_operation = &typed_spec["paths"]["/upload"]["post"];
    assert_eq!(raw_operation["operationId"], "upload");
    assert_eq!(
        raw_operation["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Upload"
    );
    assert_eq!(
        raw_operation["requestBody"], typed_operation["requestBody"],
        "the payload is still documented"
    );
    assert!(
        raw_spec["components"]["schemas"]["Answer"].is_object(),
        "the declared response body is still a component"
    );

    // A raw handler reads the body itself, so the runtime never answers 413
    // or 415 and the document must not promise them.
    assert!(typed_operation["responses"]["413"].is_object());
    assert!(typed_operation["responses"]["415"].is_object());
    assert!(raw_operation["responses"]["413"].is_null());
    assert!(raw_operation["responses"]["415"].is_null());
}

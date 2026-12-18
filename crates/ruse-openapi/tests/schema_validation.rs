//! The generated document must satisfy the official `OpenAPI` 3.1 JSON Schema.
//!
//! The schema is vendored in `schemas/openapi-3.1.json`; see the README next
//! to it for its source.

mod common;

use serde_json::Value;

fn spec(router: &ruse::Router) -> Value {
    ruse_openapi::generate(router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value()
}

fn official_schema() -> Value {
    serde_json::from_str(include_str!("schemas/openapi-3.1.json")).unwrap()
}

fn assert_valid(document: &Value) {
    let validator = jsonschema::validator_for(&official_schema()).unwrap();
    let errors = validator
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    assert!(
        errors.is_empty(),
        "the document is not valid OpenAPI 3.1:\n{}",
        errors.join("\n")
    );
}

#[test]
fn the_reference_document_is_valid() {
    assert_valid(&spec(&common::router()));
}

#[test]
fn the_annotated_document_is_valid() {
    assert_valid(&spec(&common::annotated_router()));
}

#[test]
fn a_minimal_document_is_valid() {
    async fn handler(_request: ruse::Request<ruse::Input>) -> ruse::Result<ruse::Responses<()>> {
        Ok(ruse::Responses::empty())
    }

    let router = ruse::Router::new()
        .with(ruse::Endpoint::<ruse::Input>::get("ping", "/ping").handle(handler));
    assert_valid(&spec(&router));
}

#[test]
fn a_byte_response_uses_its_content_type() {
    type FileOut = (ruse::response::Ok<ruse::Bytes<String>>,);

    async fn handler(_request: ruse::Request<ruse::Input>) -> ruse::Reply<FileOut> {
        Ok(ruse::Responses::new(String::from("hello")))
    }

    let router = ruse::Router::new().with(
        ruse::Endpoint::<ruse::Input, FileOut>::get("file", "/file")
            .responses((ruse::Response::new()
                .content_type("text/plain; charset=utf-8")
                .header("cache-control", "public, max-age=60"),))
            .handle(handler),
    );
    let document = spec(&router);

    assert_valid(&document);
    assert_eq!(
        document["paths"]["/file"]["get"]["responses"]["200"]["content"]["text/plain; charset=utf-8"]
            ["schema"]["type"],
        "string"
    );
    let header = &document["paths"]["/file"]["get"]["responses"]["200"]["headers"]["cache-control"];
    assert_eq!(
        header["required"], true,
        "a fixed header is always sent: {header}"
    );
    assert_eq!(
        header["schema"],
        serde_json::json!({"type": "string", "const": "public, max-age=60"}),
        "the fixed value is part of the schema: {header}"
    );
}

#[test]
fn a_generic_response_is_valid() {
    use serde::Serialize;
    use specta::Type;

    #[derive(Serialize, Type)]
    struct Page<T> {
        items: Vec<T>,
        total: u32,
    }

    #[derive(Serialize, Type)]
    struct Item {
        id: u32,
    }

    async fn handler(
        _request: ruse::Request<ruse::Input>,
    ) -> ruse::Result<ruse::Responses<(ruse::response::Ok<Page<Item>>,)>> {
        Ok(ruse::Responses::new(Page {
            items: Vec::new(),
            total: 0,
        }))
    }

    let router = ruse::Router::new().with(
        ruse::Endpoint::<ruse::Input, (ruse::response::Ok<Page<Item>>,)>::get(
            "listItems",
            "/items",
        )
        .handle(handler),
    );
    let document = spec(&router);

    assert_valid(&document);
    assert!(
        document["components"]["schemas"]
            .get("Page_Item_")
            .is_some(),
        "a generic instantiation gets a valid component name: {document}"
    );
    assert_eq!(
        document["paths"]["/items"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/Page_Item_"
    );
}

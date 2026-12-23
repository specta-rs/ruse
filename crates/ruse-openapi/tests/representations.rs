//! A `Representations` response documents each media type with its own
//! schema.

use ruse::{
    Accepts, Endpoint, Input, Json, Representations, Responses, Router, Text, Yaml, codec,
    one_of::Three, response,
};
use serde::Serialize;
use serde_json::{Value, json};
use specta::Type;

#[derive(Serialize, Type)]
struct Config {
    name: String,
    replicas: u32,
    owner: Option<String>,
}

#[derive(Serialize, Type)]
struct PrunedConfig {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    replicas: Option<u32>,
}

#[derive(Serialize, Type)]
struct Summary {
    total: u32,
}

fn spec() -> Value {
    type ConfigApi =
        Endpoint<Input, response::Ok<Representations<(Json<Config>, Yaml<PrunedConfig>, Text)>>>;
    type SummaryApi = Endpoint<Input, response::Ok<Accepts<Summary, (codec::Json, codec::Yaml)>>>;
    let router = Router::new()
        .with(
            ConfigApi::get("getConfig", "/config")
                .handle(|_| async { Ok(Responses::new(Three::C(String::new()))) }),
        )
        .with(
            SummaryApi::get("getSummary", "/summary")
                .handle(|_| async { Ok(Responses::new(Summary { total: 1 })) }),
        );
    ruse_openapi::generate(&router, ruse_openapi::Info::new("Representations", "0.1.0"))
        .unwrap()
        .into_value()
}

#[test]
fn each_representation_has_its_own_schema() {
    let spec = spec();
    let content = &spec["paths"]["/config"]["get"]["responses"]["200"]["content"];
    assert_eq!(
        content,
        &json!({
            "application/json": {"schema": {"$ref": "#/components/schemas/Config"}},
            "application/yaml": {"schema": {"$ref": "#/components/schemas/PrunedConfig"}},
            "text/plain; charset=utf-8": {"schema": {"type": "string"}},
        })
    );
    // An `Accepts` body shares one schema.
    let content = &spec["paths"]["/summary"]["get"]["responses"]["200"]["content"];
    assert_eq!(
        content["application/yaml"]["schema"],
        json!({"$ref": "#/components/schemas/Summary"})
    );
}

#[test]
fn the_document_is_valid_openapi() {
    let schema: Value = serde_json::from_str(include_str!("schemas/openapi-3.1.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let document = spec();
    let errors = validator
        .iter_errors(&document)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    assert!(
        errors.is_empty(),
        "invalid OpenAPI 3.1:\n{}",
        errors.join("\n")
    );
}

#[test]
fn representations_snapshot() {
    insta::assert_json_snapshot!(spec());
}

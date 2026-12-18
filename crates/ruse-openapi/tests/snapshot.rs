//! The shape of the generated document.

mod common;

use serde_json::Value;

fn spec() -> Value {
    ruse_openapi::generate(&common::router(), ruse_openapi::Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value()
}

#[test]
fn snapshot() {
    insta::assert_json_snapshot!(spec());
}

#[test]
fn annotations_snapshot() {
    let spec = ruse_openapi::generate(
        &common::annotated_router(),
        ruse_openapi::Info::new("Annotated", "0.1.0"),
    )
    .unwrap()
    .into_value();
    insta::assert_json_snapshot!(spec);
}

#[test]
fn every_operation_documents_its_failure_modes() {
    let spec = spec();

    for (path, item) in spec["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            let responses = operation["responses"].as_object().unwrap();
            assert!(
                responses.contains_key("400"),
                "{method} {path} has no 400 DecodeError response"
            );
            assert!(
                operation["operationId"].is_string(),
                "{method} {path} has no operationId"
            );
        }
    }

    let create = &spec["paths"]["/users"]["post"];
    assert!(create["responses"]["415"].is_object());
    assert_eq!(create["operationId"], "createUser");
    assert_eq!(create["summary"], "Create a user");
    assert_eq!(create["tags"], serde_json::json!(["users"]));
    assert_eq!(create["requestBody"]["description"], "The new user");
    assert_eq!(
        create["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CreateUser"
    );
    assert_eq!(
        create["responses"]["201"]["headers"]["location"]["schema"]["type"],
        "string"
    );
    assert_eq!(
        create["responses"]["422"]["description"], "Success",
        "a response without a Description annotation defaults to `Success`"
    );
}

#[test]
fn parameters_come_from_the_types() {
    let spec = spec();

    let get = &spec["paths"]["/users/{id}"]["get"];
    let parameters = get["parameters"].as_array().unwrap();
    assert_eq!(parameters.len(), 2);

    let id = &parameters[0];
    assert_eq!(id["name"], "id");
    assert_eq!(id["in"], "path");
    assert_eq!(id["required"], true);
    assert_eq!(id["schema"]["type"], "integer");

    let request_id = &parameters[1];
    assert_eq!(request_id["name"], "x-request-id");
    assert_eq!(request_id["in"], "header");
    assert_eq!(request_id["required"], false);

    let list = &spec["paths"]["/users"]["get"];
    let parameters = list["parameters"].as_array().unwrap();
    let page = &parameters[0];
    assert_eq!(page["name"], "page");
    assert_eq!(page["required"], false);
    let tag = &parameters[1];
    assert_eq!(tag["name"], "tag");
    assert_eq!(tag["required"], true);
    assert_eq!(tag["style"], "form");
    assert_eq!(tag["explode"], true);
    assert_eq!(tag["schema"]["type"], "array");
}

#[test]
fn excluded_endpoints_are_not_documented() {
    let spec = spec();

    assert!(spec["paths"]["/users/{id}"]["get"].is_object());
    assert!(spec["paths"]["/users/{id}"]["delete"].is_null());
    assert!(
        spec["paths"]["/inline/users/{id}"]["get"].is_object(),
        "an inline endpoint is documented"
    );
}

#[test]
fn only_referenced_components_are_exported() {
    let spec = spec();
    let schemas = spec["components"]["schemas"].as_object().unwrap();

    for name in ["User", "UserPage", "CreateUser", "DecodeError"] {
        assert!(schemas.contains_key(name), "missing component {name}");
    }
    for name in ["ListUsersQuery", "CommonHeaders", "Location"] {
        assert!(
            !schemas.contains_key(name),
            "{name} is expanded into parameters or headers, not a component"
        );
    }
}

async fn no_content(_request: ruse::Request<ruse::Input>) -> ruse::Result<ruse::Responses<()>> {
    Ok(ruse::Responses::empty())
}

#[test]
fn an_endpoint_without_responses_is_204() {
    let router = ruse::Router::new()
        .with(ruse::Endpoint::<ruse::Input>::delete("removeThing", "/things").handle(no_content));
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value();

    let response = &spec["paths"]["/things"]["delete"]["responses"]["204"];
    assert_eq!(response["description"], "Success");
    assert!(response["content"].is_null());
}

#[test]
fn parameter_names_follow_serde_renames() {
    use serde::Deserialize;
    use specta::Type;

    #[derive(Deserialize, Type)]
    struct RenamedPath {
        #[serde(rename = "user-id")]
        #[allow(dead_code)]
        user_id: u32,
    }

    async fn handler(
        _request: ruse::Request<ruse::Input<RenamedPath>>,
    ) -> ruse::Result<ruse::Responses<()>> {
        Ok(ruse::Responses::empty())
    }

    let router = ruse::Router::new().with(
        ruse::Endpoint::<ruse::Input<RenamedPath>>::get("renamed", "/users/:user-id")
            .handle(handler),
    );
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value();

    let parameters = spec["paths"]["/users/{user-id}"]["get"]["parameters"]
        .as_array()
        .unwrap();
    assert_eq!(parameters[0]["name"], "user-id");
    assert_eq!(parameters[0]["required"], true);
}

#[test]
fn doc_comments_are_trimmed_in_descriptions() {
    use ruse::Schema;
    use serde::Serialize;
    use specta::Type;

    /// The signed-in account.
    #[derive(Serialize, Type)]
    struct Account {
        /// The account's display name.
        name: String,
        /// True when the reported manifest matches the desired manifest and no
        /// declaration is failed or unsupported.
        manifest_matches: bool,
    }

    /// The first line.
    ///
    /// The second line.
    #[derive(Serialize, Type)]
    struct MultiLine {
        value: u32,
    }

    const SCHEMAS: &[Schema] = &[Schema::of::<Account>(), Schema::of::<MultiLine>()];
    let router = ruse::Router::new().annotate(ruse_openapi::OpenAPI::AdditionalSchemas(SCHEMAS));
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value();

    let schemas = &spec["components"]["schemas"];
    assert_eq!(schemas["Account"]["description"], "The signed-in account.");
    assert_eq!(
        schemas["Account"]["properties"]["name"]["description"],
        "The account's display name."
    );
    assert_eq!(
        schemas["Account"]["properties"]["manifest_matches"]["description"],
        "True when the reported manifest matches the desired manifest and no\ndeclaration is failed or unsupported."
    );
    assert_eq!(
        schemas["MultiLine"]["description"],
        "The first line.\n\nThe second line."
    );
}

//! Router-level document annotations. Group and endpoint annotations live in
//! `overrides.rs` and `groups.rs`.

use ruse::{Endpoint, Group, Input, Request, Responses, Router, Schema};
use ruse_openapi::{ExternalDocs, Info, License, OpenAPI, Server, generate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use specta::Type;

#[derive(Serialize, Deserialize, Type)]
struct Webhook {
    id: u32,
    delivery: WebhookDelivery,
}

#[derive(Serialize, Deserialize, Type)]
struct WebhookDelivery {
    attempts: u32,
}

const LICENSE: License = License {
    name: "MIT",
    identifier: Some("MIT"),
    url: None,
};

const SERVERS: [Server; 2] = [
    Server {
        url: "https://api.example.com",
        description: Some("Production"),
    },
    Server {
        url: "https://staging.example.com",
        description: None,
    },
];

const EXTERNAL_DOCS: ExternalDocs = ExternalDocs {
    url: "https://docs.example.com",
    description: Some("The handbook"),
};

const SCHEMAS: &[Schema] = &[Schema::of::<Webhook>()];

async fn ok(_req: Request<Input>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

fn endpoint(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<Input>::get(id, path).handle(ok)
}

fn annotated_router() -> Router {
    Router::new()
        .annotate(OpenAPI::Description("The example API"))
        .annotate(OpenAPI::Summary("Everything the example does"))
        .annotate(OpenAPI::License(&LICENSE))
        .annotate(OpenAPI::Servers(&SERVERS))
        .annotate(OpenAPI::ExternalDocs(&EXTERNAL_DOCS))
        .annotate(OpenAPI::AdditionalSchemas(SCHEMAS))
        .with(endpoint("ping", "/ping"))
}

fn spec(router: &Router) -> Value {
    generate(router, Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value()
}

#[test]
fn the_router_annotations_fill_the_document_metadata() {
    let spec = spec(&annotated_router());

    assert_eq!(spec["info"]["title"], "Basic");
    assert_eq!(spec["info"]["version"], "0.1.0");
    assert_eq!(spec["info"]["description"], "The example API");
    assert_eq!(spec["info"]["summary"], "Everything the example does");
    assert_eq!(
        spec["info"]["license"],
        serde_json::json!({"name": "MIT", "identifier": "MIT"})
    );
    assert_eq!(
        spec["servers"],
        serde_json::json!([
            {"url": "https://api.example.com", "description": "Production"},
            {"url": "https://staging.example.com"},
        ])
    );
    assert_eq!(
        spec["externalDocs"],
        serde_json::json!({
            "url": "https://docs.example.com",
            "description": "The handbook",
        })
    );
}

#[test]
fn the_annotations_can_be_written_inline() {
    let router = Router::new()
        .annotate(OpenAPI::License(&License {
            name: "MIT",
            identifier: Some("MIT"),
            url: None,
        }))
        .annotate(OpenAPI::Servers(&[Server {
            url: "https://api.example.com",
            description: Some("Production"),
        }]))
        .annotate(OpenAPI::ExternalDocs(&ExternalDocs {
            url: "https://docs.example.com",
            description: None,
        }))
        .with(endpoint("ping", "/ping"));
    let spec = spec(&router);
    assert_eq!(spec["info"]["license"]["name"], "MIT");
    assert_eq!(spec["servers"][0]["url"], "https://api.example.com");
    assert_eq!(spec["servers"][0]["description"], "Production");
    assert_eq!(spec["externalDocs"]["url"], "https://docs.example.com");
}

#[test]
fn servers_can_come_from_a_static_array() {
    static SERVERS: [Server; 1] = [Server {
        url: "https://static.example.com",
        description: Some("Static"),
    }];
    let router = Router::new()
        .annotate(OpenAPI::Servers(&SERVERS))
        .with(endpoint("ping", "/ping"));
    assert_eq!(
        spec(&router)["servers"],
        serde_json::json!([{"url": "https://static.example.com", "description": "Static"}])
    );
}

#[test]
fn a_license_url_instead_of_an_identifier() {
    const LICENSE: License = License {
        name: "Apache-2.0",
        identifier: None,
        url: Some("https://www.apache.org/licenses/LICENSE-2.0"),
    };
    let router = Router::new()
        .annotate(OpenAPI::License(&LICENSE))
        .with(endpoint("ping", "/ping"));
    let spec = spec(&router);
    assert_eq!(
        spec["info"]["license"],
        serde_json::json!({
            "name": "Apache-2.0",
            "url": "https://www.apache.org/licenses/LICENSE-2.0",
        })
    );
}

#[test]
fn an_empty_server_list_is_omitted() {
    const NONE: [Server; 0] = [];
    let router = Router::new()
        .annotate(OpenAPI::Servers(&NONE))
        .with(endpoint("ping", "/ping"));
    assert!(spec(&router)["servers"].is_null());
}

#[test]
fn additional_schemas_are_components_even_when_nothing_references_them() {
    let spec = spec(&annotated_router());
    let schemas = spec["components"]["schemas"].as_object().unwrap();

    assert!(schemas.contains_key("Webhook"), "{schemas:?}");
    assert!(
        schemas.contains_key("WebhookDelivery"),
        "a dependency of an additional schema is kept too: {schemas:?}"
    );
    assert!(spec["paths"]["/ping"]["get"]["responses"]["204"].is_object());
}

#[test]
fn additional_schemas_can_be_written_inline_or_through_a_const() {
    let inline = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(
            const { &[Schema::of::<Webhook>()] },
        ))
        .with(endpoint("ping", "/ping"));
    assert!(
        spec(&inline)["components"]["schemas"]
            .get("Webhook")
            .is_some()
    );

    // `SCHEMAS` is a `const`; the const one is covered by the router above.
    let from_const = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(SCHEMAS))
        .with(endpoint("ping", "/ping"));
    assert!(
        spec(&from_const)["components"]["schemas"]
            .get("Webhook")
            .is_some()
    );
}

#[test]
fn an_additional_schema_has_to_be_a_named_type() {
    let router = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(const { &[Schema::of::<u32>()] }))
        .with(endpoint("ping", "/ping"));
    let error = generate(&router, Info::new("Basic", "0.1.0")).unwrap_err();
    assert!(matches!(error, ruse_openapi::Error::UnsupportedType { .. }));
}

#[test]
fn the_router_annotations_do_not_describe_its_own_endpoints() {
    let spec = spec(&annotated_router());
    let operation = &spec["paths"]["/ping"]["get"];
    assert!(operation["summary"].is_null());
    assert!(operation["description"].is_null());
}

#[test]
fn a_merged_router_annotation_becomes_an_endpoint_default() {
    let inner = Router::new()
        .annotate(OpenAPI::Description("From the merged router"))
        .annotate(OpenAPI::Summary("Merged summary"))
        .with(endpoint("inner", "/inner"));
    let top = Router::new()
        .annotate(OpenAPI::Description("The top document"))
        .merge(inner);
    let spec = spec(&top);

    assert_eq!(spec["info"]["description"], "The top document");
    assert_eq!(
        spec["paths"]["/inner"]["get"]["description"],
        "From the merged router"
    );
    assert_eq!(spec["paths"]["/inner"]["get"]["summary"], "Merged summary");
}

#[test]
fn an_endpoint_external_docs_describes_its_operation() {
    const DOCS: ExternalDocs = ExternalDocs {
        url: "https://docs.example.com/users",
        description: None,
    };
    let router = Router::new().with(
        Endpoint::<Input>::get("getUser", "/users")
            .annotate(OpenAPI::ExternalDocs(&DOCS))
            .handle(ok),
    );
    let spec = spec(&router);
    assert_eq!(
        spec["paths"]["/users"]["get"]["externalDocs"],
        serde_json::json!({"url": "https://docs.example.com/users"})
    );
}

#[test]
fn a_group_external_docs_describes_its_tag() {
    const DOCS: ExternalDocs = ExternalDocs {
        url: "https://docs.example.com/admin",
        description: Some("Admin operations"),
    };
    struct Admin;
    impl ruse::GroupDef for Admin {
        const ID: &'static str = "admin";
        type Api = ();
        type Middleware = ();
    }

    let group = Group::<Admin>::new()
        .annotate(OpenAPI::Description("The admin tag"))
        .annotate(OpenAPI::ExternalDocs(&DOCS))
        .with(Endpoint::<Input, (), (), Admin>::get("list", "/admin").handle(ok));
    let spec = spec(&Router::new().group(group));

    assert_eq!(
        spec["tags"],
        serde_json::json!([{
            "name": "admin",
            "description": "The admin tag",
            "externalDocs": {
                "url": "https://docs.example.com/admin",
                "description": "Admin operations",
            },
        }])
    );
    assert!(
        spec["paths"]["/admin"]["get"]["externalDocs"].is_null(),
        "the group's own annotations describe its tag, not its operations"
    );
}

#[test]
fn a_merged_router_contributes_its_additional_schemas() {
    #[derive(Serialize, Deserialize, Type)]
    struct MergedOnly {
        id: u32,
    }

    let inner = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(
            const { &[Schema::of::<MergedOnly>()] },
        ))
        .with(endpoint("inner", "/inner"));
    let top = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(SCHEMAS))
        .merge(inner);

    let spec = spec(&top);
    let schemas = spec["components"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("Webhook"), "{schemas:?}");
    assert!(
        schemas.contains_key("MergedOnly"),
        "a merged router's extra components are additive: {schemas:?}"
    );
}

#[test]
fn a_nested_router_contributes_its_additional_schemas() {
    #[derive(Serialize, Deserialize, Type)]
    struct NestedOnly {
        id: u32,
    }

    let inner = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(
            const { &[Schema::of::<NestedOnly>()] },
        ))
        .with(endpoint("inner", "/inner"));
    let top = Router::new().nest("/v1", inner);

    let spec = spec(&top);
    assert!(
        spec["components"]["schemas"].get("NestedOnly").is_some(),
        "a nested router's extra components are additive: {spec}"
    );
}

#[test]
fn a_schema_contributed_by_several_routers_is_documented_once() {
    let inner = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(SCHEMAS))
        .with(endpoint("inner", "/inner"));
    let top = Router::new()
        .annotate(OpenAPI::AdditionalSchemas(SCHEMAS))
        .merge(inner);

    let spec = spec(&top);
    let schemas = spec["components"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("Webhook"), "{schemas:?}");
    assert_eq!(
        schemas.keys().filter(|name| *name == "Webhook").count(),
        1,
        "the same schema is not added twice: {schemas:?}"
    );
}

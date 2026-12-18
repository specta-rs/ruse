//! `Override` and `Transform` at every scope.

use ruse::{Endpoint, Group, GroupDef, Handled, Input, Request, Responses, Router};
use ruse_openapi::{Info, OpenAPI, generate};
use serde_json::{Value, json};

async fn ok(_req: Request<Input>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

fn endpoint(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<Input>::get(id, path).handle(ok)
}

/// An endpoint in the group `G`, which has no middleware.
fn grouped<G: GroupDef<Api = (), Middleware = ()>>(
    id: &'static str,
    path: &'static str,
) -> Handled<G> {
    Endpoint::<Input, (), (), G>::get(id, path).handle(ok)
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = ();
}

fn spec(router: &Router) -> Value {
    generate(router, Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value()
}

/// Appends `name` to the target's `x-order` array.
fn push(value: &mut Value, name: &str) {
    let mut order = value
        .get("x-order")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    order.push(Value::String(name.to_owned()));
    value["x-order"] = Value::Array(order);
}

fn push_router(value: &mut Value) {
    push(value, "router");
}

fn push_second(value: &mut Value) {
    push(value, "second");
}

fn push_endpoint(value: &mut Value) {
    push(value, "endpoint");
}

fn push_merged(value: &mut Value) {
    push(value, "merged");
}

fn record_summary(value: &mut Value) {
    value["x-seen"] = value
        .get("summary")
        .cloned()
        .unwrap_or(Value::String(String::from("none")));
}

#[test]
fn a_router_override_deep_merges_into_the_document() {
    let router = Router::new()
        .annotate(OpenAPI::Override(
            r#"{
                "info": {"contact": {"email": "api@example.com"}},
                "x-ruse": {"enabled": true}
            }"#,
        ))
        .with(endpoint("ping", "/ping"));
    let spec = spec(&router);

    assert_eq!(spec["info"]["title"], "Basic");
    assert_eq!(spec["info"]["version"], "0.1.0");
    assert_eq!(spec["info"]["contact"]["email"], "api@example.com");
    assert_eq!(spec["x-ruse"]["enabled"], true);
}

#[test]
fn an_override_replaces_a_generated_key() {
    let router = Router::new()
        .annotate(OpenAPI::Description("Generated"))
        .annotate(OpenAPI::Override(
            r#"{"info": {"description": "Overridden"}}"#,
        ))
        .with(endpoint("ping", "/ping"));
    assert_eq!(spec(&router)["info"]["description"], "Overridden");
}

#[test]
fn a_group_override_merges_into_the_tag() {
    let group = Group::<Users>::new()
        .annotate(OpenAPI::Description("Generated"))
        .annotate(OpenAPI::Override(
            r#"{"description": "Overridden", "x-tag": true}"#,
        ))
        .with(grouped("list", "/users"));
    let spec = spec(&Router::new().group(group));

    assert_eq!(
        spec["tags"],
        json!([{"name": "users", "description": "Overridden", "x-tag": true}])
    );
    assert!(
        spec["paths"]["/users"]["get"]["x-tag"].is_null(),
        "the group's own override describes its tag, not its operations"
    );
}

#[test]
fn an_endpoint_override_merges_into_the_operation() {
    let router = Router::new().with(
        Endpoint::<Input>::get("ping", "/ping")
            .annotate(OpenAPI::Summary("Generated"))
            .annotate(OpenAPI::Override(
                r#"{"summary": "Overridden", "x-op": true}"#,
            ))
            .handle(ok),
    );
    let spec = spec(&router);
    let operation = &spec["paths"]["/ping"]["get"];
    assert_eq!(operation["summary"], "Overridden");
    assert_eq!(operation["x-op"], true);
    assert_eq!(operation["operationId"], "ping");
}

#[test]
fn a_merged_router_override_reaches_its_endpoints() {
    let inner = Router::new()
        .annotate(OpenAPI::Override(r#"{"x-inner": true}"#))
        .with(endpoint("inner", "/inner"));
    let top = Router::new()
        .annotate(OpenAPI::Override(r#"{"x-top": true}"#))
        .merge(inner);
    let spec = spec(&top);

    assert_eq!(spec["x-top"], true);
    assert!(
        spec["x-inner"].is_null(),
        "a merged router's annotations only reach its endpoints"
    );
    assert_eq!(spec["paths"]["/inner"]["get"]["x-inner"], true);
}

#[test]
fn overrides_from_least_to_most_specific_win() {
    let inner = Router::new()
        .annotate(OpenAPI::Override(r#"{"x-value": "merged"}"#))
        .with(
            Endpoint::<Input>::get("inner", "/inner")
                .annotate(OpenAPI::Override(r#"{"x-value": "endpoint"}"#))
                .handle(ok),
        );
    let spec = spec(&Router::new().merge(inner));
    assert_eq!(spec["paths"]["/inner"]["get"]["x-value"], "endpoint");
}

#[test]
fn invalid_json_is_an_error() {
    let router = Router::new()
        .annotate(OpenAPI::Override("{"))
        .with(endpoint("ping", "/ping"));
    let error = generate(&router, Info::new("Basic", "0.1.0")).unwrap_err();
    assert!(matches!(error, ruse_openapi::Error::Override { .. }));
    assert!(error.to_string().contains("the document"));
}

#[test]
fn a_non_object_override_is_an_error() {
    let group = Group::<Users>::new()
        .annotate(OpenAPI::Override("[]"))
        .with(grouped("list", "/users"));
    let error = generate(&Router::new().group(group), Info::new("Basic", "0.1.0")).unwrap_err();
    assert!(matches!(error, ruse_openapi::Error::Override { .. }));
    assert!(error.to_string().contains("must be a JSON object"));

    let router = Router::new().with(
        Endpoint::<Input>::get("ping", "/ping")
            .annotate(OpenAPI::Override("\"text\""))
            .handle(ok),
    );
    let error = generate(&router, Info::new("Basic", "0.1.0")).unwrap_err();
    assert!(matches!(error, ruse_openapi::Error::Override { .. }));
    assert!(error.to_string().contains("operation `ping`"));
}

#[test]
fn a_router_transform_runs_after_the_overrides_and_last() {
    let router = Router::new()
        .annotate(OpenAPI::Override(
            r#"{"info": {"description": "Generated"}}"#,
        ))
        .annotate(OpenAPI::Transform(push_router))
        .annotate(OpenAPI::Transform(push_second))
        .with(endpoint("ping", "/ping"));
    let spec = spec(&router);

    assert_eq!(spec["info"]["description"], "Generated");
    assert_eq!(spec["x-order"], json!(["router", "second"]));
}

#[test]
fn transforms_are_ordered_from_least_to_most_specific() {
    let inner = Router::new()
        .annotate(OpenAPI::Transform(push_merged))
        .with(
            Endpoint::<Input>::get("inner", "/inner")
                .annotate(OpenAPI::Transform(push_endpoint))
                .handle(ok),
        );
    let spec = spec(&Router::new().merge(inner));
    assert_eq!(
        spec["paths"]["/inner"]["get"]["x-order"],
        json!(["merged", "endpoint"])
    );
}

#[test]
fn an_endpoint_transform_runs_after_its_override() {
    type Ping = Endpoint<Input>;
    const PING: Ping = Endpoint::get("ping", "/ping")
        .annotate(OpenAPI::Override(r#"{"summary": "Overridden"}"#))
        .annotate(OpenAPI::Transform(record_summary));

    let router = Router::new().with(PING.handle(ok));
    assert_eq!(
        spec(&router)["paths"]["/ping"]["get"]["x-seen"],
        "Overridden"
    );
}

#[test]
fn a_group_transform_rewrites_the_tag() {
    let group = Group::<Users>::new()
        .annotate(OpenAPI::Transform(push_merged))
        .with(grouped("list", "/users"));
    let spec = spec(&Router::new().group(group));
    assert_eq!(spec["tags"][0]["x-order"], json!(["merged"]));
}

#[test]
fn a_group_default_transform_rewrites_its_operations() {
    let group = Group::<Users>::new()
        .annotate_endpoints(OpenAPI::Transform(push_merged))
        .with(grouped("list", "/users"));
    let spec = spec(&Router::new().group(group));
    assert_eq!(spec["tags"][0]["x-order"], Value::Null);
    assert_eq!(spec["paths"]["/users"]["get"]["x-order"], json!(["merged"]));
}

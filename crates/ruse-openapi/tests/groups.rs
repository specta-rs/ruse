//! Groups as `OpenAPI` tags and scoped annotations.

use ruse::{Endpoint, Group, Request, Responses, Router};
use ruse_openapi::{Info, OpenAPI, generate};
use serde_json::Value;

async fn ok(_req: Request<()>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

fn spec(router: &Router) -> Value {
    generate(router, Info::new("Groups", "0.1.0"))
        .unwrap()
        .into_value()
}

fn endpoint(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<()>::get(id, path).handle(ok)
}

#[test]
fn groups_become_tags_in_first_appearance_order() {
    let users = Group::new("users")
        .prefix("/users")
        .annotate(OpenAPI::Description("User management"))
        .with(endpoint("list", "/"));
    let audit = Group::new("audit").with(endpoint("list", "/audit"));
    // A second group with the same identifier adds to the tag already
    // declared, without repeating it.
    let more_users = Group::new("users")
        .prefix("/people")
        .with(endpoint("get", "/detail"));

    let router = Router::new().group(users).group(audit).group(more_users);
    let spec = spec(&router);

    assert_eq!(
        spec["tags"],
        serde_json::json!([
            {"name": "users", "description": "User management"},
            {"name": "audit"},
        ])
    );
    assert_eq!(spec["paths"]["/users"]["get"]["operationId"], "users.list");
    assert_eq!(
        spec["paths"]["/people/detail"]["get"]["operationId"],
        "users.get"
    );
    assert_eq!(spec["paths"]["/audit"]["get"]["operationId"], "audit.list");
}

#[test]
fn a_top_level_group_keeps_the_plain_operation_id() {
    let health = Group::new("health")
        .top_level(true)
        .with(endpoint("health", "/health"));
    let spec = spec(&Router::new().group(health));
    assert_eq!(spec["paths"]["/health"]["get"]["operationId"], "health");
    assert_eq!(spec["tags"], serde_json::json!([{"name": "health"}]));
}

#[test]
fn the_group_tag_comes_first_and_tags_merge_and_dedupe() {
    let group = Group::new("users")
        .prefix("/users")
        .annotate_endpoints(OpenAPI::Tags(&["management", "users"]))
        .with(
            Endpoint::<()>::get("detail", "/detail")
                .annotate(OpenAPI::Tags(&["details", "management"]))
                .handle(ok),
        );
    let spec = spec(&Router::new().group(group));
    assert_eq!(
        spec["paths"]["/users/detail"]["get"]["tags"],
        serde_json::json!(["users", "management", "details"])
    );
}

#[test]
fn group_defaults_are_less_specific_than_endpoint_annotations() {
    let group = Group::new("things")
        .annotate_endpoints(OpenAPI::Summary("From the group"))
        .annotate_endpoints(OpenAPI::Deprecated(true))
        .with(
            Endpoint::<()>::get("own", "/own")
                .annotate(OpenAPI::Summary("From the endpoint"))
                .handle(ok),
        )
        .with(endpoint("default", "/default"));
    let spec = spec(&Router::new().group(group));

    let own = &spec["paths"]["/own"]["get"];
    assert_eq!(own["summary"], "From the endpoint");
    assert_eq!(own["deprecated"], true);
    assert_eq!(own["tags"], serde_json::json!(["things"]));

    let default = &spec["paths"]["/default"]["get"];
    assert_eq!(default["summary"], "From the group");
    assert_eq!(default["deprecated"], true);
}

#[test]
fn excluded_endpoints_do_not_create_tags() {
    let hidden = Group::new("hidden")
        .annotate_endpoints(OpenAPI::Exclude(true))
        .with(endpoint("hidden", "/hidden"));
    let visible = Group::new("visible").with(
        Endpoint::<()>::get("shown", "/visible")
            .annotate(OpenAPI::Exclude(false))
            .handle(ok),
    );
    let spec = spec(&Router::new().group(hidden).group(visible));

    assert_eq!(spec["tags"], serde_json::json!([{"name": "visible"}]));
    assert!(spec["paths"]["/hidden"].is_null());
    assert_eq!(
        spec["paths"]["/visible"]["get"]["tags"],
        serde_json::json!(["visible"])
    );
}

#[test]
fn merged_router_annotations_apply_as_a_scope() {
    let inner = Router::new()
        .annotate(OpenAPI::Tags(&["inner"]))
        .with(endpoint("inner", "/inner"));
    let middle = Router::new()
        .annotate(OpenAPI::Tags(&["middle"]))
        .annotate(OpenAPI::Summary("Merged"))
        .merge(inner);
    let outer = Router::new()
        .annotate(OpenAPI::Tags(&["outer"]))
        .merge(middle);
    // Only when a router is merged again do its own annotations reach its
    // endpoints.
    let top = Router::new().merge(outer);
    let spec = spec(&top);

    let operation = &spec["paths"]["/inner"]["get"];
    assert_eq!(operation["summary"], "Merged");
    assert_eq!(
        operation["tags"],
        serde_json::json!(["outer", "middle", "inner"])
    );
}

#[test]
fn a_router_annotation_does_not_describe_its_own_endpoints() {
    let router = Router::new()
        .annotate(OpenAPI::Summary("Router"))
        .with(endpoint("own", "/own"));
    let spec = spec(&router);
    assert!(spec["paths"]["/own"]["get"]["summary"].is_null());
}

// ---------------------------------------------------------------------------
// Regression: `operation_tags` asked each scope for one `Tags` annotation, so a
// scope that carried two of them only contributed the first. Every annotation
// at a scope now merges in order.
// ---------------------------------------------------------------------------

#[test]
fn every_tags_annotation_at_a_scope_is_merged() {
    let router = Router::new().with(
        Endpoint::<()>::get("ping", "/ping")
            .annotate(OpenAPI::Tags(&["one"]))
            .annotate(OpenAPI::Tags(&["two"]))
            .handle(ok),
    );
    let spec = spec(&router);
    assert_eq!(
        spec["paths"]["/ping"]["get"]["tags"],
        serde_json::json!(["one", "two"])
    );
}

//! Every response a real router produces must be one the spec documents.

mod common;

use http::{Request, Response, StatusCode};
use ruse::Router;
use serde_json::Value;

fn spec(router: &Router) -> Value {
    ruse_openapi::generate(router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value()
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response<Vec<u8>> {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = router
        .handle(request.body(ruse::Body::from(body.to_vec())).unwrap())
        .await;
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, body.collect().await.unwrap().to_vec())
}

/// Rewrites `#/components/schemas/..` to `#/$defs/..` so a schema can be
/// validated against a standalone JSON Schema document.
fn rewire(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get("$ref").cloned()
                && let Some(name) = reference.strip_prefix("#/components/schemas/")
            {
                map.insert("$ref".into(), Value::String(format!("#/$defs/{name}")));
            }
            for value in map.values_mut() {
                rewire(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                rewire(value);
            }
        }
        _ => {}
    }
}

fn validate(spec: &Value, schema: &Value, body: &Value) {
    let mut definitions = spec["components"]["schemas"].clone();
    rewire(&mut definitions);
    let mut schema = schema.clone();
    rewire(&mut schema);

    let document = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": definitions,
        "allOf": [schema],
    });
    let validator = jsonschema::validator_for(&document).unwrap();
    let errors = validator
        .iter_errors(body)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    assert!(
        errors.is_empty(),
        "the body does not match the documented schema:\n{}\n{body}",
        errors.join("\n")
    );
}

fn assert_documented(spec: &Value, path: &str, method: &str, response: &Response<Vec<u8>>) {
    let operation = &spec["paths"][path][method];
    assert!(
        operation.is_object(),
        "{method} {path} is missing from the document"
    );

    let status = response.status().as_u16().to_string();
    let documented = &operation["responses"][&status];
    assert!(
        documented.is_object(),
        "{method} {path} responds {status}, which the document does not declare: {operation}"
    );

    if let Some(headers) = documented["headers"].as_object() {
        for name in headers.keys() {
            assert!(
                response.headers().contains_key(name.as_str()),
                "{method} {path} {status} is missing the documented header {name}"
            );
        }
    }

    match documented["content"]["application/json"]["schema"].as_object() {
        Some(schema) => {
            assert_eq!(
                response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok()),
                Some("application/json")
            );
            let body: Value =
                serde_json::from_slice(response.body()).expect("the response body is JSON");
            validate(spec, &Value::Object(schema.clone()), &body);
        }
        None => assert!(
            response.body().is_empty(),
            "{method} {path} {status} is documented without content but has a body"
        ),
    }
}

const JSON: &str = "application/json";

#[tokio::test]
async fn every_response_matches_the_spec() {
    let router = common::router();
    let spec = spec(&router);

    // 200 with the user.
    let response = call(&router, "GET", "/users/1", &[("x-request-id", "id-1")], b"").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_documented(&spec, "/users/{id}", "get", &response);

    // 404 from `HttpStatus`.
    let response = call(&router, "GET", "/users/0", &[], b"").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_documented(&spec, "/users/{id}", "get", &response);

    // 400 from a path parameter that does not decode.
    let response = call(&router, "GET", "/users/nope", &[], b"").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_documented(&spec, "/users/{id}", "get", &response);

    // 200 from the query, including a repeated key.
    let response = call(&router, "GET", "/users?page=2&tag=a&tag=b", &[], b"").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_documented(&spec, "/users", "get", &response);

    // 201 with the typed `location` header.
    let response = call(
        &router,
        "POST",
        "/users",
        &[(CONTENT_TYPE, JSON)],
        br#"{"name":"Ada"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert!(response.headers().contains_key("location"));
    assert_documented(&spec, "/users", "post", &response);

    // 422 from the handler's declared error.
    let response = call(
        &router,
        "POST",
        "/users",
        &[(CONTENT_TYPE, JSON)],
        br#"{"name":""}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_documented(&spec, "/users", "post", &response);

    // 415 when the Content-Type is missing.
    let response = call(&router, "POST", "/users", &[], br#"{"name":"Ada"}"#).await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_documented(&spec, "/users", "post", &response);

    // 400 from a JSON body that does not decode.
    let response = call(&router, "POST", "/users", &[(CONTENT_TYPE, JSON)], b"{").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_documented(&spec, "/users", "post", &response);

    // 200 from the inline endpoint.
    let response = call(&router, "GET", "/inline/users/7", &[], b"").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_documented(&spec, "/inline/users/{id}", "get", &response);
}

const CONTENT_TYPE: &str = "content-type";

#[tokio::test]
async fn excluded_endpoints_are_routed_but_not_documented() {
    let router = common::router();
    let spec = spec(&router);

    let response = call(&router, "DELETE", "/users/1", &[], b"").await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.body().as_slice(), b"");
    assert!(
        spec["paths"]["/users/{id}"]["delete"].is_null(),
        "`Exclude` keeps the operation out of the document"
    );
}

#[tokio::test]
async fn the_json_endpoint_serves_the_document() {
    let router = common::router();
    let served =
        ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    let document = served.as_value().clone();
    let router = router.with(ruse_openapi::json_endpoint("/openapi.json", served));

    // Generating again validates a router that contains the document endpoint.
    let regenerated = spec(&router);
    assert!(
        regenerated["paths"]["/openapi.json"].is_null(),
        "the document endpoint is excluded"
    );

    let response = call(&router, "GET", "/openapi.json", &[], b"").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some(JSON)
    );
    let body: Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(body, document);
}

#[tokio::test]
async fn the_json_endpoint_revalidates_with_etag() {
    let router = common::router();
    let served =
        ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    let router = router.with(ruse_openapi::json_endpoint("/openapi.json", served));

    let response = call(&router, "GET", "/openapi.json", &[], b"").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-cache")
    );
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .expect("the document carries an ETag")
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));

    for value in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"stale\", W/{etag}"),
        String::from("*"),
    ] {
        let response = call(
            &router,
            "GET",
            "/openapi.json",
            &[("if-none-match", value.as_str())],
            b"",
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{value}");
        assert!(response.body().is_empty(), "{value}");
        assert_eq!(
            response
                .headers()
                .get("cache-control")
                .and_then(|value| value.to_str().ok()),
            Some("no-cache")
        );
        assert_eq!(
            response
                .headers()
                .get("etag")
                .and_then(|value| value.to_str().ok()),
            Some(etag.as_str())
        );
    }

    let response = call(
        &router,
        "GET",
        "/openapi.json",
        &[("if-none-match", "\"stale\"")],
        b"",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(response.body().as_slice(), b"");
}

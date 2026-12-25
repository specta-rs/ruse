//! The docs router driven through the core router.
#![cfg(any(feature = "scalar-bundled", feature = "scalar-cdn"))]

use ruse::{StatusCode, test::TestRequest};

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
#[tokio::test]
async fn serves_the_page_and_the_bundled_script() {
    let router = ruse_openapi::scalar::Docs::new("/docs", "/openapi.json")
        .title("Basic <API>")
        .theme("purple")
        .router();

    let html = TestRequest::get(&router, "/docs")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/html; charset=utf-8")
        .assert_header("cache-control", "no-cache")
        .text();
    assert!(html.contains("<title>Basic &lt;API&gt;</title>"));
    assert!(html.contains("/docs/scalar.js?v="));
    assert!(html.contains(r#""url":"/openapi.json""#));
    assert!(html.contains(r#""theme":"purple""#));
    assert!(html.contains(r#""showDeveloperTools":"never""#));
    assert!(html.contains("Scalar.createApiReference('#app', "));
    assert!(!html.contains("cdn.jsdelivr.net"));

    let response = TestRequest::get(&router, "/docs/scalar.js")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "application/javascript; charset=utf-8")
        .assert_header("cache-control", "public, max-age=31536000, immutable");
    assert!(response.body.starts_with(b"(function(){try{"));
    let response = response
        .assert_no_header("content-encoding")
        .assert_header("vary", "accept-encoding");
    let compressed = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/scalar/standalone.js.br"
    ))
    .unwrap();
    let expected = ruse_static::precompressed::Precompressed::new(compressed.leak())
        .decompressed()
        .unwrap();
    assert_eq!(response.body, expected);

    // A client that accepts Brotli gets the embedded bytes as they are.
    let response = TestRequest::get(&router, "/docs/scalar.js")
        .header("accept-encoding", "gzip, deflate, br")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-encoding", "br")
        .assert_header("vary", "accept-encoding")
        .assert_header("content-type", "application/javascript; charset=utf-8");
    let compressed = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/scalar/standalone.js.br"
    ))
    .unwrap();
    assert_eq!(response.body, compressed);
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
#[tokio::test]
async fn a_compression_layer_leaves_the_brotli_script_alone() {
    let router =
        ruse_openapi::scalar::docs("/docs", "/openapi.json").layer(ruse::Compression::new());

    let response = TestRequest::get(&router, "/docs/scalar.js")
        .header("accept-encoding", "br")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-encoding", "br");
    assert_eq!(response.headers.get_all("vary").iter().count(), 1);
    let compressed = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/scalar/standalone.js.br"
    ))
    .unwrap();
    assert_eq!(response.body, compressed);

    // A gzip-only client gets the decompressed script, gzipped by the layer.
    let response = TestRequest::get(&router, "/docs/scalar.js")
        .header("accept-encoding", "gzip")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-encoding", "gzip");
    assert_eq!(response.headers.get_all("vary").iter().count(), 1);
}

#[tokio::test]
async fn the_page_revalidates_with_etag() {
    let router = ruse_openapi::scalar::docs("/docs", "/openapi.json");

    let response = TestRequest::get(&router, "/docs")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("cache-control", "no-cache");
    let etag = response
        .header("etag")
        .expect("the page carries an ETag")
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    assert_ne!(response.body.as_ref(), b"");

    for value in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"stale\", W/{etag}"),
        String::from("*"),
    ] {
        let response = TestRequest::get(&router, "/docs")
            .header("if-none-match", &value)
            .send()
            .await;
        assert_eq!(response.status, StatusCode::NOT_MODIFIED, "{value}");
        assert!(response.body.is_empty(), "{value}");
        response
            .assert_header("cache-control", "no-cache")
            .assert_header("etag", &etag);
    }

    let response = TestRequest::get(&router, "/docs")
        .header("if-none-match", "\"stale\"")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_ne!(response.body.as_ref(), b"");
}

#[tokio::test]
async fn custom_configuration_is_injected_and_overrides_defaults() {
    let router = ruse_openapi::scalar::Docs::new("/docs", "/openapi.json")
        .theme("purple")
        .configuration(serde_json::json!({
            "url": "/custom.json",
            "theme": "moon",
            "showDeveloperTools": "always",
            "defaultOpenAllTags": true,
        }))
        .router();

    let html = TestRequest::get(&router, "/docs")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .text();
    assert!(html.contains(r#""url":"/custom.json""#));
    assert!(html.contains(r#""theme":"moon""#));
    assert!(html.contains(r#""showDeveloperTools":"always""#));
    assert!(html.contains(r#""defaultOpenAllTags":true"#));
}

#[tokio::test]
async fn normalizes_a_trailing_slash_and_escapes_the_configuration() {
    let router = ruse_openapi::scalar::Docs::new("/docs/", "/openapi.json?x=</script>").router();

    let html = TestRequest::get(&router, "/docs")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .text();
    assert!(html.contains(r#""url":"/openapi.json?x=<\/script>""#));
}

#[tokio::test]
async fn the_root_path_serves_the_page() {
    let router = ruse_openapi::scalar::docs("/", "/openapi.json");

    let html = TestRequest::get(&router, "/")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("cache-control", "no-cache")
        .text();
    assert!(html.contains("/openapi.json"));
    assert!(html.contains("Scalar.createApiReference('#app', "));
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
#[tokio::test]
async fn the_root_path_serves_the_bundled_script() {
    let router = ruse_openapi::scalar::docs("/", "/openapi.json");

    let response = TestRequest::get(&router, "/scalar.js")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("cache-control", "public, max-age=31536000, immutable");
    assert!(response.body.starts_with(b"(function(){try{"));
}

// Regression: the docs endpoints' operation ids used to be built with
// `format!` and leaked. The docs path is now the endpoints' namespace, so the
// ids stay `"{docs}.{id}"` and two docs routers can share a document.
#[test]
fn several_docs_routers_can_share_a_router() {
    let router = ruse_openapi::scalar::docs("/docs", "/openapi.json")
        .merge(ruse_openapi::scalar::docs("/reference", "/openapi.json"));
    router.validate().unwrap();
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    assert_eq!(spec.as_value()["paths"], serde_json::json!({}));

    let ids: Vec<_> = router
        .endpoints()
        .iter()
        .map(|endpoint| endpoint.operation_id().into_owned())
        .collect();
    let docs = ruse_openapi::scalar::docs("/docs", "/openapi.json");
    let per_router = docs.endpoints().len();
    assert_eq!(ids.len(), 2 * per_router);
    assert_eq!(ids[0], "/docs.ruseScalarDocs");
    assert_eq!(ids[per_router], "/reference.ruseScalarDocs");
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len());
}

#[cfg(all(feature = "scalar-bundled", not(feature = "scalar-cdn")))]
#[test]
fn the_bundled_operation_ids_are_namespaced_by_the_docs_path() {
    let router = ruse_openapi::scalar::docs("/docs/", "/openapi.json");
    let ids: Vec<_> = router
        .endpoints()
        .iter()
        .map(|endpoint| endpoint.operation_id().into_owned())
        .collect();
    assert_eq!(ids, ["/docs.ruseScalarDocs", "/docs.ruseScalarBundle"]);
    assert!(
        router
            .endpoints()
            .iter()
            .all(|endpoint| endpoint.id_namespace() == Some("/docs"))
    );
}

#[tokio::test]
async fn the_docs_endpoints_are_left_out_of_the_spec() {
    let router = ruse_openapi::scalar::docs("/docs", "/openapi.json");
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    assert_eq!(spec.as_value()["paths"], serde_json::json!({}));
}

#[test]
#[should_panic(expected = "must not contain path parameters")]
fn a_docs_path_with_a_path_parameter_is_rejected() {
    let _ = ruse_openapi::scalar::Docs::new("/docs/:version", "/openapi.json");
}

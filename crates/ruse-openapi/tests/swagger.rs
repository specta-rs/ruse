//! The Swagger UI router driven through the core router.
#![cfg(any(feature = "swagger-bundled", feature = "swagger-cdn"))]

use http::{HeaderMap, Request as HttpRequest, StatusCode};

async fn send(router: &ruse::Router, uri: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    send_with_headers(router, uri, &[]).await
}

async fn send_with_headers(
    router: &ruse::Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut request = HttpRequest::builder().uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(ruse::Body::empty()).unwrap();
    let (parts, body) = router.handle(request).await.into_parts();
    (
        parts.status,
        parts.headers,
        body.collect().await.unwrap().to_vec(),
    )
}

#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
#[tokio::test]
async fn serves_the_page_and_the_bundled_assets() {
    let router = ruse_openapi::swagger::Docs::new("/docs", "/openapi.json")
        .title("Basic <API>")
        .theme("monokai")
        .router();

    let (status, headers, body) = send(&router, "/docs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").unwrap(),
        "text/html; charset=utf-8"
    );
    assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("<title>Basic &lt;API&gt;</title>"));
    assert!(html.contains("/docs/swagger-ui.css?v="));
    assert!(html.contains("/docs/swagger-ui.js?v="));
    assert!(html.contains(r#""url":"/openapi.json""#));
    assert!(html.contains(r##""dom_id":"#swagger-ui""##));
    assert!(html.contains(r#"{"theme":"monokai"}"#));
    assert!(html.contains("SwaggerUIBundle("));
    assert!(!html.contains("cdn.jsdelivr.net"));

    let (status, headers, body) = send(&router, "/docs/swagger-ui.css").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").unwrap(),
        "text/css; charset=utf-8"
    );
    assert_eq!(
        headers.get("cache-control").unwrap(),
        "public, max-age=31536000, immutable"
    );
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers.get("vary").unwrap(), "accept-encoding");
    let compressed = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/swagger/swagger-ui.css.br"
    ))
    .unwrap();
    let expected = ruse_static::precompressed::Precompressed::new(compressed.clone().leak())
        .decompressed()
        .unwrap();
    assert_eq!(body, expected);
    let (status, headers, body) = send_with_headers(
        &router,
        "/docs/swagger-ui.css",
        &[("accept-encoding", "br")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-encoding").unwrap(), "br");
    assert_eq!(body, compressed);

    let (status, headers, body) = send(&router, "/docs/swagger-ui.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").unwrap(),
        "application/javascript; charset=utf-8"
    );
    assert_eq!(
        headers.get("cache-control").unwrap(),
        "public, max-age=31536000, immutable"
    );
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers.get("vary").unwrap(), "accept-encoding");
    let compressed = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/swagger/swagger-ui-bundle.js.br"
    ))
    .unwrap();
    let expected = ruse_static::precompressed::Precompressed::new(compressed.clone().leak())
        .decompressed()
        .unwrap();
    assert_eq!(body, expected);
    let (status, headers, body) =
        send_with_headers(&router, "/docs/swagger-ui.js", &[("accept-encoding", "br")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-encoding").unwrap(), "br");
    assert_eq!(body, compressed);
}

#[tokio::test]
async fn the_page_revalidates_with_etag() {
    let router = ruse_openapi::swagger::docs("/docs", "/openapi.json");

    let (status, headers, body) = send(&router, "/docs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
    let etag = headers
        .get("etag")
        .expect("the page carries an ETag")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    assert_ne!(body.as_slice(), b"");

    for value in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"stale\", W/{etag}"),
        String::from("*"),
    ] {
        let (status, headers, body) =
            send_with_headers(&router, "/docs", &[("if-none-match", value.as_str())]).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "{value}");
        assert!(body.is_empty(), "{value}");
        assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
        assert_eq!(headers.get("etag").unwrap(), etag.as_str());
    }

    let (status, _, body) =
        send_with_headers(&router, "/docs", &[("if-none-match", "\"stale\"")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(body.as_slice(), b"");
}

#[tokio::test]
async fn custom_configuration_is_injected_and_overrides_defaults() {
    let router = ruse_openapi::swagger::Docs::new("/docs", "/openapi.json")
        .theme("monokai")
        .configuration(serde_json::json!({
            "url": "/custom.json",
            "dom_id": "#custom",
            "syntaxHighlight": {"theme": "agate"},
            "docExpansion": "none",
        }))
        .router();

    let (status, _, body) = send(&router, "/docs").await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains(r#""url":"/custom.json""#));
    assert!(html.contains(r##""dom_id":"#custom""##));
    assert!(html.contains(r#"{"theme":"agate"}"#));
    assert!(!html.contains("monokai"));
    assert!(html.contains(r#""docExpansion":"none""#));
}

#[tokio::test]
async fn normalizes_a_trailing_slash_and_escapes_the_configuration() {
    let router = ruse_openapi::swagger::Docs::new("/docs/", "/openapi.json?x=</script>").router();

    let (status, _, body) = send(&router, "/docs").await;
    assert_eq!(status, StatusCode::OK);
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains(r#""url":"/openapi.json?x=<\/script>""#));
}

#[tokio::test]
async fn the_root_path_serves_the_page() {
    let router = ruse_openapi::swagger::docs("/", "/openapi.json");

    let (status, headers, body) = send(&router, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("/openapi.json"));
    assert!(html.contains("SwaggerUIBundle("));
}

#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
#[tokio::test]
async fn the_root_path_serves_the_bundled_assets() {
    let router = ruse_openapi::swagger::docs("/", "/openapi.json");

    for asset in ["/swagger-ui.css", "/swagger-ui.js"] {
        let (status, headers, _) = send(&router, asset).await;
        assert_eq!(status, StatusCode::OK, "{asset}");
        assert_eq!(
            headers.get("cache-control").unwrap(),
            "public, max-age=31536000, immutable"
        );
    }
}

// Regression: the docs endpoints' operation ids used to be built with
// `format!` and leaked. The docs path is now the endpoints' namespace, so the
// ids stay `"{docs}.{id}"` and two docs routers can share a document.
#[test]
fn several_docs_routers_can_share_a_router() {
    let router = ruse_openapi::swagger::docs("/docs", "/openapi.json")
        .merge(ruse_openapi::swagger::docs("/reference", "/openapi.json"));
    router.validate().unwrap();
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    assert_eq!(spec.as_value()["paths"], serde_json::json!({}));

    let ids: Vec<_> = router
        .endpoints()
        .iter()
        .map(|endpoint| endpoint.operation_id().into_owned())
        .collect();
    let docs = ruse_openapi::swagger::docs("/docs", "/openapi.json");
    let per_router = docs.endpoints().len();
    assert_eq!(ids.len(), 2 * per_router);
    assert_eq!(ids[0], "/docs.ruseSwaggerDocs");
    assert_eq!(ids[per_router], "/reference.ruseSwaggerDocs");
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len());
}

#[cfg(all(feature = "swagger-bundled", not(feature = "swagger-cdn")))]
#[test]
fn the_bundled_operation_ids_are_namespaced_by_the_docs_path() {
    let router = ruse_openapi::swagger::docs("/docs/", "/openapi.json");
    let ids: Vec<_> = router
        .endpoints()
        .iter()
        .map(|endpoint| endpoint.operation_id().into_owned())
        .collect();
    assert_eq!(
        ids,
        [
            "/docs.ruseSwaggerDocs",
            "/docs.ruseSwaggerStyles",
            "/docs.ruseSwaggerBundle"
        ]
    );
    assert!(
        router
            .endpoints()
            .iter()
            .all(|endpoint| endpoint.id_namespace() == Some("/docs"))
    );
}

#[tokio::test]
async fn the_docs_endpoints_are_left_out_of_the_spec() {
    let router = ruse_openapi::swagger::docs("/docs", "/openapi.json");
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    assert_eq!(spec.as_value()["paths"], serde_json::json!({}));
}

#[cfg(feature = "swagger-cdn")]
#[tokio::test]
async fn serves_the_page_with_the_cdn_assets() {
    let router = ruse_openapi::swagger::docs("/docs", "/openapi.json");
    let (status, headers, body) = send(&router, "/docs").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("cache-control").unwrap(), "no-cache");
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("cdn.jsdelivr.net/npm/swagger-ui-dist@"));
    assert!(html.contains("/swagger-ui-bundle.js"));
    assert!(html.contains("/swagger-ui.css"));
    assert_eq!(html.matches("integrity=\"sha384-").count(), 2);
    assert!(html.contains(r#"crossorigin="anonymous""#));

    for asset in ["/docs/swagger-ui.js", "/docs/swagger-ui.css"] {
        let (status, _, _) = send(&router, asset).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[test]
#[should_panic(expected = "must not contain path parameters")]
fn a_docs_path_with_a_path_parameter_is_rejected() {
    let _ = ruse_openapi::swagger::Docs::new("/docs/:version", "/openapi.json");
}

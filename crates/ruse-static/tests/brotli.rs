//! Serving Brotli-compressed embedded files.
#![cfg(feature = "brotli")]

use http::{Method, Request, StatusCode};
use ruse::{Body, Router};
use ruse_static::{BrotliFile, EmbeddedFile, StaticAssets};

/// Builds a site with `index.html` as a plain file and `app.js` as a Brotli file.
fn brotli_site(script: &'static str) -> (StaticAssets, Vec<u8>) {
    let mut compressed = Vec::new();
    brotli::BrotliCompress(
        &mut script.as_bytes(),
        &mut compressed,
        &brotli::enc::BrotliEncoderParams::default(),
    )
    .unwrap();
    let files: &'static [EmbeddedFile] = Box::leak(Box::new([EmbeddedFile {
        path: "index.html",
        bytes: b"<html>app</html>",
    }]));
    let brotli: &'static [BrotliFile] = Box::leak(Box::new([BrotliFile {
        path: "assets/app.js",
        bytes: compressed.clone().leak(),
        etag: String::leak(ruse_static::etag(script.as_bytes())),
        len: script.len() as u64,
    }]));
    (
        StaticAssets::embedded_with_brotli(files, brotli),
        compressed,
    )
}

fn brotli_request(method: Method, path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn brotli_files_are_sent_compressed_or_decompressed() {
    let script = "console.log('hello from a compressed file');\n";
    let (site, compressed) = brotli_site(script);
    let router = site.attach(Router::new());
    let plain_etag = ruse_static::etag(script.as_bytes());
    let brotli_etag = format!("{}-br\"", plain_etag.strip_suffix('"').unwrap());

    let response = router
        .handle(brotli_request(
            Method::GET,
            "/assets/app.js",
            &[("accept-encoding", "gzip, br")],
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-encoding"], "br");
    assert_eq!(response.headers()["vary"], "accept-encoding");
    assert_eq!(response.headers()["etag"], brotli_etag.as_str());
    assert_eq!(
        response.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        &response.into_body().collect().await.unwrap()[..],
        &compressed[..]
    );

    for accept in [
        None,
        Some("gzip"),
        Some("br;q=0"),
        Some("br;q=0.5, identity"),
    ] {
        let headers: Vec<_> = accept
            .map(|value| ("accept-encoding", value))
            .into_iter()
            .collect();
        let response = router
            .handle(brotli_request(Method::GET, "/assets/app.js", &headers))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{accept:?}");
        assert!(
            response.headers().get("content-encoding").is_none(),
            "{accept:?}"
        );
        assert_eq!(response.headers()["vary"], "accept-encoding");
        assert_eq!(response.headers()["etag"], plain_etag.as_str());
        assert_eq!(
            &response.into_body().collect().await.unwrap()[..],
            script.as_bytes()
        );
    }

    // Plain files are untouched.
    let response = router
        .handle(brotli_request(
            Method::GET,
            "/",
            &[("accept-encoding", "br")],
        ))
        .await;
    assert!(response.headers().get("content-encoding").is_none());
    assert!(response.headers().get("vary").is_none());
}

#[tokio::test]
async fn brotli_files_revalidate_per_representation() {
    let script = "console.log('revalidate me');\n";
    let (site, _) = brotli_site(script);
    let plain_etag = ruse_static::etag(script.as_bytes());
    let brotli_etag = format!("{}-br\"", plain_etag.strip_suffix('"').unwrap());

    let br = [
        ("accept-encoding", "br"),
        ("if-none-match", brotli_etag.as_str()),
    ];
    let response = site.serve(&brotli_request(Method::GET, "/assets/app.js", &br));
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()["etag"], brotli_etag.as_str());
    assert_eq!(response.headers()["vary"], "accept-encoding");
    assert!(
        response
            .extensions()
            .get::<ruse::NotModifiedContentType>()
            .is_none()
    );

    let plain = [("if-none-match", plain_etag.as_str())];
    let response = site.serve(&brotli_request(Method::GET, "/assets/app.js", &plain));
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()["etag"], plain_etag.as_str());
    assert_eq!(response.headers()["vary"], "accept-encoding");

    // A tag only matches the representation the request selects.
    let crossed = [
        ("accept-encoding", "br"),
        ("if-none-match", plain_etag.as_str()),
    ];
    let response = site.serve(&brotli_request(Method::GET, "/assets/app.js", &crossed));
    assert_eq!(response.status(), StatusCode::OK);
    let crossed = [("if-none-match", brotli_etag.as_str())];
    let response = site.serve(&brotli_request(Method::GET, "/assets/app.js", &crossed));
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn brotli_head_responses_carry_the_representation_length() {
    let script = "console.log('head');\n";
    let (site, compressed) = brotli_site(script);
    let router = site.attach(Router::new());

    let response = router
        .handle(brotli_request(
            Method::HEAD,
            "/assets/app.js",
            &[("accept-encoding", "br")],
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-encoding"], "br");
    assert_eq!(
        response.headers()["content-length"],
        compressed.len().to_string().as_str()
    );

    let response = router
        .handle(brotli_request(Method::HEAD, "/assets/app.js", &[]))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-length"],
        script.len().to_string().as_str()
    );
}

#[tokio::test]
async fn compression_passes_brotli_files_through() {
    let script: &'static str = String::leak("console.log('compress me');\n".repeat(100));
    let (site, compressed) = brotli_site(script);
    let router = site.attach(Router::new()).layer(ruse::Compression::new());

    let response = router
        .handle(brotli_request(
            Method::GET,
            "/assets/app.js",
            &[("accept-encoding", "br")],
        ))
        .await;
    assert_eq!(response.headers()["content-encoding"], "br");
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    assert!(etag.starts_with('"'), "{etag}");
    assert_eq!(response.headers().get_all("vary").iter().count(), 1);
    assert_eq!(
        &response.into_body().collect().await.unwrap()[..],
        &compressed[..]
    );

    // The 304 keeps the same strong tag as the 200.
    let response = router
        .handle(brotli_request(
            Method::GET,
            "/assets/app.js",
            &[("accept-encoding", "br"), ("if-none-match", etag.as_str())],
        ))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()["etag"], etag.as_str());

    // A gzip-only client gets the decompressed file encoded by the layer.
    let response = router
        .handle(brotli_request(
            Method::GET,
            "/assets/app.js",
            &[("accept-encoding", "gzip")],
        ))
        .await;
    assert_eq!(response.headers()["content-encoding"], "gzip");
    assert_eq!(response.headers().get_all("vary").iter().count(), 1);
}

#[tokio::test]
async fn an_invalid_brotli_file_is_a_server_error() {
    static BROTLI: &[BrotliFile] = &[BrotliFile {
        path: "broken.js",
        bytes: b"not brotli at all",
        etag: "\"broken\"",
        len: 4,
    }];
    let site = StaticAssets::embedded_with_brotli(&[], BROTLI);

    let response = site.serve(&brotli_request(Method::GET, "/broken.js", &[]));
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    // Clients that accept Brotli get the bytes as they are.
    let response = site.serve(&brotli_request(
        Method::GET,
        "/broken.js",
        &[("accept-encoding", "br")],
    ));
    assert_eq!(response.status(), StatusCode::OK);
}

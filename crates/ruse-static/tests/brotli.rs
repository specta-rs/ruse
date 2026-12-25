//! Serving Brotli-compressed embedded files.
#![cfg(feature = "brotli")]

use http::StatusCode;
use ruse::{Router, test::TestRequest};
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

#[tokio::test]
async fn brotli_files_are_sent_compressed_or_decompressed() {
    let script = "console.log('hello from a compressed file');\n";
    let (site, compressed) = brotli_site(script);
    let router = site.attach(Router::new());
    let plain_etag = ruse_static::etag(script.as_bytes());
    let brotli_etag = format!("{}-br\"", plain_etag.strip_suffix('"').unwrap());

    let response = TestRequest::get(&router, "/assets/app.js")
        .header("accept-encoding", "gzip, br")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-encoding", "br")
        .assert_header("vary", "accept-encoding")
        .assert_header("etag", &brotli_etag)
        .assert_header("content-type", "text/javascript; charset=utf-8");
    assert_eq!(&response.body[..], &compressed[..]);

    for accept in [
        None,
        Some("gzip"),
        Some("br;q=0"),
        Some("br;q=0.5, identity"),
    ] {
        let mut request = TestRequest::get(&router, "/assets/app.js");
        if let Some(value) = accept {
            request = request.header("accept-encoding", value);
        }
        let response = request.send().await;
        assert_eq!(response.status, StatusCode::OK, "{accept:?}");
        assert!(
            response.headers.get("content-encoding").is_none(),
            "{accept:?}"
        );
        let response = response
            .assert_header("vary", "accept-encoding")
            .assert_header("etag", &plain_etag);
        assert_eq!(&response.body[..], script.as_bytes());
    }

    // Plain files are untouched.
    TestRequest::get(&router, "/")
        .header("accept-encoding", "br")
        .send()
        .await
        .assert_no_header("content-encoding")
        .assert_no_header("vary");
}

#[tokio::test]
async fn brotli_files_revalidate_per_representation() {
    let script = "console.log('revalidate me');\n";
    let (site, _) = brotli_site(script);
    let plain_etag = ruse_static::etag(script.as_bytes());
    let brotli_etag = format!("{}-br\"", plain_etag.strip_suffix('"').unwrap());

    let response = TestRequest::get(&site, "/assets/app.js")
        .header("accept-encoding", "br")
        .header("if-none-match", &brotli_etag)
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED)
        .assert_header("etag", &brotli_etag)
        .assert_header("vary", "accept-encoding");
    assert!(
        response
            .extension::<ruse::NotModifiedContentType>()
            .is_none()
    );

    TestRequest::get(&site, "/assets/app.js")
        .header("if-none-match", &plain_etag)
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED)
        .assert_header("etag", &plain_etag)
        .assert_header("vary", "accept-encoding");

    // A tag only matches the representation the request selects.
    TestRequest::get(&site, "/assets/app.js")
        .header("accept-encoding", "br")
        .header("if-none-match", &plain_etag)
        .send()
        .await
        .assert_status(StatusCode::OK);
    TestRequest::get(&site, "/assets/app.js")
        .header("if-none-match", &brotli_etag)
        .send()
        .await
        .assert_status(StatusCode::OK);
}

#[tokio::test]
async fn brotli_head_responses_carry_the_representation_length() {
    let script = "console.log('head');\n";
    let (site, compressed) = brotli_site(script);
    let router = site.attach(Router::new());

    TestRequest::head(&router, "/assets/app.js")
        .header("accept-encoding", "br")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-encoding", "br")
        .assert_header("content-length", &compressed.len().to_string());

    TestRequest::head(&router, "/assets/app.js")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-length", &script.len().to_string());
}

#[tokio::test]
async fn compression_passes_brotli_files_through() {
    let script: &'static str = String::leak("console.log('compress me');\n".repeat(100));
    let (site, compressed) = brotli_site(script);
    let router = site.attach(Router::new()).layer(ruse::Compression::new());

    let response = TestRequest::get(&router, "/assets/app.js")
        .header("accept-encoding", "br")
        .send()
        .await
        .assert_header("content-encoding", "br");
    let etag = response.header("etag").unwrap().to_owned();
    assert!(etag.starts_with('"'), "{etag}");
    assert_eq!(response.headers.get_all("vary").iter().count(), 1);
    assert_eq!(&response.body[..], &compressed[..]);

    // The 304 keeps the same strong tag as the 200.
    TestRequest::get(&router, "/assets/app.js")
        .header("accept-encoding", "br")
        .header("if-none-match", &etag)
        .send()
        .await
        .assert_status(StatusCode::NOT_MODIFIED)
        .assert_header("etag", &etag);

    // A gzip-only client gets the decompressed file encoded by the layer.
    let response = TestRequest::get(&router, "/assets/app.js")
        .header("accept-encoding", "gzip")
        .send()
        .await
        .assert_header("content-encoding", "gzip");
    assert_eq!(response.headers.get_all("vary").iter().count(), 1);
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

    TestRequest::get(&site, "/broken.js")
        .send()
        .await
        .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    // Clients that accept Brotli get the bytes as they are.
    TestRequest::get(&site, "/broken.js")
        .header("accept-encoding", "br")
        .send()
        .await
        .assert_status(StatusCode::OK);
}

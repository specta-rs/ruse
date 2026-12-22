//! Response compression negotiation, headers and pass-through cases.
#![cfg(feature = "compression")]

use std::io::Read;

use flate2::read::GzDecoder;
use futures_util::stream;
use http::{Request as HttpRequest, Response as HttpResponse, header};
use ruse::{Body, Compression, Endpoint, Errors, Input, Responses, Router};

fn router(min_size: usize) -> Router {
    let large_json = format!(r#"{{"data":"{}"}}"#, "hello world ".repeat(200));
    let large_text = "hello world ".repeat(200);
    Router::new()
        .with(Endpoint::<Input>::get("json", "/json").handle({
            let large_json = large_json.clone();
            move |_| {
                let large_json = large_json.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::ETAG, r#""abc""#)
                            .header("content-digest", "sha-256=:abc:")
                            .header("repr-digest", "sha-256=:abc:")
                            .header("digest", "sha-256=abc")
                            .body(Body::from(large_json))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(Endpoint::<Input>::get("text", "/text").handle({
            let large_text = large_text.clone();
            move |_| {
                let large_text = large_text.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                            .body(Body::from(large_text))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(Endpoint::<Input>::get("png", "/png").handle({
            let large_text = large_text.clone();
            move |_| {
                let large_text = large_text.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "image/png")
                            .body(Body::from(large_text))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(
            Endpoint::<Input>::get("stream", "/stream").handle(|_| async {
                let chunks = stream::iter([Ok::<_, std::io::Error>("hello world ".repeat(200))]);
                Ok::<_, Errors<()>>(Responses::raw(
                    HttpResponse::builder()
                        .header(header::CONTENT_TYPE, "text/plain")
                        .body(Body::from_stream(chunks))
                        .unwrap(),
                ))
            }),
        )
        .with(Endpoint::<Input>::get("small", "/small").handle(|_| async {
            Ok::<_, Errors<()>>(Responses::raw(
                HttpResponse::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"ok":true}"#))
                    .unwrap(),
            ))
        }))
        .with(Endpoint::<Input>::get("encoded", "/encoded").handle({
            let large_json = large_json.clone();
            move |_| {
                let large_json = large_json.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::CONTENT_ENCODING, "gzip")
                            .body(Body::from(large_json))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(
            Endpoint::<Input>::get("no-transform", "/no-transform").handle({
                let large_json = large_json.clone();
                move |_| {
                    let large_json = large_json.clone();
                    async move {
                        Ok::<_, Errors<()>>(Responses::raw(
                            HttpResponse::builder()
                                .header(header::CONTENT_TYPE, "application/json")
                                .header(header::CACHE_CONTROL, "public, no-transform")
                                .body(Body::from(large_json))
                                .unwrap(),
                        ))
                    }
                }
            }),
        )
        .layer(Compression::new().min_size(min_size))
}

async fn send(
    router: &Router,
    path: &str,
    accept_encoding: Option<&str>,
    range: bool,
) -> HttpResponse<Body> {
    let mut builder = HttpRequest::get(path);
    if let Some(value) = accept_encoding {
        builder = builder.header(header::ACCEPT_ENCODING, value);
    }
    if range {
        builder = builder.header(header::RANGE, "bytes=0-10");
    }
    router.handle(builder.body(Body::empty()).unwrap()).await
}

async fn bytes(response: HttpResponse<Body>) -> Vec<u8> {
    response.into_body().collect().await.unwrap().to_vec()
}

#[tokio::test]
async fn prefers_brotli_and_weakens_the_etag() {
    let router = router(0);
    let response = send(&router, "/json", Some("gzip, br"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");
    assert_eq!(response.headers()[header::ETAG], r#"W/"abc""#);
    for name in ["content-digest", "repr-digest", "digest"] {
        assert!(!response.headers().contains_key(name));
    }
    assert!(
        response.headers()[header::VARY]
            .to_str()
            .unwrap()
            .contains("Accept-Encoding")
    );
    let original = format!(r#"{{"data":"{}"}}"#, "hello world ".repeat(200));
    let length = response.headers()[header::CONTENT_LENGTH]
        .to_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let compressed = bytes(response).await;
    assert_eq!(compressed.len(), length);
    assert!(compressed.len() < original.len());
    let mut decoded = String::new();
    brotli::Decompressor::new(compressed.as_slice(), 4096)
        .read_to_string(&mut decoded)
        .unwrap();
    assert_eq!(decoded, original);
}

#[tokio::test]
async fn uses_gzip_when_brotli_is_not_accepted() {
    let router = router(0);
    let response = send(&router, "/text", Some("gzip"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    let compressed = bytes(response).await;
    let mut decoded = String::new();
    GzDecoder::new(compressed.as_slice())
        .read_to_string(&mut decoded)
        .unwrap();
    assert_eq!(decoded, "hello world ".repeat(200));
}

#[tokio::test]
async fn ignores_malformed_q_values() {
    let router = router(0);
    let response = send(&router, "/json", Some("gzip;q=0.1, br;q=nope"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");
}

#[tokio::test]
async fn leaves_identity_and_disallowed_encodings_alone() {
    let router = router(0);
    for accept in [None, Some("gzip;q=0, br;q=0"), Some("deflate")] {
        let response = send(&router, "/json", accept, false).await;
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
        for name in ["content-digest", "repr-digest", "digest"] {
            assert!(response.headers().contains_key(name));
        }
        assert!(
            String::from_utf8(bytes(response).await)
                .unwrap()
                .starts_with(r#"{"data":"#)
        );
    }
}

#[tokio::test]
async fn skips_small_streamed_incompressible_encoded_and_range_responses() {
    let small = router(1024);
    let response = send(&small, "/small", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));

    let router = router(0);
    let response = send(&router, "/stream", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(
        bytes(response).await.len(),
        "hello world ".repeat(200).len()
    );

    let response = send(&router, "/png", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));

    let response = send(&router, "/no-transform", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));

    let response = send(&router, "/encoded", Some("br"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");

    let response = send(&router, "/json", Some("br"), true).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
}

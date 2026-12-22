//! Response compression negotiation, headers and pass-through cases.
#![cfg(feature = "compression")]

use std::io::Read;

use flate2::read::GzDecoder;
use futures_util::stream;
use http::{Request as HttpRequest, Response as HttpResponse, header};
use ruse::{Body, Compression, Endpoint, Errors, Input, Responses, Router, StatusCode};

#[allow(clippy::too_many_lines)]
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
                        .header(header::ETAG, r#""abc""#)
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
            Endpoint::<Input>::get("not-modified", "/not-modified").handle(|_| async {
                Ok::<_, Errors<()>>(Responses::raw(
                    HttpResponse::builder()
                        .status(StatusCode::NOT_MODIFIED)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ETAG, r#""abc""#)
                        .header("digest", "sha-256=abc")
                        .body(Body::empty())
                        .unwrap(),
                ))
            }),
        )
        .with(
            Endpoint::<Input>::get("not-modified-no-type", "/not-modified-no-type").handle(
                |_| async {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .status(StatusCode::NOT_MODIFIED)
                            .header(header::ETAG, r#""abc""#)
                            .header("digest", "sha-256=abc")
                            .body(Body::empty())
                            .unwrap(),
                    ))
                },
            ),
        )
        .with(Endpoint::<Input>::get("partial", "/partial").handle({
            let large_text = large_text.clone();
            move |_| {
                let large_text = large_text.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_TYPE, "text/plain")
                            .header(header::CONTENT_RANGE, "bytes 0-10/100")
                            .header(header::ETAG, r#""abc""#)
                            .body(Body::from(large_text))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(Endpoint::<Input>::get("vary", "/vary").handle({
            let large_text = large_text.clone();
            move |_| {
                let large_text = large_text.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "text/plain")
                            .header(header::VARY, "Accept-Language")
                            .header(header::ETAG, r#"W/"abc""#)
                            .body(Body::from(large_text))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(Endpoint::<Input>::get("deflate", "/deflate").handle({
            let large_text = large_text.clone();
            move |_| {
                let large_text = large_text.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(header::CONTENT_ENCODING, "deflate")
                            .body(Body::from(large_text))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(
            Endpoint::<Input>::get("multi-encoded", "/multi-encoded").handle(|_| async {
                let mut response = HttpResponse::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"ok":true}"#))
                    .unwrap();
                response.headers_mut().append(
                    header::CONTENT_ENCODING,
                    http::HeaderValue::from_static("gzip"),
                );
                response.headers_mut().append(
                    header::CONTENT_ENCODING,
                    http::HeaderValue::from_static("br"),
                );
                Ok::<_, Errors<()>>(Responses::raw(response))
            }),
        )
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
        .with(Endpoint::<Input>::get("empty", "/empty").handle(|_| async {
            Ok::<_, Errors<()>>(Responses::raw(
                HttpResponse::builder()
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::empty())
                    .unwrap(),
            ))
        }))
        .layer(Compression::new().min_size(min_size))
}

async fn send_headers(
    router: &Router,
    path: &str,
    method: http::Method,
    headers: &[(header::HeaderName, &str)],
) -> HttpResponse<Body> {
    let mut builder = HttpRequest::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(name, *value);
    }
    router.handle(builder.body(Body::empty()).unwrap()).await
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
async fn treats_a_malformed_accept_encoding_as_absent() {
    let router = router(0);
    for accept in [
        "gzip;q=0.1, br;q=nope",
        "br;q=.5",
        "br;q=1.01",
        "br;q=1.5",
        "br;q=2",
        "br;q=-1",
        "br;q=0.5000",
        "br;q=1e-1",
        "br;q=00.5",
        "br;q= 0.5",
        "br;q=inf",
        "br;level=1",
        "br;q=0.5;q=0.6",
        "gzip, b@r",
        "gzip, ;q=1",
    ] {
        let response = send(&router, "/json", Some(accept), false).await;
        assert_eq!(response.status(), StatusCode::OK, "{accept}");
        assert!(
            !response.headers().contains_key(header::CONTENT_ENCODING),
            "{accept}"
        );
        assert_eq!(response.headers()[header::ETAG], r#""abc""#, "{accept}");
    }

    // A malformed header can't refuse identity, so it never causes a 406.
    for accept in ["gzip, identity;q=0x", "identity;q=0, br;q=nope"] {
        let response = send(&router, "/png", Some(accept), false).await;
        assert_eq!(response.status(), StatusCode::OK, "{accept}");
    }
}

#[tokio::test]
async fn parses_well_formed_weights_and_whitespace() {
    let router = router(0);
    for (accept, expected) in [
        ("gzip;q=0.999, br;q=0.998", "gzip"),
        ("gzip;q=1.000, br;q=0.5", "gzip"),
        ("gzip;q=0., br;q=1.", "br"),
        ("gzip ; q=0.8 ,\tbr\t;\tQ=0.9", "br"),
        ("GZIP;q=1, BR;q=0.1", "gzip"),
        ("gzip;q=0.5, , br;q=0.1", "gzip"),
        ("br;q=1, br;q=0, gzip;q=0.5", "gzip"),
    ] {
        let response = send(&router, "/json", Some(accept), false).await;
        assert_eq!(
            response.headers()[header::CONTENT_ENCODING],
            expected,
            "{accept}"
        );
    }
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
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");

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

#[tokio::test]
async fn weakens_validators_when_encoding_is_negotiated_even_if_not_encoded() {
    let tiny = router(usize::MAX);
    let response = send(&tiny, "/json", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
    assert_eq!(response.headers()[header::ETAG], r#"W/"abc""#);
    for name in ["content-digest", "repr-digest", "digest"] {
        assert!(!response.headers().contains_key(name));
    }

    let streaming = router(0);
    let response = send(&streaming, "/stream", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(response.headers()[header::ETAG], r#"W/"abc""#);

    let response = send(&tiny, "/json", None, false).await;
    assert_eq!(response.headers()[header::ETAG], r#""abc""#);
    for name in ["content-digest", "repr-digest", "digest"] {
        assert!(response.headers().contains_key(name));
    }
}

#[tokio::test]
async fn not_modified_keeps_vary_and_weak_etag_consistent() {
    let router = router(0);
    let response = send_headers(
        &router,
        "/not-modified",
        http::Method::GET,
        &[
            (header::ACCEPT_ENCODING, "br"),
            (header::IF_NONE_MATCH, r#"W/"abc""#),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::ETAG], r#"W/"abc""#);
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");

    for value in [r#""abc""#, "*"] {
        let response = send_headers(
            &router,
            "/not-modified",
            http::Method::GET,
            &[
                (header::ACCEPT_ENCODING, "br"),
                (header::IF_NONE_MATCH, value),
            ],
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers()[header::ETAG], r#"W/"abc""#);
        assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
        assert!(!response.headers().contains_key("digest"));
    }

    let response = send_headers(
        &router,
        "/not-modified",
        http::Method::GET,
        &[(header::IF_NONE_MATCH, r#""abc""#)],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::ETAG], r#""abc""#);
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
    assert_eq!(response.headers()["digest"], "sha-256=abc");

    let response = send_headers(
        &router,
        "/not-modified",
        http::Method::GET,
        &[
            (header::ACCEPT_ENCODING, "br"),
            (header::IF_NONE_MATCH, r#"W/"abc""#),
            (header::RANGE, "bytes=0-10"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");

    let response = send_headers(
        &router,
        "/not-modified-no-type",
        http::Method::GET,
        &[
            (header::ACCEPT_ENCODING, "br"),
            (header::IF_NONE_MATCH, r#"W/"abc""#),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(response.headers()[header::ETAG], r#""abc""#);
    assert_eq!(response.headers()["digest"], "sha-256=abc");
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
}

#[tokio::test]
async fn head_reports_the_compressed_headers_without_a_body() {
    let router = router(0);
    let response = send_headers(
        &router,
        "/json",
        http::Method::HEAD,
        &[(header::ACCEPT_ENCODING, "br")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");
    let length = response.headers()[header::CONTENT_LENGTH]
        .to_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(length > 0);
    assert_eq!(bytes(response).await.len(), 0);
}

#[tokio::test]
async fn skips_no_transform_requests_partial_responses_and_merges_vary() {
    let router = router(0);
    let response = send_headers(
        &router,
        "/json",
        http::Method::GET,
        &[
            (header::ACCEPT_ENCODING, "br"),
            (header::CACHE_CONTROL, "no-transform"),
        ],
    )
    .await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(response.headers()[header::ETAG], r#""abc""#);

    let response = send(&router, "/partial", Some("br"), false).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");

    let response = send(&router, "/vary", Some("br"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");
    let vary: Vec<&str> = response
        .headers()
        .get_all(header::VARY)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect();
    assert!(vary.iter().any(|value| value.contains("Accept-Language")));
    assert!(vary.iter().any(|value| value.contains("Accept-Encoding")));
    assert_eq!(response.headers()[header::ETAG], r#"W/"abc""#);
}

#[tokio::test]
async fn negotiates_quality_identity_and_min_size_boundaries() {
    let any_size = router(0);
    let response = send(
        &any_size,
        "/json",
        Some("br;q=0.5, gzip;q=0.9, identity;q=0.1"),
        false,
    )
    .await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");

    let response = send(&any_size, "/json", Some("identity;q=1, gzip;q=0.5"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));

    let response = send(&any_size, "/json", Some("gzip;q=0.5"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");

    let response = send(&any_size, "/json", Some("br;q=0.9, gzip;q=0.8"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");

    let response = send(&any_size, "/json", Some("*"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");

    let response = send(&any_size, "/json", Some("identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
    assert_eq!(response.headers()[header::VARY], "Accept-Encoding");

    let response = send(&any_size, "/png", Some("gzip, identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);

    let response = send(&any_size, "/json", Some("gzip, identity;q=0"), true).await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);

    let response = send(&any_size, "/encoded", Some("br, identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);

    let response = send(&any_size, "/encoded", Some("gzip, identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");

    let response = send(
        &any_size,
        "/deflate",
        Some("gzip, deflate, identity;q=0"),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "deflate");

    let response = send(
        &any_size,
        "/deflate",
        Some("deflate;q=0, *;q=1, identity;q=0"),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);

    let response = send(
        &any_size,
        "/multi-encoded",
        Some("gzip, identity;q=0"),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);

    let response = send(
        &any_size,
        "/multi-encoded",
        Some("gzip, br, identity;q=0"),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Refusing identity encodes bodies below `min_size` or that don't shrink.
    let default_size = router(1024);
    let response = send(&default_size, "/small", Some("gzip, identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
    let body = bytes(response).await;
    let mut decoded = String::new();
    GzDecoder::new(body.as_slice())
        .read_to_string(&mut decoded)
        .unwrap();
    assert_eq!(decoded, r#"{"ok":true}"#);

    // Errors and empty responses keep their status instead of becoming 406.
    let response = send(&default_size, "/missing", Some("gzip, identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(&default_size, "/empty", Some("gzip, identity;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
    // An empty `HEAD` body says nothing about the `GET` representation.
    let response = send_headers(
        &default_size,
        "/png",
        http::Method::HEAD,
        &[(header::ACCEPT_ENCODING, "gzip, identity;q=0")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
    let response = send(&default_size, "/png", Some("*;q=0"), false).await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);

    let body_length = "hello world ".repeat(200).len();
    let boundary = router(body_length);
    let response = send(&boundary, "/text", Some("br"), false).await;
    assert_eq!(response.headers()[header::CONTENT_ENCODING], "br");

    let just_over = router(body_length + 1);
    let response = send(&just_over, "/text", Some("br"), false).await;
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
}

/// Random bytes, which no encoder can shrink.
fn incompressible(len: usize) -> Vec<u8> {
    let mut seed: u32 = 0x1234_5678;
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed.to_le_bytes()[0]
        })
        .collect()
}

fn decode(encoding: &str, compressed: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::new();
    match encoding {
        "br" => brotli::Decompressor::new(compressed, 4096)
            .read_to_end(&mut decoded)
            .unwrap(),
        "gzip" => GzDecoder::new(compressed)
            .read_to_end(&mut decoded)
            .unwrap(),
        other => panic!("unexpected encoding {other}"),
    };
    decoded
}

#[tokio::test]
async fn round_trips_bodies_that_grow_or_exceed_the_scratch_buffer() {
    let noise = incompressible(40 * 1024);
    let large = "hello world ".repeat(64 * 1024);
    let router = Router::new()
        .with(Endpoint::<Input>::get("noise", "/noise").handle({
            let noise = noise.clone();
            move |_| {
                let noise = noise.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "text/plain")
                            .body(Body::from(noise))
                            .unwrap(),
                    ))
                }
            }
        }))
        .with(Endpoint::<Input>::get("large", "/large").handle({
            let large = large.clone();
            move |_| {
                let large = large.clone();
                async move {
                    Ok::<_, Errors<()>>(Responses::raw(
                        HttpResponse::builder()
                            .header(header::CONTENT_TYPE, "text/plain")
                            .body(Body::from(large))
                            .unwrap(),
                    ))
                }
            }
        }))
        .layer(Compression::new());
    for encoding in ["br", "gzip"] {
        // Output that doesn't shrink the body is dropped.
        let response = send(&router, "/noise", Some(encoding), false).await;
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(bytes(response).await, noise);

        // Unless the client refuses identity, which grows the output past
        // the body's size.
        let accept = format!("{encoding}, identity;q=0");
        let response = send(&router, "/noise", Some(&accept), false).await;
        assert_eq!(response.headers()[header::CONTENT_ENCODING], encoding);
        let compressed = bytes(response).await;
        assert!(compressed.len() >= noise.len());
        assert_eq!(decode(encoding, &compressed), noise);

        // Repeated responses reuse the thread's encoder state.
        for _ in 0..2 {
            let response = send(&router, "/large", Some(encoding), false).await;
            assert_eq!(response.headers()[header::CONTENT_ENCODING], encoding);
            let length: usize = response.headers()[header::CONTENT_LENGTH]
                .to_str()
                .unwrap()
                .parse()
                .unwrap();
            let compressed = bytes(response).await;
            assert_eq!(compressed.len(), length);
            assert_eq!(decode(encoding, &compressed), large.as_bytes());
        }
    }
}

fn text_router(compression: Compression) -> Router {
    Router::new()
        .with(Endpoint::<Input>::get("text", "/text").handle(|_| async {
            Ok::<_, Errors<()>>(Responses::raw(
                HttpResponse::builder()
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from("hello world ".repeat(400)))
                    .unwrap(),
            ))
        }))
        .layer(compression)
}

#[tokio::test]
async fn honours_configured_levels_across_layers_on_one_thread() {
    let expected = "hello world ".repeat(400).into_bytes();
    let fast = text_router(Compression::new().brotli_quality(0).gzip_level(1));
    let small = text_router(Compression::new().brotli_quality(11).gzip_level(9));
    let mut sizes = Vec::new();
    // Alternate layers so the thread's gzip stream switches level each time.
    for _ in 0..2 {
        for router in [&fast, &small] {
            for encoding in ["br", "gzip"] {
                let response = send(router, "/text", Some(encoding), false).await;
                assert_eq!(response.headers()[header::CONTENT_ENCODING], encoding);
                let compressed = bytes(response).await;
                assert_eq!(decode(encoding, &compressed), expected);
                sizes.push(compressed.len());
            }
        }
    }
    // Stronger settings produce smaller output, and repeats are identical.
    assert!(sizes[2] < sizes[0] && sizes[3] < sizes[1], "{sizes:?}");
    assert_eq!(sizes[..4], sizes[4..]);
}

#[test]
#[should_panic(expected = "Brotli quality must be from 0 to 11")]
fn rejects_out_of_range_brotli_quality() {
    let _ = Compression::new().brotli_quality(12);
}

#[test]
#[should_panic(expected = "gzip level must be from 0 to 9")]
fn rejects_out_of_range_gzip_level() {
    let _ = Compression::new().gzip_level(10);
}

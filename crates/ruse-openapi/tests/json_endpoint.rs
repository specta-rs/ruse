//! The endpoint that serves the generated document.

use ruse::{Endpoint, Input, Request, Responses, Router, StatusCode};
use ruse_openapi::{Info, generate, json_endpoint};

async fn ok(_request: Request<Input>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

fn endpoint(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<Input>::get(id, path).handle(ok)
}

// ---------------------------------------------------------------------------
// Regression: the document endpoint read `If-None-Match` as an `Option<String>`
// and the typed-header decoder rejects a field with two values, so a request
// carrying two field lines was answered with 400. RFC 9110 combines repeated
// field lines into a comma-separated list, and the header is now a list, so
// any of the ETags can match.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_repeated_if_none_match_header_still_revalidates() {
    let router = Router::new().with(endpoint("ping", "/ping"));
    let document = generate(&router, Info::new("Document", "0.1.0")).unwrap();
    let router = router.with(json_endpoint("/openapi.json", document));

    let first = http::Request::builder()
        .uri("/openapi.json")
        .body(ruse::Body::empty())
        .unwrap();
    let etag = router
        .handle(first)
        .await
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    let request = http::Request::builder()
        .uri("/openapi.json")
        .header("if-none-match", "\"stale\"")
        .header("if-none-match", &etag)
        .body(ruse::Body::empty())
        .unwrap();
    assert_eq!(
        router.handle(request).await.status(),
        StatusCode::NOT_MODIFIED,
        "the matching ETag is in the second field"
    );
}

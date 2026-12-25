//! The endpoint that serves the generated document.

use ruse::{Endpoint, Input, Request, Responses, Router, StatusCode, test::TestRequest};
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

    let etag = TestRequest::get(&router, "/openapi.json")
        .send()
        .await
        .header("etag")
        .unwrap()
        .to_owned();

    let response = TestRequest::get(&router, "/openapi.json")
        .header("if-none-match", "\"stale\"")
        .header("if-none-match", &etag)
        .send()
        .await;
    assert_eq!(
        response.status,
        StatusCode::NOT_MODIFIED,
        "the matching ETag is in the second field"
    );
}

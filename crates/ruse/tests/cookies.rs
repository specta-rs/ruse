//! Cookies: reading the `Cookie` header and formatting `Set-Cookie`.

use std::time::Duration;

use http::{HeaderMap, Request as HttpRequest, Response as HttpResponse, StatusCode};
use ruse::{
    Body, Cookie, Endpoint, Input, ReplyOf, RequestOf, Responses, Router, SameSite, Text, response,
};

type CookieApi = Endpoint<Input, response::Ok<Text>>;

async fn read_cookies(req: RequestOf<CookieApi>) -> ReplyOf<CookieApi> {
    Ok(Responses::new(format!(
        "{:?}/{:?}/{:?}",
        req.cookie("a"),
        req.cookie("b"),
        req.cookie("missing")
    )))
}

async fn send(router: &Router, cookie_headers: &[&str]) -> (StatusCode, HeaderMap, String) {
    let mut request = HttpRequest::builder().uri("/cookies");
    for value in cookie_headers {
        request = request.header("cookie", *value);
    }
    let response = router.handle(request.body(Body::empty()).unwrap()).await;
    let (parts, body) = response.into_parts();
    let body = body.collect().await.unwrap();
    (
        parts.status,
        parts.headers,
        String::from_utf8(body.to_vec()).unwrap(),
    )
}

#[tokio::test]
async fn reads_cookies_from_one_or_more_headers() {
    let router = Router::new().with(CookieApi::get("cookies", "/cookies").handle(read_cookies));

    let (status, _, text) = send(&router, &["a=1; b=two"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, r#"Some("1")/Some("two")/None"#);

    let (_, _, text) = send(&router, &["a=1", "b=\"two\""]).await;
    assert_eq!(text, r#"Some("1")/Some("two")/None"#);

    let (_, _, text) = send(&router, &[]).await;
    assert_eq!(text, "None/None/None");
}

#[tokio::test]
async fn cookie_names_match_exactly() {
    let router = Router::new().with(CookieApi::get("cookies", "/cookies").handle(read_cookies));
    let (_, _, text) = send(&router, &["aa=1; a_b=2; A=3"]).await;
    assert_eq!(text, "None/None/None");
}

#[test]
fn formats_a_basic_cookie() {
    assert_eq!(Cookie::new("session", "abc").to_string(), "session=abc");
    assert_eq!(
        Cookie::new("session", "abc").to_header_value(),
        "session=abc"
    );
}

#[test]
fn formats_every_attribute() {
    let cookie = Cookie::new("session", "abc")
        .path("/app")
        .domain("example.com")
        .max_age(Duration::from_secs(3_600))
        .expires_unix(784_111_777)
        .http_only(true)
        .secure(true)
        .same_site(SameSite::Lax);
    assert_eq!(
        cookie.to_string(),
        "session=abc; Path=/app; Domain=example.com; Expires=Sun, 06 Nov 1994 08:49:37 GMT; \
         Max-Age=3600; Secure; HttpOnly; SameSite=Lax"
    );
}

#[test]
fn escapes_values_and_attributes() {
    // Space, `;`, a quote and a newline can't appear in a cookie, so they're
    // percent-encoded and can't inject another header.
    let cookie = Cookie::new("c", "a b;c\"\r\n").path("/a;b");
    assert_eq!(cookie.to_string(), "c=a%20b%3Bc%22%0D%0A; Path=/a%3Bb");
    let _ = cookie.to_header_value();
}

#[test]
fn formats_known_expiry_dates() {
    assert_eq!(
        Cookie::new("c", "v").expires_unix(0).to_string(),
        "c=v; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
    );
    // 2000-02-29, a leap day.
    assert_eq!(
        Cookie::new("c", "v").expires_unix(951_782_400).to_string(),
        "c=v; Expires=Tue, 29 Feb 2000 00:00:00 GMT"
    );
}

#[test]
fn formats_every_same_site_value() {
    for (same_site, expected) in [
        (SameSite::Strict, "Strict"),
        (SameSite::Lax, "Lax"),
        (SameSite::None, "None"),
    ] {
        assert_eq!(same_site.to_string(), expected);
        // `None` adds `Secure`, because browsers reject it without one.
        let secure = if same_site == SameSite::None {
            "; Secure"
        } else {
            ""
        };
        assert_eq!(
            Cookie::new("c", "v").same_site(same_site).to_string(),
            format!("c=v{secure}; SameSite={expected}")
        );
    }
}

/// Regression: `Cookie` percent-encodes a value, but reading it back kept the
/// escapes, so a cookie set with a space never round-tripped.
#[tokio::test]
async fn a_cookie_value_round_trips() {
    let router = Router::new().with(CookieApi::get("cookies", "/cookies").handle(read_cookies));
    let encoded = Cookie::new("a", "a b").to_header_value();
    let (status, _, text) = send(&router, &[encoded.to_str().unwrap()]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, r#"Some("a b")/None/None"#);
}

#[test]
#[should_panic(expected = "RFC 6265 token")]
fn rejects_an_invalid_cookie_name() {
    let _ = Cookie::new("bad name", "v");
}

#[allow(dead_code)]
fn response_ext_types_are_exported() {
    // Compile check: `ResponseExt` works on both unions.
    fn assert_ext<T: ruse::ResponseExt>(_: T) {}
    assert_ext(Responses::<()>::empty());
    assert_ext(ruse::Errors::<()>::raw(HttpResponse::new(Body::empty())));
}

#[tokio::test]
async fn empty_responses_keep_their_cookies() {
    use ruse::{Input, Reply, Request, ResponseExt};

    async fn handler(_: Request<Input>) -> Reply {
        Ok(Responses::empty().set_cookie(Cookie::new("session", "abc")))
    }
    let router = Router::new().with(Endpoint::<Input>::post("logout", "/logout").handle(handler));
    let response = router
        .handle(
            HttpRequest::builder()
                .method("POST")
                .uri("/logout")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["set-cookie"], "session=abc");
}

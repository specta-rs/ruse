//! Escape hatches: the raw request parts, undecoded bodies and raw responses.

use http::{
    HeaderMap, HeaderName, HeaderValue, Method, Request as HttpRequest, Response as HttpResponse,
    StatusCode, Version, header,
};
use ruse::{
    Body, Cookie, Endpoint, Errors, Input, Json, Raw, ReplyOf, RequestOf, ResponseExt, Responses,
    Router, SameSite, Text, response,
};
use serde::Deserialize;
use specta::Type;

#[derive(Clone)]
struct Marker(&'static str);

#[derive(Debug, PartialEq, Deserialize, Type)]
struct Payload {
    name: String,
}

#[derive(Deserialize, Type)]
struct Item {
    id: u32,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }

    fn cookies(&self) -> Vec<&str> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect()
    }
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .extension(Marker("from the request"))
        .body(Body::from(body.to_vec()))
        .unwrap();
    let response = router.handle(request).await;
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_vec(),
    }
}

// `req.raw()` exposes the parts the typed request doesn't describe, while the
// declared parts are still decoded.
type PartsApi = Endpoint<Input<Item, (), (), Json<Payload>>, response::Ok<()>>;

async fn parts(req: RequestOf<PartsApi>) -> ReplyOf<PartsApi> {
    let raw = req.raw();
    assert_eq!(raw.method, Method::POST);
    assert_eq!(raw.uri.path(), "/items/7");
    assert_eq!(raw.uri.query(), Some("tag=a"));
    assert_eq!(raw.version, Version::HTTP_11);
    assert_eq!(
        raw.extensions.get::<Marker>().unwrap().0,
        "from the request"
    );
    assert_eq!(raw.headers.get("x-custom").unwrap(), "sent");
    assert_eq!(req.path.id, 7);
    assert_eq!(req.payload.name, "decoded");
    Ok(Responses::new(()))
}

// `Raw` decodes the parts but hands over the body as it arrived, and never
// checks the content type.
type RawApi = Endpoint<Input<Item, (), (), Raw<Json<Payload>>>, response::Ok<Text>>;

async fn raw(req: RequestOf<RawApi>) -> ReplyOf<RawApi> {
    assert_eq!(req.path.id, 7);
    assert_eq!(req.raw().uri.path(), "/raw/7");
    let body = req.payload.collect().await.unwrap();
    Ok(Responses::new(String::from_utf8(body.to_vec()).unwrap()))
}

// A raw response bypasses the declaration and still receives extra headers.
type RedirectApi = Endpoint<Input, response::Ok<Text>>;

async fn redirect(_: RequestOf<RedirectApi>) -> ReplyOf<RedirectApi> {
    Ok(Responses::raw(
        HttpResponse::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, "/elsewhere")
            .header("x-raw", "raw")
            .body(Body::from("moved"))
            .unwrap(),
    )
    .header(
        HeaderName::from_static("x-extra"),
        HeaderValue::from_static("extra"),
    )
    .set_cookie(Cookie::new("raw", "cookie")))
}

// Extra headers apply to declared responses too, on success and on error.
type ExtraApi = Endpoint<Input, response::Ok<Text>, response::BadRequest<Text>>;

async fn extra_ok(_: RequestOf<ExtraApi>) -> ReplyOf<ExtraApi> {
    Ok(Responses::new("ok".to_owned())
        .header(
            HeaderName::from_static("x-extra"),
            HeaderValue::from_static("success"),
        )
        .set_cookie(Cookie::new("a", "1").path("/").http_only(true).secure(true)))
}

async fn extra_error(_: RequestOf<ExtraApi>) -> ReplyOf<ExtraApi> {
    Err(Errors::new("bad".to_owned())
        .header(
            HeaderName::from_static("x-extra"),
            HeaderValue::from_static("failure"),
        )
        .set_cookie(Cookie::new("b", "2").same_site(SameSite::Lax)))
}

fn router() -> Router {
    Router::new()
        .with(PartsApi::post("parts", "/items/:id").handle(parts))
        .with(RawApi::post("raw", "/raw/:id").handle(raw))
        .with(RedirectApi::get("redirect", "/redirect").handle(redirect))
        .with(ExtraApi::get("extraOk", "/extra/ok").handle(extra_ok))
        .with(ExtraApi::get("extraError", "/extra/error").handle(extra_error))
}

#[tokio::test]
async fn request_parts_are_visible_while_the_typed_parts_decode() {
    let reply = send(
        &router(),
        "POST",
        "/items/7?tag=a",
        &[("content-type", "application/json"), ("x-custom", "sent")],
        br#"{"name":"decoded"}"#,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn a_raw_payload_gets_the_undecoded_body_without_a_content_type_check() {
    let reply = send(
        &router(),
        "POST",
        "/raw/7",
        &[("content-type", "image/png")],
        b"not json",
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.text(), "not json");
}

#[tokio::test]
async fn a_raw_response_is_sent_unchanged_with_extra_headers() {
    let reply = send(&router(), "GET", "/redirect", &[], b"").await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(reply.header("location"), Some("/elsewhere"));
    assert_eq!(reply.header("x-raw"), Some("raw"));
    assert_eq!(reply.header("x-extra"), Some("extra"));
    assert_eq!(reply.text(), "moved");
    assert_eq!(reply.cookies(), ["raw=cookie"]);
}

#[tokio::test]
async fn extra_headers_and_cookies_apply_to_success_and_error() {
    let router = router();

    let ok = send(&router, "GET", "/extra/ok", &[], b"").await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.header("x-extra"), Some("success"));
    assert_eq!(ok.text(), "ok");
    assert_eq!(ok.cookies(), ["a=1; Path=/; Secure; HttpOnly"]);

    let error = send(&router, "GET", "/extra/error", &[], b"").await;
    assert_eq!(error.status, StatusCode::BAD_REQUEST);
    assert_eq!(error.header("x-extra"), Some("failure"));
    assert_eq!(error.text(), "bad");
    assert_eq!(error.cookies(), ["b=2; SameSite=Lax"]);
}

#[tokio::test]
async fn a_raw_error_is_sent_unchanged() {
    type RawErrorApi = Endpoint<Input, (), response::InternalServerError<Text>>;

    async fn raw_error(_: RequestOf<RawErrorApi>) -> ReplyOf<RawErrorApi> {
        Err(Errors::raw(
            HttpResponse::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("retry-after", "1")
                .body(Body::from("down"))
                .unwrap(),
        ))
    }

    let router = Router::new().with(RawErrorApi::get("rawError", "/raw-error").handle(raw_error));
    let reply = send(&router, "GET", "/raw-error", &[], b"").await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply.header("retry-after"), Some("1"));
    assert_eq!(reply.text(), "down");
}

#[test]
fn only_raw_handlers_are_marked_raw() {
    let router = router();
    let raw = router
        .endpoints()
        .iter()
        .find(|endpoint| endpoint.id() == "raw")
        .expect("the raw endpoint is in the router");
    assert!(raw.is_raw());

    let typed = router
        .endpoints()
        .iter()
        .find(|endpoint| endpoint.id() == "parts")
        .expect("the typed endpoint is in the router");
    assert!(!typed.is_raw());
}

#[test]
fn a_raw_payload_with_state_is_also_marked_raw() {
    #[derive(Clone)]
    struct AppState;

    type StateApi = Endpoint<
        Input<(), (), (), Raw<Json<Payload>>>,
        response::Ok<Text>,
        (),
        ruse::With<(), (ruse::Provide<AppState>,)>,
    >;

    async fn raw_with_state(request: RequestOf<StateApi>) -> ReplyOf<StateApi> {
        let _state: &AppState = request.provided.get();
        let body = request.payload.collect().await.unwrap();
        Ok(Responses::new(String::from_utf8(body.to_vec()).unwrap()))
    }

    let router = Router::new().with(
        StateApi::post("rawState", "/raw-state")
            .handle_with((ruse::State(AppState),), raw_with_state),
    );

    assert!(router.endpoints()[0].is_raw());
}

#[tokio::test]
async fn an_explicit_max_size_limits_a_raw_payload() {
    #[allow(clippy::type_complexity)]
    const LIMITED: Endpoint<Input<(), (), (), Raw<Json<Payload>>>, response::Ok<Text>> =
        Endpoint::post("limitedRaw", "/limited").payload(ruse::Payload::new().max_size(4));
    let router = Router::new().with(LIMITED.handle(|req| async move {
        Ok(Responses::new(match req.payload.collect().await {
            Ok(body) => format!("{} bytes", body.len()),
            Err(_) => "too large".to_owned(),
        }))
    }));

    let reply = send(&router, "POST", "/limited", &[], b"1234").await;
    assert_eq!(reply.text(), "4 bytes");
    let reply = send(&router, "POST", "/limited", &[], b"12345").await;
    assert_eq!(reply.text(), "too large");
}

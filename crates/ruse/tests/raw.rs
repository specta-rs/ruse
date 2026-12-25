//! Escape hatches: the raw request parts, undecoded bodies and raw responses.

use http::{
    HeaderName, HeaderValue, Method, Response as HttpResponse, StatusCode, Version, header,
};
use ruse::{
    Body, Cookie, Endpoint, Errors, Input, Json, Raw, ReplyOf, RequestOf, ResponseExt, Responses,
    Router, SameSite, Text, response, test::TestRequest,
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

// This router fails `Router::validate` ("duplicate handed-over value type" on
// `GET /extra/ok`), so requests to it are `unchecked`.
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
    TestRequest::post(&router(), "/items/7?tag=a")
        .unchecked()
        .header("content-type", "application/json")
        .header("x-custom", "sent")
        .extension(Marker("from the request"))
        .body(r#"{"name":"decoded"}"#)
        .send()
        .await
        .assert_status(StatusCode::OK);
}

#[tokio::test]
async fn a_raw_payload_gets_the_undecoded_body_without_a_content_type_check() {
    let reply = TestRequest::post(&router(), "/raw/7")
        .unchecked()
        .header("content-type", "image/png")
        .body("not json")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(reply.text(), "not json");
}

#[tokio::test]
async fn a_raw_response_is_sent_unchanged_with_extra_headers() {
    let reply = TestRequest::get(&router(), "/redirect")
        .unchecked()
        .send()
        .await
        .assert_status(StatusCode::FOUND)
        .assert_header("location", "/elsewhere")
        .assert_header("x-raw", "raw")
        .assert_header("x-extra", "extra")
        .assert_header_all(header::SET_COOKIE.as_str(), &["raw=cookie"]);
    assert_eq!(reply.text(), "moved");
}

#[tokio::test]
async fn extra_headers_and_cookies_apply_to_success_and_error() {
    let router = router();

    let ok = TestRequest::get(&router, "/extra/ok")
        .unchecked()
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("x-extra", "success")
        .assert_header_all(
            header::SET_COOKIE.as_str(),
            &["a=1; Path=/; Secure; HttpOnly"],
        );
    assert_eq!(ok.text(), "ok");

    let error = TestRequest::get(&router, "/extra/error")
        .unchecked()
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST)
        .assert_header("x-extra", "failure")
        .assert_header_all(header::SET_COOKIE.as_str(), &["b=2; SameSite=Lax"]);
    assert_eq!(error.text(), "bad");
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
    let reply = TestRequest::get(&router, "/raw-error")
        .send()
        .await
        .assert_status(StatusCode::SERVICE_UNAVAILABLE)
        .assert_header("retry-after", "1");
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

    let reply = TestRequest::post(&router, "/limited")
        .body("1234")
        .send()
        .await;
    assert_eq!(reply.text(), "4 bytes");
    let reply = TestRequest::post(&router, "/limited")
        .body("12345")
        .send()
        .await;
    assert_eq!(reply.text(), "too large");
}

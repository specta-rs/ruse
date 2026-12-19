//! Typed redirects with the standard `Location` header.

use http::HeaderValue;
use http::header::CACHE_CONTROL;
use ruse::{
    Cookie, Endpoint, Errors, Input, ResponseExt, Responses, Router, StatusCode, WithHeaders,
    client::{Args, ClientError},
    response,
    status::{Code, RedirectStatus},
};

type RedirectApi = Endpoint<Input, response::Redirect>;
const NEXT: RedirectApi = Endpoint::get("next", "/next");

type FoundApi = Endpoint<Input, response::Found<(), response::Location>>;
const OLD: FoundApi = Endpoint::get("old", "/old");

type RestrictedApi = Endpoint<Input, response::Ok<String>, response::Redirect>;
const RESTRICTED: RestrictedApi = Endpoint::get("restricted", "/restricted");

type MixedApi = Endpoint<Input, (response::Redirect, response::Ok<String>)>;

type PermanentApi = Endpoint<Input, response::PermanentRedirect<(), response::Location>>;
const MOVED: PermanentApi = Endpoint::get("moved", "/moved");

#[tokio::test]
async fn redirects_set_location_and_extra_headers() {
    let router = Router::new()
        .with(NEXT.handle(|_req| async { Ok(Responses::redirect("/dashboard")) }))
        .with(OLD.handle(|_req| async {
            Ok(Responses::redirect("/new-location")
                .header(CACHE_CONTROL, HeaderValue::from_static("no-store"))
                .set_cookie(Cookie::new("visited", "old")))
        }));
    let client = ruse::test::client(router);

    let response = NEXT.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()["location"], "/dashboard");
    assert!(response.headers().get("content-type").is_none());

    let response = OLD.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(response.headers()["location"], "/new-location");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(
        response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("visited=old")
    );
}

#[tokio::test]
async fn typed_client_decodes_the_location_header() {
    let router =
        Router::new().with(NEXT.handle(|_req| async { Ok(Responses::redirect("/dashboard")) }));
    let client = ruse::test::client(router);

    let response = NEXT.call(&client, Args::default()).await.unwrap();
    let WithHeaders((), location) = response
        .take::<WithHeaders<(), response::Location>, _>()
        .unwrap();
    assert_eq!(location, response::Location::new("/dashboard"));
}

#[tokio::test]
async fn redirect_can_be_a_declared_error() {
    let router =
        Router::new().with(RESTRICTED.handle(|_req| async { Err(Errors::redirect("/login")) }));
    let client = ruse::test::client(router);

    let error = RESTRICTED.call(&client, Args::default()).await.unwrap_err();
    let ClientError::Declared(errors) = error else {
        panic!("expected a declared redirect error, got {error:?}");
    };
    let WithHeaders((), location) = errors
        .take::<WithHeaders<(), response::Location>, _>()
        .unwrap();
    assert_eq!(location.location, "/login");
}

#[tokio::test]
async fn redirect_value_works_in_a_tuple_response_set() {
    let router = Router::new().with(
        MixedApi::get("mixed", "/mixed")
            .handle(|_req| async { Ok(Responses::new(response::redirect("/next"))) }),
    );
    let response = ruse::test::TestRequest::get(&router, "/mixed").send().await;
    assert_eq!(response.status, StatusCode::SEE_OTHER);
    assert_eq!(response.header("location"), Some("/next"));
}

#[tokio::test]
async fn every_redirect_status_uses_the_helper() {
    let router =
        Router::new().with(MOVED.handle(|_req| async { Ok(Responses::redirect("/docs/v2")) }));
    let response = ruse::test::TestRequest::get(&router, "/moved").send().await;
    assert_eq!(response.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(response.header("location"), Some("/docs/v2"));
}

#[test]
fn redirect_statuses_are_the_standard_codes() {
    fn assert_redirect<S: RedirectStatus>() {}
    assert_redirect::<Code<301>>();
    assert_redirect::<Code<302>>();
    assert_redirect::<Code<303>>();
    assert_redirect::<Code<307>>();
    assert_redirect::<Code<308>>();
}

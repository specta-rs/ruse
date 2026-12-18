//! The raw request and response helpers in `ruse::test`.

use http::StatusCode;
use ruse::{
    Cookie, Endpoint, Form, Input, Json, ReplyOf, RequestOf, Responses, Router, Text, WithHeaders,
    response, test::TestRequest,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Deserialize, Serialize, Type)]
struct CreateUser {
    name: String,
}

type CreateUserApi = Endpoint<Input<(), (), (), Json<CreateUser>>, response::Ok<String>>;
const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");

async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
    Ok(Responses::new(req.payload.name))
}

#[derive(Debug, Deserialize, Serialize, Type)]
struct Login {
    email: String,
    password: String,
}

type LoginApi = Endpoint<Input<(), (), (), Form<Login>>, response::Ok<String>>;
const LOGIN: LoginApi = Endpoint::post("login", "/login");

async fn login(req: RequestOf<LoginApi>) -> ReplyOf<LoginApi> {
    Ok(Responses::new(format!(
        "{}:{}",
        req.payload.email, req.payload.password
    )))
}

#[derive(Debug, Deserialize, Type)]
struct Auth {
    #[serde(rename = "authorization")]
    authorization: String,
}

#[derive(Debug, Serialize, Type)]
struct SetSession {
    #[serde(rename = "set-cookie")]
    cookie: String,
}

type WhoAmIApi = Endpoint<Input<(), (), Auth>, response::Ok<String, SetSession>>;
const WHO_AM_I: WhoAmIApi = Endpoint::get("whoAmI", "/whoami");

async fn who_am_i(req: RequestOf<WhoAmIApi>) -> ReplyOf<WhoAmIApi> {
    Ok(Responses::new(WithHeaders(
        req.headers.authorization,
        SetSession {
            cookie: Cookie::new("session", "abc").to_string(),
        },
    )))
}

#[derive(Debug, Deserialize, Type)]
struct Search {
    q: String,
}

type SearchApi = Endpoint<Input<(), Search>, response::Ok<String>>;
const SEARCH: SearchApi = Endpoint::get("search", "/search");

async fn search(req: RequestOf<SearchApi>) -> ReplyOf<SearchApi> {
    Ok(Responses::new(req.query.q))
}

type ShoutApi = Endpoint<Input<(), (), (), Text>, response::Ok<Text>>;
const SHOUT: ShoutApi = Endpoint::post("shout", "/shout");

async fn shout(req: RequestOf<ShoutApi>) -> ReplyOf<ShoutApi> {
    Ok(Responses::new(req.payload.to_uppercase()))
}

fn router() -> Router {
    Router::new()
        .with(CREATE_USER.handle(create_user))
        .with(LOGIN.handle(login))
        .with(WHO_AM_I.handle(who_am_i))
        .with(SEARCH.handle(search))
        .with(SHOUT.handle(shout))
}

#[tokio::test]
async fn sends_a_json_body_and_decodes_the_response() {
    let router = router();
    let response = TestRequest::post(&router, "/users")
        .json(&CreateUser {
            name: "Ferris".to_owned(),
        })
        .send()
        .await
        .assert_status(StatusCode::OK);

    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.json::<String>(), "Ferris");
    assert_eq!(response.json_value(), serde_json::json!("Ferris"));
}

#[tokio::test]
async fn sends_a_urlencoded_form_body() {
    let router = router();
    let response = TestRequest::post(&router, "/login")
        .form(&[("email", "a b@example.com"), ("password", "p&q=1")])
        .send()
        .await
        .assert_status(StatusCode::OK);

    assert_eq!(response.json::<String>(), "a b@example.com:p&q=1");
}

#[tokio::test]
async fn sends_headers_and_reads_response_cookies() {
    let router = router();
    let response = TestRequest::get(&router, "/whoami")
        .bearer("secret")
        .send()
        .await
        .assert_status(StatusCode::OK);

    assert_eq!(response.json::<String>(), "Bearer secret");
    assert_eq!(response.cookies(), ["session=abc"]);
    assert_eq!(response.cookie("session").as_deref(), Some("abc"));
    assert_eq!(response.cookie("missing"), None);
}

#[tokio::test]
async fn sends_the_path_and_query() {
    let router = router();
    let response = TestRequest::get(&router, "/search?q=red+crab")
        .send()
        .await
        .assert_status(StatusCode::OK);

    assert_eq!(response.json::<String>(), "red crab");
}

#[tokio::test]
async fn sends_a_raw_body_without_a_content_type() {
    let router = router();
    let missing = TestRequest::post(&router, "/shout")
        .body("hello")
        .send()
        .await;
    assert_eq!(missing.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let response = TestRequest::post(&router, "/shout")
        .body("hello")
        .header("content-type", "text/plain")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.text(), "HELLO");
    assert_eq!(
        response.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
}

#[tokio::test]
#[should_panic(expected = "GET /missing returned 404")]
async fn assert_status_names_the_request_and_status() {
    let router = router();
    let _ = TestRequest::get(&router, "/missing")
        .send()
        .await
        .assert_status(StatusCode::OK);
}

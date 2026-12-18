//! The raw request and response helpers in `ruse::test`.

use std::io;

use futures_util::stream;
use http::{Method, StatusCode};
use ruse::{
    Body, Cookie, Endpoint, Form, Input, Json, ReplyOf, RequestOf, ResponseExt, Responses, Router,
    Text, response, test::TestRequest,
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
struct TaggedForm {
    tag: Vec<String>,
}

type TaggedFormApi = Endpoint<Input<(), (), (), Form<TaggedForm>>, response::Ok<String>>;
const TAGGED_FORM: TaggedFormApi = Endpoint::post("taggedForm", "/tagged-form");

async fn tagged_form(req: RequestOf<TaggedFormApi>) -> ReplyOf<TaggedFormApi> {
    Ok(Responses::new(req.payload.tag.join("|")))
}

#[derive(Debug, Deserialize, Type)]
struct Auth {
    #[serde(rename = "authorization")]
    authorization: String,
}

type WhoAmIApi = Endpoint<Input<(), (), Auth>, response::Ok<String>>;
const WHO_AM_I: WhoAmIApi = Endpoint::get("whoAmI", "/whoami");

async fn who_am_i(req: RequestOf<WhoAmIApi>) -> ReplyOf<WhoAmIApi> {
    Ok(Responses::new(req.headers.authorization).set_cookie(
        Cookie::new("session", "hello; world")
            .path("/")
            .http_only(true),
    ))
}

#[derive(Debug, Deserialize, Type)]
struct Tags {
    #[serde(rename = "x-tag")]
    tags: Vec<String>,
}

type TagsApi = Endpoint<Input<(), (), Tags>, response::Ok<String>>;
const TAGS: TagsApi = Endpoint::get("tags", "/tags");

async fn tags(req: RequestOf<TagsApi>) -> ReplyOf<TagsApi> {
    Ok(Responses::new(req.headers.tags.join("|")))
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

type BrokenStreamApi = Endpoint<Input, response::Ok<Body>>;
const BROKEN_STREAM: BrokenStreamApi = Endpoint::get("brokenStream", "/broken-stream");

async fn broken_stream(_req: RequestOf<BrokenStreamApi>) -> ReplyOf<BrokenStreamApi> {
    let chunks = stream::once(async { Err::<&'static str, io::Error>(io::Error::other("boom")) });
    Ok(Responses::new(Body::from_stream(chunks)))
}

type PingApi = Endpoint<Input, response::Ok<String>>;
const PING: PingApi = Endpoint::get("ping", "/ping");

async fn ping(_req: RequestOf<PingApi>) -> ReplyOf<PingApi> {
    Ok(Responses::new("pong".to_owned()))
}

fn router() -> Router {
    Router::new()
        .with(CREATE_USER.handle(create_user))
        .with(LOGIN.handle(login))
        .with(TAGGED_FORM.handle(tagged_form))
        .with(WHO_AM_I.handle(who_am_i))
        .with(TAGS.handle(tags))
        .with(SEARCH.handle(search))
        .with(SHOUT.handle(shout))
        .with(BROKEN_STREAM.handle(broken_stream))
        .with(PING.handle(ping))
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

    assert_eq!(response.method(), &Method::POST);
    assert_eq!(response.path(), "/users");
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.json::<String>(), "Ferris");
    assert_eq!(response.json_value(), serde_json::json!("Ferris"));
}

#[tokio::test]
async fn sends_a_urlencoded_form_body_and_keeps_repeated_keys() {
    let router = router();
    let login = TestRequest::post(&router, "/login")
        .form(&[("email", "a b@example.com"), ("password", "p&q=1")])
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(login.json::<String>(), "a b@example.com:p&q=1");

    let tagged = TestRequest::post(&router, "/tagged-form")
        .form(&[("tag", "a"), ("tag", "b")])
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(tagged.json::<String>(), "a|b");
}

#[tokio::test]
async fn appends_repeated_request_headers() {
    let router = router();
    let response = TestRequest::get(&router, "/tags")
        .header("x-tag", "a")
        .header("x-tag", "b")
        .send()
        .await
        .assert_status(StatusCode::OK);

    assert_eq!(response.json::<String>(), "a|b");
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
    assert_eq!(
        response.header("set-cookie"),
        Some("session=hello%3B%20world; Path=/; HttpOnly")
    );
    assert_eq!(
        response.cookies(),
        [("session".to_owned(), "hello; world".to_owned())]
    );
    assert_eq!(response.cookie("session").as_deref(), Some("hello; world"));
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
async fn sends_an_unrouted_http_method() {
    let router = router();
    let response = TestRequest::new(&router, Method::TRACE, "/users")
        .send()
        .await;

    assert_eq!(response.status, StatusCode::METHOD_NOT_ALLOWED);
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

#[tokio::test]
#[should_panic(expected = "POST /shout returned 200 OK with a body that isn't valid JSON")]
async fn json_names_the_request_status_and_body() {
    let router = router();
    let response = TestRequest::post(&router, "/shout")
        .body("hello")
        .header("content-type", "text/plain")
        .send()
        .await;
    let _: String = response.json();
}

#[tokio::test]
#[should_panic(expected = "GET /broken-stream returned 200 OK but its body failed to read")]
async fn send_names_the_request_when_the_body_fails() {
    let router = router();
    let _ = TestRequest::get(&router, "/broken-stream").send().await;
}

#[tokio::test]
#[should_panic(expected = "the router is invalid")]
async fn send_validates_the_router() {
    let router = Router::new()
        .with(PING.handle(ping))
        .with(PING.handle(ping));
    let _ = TestRequest::get(&router, "/ping").send().await;
}

struct Unserializable;

impl Serialize for Unserializable {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("nope"))
    }
}

#[tokio::test]
#[should_panic(expected = "failed to serialize JSON body: nope")]
async fn json_names_when_the_body_cannot_serialize() {
    let router = router();
    let _ = TestRequest::post(&router, "/users").json(&Unserializable);
}

#[tokio::test]
#[should_panic(expected = "invalid header name `bad name`")]
async fn header_names_an_invalid_name() {
    let router = router();
    let _ = TestRequest::get(&router, "/tags").header("bad name", "value");
}

#[tokio::test]
#[should_panic(expected = "invalid value for header `x-tag`")]
async fn header_names_an_invalid_value() {
    let router = router();
    let _ = TestRequest::get(&router, "/tags").header("x-tag", "a\nb");
}

#[tokio::test]
#[should_panic(expected = "invalid bearer token")]
async fn bearer_names_an_invalid_token() {
    let router = router();
    let _ = TestRequest::get(&router, "/whoami").bearer("a\nb");
}

#[tokio::test]
#[should_panic(expected = "GET not a path isn't a valid test request")]
async fn request_build_failure_names_the_request() {
    let router = router();
    let _ = TestRequest::get(&router, "not a path").send().await;
}

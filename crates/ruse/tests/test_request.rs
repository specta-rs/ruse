//! The raw request and response helpers in `ruse::test`.

// The test security layer checks its credential without awaiting anything.
#![allow(clippy::unused_async_trait_impl)]

use std::{io, time::Duration};

use futures_util::{StreamExt, stream};
use http::{Method, StatusCode};
use ruse::{
    Body, Cookie, Endpoint, Errors, Event, Form, Group, GroupDef, HttpStatus, Input, Json,
    Middleware, ReplyOf, RequestOf, ResponseExt, Responses, Router, Sse, Text,
    client::{Args, ClientError},
    codec,
    errors::Unauthorized,
    response,
    security::{AuthCx, AuthResult, Bearer, CredentialOf, Name, Redacted, SecurityLayer},
    test::{SseEvent, TestRequest},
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

// New APIs: method strings, unchecked, query, cookies, codecs ----------------

#[tokio::test]
async fn method_accepts_a_string_or_an_http_method() {
    let router = router();
    TestRequest::method(&router, "GET", "/ping")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"pong");
    TestRequest::method(&router, Method::GET, "/ping")
        .send()
        .await
        .assert_status(StatusCode::OK);
    TestRequest::method(&router, "PROPFIND", "/ping")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
#[should_panic(expected = "invalid HTTP method")]
async fn method_names_an_invalid_method() {
    let router = router();
    let _ = TestRequest::method(&router, "BAD METHOD", "/ping");
}

#[tokio::test]
async fn unchecked_sends_to_an_invalid_router() {
    let router = Router::new()
        .with(PING.handle(ping))
        .with(PING.handle(ping));
    assert!(router.validate().is_err());
    let response = TestRequest::get(&router, "/ping").unchecked().send().await;
    assert_eq!(response.status, StatusCode::OK);
}

#[derive(Serialize)]
struct SearchQuery<'a> {
    q: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<u32>,
}

#[tokio::test]
async fn query_encodes_a_serializable_value() {
    let router = router();
    let response = TestRequest::get(&router, "/search")
        .query(&SearchQuery {
            q: "red crab",
            page: None,
        })
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"red crab");
    assert_eq!(response.path(), "/search?q=red+crab");

    let appended = TestRequest::get(&router, "/search?page=2")
        .query(&SearchQuery {
            q: "a&b",
            page: None,
        })
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(appended.path(), "/search?page=2&q=a%26b");
    assert_eq!(appended.json::<String>(), "a&b");
}

type CookieEchoApi = Endpoint<Input, response::Ok<String>>;
const COOKIE_ECHO: CookieEchoApi = Endpoint::get("cookieEcho", "/cookie-echo");

async fn cookie_echo(req: RequestOf<CookieEchoApi>) -> ReplyOf<CookieEchoApi> {
    Ok(Responses::new(format!(
        "{}|{}",
        req.cookie("session").unwrap_or("-"),
        req.cookie("theme").unwrap_or("-")
    )))
}

#[tokio::test]
async fn cookie_sends_cookies_the_handler_reads_back() {
    let router = Router::new().with(COOKIE_ECHO.handle(cookie_echo));
    TestRequest::get(&router, "/cookie-echo")
        .cookie("session", "hello; world")
        .cookie("theme", "dark")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"hello; world|dark");
}

#[tokio::test]
async fn encoded_sends_a_body_with_any_codec() {
    let router = router();
    TestRequest::post(&router, "/login")
        .encoded(
            codec::Form,
            &Login {
                email: "a b@example.com".to_owned(),
                password: "p&q".to_owned(),
            },
        )
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"a b@example.com:p&q");

    let response = TestRequest::post(&router, "/shout")
        .encoded(codec::Text, "hello")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(response.text(), "HELLO");

    TestRequest::post(&router, "/users")
        .encoded(
            codec::Json,
            &CreateUser {
                name: "Ferris".to_owned(),
            },
        )
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"Ferris");
}

// Assertions -----------------------------------------------------------------

#[tokio::test]
async fn header_assertions_check_presence_and_value() {
    let router = router();
    TestRequest::get(&router, "/ping")
        .send()
        .await
        .assert_header("content-type", "application/json")
        .assert_no_header("set-cookie");
}

#[tokio::test]
#[should_panic(
    expected = "GET /ping returned the header `content-type: application/json`, expected `text/plain`"
)]
async fn assert_header_names_the_actual_value() {
    let router = router();
    let _ = TestRequest::get(&router, "/ping")
        .send()
        .await
        .assert_header("content-type", "text/plain");
}

#[tokio::test]
#[should_panic(expected = "without the header `x-missing`")]
async fn assert_header_names_a_missing_header() {
    let router = router();
    let _ = TestRequest::get(&router, "/ping")
        .send()
        .await
        .assert_header("x-missing", "1");
}

#[tokio::test]
#[should_panic(expected = "GET /ping returned the header `content-type")]
async fn assert_no_header_names_the_header() {
    let router = router();
    let _ = TestRequest::get(&router, "/ping")
        .send()
        .await
        .assert_no_header("content-type");
}

#[tokio::test]
#[should_panic(expected = "GET /ping returned 200 OK with a different JSON body")]
async fn assert_json_names_the_request() {
    let router = router();
    let _ = TestRequest::get(&router, "/ping")
        .send()
        .await
        .assert_json(&"ping");
}

#[derive(Debug, Deserialize, Serialize, Type, PartialEq)]
struct NoSuchUser {
    id: u32,
}

impl HttpStatus for NoSuchUser {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

#[derive(Debug, Deserialize, Serialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Debug, Default, Deserialize, Serialize, Type)]
struct Fields {
    field: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, Type)]
struct Trace {
    #[serde(rename = "x-trace")]
    trace: String,
}

#[derive(Debug, Deserialize, Serialize, Type, PartialEq)]
struct Rename {
    name: String,
}

#[derive(Debug, Deserialize, Serialize, Type, PartialEq)]
struct User {
    id: u32,
    name: String,
    fields: Vec<String>,
    trace: String,
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = ();
    type Middleware = ();
}

type UpdateUserInput = Input<UserPath, Fields, Trace, Json<Rename>>;
type UpdateUserApi = Endpoint<UpdateUserInput, response::Ok<User>, response::Of<NoSuchUser>, Users>;
const UPDATE_USER: UpdateUserApi = Endpoint::patch("updateUser", "/:id");

async fn update_user(req: RequestOf<UpdateUserApi>) -> ReplyOf<UpdateUserApi> {
    if req.path.id == 0 {
        return Err(Errors::new(NoSuchUser { id: 0 }));
    }
    Ok(Responses::new(User {
        id: req.path.id,
        name: req.payload.name,
        fields: req.query.field,
        trace: req.headers.trace,
    }))
}

fn users_router() -> Router {
    Router::new().nest(
        "/v1",
        Router::new().group(Group::<Users>::new().with(UPDATE_USER.handle(update_user))),
    )
}

fn update_args(id: u32) -> Args<UpdateUserInput> {
    Args::new(
        UserPath { id },
        Fields {
            field: vec!["name".to_owned(), "email".to_owned()],
        },
        Trace {
            trace: "abc".to_owned(),
        },
        Rename {
            name: "Ferris".to_owned(),
        },
    )
}

#[tokio::test]
async fn assert_error_checks_the_status_and_decodes_the_body() {
    let router = users_router();
    let error = TestRequest::endpoint(&router, &UPDATE_USER, update_args(0))
        .send()
        .await
        .assert_error::<NoSuchUser>();
    assert_eq!(error, NoSuchUser { id: 0 });
}

#[tokio::test]
#[should_panic(
    expected = "PATCH /v1/users/7?field=name&field=email returned 200 OK, expected the error"
)]
async fn assert_error_names_the_status() {
    let router = users_router();
    let _ = TestRequest::endpoint(&router, &UPDATE_USER, update_args(7))
        .send()
        .await
        .assert_error::<NoSuchUser>();
}

// Typed endpoint requests ----------------------------------------------------

#[tokio::test]
async fn endpoint_builds_the_request_a_call_sends() {
    let router = users_router();
    let request = TestRequest::endpoint(&router, &UPDATE_USER, update_args(7));
    assert_eq!(request.http_method(), Method::PATCH);
    assert_eq!(request.path(), "/v1/users/7?field=name&field=email");
    assert_eq!(request.headers()["x-trace"], "abc");
    assert_eq!(request.headers()["content-type"], "application/json");

    let response = request
        .header("x-extra", "kept")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "application/json");
    let user = response
        .decode(&UPDATE_USER)
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(
        user,
        User {
            id: 7,
            name: "Ferris".to_owned(),
            fields: vec!["name".to_owned(), "email".to_owned()],
            trace: "abc".to_owned(),
        }
    );
}

#[tokio::test]
async fn decode_returns_declared_errors() {
    let router = users_router();
    let response = TestRequest::endpoint(&router, &UPDATE_USER, update_args(0))
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
    let Err(ClientError::Declared(errors)) = response.decode(&UPDATE_USER).await else {
        panic!("expected a declared error");
    };
    assert_eq!(
        errors.take::<NoSuchUser, _>().unwrap(),
        NoSuchUser { id: 0 }
    );
}

#[tokio::test]
#[should_panic(expected = "the endpoint `updateUser` isn't mounted on the service under test")]
async fn endpoint_names_an_unmounted_endpoint() {
    let router = router();
    let _ = TestRequest::endpoint(&router, &UPDATE_USER, update_args(7));
}

#[tokio::test]
async fn endpoint_uses_its_own_path_on_a_service_without_routes() {
    let echo = |request: http::Request<Body>| async move {
        http::Response::new(Body::from(request.uri().to_string()))
    };
    let response = TestRequest::endpoint(&echo, &UPDATE_USER, update_args(7))
        .send()
        .await;
    assert_eq!(response.text(), "/users/7?field=name&field=email");
}

struct Token;
impl Name for Token {
    const NAME: &'static str = "token";
}

struct TokenAuth;
impl Middleware for TokenAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
    type Security = (Bearer<Token>,);
}

struct TokenLayer;
impl SecurityLayer for TokenLayer {
    type Middleware = TokenAuth;

    async fn authenticate(
        &self,
        token: CredentialOf<TokenAuth>,
        _cx: &mut AuthCx<'_, TokenAuth>,
    ) -> AuthResult<TokenAuth> {
        if token.expose() == "secret" {
            Ok(())
        } else {
            Err(Errors::new(Unauthorized))
        }
    }
}

struct Private;
impl GroupDef for Private {
    const ID: &'static str = "private";
    type Api = ();
    type Middleware = (TokenAuth,);
}

type SecretApi = Endpoint<Input, response::Ok<String>, (), Private>;
const SECRET: SecretApi = Endpoint::get("secret", "/secret");

#[tokio::test]
async fn authenticate_sends_a_middleware_credential() {
    let router = Router::new().group(
        Group::<Private>::new()
            .middleware(TokenLayer)
            .with(SECRET.handle(|_req| async { Ok(Responses::new("hidden".to_owned())) })),
    );

    TestRequest::endpoint(&router, &SECRET, Args::default())
        .send()
        .await
        .assert_error::<Unauthorized>();

    let response = TestRequest::endpoint(&router, &SECRET, Args::default())
        .authenticate::<TokenAuth>(&Redacted::new("secret".to_owned()))
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(
        response
            .decode(&SECRET)
            .await
            .unwrap()
            .take::<String, _>()
            .unwrap(),
        "hidden"
    );
}

// Services other than a router -----------------------------------------------

#[tokio::test]
async fn sends_to_a_closure() {
    let echo = |request: http::Request<Body>| async move {
        let method = request.method().to_string();
        let body = request.into_body().collect().await.unwrap();
        http::Response::builder()
            .header("x-method", method)
            .body(Body::from(body))
            .unwrap()
    };
    let response = TestRequest::post(&echo, "/anything")
        .body("hi")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("x-method", "POST");
    assert_eq!(response.text(), "hi");
}

// Streaming responses --------------------------------------------------------

type ChunksApi = Endpoint<Input, response::Ok<Body>>;
const CHUNKS: ChunksApi = Endpoint::get("chunks", "/chunks");

type TicksApi = Endpoint<Input, response::Ok<Sse<u32>>>;
const TICKS: TicksApi = Endpoint::get("ticks", "/ticks");

fn streaming_router() -> Router {
    Router::new()
        .with(CHUNKS.handle(|_req| async {
            let chunks = stream::iter(["one", "two", "three"].map(Ok::<_, io::Error>));
            Ok(Responses::new(Body::from_stream(chunks)))
        }))
        .with(TICKS.handle(|_req| async {
            let events = stream::iter((1..=3).map(|n: u32| {
                Event::new(n)
                    .event("tick")
                    .id(n.to_string())
                    .retry(Duration::from_millis(500))
            }));
            Ok(Responses::new(Sse::new(events)))
        }))
}

#[tokio::test]
async fn send_streaming_reads_chunks_as_they_arrive() {
    let router = streaming_router();
    let mut stream = TestRequest::get(&router, "/chunks")
        .send_streaming()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(stream.next_chunk().await.unwrap(), "one");
    assert_eq!(stream.next_chunk().await.unwrap(), "two");
    let rest = stream.collect().await;
    assert_eq!(rest.text(), "three");
}

#[tokio::test]
async fn sse_events_parses_a_router_event_stream() {
    let router = streaming_router();
    let stream = TestRequest::get(&router, "/ticks").send_streaming().await;
    assert_eq!(stream.header("content-type"), Some("text/event-stream"));
    let events: Vec<SseEvent> = stream.sse_events().collect().await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].event.as_deref(), Some("tick"));
    assert_eq!(events[0].id.as_deref(), Some("1"));
    assert_eq!(events[0].retry, Some(500));
    assert_eq!(events[2].json::<u32>(), 3);
}

#[tokio::test]
async fn next_event_follows_the_event_stream_format() {
    // Lines split across chunks, every line terminator, comments, multi-line
    // data, a block without data and an unfinished event at the end.
    let raw = [
        ": a comment\r\n",
        "event: first\r\ndata: a\r\nda",
        "ta: b\r\nid: 1\r\n\r\n",
        "data:no space\rid\r\n\n",
        "event: ignored\n\n",
        "retry: soon\ndata\n\n",
        "data: unfinished\n",
    ];
    let body = move |_request: http::Request<Body>| async move {
        let chunks = stream::iter(raw.map(Ok::<_, io::Error>));
        http::Response::new(Body::from_stream(chunks))
    };
    let mut stream = TestRequest::get(&body, "/").send_streaming().await;

    assert_eq!(
        stream.next_event().await.unwrap(),
        SseEvent {
            event: Some("first".to_owned()),
            data: "a\nb".to_owned(),
            id: Some("1".to_owned()),
            retry: None,
        }
    );
    assert_eq!(
        stream.next_event().await.unwrap(),
        SseEvent {
            data: "no space".to_owned(),
            id: Some(String::new()),
            ..SseEvent::default()
        }
    );
    assert_eq!(stream.next_event().await.unwrap(), SseEvent::default());
    assert_eq!(stream.next_event().await, None);
}

#[derive(Clone)]
struct RequestTag(&'static str);

#[tokio::test]
async fn extension_reaches_the_service() {
    let service = |request: http::Request<Body>| async move {
        let tag = request
            .extensions()
            .get::<RequestTag>()
            .map_or("none", |tag| tag.0);
        http::Response::new(Body::from(tag))
    };
    let response = TestRequest::get(&service, "/")
        .extension(RequestTag("first"))
        .extension(RequestTag("second"))
        .send()
        .await;
    assert_eq!(response.text(), "second");
    assert_eq!(TestRequest::get(&service, "/").send().await.text(), "none");
}

#[tokio::test]
async fn extension_carries_a_spawner_to_the_router() {
    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    let sender = std::sync::Mutex::new(Some(sender));
    let router = Router::new().with(
        Endpoint::<Input>::get("detached", "/detached")
            .uninterruptible()
            .handle(|_req| async { Ok(Responses::empty()) }),
    );
    let spawner = ruse::Spawner::new(move |future| {
        if let Some(sender) = sender.lock().unwrap().take() {
            let _ = sender.send(());
        }
        tokio::spawn(future);
    });
    TestRequest::get(&router, "/detached")
        .extension(spawner)
        .send()
        .await
        .assert_status(StatusCode::NO_CONTENT);
    receiver.await.expect("the router used the spawner");
}

#[cfg(feature = "multipart")]
#[tokio::test]
async fn multipart_sends_a_typed_form() {
    #[derive(Debug, Deserialize, Serialize, Type)]
    struct Upload {
        title: String,
        tags: Vec<String>,
        avatar: ruse::File,
    }

    type UploadApi = Endpoint<Input<(), (), (), ruse::Multipart<Upload>>, response::Ok<String>>;
    const UPLOAD: UploadApi = Endpoint::post("upload", "/upload");

    let router = Router::new().with(UPLOAD.handle(|req: RequestOf<UploadApi>| async move {
        let form = req.payload;
        Ok(Responses::new(format!(
            "{} {:?} {} {}",
            form.title,
            form.tags,
            form.avatar.file_name().unwrap_or_default(),
            String::from_utf8_lossy(form.avatar.bytes())
        )))
    }));

    TestRequest::post(&router, "/upload")
        .multipart(&Upload {
            title: "Hello".to_owned(),
            tags: vec!["a".to_owned(), "b".to_owned()],
            avatar: ruse::File::new("me.txt", "text/plain", "face"),
        })
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&r#"Hello ["a", "b"] me.txt face"#);
}

#[tokio::test]
async fn header_all_reads_every_value_in_order() {
    let service = |_request: http::Request<Body>| async {
        http::Response::builder()
            .header("vary", "accept")
            .header("vary", "accept-encoding")
            .body(Body::empty())
            .unwrap()
    };
    let response = TestRequest::get(&service, "/").send().await;
    assert_eq!(response.header_all("vary"), ["accept", "accept-encoding"]);
    assert_eq!(response.header_all("etag"), Vec::<&str>::new());
    response
        .assert_header_all("vary", &["accept", "accept-encoding"])
        .assert_header_all("etag", &[]);
}

#[tokio::test]
#[should_panic(expected = "GET / returned different values for the header `vary`")]
async fn assert_header_all_names_the_header() {
    let service = |_request: http::Request<Body>| async {
        http::Response::builder()
            .header("vary", "accept")
            .body(Body::empty())
            .unwrap()
    };
    TestRequest::get(&service, "/")
        .send()
        .await
        .assert_header_all("vary", &["accept", "accept-encoding"]);
}

#[derive(Clone, Debug, PartialEq)]
struct ResponseTag(&'static str);

#[tokio::test]
async fn response_extensions_are_kept() {
    let service = |_request: http::Request<Body>| async {
        let mut response = http::Response::new(Body::from("hello"));
        response.extensions_mut().insert(ResponseTag("tagged"));
        response
    };
    let stream = TestRequest::get(&service, "/").send_streaming().await;
    assert_eq!(
        stream.extension::<ResponseTag>(),
        Some(&ResponseTag("tagged"))
    );
    let response = stream.collect().await;
    assert_eq!(
        response.extension::<ResponseTag>(),
        Some(&ResponseTag("tagged"))
    );
    assert!(response.extension::<RequestTag>().is_none());
}

#[tokio::test]
async fn size_hint_counts_the_unread_body() {
    let service = |_request: http::Request<Body>| async {
        http::Response::new(Body::from("data: 1\n\ndata: 2"))
    };
    let mut stream = TestRequest::get(&service, "/").send_streaming().await;
    assert_eq!(stream.size_hint().exact(), Some(16));
    assert_eq!(stream.next_event().await.unwrap().data, "1");
    // The unfinished second event is buffered, not lost.
    assert_eq!(stream.size_hint().exact(), Some(7));
}

#[tokio::test]
async fn try_next_chunk_returns_the_body_error() {
    let service = |_request: http::Request<Body>| async {
        http::Response::new(Body::from_stream(stream::iter([
            Ok(bytes::Bytes::from_static(b"first")),
            Err(io::Error::other("the stream broke")),
        ])))
    };
    let mut stream = TestRequest::get(&service, "/").send_streaming().await;
    assert_eq!(stream.try_next_chunk().await.unwrap().unwrap(), "first");
    let error = stream.try_next_chunk().await.unwrap().unwrap_err();
    assert!(error.to_string().contains("the stream broke"), "{error}");
}

#[tokio::test]
async fn header_value_sends_bytes_that_arent_text() {
    let service = |request: http::Request<Body>| async move {
        let raw = request.headers()["x-raw"].as_bytes().to_vec();
        http::Response::new(Body::from(raw))
    };
    let response = TestRequest::get(&service, "/")
        .header_value("x-raw", http::HeaderValue::from_bytes(b"caf\xe9").unwrap())
        .send()
        .await;
    assert_eq!(&response.body[..], b"caf\xe9");
}

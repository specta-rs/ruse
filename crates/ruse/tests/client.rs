//! The typed client, URL builder and test client.

use std::convert::Infallible;

use bytes::Bytes;
use futures_util::stream;
use http::{HeaderValue, StatusCode, header};
use ruse::{
    Body, Bytes as EncodedBytes, Endpoint, Errors, Form, Group, Headers, HttpStatus, Json,
    NoPayload, Path, Query, ReplyOf, RequestOf, Responses, Router, Text, WithHeaders,
    client::ClientError, errors::NotFound, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

// Types ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Debug, Serialize, Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct NamePath {
    name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Search {
    q: String,
    tag: Vec<String>,
    missing: Option<String>,
    page: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct EchoHeaders {
    #[serde(rename = "x-token")]
    token: String,
    #[serde(rename = "x-count")]
    count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct FormData {
    email: String,
    interests: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Location {
    location: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct NotFoundBody {
    message: String,
}

impl HttpStatus for NotFoundBody {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

// Endpoints -----------------------------------------------------------------

type JsonApi = Endpoint<Json<User>, response::Ok<User>>;
const JSON: JsonApi = Endpoint::post("json", "/json");

type FormApi = Endpoint<Form<FormData>, response::Ok<Text>>;
const FORM: FormApi = Endpoint::post("form", "/form");

type TextApi = Endpoint<Text, response::Ok<Text>>;
const TEXT: TextApi = Endpoint::post("text", "/text");

type FormResponseApi = Endpoint<(), response::Ok<Form<FormData>>>;
const FORM_RESPONSE: FormResponseApi = Endpoint::get("formResponse", "/form-response");

type BytesApi = Endpoint<EncodedBytes, response::Ok<EncodedBytes>>;
const BYTES: BytesApi = Endpoint::post("bytes", "/bytes");

type QueryApi = Endpoint<Query<Search>, response::Ok<Search>>;
const QUERY: QueryApi = Endpoint::get("search", "/search");

type HeadersApi = Endpoint<Headers<EchoHeaders>, response::Ok<EchoHeaders>>;
const HEADERS: HeadersApi = Endpoint::get("headers", "/headers");

type NameApi = Endpoint<Path<NamePath>, response::Ok<Text>>;
const NAME: NameApi = Endpoint::get("name", "/names/:name");

type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>>;
const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");

type CreateApi = Endpoint<Json<User>, response::Created<User, Location>>;
const CREATE: CreateApi = Endpoint::post("createUser", "/users");

type StreamApi = Endpoint<(), response::Ok<Body>>;
const STREAM: StreamApi = Endpoint::get("stream", "/stream");

type ErrorApi = Endpoint<Path<UserPath>, response::Ok<User>, response::Of<NotFoundBody>>;
const ERROR: ErrorApi = Endpoint::get("getUserError", "/errors/:id");

type NoContentApi = Endpoint<(), response::Ok<Text>, response::Of<NotFound>>;
const NO_CONTENT: NoContentApi =
    Endpoint::get("noContent", "/no-content").errors(NotFound::no_content());

type UnexpectedApi = Endpoint<(), response::Ok<Text>>;
const UNEXPECTED: UnexpectedApi = Endpoint::get("teapot", "/teapot");

type MapApi = Endpoint<(), response::Ok<Text>>;

type EmptyApi = Endpoint<(), ()>;
const EMPTY: EmptyApi = Endpoint::get("empty", "/empty");

// Handlers ------------------------------------------------------------------

async fn json(req: RequestOf<JsonApi>) -> ReplyOf<JsonApi> {
    Ok(Responses::new(req.payload))
}

async fn form(req: RequestOf<FormApi>) -> ReplyOf<FormApi> {
    assert_eq!(req.payload.email, "a b@example.com");
    assert_eq!(req.payload.interests, ["rust", "http"]);
    Ok(Responses::new("form ok".to_owned()))
}

async fn form_response(_: RequestOf<FormResponseApi>) -> ReplyOf<FormResponseApi> {
    Ok(Responses::new(FormData {
        email: "a b@example.com".to_owned(),
        interests: vec!["rust".to_owned(), "http".to_owned()],
    }))
}

async fn text(req: RequestOf<TextApi>) -> ReplyOf<TextApi> {
    Ok(Responses::new(req.payload.to_uppercase()))
}

async fn bytes(req: RequestOf<BytesApi>) -> ReplyOf<BytesApi> {
    Ok(Responses::new(req.payload))
}

async fn query(req: RequestOf<QueryApi>) -> ReplyOf<QueryApi> {
    Ok(Responses::new(req.query))
}

async fn headers(req: RequestOf<HeadersApi>) -> ReplyOf<HeadersApi> {
    Ok(Responses::new(req.headers))
}

async fn name(req: RequestOf<NameApi>) -> ReplyOf<NameApi> {
    Ok(Responses::new(req.path.name))
}

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    Ok(Responses::new(User {
        id: req.path.id,
        name: "ferris".to_owned(),
    }))
}

async fn create(_: RequestOf<CreateApi>) -> ReplyOf<CreateApi> {
    Ok(Responses::new(WithHeaders(
        User {
            id: 1,
            name: "ferris".to_owned(),
        },
        Location {
            location: "/users/1".to_owned(),
        },
    )))
}

async fn stream(_: RequestOf<StreamApi>) -> ReplyOf<StreamApi> {
    let chunks = stream::iter([
        Ok::<_, Infallible>(Bytes::from_static(b"hello ")),
        Ok(Bytes::from_static(b"world")),
    ]);
    Ok(Responses::new(Body::from_stream(chunks)))
}

async fn error(_: RequestOf<ErrorApi>) -> ReplyOf<ErrorApi> {
    Err(Errors::new(NotFoundBody {
        message: "missing".to_owned(),
    }))
}

async fn no_content(_: RequestOf<NoContentApi>) -> ReplyOf<NoContentApi> {
    Err(Errors::new(NotFound))
}

async fn empty(_: RequestOf<EmptyApi>) -> ReplyOf<EmptyApi> {
    Ok(Responses::empty())
}

async fn teapot(_: RequestOf<UnexpectedApi>) -> ReplyOf<UnexpectedApi> {
    Ok(Responses::raw(
        http::Response::builder()
            .status(StatusCode::IM_A_TEAPOT)
            .body(Body::from("short and stout"))
            .unwrap(),
    ))
}

// Tests ---------------------------------------------------------------------

#[tokio::test]
async fn json_payload_and_response_round_trip() {
    let client = ruse::test::client(Router::new().with(JSON.handle(json)));
    let user = User {
        id: 7,
        name: "ferris".to_owned(),
    };
    let responses = JSON
        .call(&client, ruse::client::Args::new((), (), (), user.clone()))
        .await
        .unwrap();
    let echo = responses.take::<User, 0>().unwrap();
    assert_eq!(echo, user);
}

#[tokio::test]
async fn form_text_and_bytes_round_trip() {
    let router = Router::new()
        .with(FORM.handle(form))
        .with(FORM_RESPONSE.handle(form_response))
        .with(TEXT.handle(text))
        .with(BYTES.handle(bytes));
    let client = ruse::test::client(router);

    let form = FormData {
        email: "a b@example.com".to_owned(),
        interests: vec!["rust".to_owned(), "http".to_owned()],
    };
    let body = FORM
        .call(&client, ruse::client::Args::new((), (), (), form))
        .await
        .unwrap()
        .take::<String, 0>()
        .unwrap();
    assert_eq!(body, "form ok");

    let decoded = FORM_RESPONSE
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<FormData, 0>()
        .unwrap();
    assert_eq!(decoded.interests, ["rust", "http"]);

    let body = TEXT
        .call(
            &client,
            ruse::client::Args::new((), (), (), "plain text".to_owned()),
        )
        .await
        .unwrap()
        .take::<String, 0>()
        .unwrap();
    assert_eq!(body, "PLAIN TEXT");

    let raw = vec![0, 1, 2, 255];
    let body = BYTES
        .call(
            &client,
            ruse::client::Args::new((), (), (), Bytes::from(raw.clone())),
        )
        .await
        .unwrap()
        .take::<Bytes, 0>()
        .unwrap();
    assert_eq!(body, Bytes::from(raw));
}

#[tokio::test]
async fn query_and_headers_round_trip() {
    let router = Router::new()
        .with(QUERY.handle(query))
        .with(HEADERS.handle(headers));
    let client = ruse::test::client(router);

    let search = Search {
        q: "a b&c".to_owned(),
        tag: vec!["x".to_owned(), "y".to_owned()],
        missing: None,
        page: Some(2),
    };
    let echo = QUERY
        .call(
            &client,
            ruse::client::Args::new((), search.clone(), (), NoPayload),
        )
        .await
        .unwrap()
        .take::<Search, 0>()
        .unwrap();
    assert_eq!(echo, search);

    let typed = EchoHeaders {
        token: "secret".to_owned(),
        count: 3,
    };
    let echo = HEADERS
        .call(
            &client,
            ruse::client::Args::new((), (), typed.clone(), NoPayload),
        )
        .await
        .unwrap()
        .take::<EchoHeaders, 0>()
        .unwrap();
    assert_eq!(echo, typed);
}

#[tokio::test]
async fn path_parameters_are_percent_encoded() {
    let client = ruse::test::client(Router::new().with(NAME.handle(name)));
    let name = "a b/c?d&e%f#g".to_owned();
    let echo = NAME
        .call(
            &client,
            ruse::client::Args::new(NamePath { name: name.clone() }, (), (), NoPayload),
        )
        .await
        .unwrap()
        .take::<String, 0>()
        .unwrap();
    assert_eq!(echo, name);
}

#[tokio::test]
async fn declared_errors_come_back_typed() {
    let client = ruse::test::client(Router::new().with(ERROR.handle(error)));
    let error = ERROR
        .call(
            &client,
            ruse::client::Args::new(UserPath { id: 1 }, (), (), NoPayload),
        )
        .await
        .unwrap_err();
    let ClientError::Declared(errors) = error else {
        panic!("expected a declared error, got {error:?}");
    };
    let body = errors.take::<NotFoundBody, 0>().unwrap();
    assert_eq!(body.message, "missing");
}

#[tokio::test]
async fn bodyless_errors_are_recreated() {
    let client = ruse::test::client(Router::new().with(NO_CONTENT.handle(no_content)));
    let error = NO_CONTENT
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap_err();
    let ClientError::Declared(errors) = error else {
        panic!("expected a declared error, got {error:?}");
    };
    assert!(errors.is::<NotFound, 0>());
    assert!(errors.get::<NotFound, 0>().is_some());
    assert_eq!(errors.take::<NotFound, 0>().unwrap(), NotFound);
}

#[tokio::test]
async fn responses_with_headers_round_trip() {
    let client = ruse::test::client(Router::new().with(CREATE.handle(create)));
    let (responses, parts) = CREATE
        .call_with_raw(
            &client,
            ruse::client::Args::new(
                (),
                (),
                (),
                User {
                    id: 0,
                    name: "ignored".to_owned(),
                },
            ),
        )
        .await
        .unwrap();
    assert_eq!(parts.status, StatusCode::CREATED);
    let WithHeaders(user, location) = responses.take::<WithHeaders<User, Location>, 0>().unwrap();
    assert_eq!(user.id, 1);
    assert_eq!(location.location, "/users/1");
}

#[tokio::test]
async fn streamed_bodies_are_returned_as_body() {
    let client = ruse::test::client(Router::new().with(STREAM.handle(stream)));
    let responses = STREAM
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap();
    let body = responses.take::<Body, 0>().unwrap();
    assert_eq!(
        body.collect().await.unwrap(),
        Bytes::from_static(b"hello world")
    );
}

#[tokio::test]
async fn a_server_400_is_a_decode_failure() {
    let client = ruse::test::client(Router::new().with(JSON.handle(json)));
    let client = client.map_request(|mut request| {
        *request.body_mut() = Body::from("{");
        request
    });
    let error = JSON
        .call(
            &client,
            ruse::client::Args::new(
                (),
                (),
                (),
                User {
                    id: 1,
                    name: "ferris".to_owned(),
                },
            ),
        )
        .await
        .unwrap_err();
    let ClientError::DecodeFailed(error) = error else {
        panic!("expected a decode failure, got {error:?}");
    };
    assert_eq!(error.location, ruse::DecodeLocation::Body);
}

#[tokio::test]
async fn an_undeclared_status_is_unexpected() {
    let client = ruse::test::client(Router::new().with(UNEXPECTED.handle(teapot)));
    let error = UNEXPECTED
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap_err();
    let ClientError::Unexpected { status, body, .. } = error else {
        panic!("expected an undeclared status, got {error:?}");
    };
    assert_eq!(status, StatusCode::IM_A_TEAPOT);
    assert_eq!(body, Bytes::from_static(b"short and stout"));
}

#[tokio::test]
async fn an_endpoint_without_responses_is_empty() {
    let client = ruse::test::client(Router::new().with(EMPTY.handle(empty)));
    let responses = EMPTY
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap();
    let _ = responses;
}

#[tokio::test]
async fn routes_apply_group_and_nest_prefixes() {
    let api = Router::new().group(
        Group::new("users")
            .prefix("/api")
            .with(GET_USER.handle(get_user)),
    );
    let router = Router::new().nest("/v1", api);
    let client = ruse::test::client(router);

    // The endpoint's own path is relative; the client's routes make it full.
    assert_eq!(GET_USER.url(&UserPath { id: 3 }, &()), "/users/3");
    let user = GET_USER
        .call(
            &client,
            ruse::client::Args::new(UserPath { id: 3 }, (), (), NoPayload),
        )
        .await
        .unwrap()
        .take::<User, 0>()
        .unwrap();
    assert_eq!(user.id, 3);
}

#[tokio::test]
async fn an_endpoint_mounted_twice_is_ambiguous() {
    let router = Router::new()
        .group(Group::new("a").prefix("/a").with(GET_USER.handle(get_user)))
        .group(Group::new("b").prefix("/b").with(GET_USER.handle(get_user)));
    let client = ruse::test::client(router);
    let error = GET_USER
        .call(
            &client,
            ruse::client::Args::new(UserPath { id: 1 }, (), (), NoPayload),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::Route(_)), "got {error:?}");
}

#[test]
fn the_url_builder_encodes_paths_and_queries() {
    assert_eq!(GET_USER.url(&UserPath { id: 7 }, &()), "/users/7");

    let prefixed = GetUserApi::get("prefixed", "/users/:id").prefix("/v1");
    assert_eq!(prefixed.url(&UserPath { id: 7 }, &()), "/v1/users/7");

    let special = NAME.url(
        &NamePath {
            name: "a b/c".to_owned(),
        },
        &(),
    );
    assert_eq!(special, "/names/a%20b%2Fc");

    let search = Search {
        q: "a b&c".to_owned(),
        tag: vec!["x".to_owned(), "y".to_owned()],
        missing: None,
        page: Some(2),
    };
    assert_eq!(
        QUERY.url(&(), &search),
        "/search?page=2&q=a+b%26c&tag=x&tag=y"
    );

    assert_eq!(Endpoint::<()>::get("ping", "/ping").url(&(), &()), "/ping");
}

#[tokio::test]
async fn request_and_response_transformations_run() {
    let router = Router::new().with(MapApi::get("map", "/map").handle(
        |req: RequestOf<MapApi>| async move {
            let seen = req
                .raw()
                .headers
                .get("x-map")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("missing");
            Ok(Responses::new(seen.to_owned()))
        },
    ));
    let client = ruse::test::client(router)
        .map_request(|mut request| {
            request
                .headers_mut()
                .insert("x-map", HeaderValue::from_static("yes"));
            request
        })
        .map_response(|mut response| {
            response
                .headers_mut()
                .insert("x-seen", HeaderValue::from_static("1"));
            response
        });
    let (responses, parts) = MapApi::get("map", "/map")
        .call_with_raw(&client, ruse::client::Args::default())
        .await
        .unwrap();
    assert_eq!(responses.take::<String, 0>().unwrap(), "yes");
    assert_eq!(parts.headers.get("x-seen").unwrap(), "1");
}

#[tokio::test]
async fn the_three_response_modes_agree() {
    let client = ruse::test::client(Router::new().with(JSON.handle(json)));
    let args = || {
        ruse::client::Args::new(
            (),
            (),
            (),
            User {
                id: 2,
                name: "ferris".to_owned(),
            },
        )
    };

    let user = JSON
        .call(&client, args())
        .await
        .unwrap()
        .take::<User, 0>()
        .unwrap();
    assert_eq!(user.id, 2);

    let (responses, parts) = JSON.call_with_raw(&client, args()).await.unwrap();
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(
        parts.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    assert_eq!(responses.take::<User, 0>().unwrap().id, 2);

    let raw = JSON.call_raw(&client, args()).await.unwrap();
    let (parts, body) = raw.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    let body = body.collect().await.unwrap();
    let body: User = serde_json::from_slice(&body).unwrap();
    assert_eq!(body.id, 2);
}

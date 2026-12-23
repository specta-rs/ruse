//! The typed client, URL builder and test client.

use std::convert::Infallible;

use bytes::Bytes;
use futures_util::stream;
use http::{HeaderValue, StatusCode, header};
use ruse::{
    Body, Bytes as EncodedBytes, Endpoint, Errors, Form, Group, HttpStatus, Input, Json, NoPayload,
    ReplyOf, RequestOf, Responses, Router, Text, WithHeaders, client::ClientError,
    errors::NotFound, response,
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Location {
    location: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Health {
    ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Tags {
    #[serde(rename = "x-tag")]
    tags: Vec<String>,
}

/// A header value whose serializer fails, so the client has something to
/// report instead of silently dropping the header.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Type)]
struct FailingHeaders {
    #[serde(rename = "x-bad")]
    value: String,
}

impl Serialize for FailingHeaders {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("this header cannot be encoded"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct MyBadRequest {
    reason: String,
}

impl HttpStatus for MyBadRequest {
    const STATUS: StatusCode = StatusCode::BAD_REQUEST;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct VecPath {
    tag: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct NotFoundBody {
    message: String,
}

impl HttpStatus for NotFoundBody {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

// Endpoints -----------------------------------------------------------------

type JsonApi = Endpoint<Input<(), (), (), Json<User>>, response::Ok<User>>;
const JSON: JsonApi = Endpoint::post("json", "/json");

type FormApi = Endpoint<Input<(), (), (), Form<FormData>>, response::Ok<Text>>;
const FORM: FormApi = Endpoint::post("form", "/form");

type TextApi = Endpoint<Input<(), (), (), Text>, response::Ok<Text>>;
const TEXT: TextApi = Endpoint::post("text", "/text");

type FormResponseApi = Endpoint<Input, response::Ok<Form<FormData>>>;
const FORM_RESPONSE: FormResponseApi = Endpoint::get("formResponse", "/form-response");

type BytesApi = Endpoint<Input<(), (), (), EncodedBytes>, response::Ok<EncodedBytes>>;
const BYTES: BytesApi = Endpoint::post("bytes", "/bytes");

type QueryApi = Endpoint<Input<(), Search>, response::Ok<Search>>;
const QUERY: QueryApi = Endpoint::get("search", "/search");

type HeadersApi = Endpoint<Input<(), (), EchoHeaders>, response::Ok<EchoHeaders>>;
const HEADERS: HeadersApi = Endpoint::get("headers", "/headers");

type NameApi = Endpoint<Input<NamePath>, response::Ok<Text>>;
const NAME: NameApi = Endpoint::get("name", "/names/:name");

type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>>;
const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");

type CreateApi = Endpoint<Input<(), (), (), Json<User>>, response::Created<User, Location>>;
const CREATE: CreateApi = Endpoint::post("createUser", "/users");

type StreamApi = Endpoint<Input, response::Ok<Body>>;
const STREAM: StreamApi = Endpoint::get("stream", "/stream");

type ErrorApi = Endpoint<Input<UserPath>, response::Ok<User>, response::Of<NotFoundBody>>;
const ERROR: ErrorApi = Endpoint::get("getUserError", "/errors/:id");

type NoContentApi = Endpoint<Input, response::Ok<Text>, response::Of<NotFound>>;
const NO_CONTENT: NoContentApi =
    Endpoint::get("noContent", "/no-content").errors(NotFound::no_content());

type UnexpectedApi = Endpoint<Input, response::Ok<Text>>;
const UNEXPECTED: UnexpectedApi = Endpoint::get("teapot", "/teapot");

type MapApi = Endpoint<Input, response::Ok<Text>>;

type EmptyApi = Endpoint<Input, ()>;
const EMPTY: EmptyApi = Endpoint::get("empty", "/empty");

type HeadApi = Endpoint<Input, response::Ok<(), Location>>;
const HEAD: HeadApi = Endpoint::head("head", "/head");

type HeadBodyApi = Endpoint<Input, response::Ok<Text>>;
const HEAD_BODY: HeadBodyApi = Endpoint::head("headBody", "/head-body");

type NoContentHeadersApi = Endpoint<Input, response::NoContent<(), Location>>;
const NO_CONTENT_HEADERS: NoContentHeadersApi =
    Endpoint::get("noContentHeaders", "/no-content-headers")
        .responses(response::NoContent::<(), Location>::new().no_content());

type NotModifiedApi = Endpoint<Input, response::NotModified<(), Location>>;
const NOT_MODIFIED: NotModifiedApi = Endpoint::get("notModified", "/not-modified");

type NoContentDefaultApi = Endpoint<Input, response::NoContent<Health, Location>>;
const NO_CONTENT_DEFAULT: NoContentDefaultApi =
    Endpoint::get("noContentDefault", "/no-content-default")
        .responses(response::NoContent::<Health, Location>::new().no_content());

type TagsResponseApi = Endpoint<Input, response::Ok<Text, Tags>>;
const TAGS_RESPONSE: TagsResponseApi = Endpoint::get("tagsResponse", "/tags-response");

type FailingHeadersApi = Endpoint<Input<(), (), FailingHeaders>, response::Ok<Text>>;
const FAILING_HEADERS: FailingHeadersApi = Endpoint::get("failingHeaders", "/failing-headers");

type DeclaredBadRequestApi =
    Endpoint<Input<(), (), (), Json<Health>>, response::Ok<Health>, response::Of<MyBadRequest>>;
const DECLARED_BAD_REQUEST: DeclaredBadRequestApi =
    Endpoint::post("declaredBadRequest", "/declared-bad-request");

type VecPathApi = Endpoint<Input<VecPath>, response::Ok<Text>>;
const VEC_PATH: VecPathApi = Endpoint::get("vecPath", "/vec/:tag");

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

async fn head(_: RequestOf<HeadApi>) -> ReplyOf<HeadApi> {
    Ok(Responses::new(WithHeaders(
        (),
        Location {
            location: "/next".to_owned(),
        },
    )))
}

async fn head_body(_: RequestOf<HeadBodyApi>) -> ReplyOf<HeadBodyApi> {
    Ok(Responses::new(
        "a HEAD response never sends this".to_owned(),
    ))
}

async fn no_content_headers(_: RequestOf<NoContentHeadersApi>) -> ReplyOf<NoContentHeadersApi> {
    Ok(Responses::new(WithHeaders(
        (),
        Location {
            location: "/next".to_owned(),
        },
    )))
}

async fn not_modified(_: RequestOf<NotModifiedApi>) -> ReplyOf<NotModifiedApi> {
    Ok(Responses::new(WithHeaders(
        (),
        Location {
            location: "/next".to_owned(),
        },
    )))
}

async fn no_content_default(_: RequestOf<NoContentDefaultApi>) -> ReplyOf<NoContentDefaultApi> {
    Ok(Responses::new(WithHeaders(
        Health { ok: true },
        Location {
            location: "/next".to_owned(),
        },
    )))
}

async fn tags_response(_: RequestOf<TagsResponseApi>) -> ReplyOf<TagsResponseApi> {
    Ok(Responses::new(WithHeaders(
        "ok".to_owned(),
        Tags {
            tags: vec!["a".to_owned(), "b".to_owned()],
        },
    )))
}

async fn failing_headers(req: RequestOf<FailingHeadersApi>) -> ReplyOf<FailingHeadersApi> {
    Ok(Responses::new(req.headers.value))
}

async fn declared_bad_request(
    req: RequestOf<DeclaredBadRequestApi>,
) -> ReplyOf<DeclaredBadRequestApi> {
    Ok(Responses::new(req.payload))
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
    let echo = responses.take::<User, _>().unwrap();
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
        .take::<String, _>()
        .unwrap();
    assert_eq!(body, "form ok");

    let decoded = FORM_RESPONSE
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<FormData, _>()
        .unwrap();
    assert_eq!(decoded.interests, ["rust", "http"]);

    let body = TEXT
        .call(
            &client,
            ruse::client::Args::new((), (), (), "plain text".to_owned()),
        )
        .await
        .unwrap()
        .take::<String, _>()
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
        .take::<Bytes, _>()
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
        .take::<Search, _>()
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
        .take::<EchoHeaders, _>()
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
        .take::<String, _>()
        .unwrap();
    assert_eq!(echo, name);

    // A `.` or `..` parameter must stay one literal segment rather than
    // being resolved as path navigation.
    for dot in [".", ".."] {
        let echo = NAME
            .call(
                &client,
                ruse::client::Args::new(
                    NamePath {
                        name: dot.to_owned(),
                    },
                    (),
                    (),
                    NoPayload,
                ),
            )
            .await
            .unwrap()
            .take::<String, _>()
            .unwrap();
        assert_eq!(echo, dot);
    }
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
    let body = errors.take::<NotFoundBody, _>().unwrap();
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
    assert!(errors.is::<NotFound, _>());
    assert!(errors.get::<NotFound, _>().is_some());
    assert_eq!(errors.take::<NotFound, _>().unwrap(), NotFound);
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
    let WithHeaders(user, location) = responses.take::<WithHeaders<User, Location>, _>().unwrap();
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
    let body = responses.take::<Body, _>().unwrap();
    assert_eq!(
        body.collect().await.unwrap(),
        Bytes::from_static(b"hello world")
    );
}

#[tokio::test]
async fn a_server_400_is_a_decode_failure() {
    let client = ruse::test::client(Router::new().with(JSON.handle(json)));
    let client = client.map_request(|_cx, mut request| {
        *request.body_mut() = Body::from("{");
        std::future::ready(request)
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

struct ApiUsers;
impl ruse::GroupDef for ApiUsers {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/api");
    type Api = ();
    type Middleware = ();
}

const API_USER: Endpoint<Input<UserPath>, response::Ok<User>, (), ApiUsers> =
    Endpoint::get("getUser", "/users/:id");

#[tokio::test]
async fn routes_apply_group_and_nest_prefixes() {
    let api = Router::new().group(Group::<ApiUsers>::new().with(API_USER.handle(get_user)));
    let router = Router::new().nest("/v1", api);
    let client = ruse::test::client(router);

    // The group's prefix is part of the endpoint's type, so the URL builder
    // knows it; the client's routes add the `nest` prefix.
    assert_eq!(API_USER.url(&UserPath { id: 3 }, &()), "/api/users/3");
    let user = API_USER
        .call(
            &client,
            ruse::client::Args::new(UserPath { id: 3 }, (), (), NoPayload),
        )
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 3);
}

#[tokio::test]
async fn an_endpoint_mounted_twice_is_ambiguous() {
    // Nesting doesn't namespace operation ids the way a group does, so this
    // router fails validation; the client is built without it to show the
    // ambiguity is still reported.
    let router = Router::new()
        .nest("/a", Router::new().with(GET_USER.handle(get_user)))
        .nest("/b", Router::new().with(GET_USER.handle(get_user)));
    let table = ruse::client::Routes::of(&router);
    let client = ruse::client::Client::new(ruse::test::RouterTransport::new(router)).routes(table);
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

    assert_eq!(
        Endpoint::<Input>::get("ping", "/ping").url(&(), &()),
        "/ping"
    );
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
        .map_request(|_cx, mut request| {
            request
                .headers_mut()
                .insert("x-map", HeaderValue::from_static("yes"));
            std::future::ready(request)
        })
        .map_response(|_cx, mut response| {
            response
                .headers_mut()
                .insert("x-seen", HeaderValue::from_static("1"));
            std::future::ready(response)
        });
    let (responses, parts) = MapApi::get("map", "/map")
        .call_with_raw(&client, ruse::client::Args::default())
        .await
        .unwrap();
    assert_eq!(responses.take::<String, _>().unwrap(), "yes");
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
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 2);

    let (responses, parts) = JSON.call_with_raw(&client, args()).await.unwrap();
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(
        parts.headers.get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    assert_eq!(responses.take::<User, _>().unwrap().id, 2);

    let raw = JSON.call_raw(&client, args()).await.unwrap();
    let (parts, body) = raw.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    let body = body.collect().await.unwrap();
    let body: User = serde_json::from_slice(&body).unwrap();
    assert_eq!(body.id, 2);
}

// -- response size limits ---------------------------------------------------
//
// A buffered response is read into memory, so the client limits it to
// `DEFAULT_MAX_SIZE` unless `max_response_size` changes it. A streamed `Body`
// response is handed over as it arrives, with the limit applied to the body
// itself.

#[tokio::test]
async fn a_buffered_response_over_the_limit_is_too_large() {
    let client =
        ruse::test::client(Router::new().with(JSON.handle(json))).max_response_size(Some(8));
    let args = || {
        ruse::client::Args::new(
            (),
            (),
            (),
            User {
                id: 1,
                name: "ferris".to_owned(),
            },
        )
    };

    let error = JSON.call(&client, args()).await.unwrap_err();
    assert!(
        matches!(error, ClientError::TooLarge { limit: 8 }),
        "got {error:?}"
    );

    // `call_with_raw` decodes too, so the same limit applies.
    let error = JSON.call_with_raw(&client, args()).await.unwrap_err();
    assert!(
        matches!(error, ClientError::TooLarge { limit: 8 }),
        "got {error:?}"
    );
}

#[tokio::test]
async fn a_buffered_response_under_the_limit_decodes() {
    let client =
        ruse::test::client(Router::new().with(JSON.handle(json))).max_response_size(Some(1024));
    let user = JSON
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
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 1);
}

#[tokio::test]
async fn a_none_response_limit_disables_the_limit() {
    let client = ruse::test::client(Router::new().with(JSON.handle(json)))
        .max_response_size(Some(1))
        .max_response_size(None);
    let user = JSON
        .call(
            &client,
            ruse::client::Args::new(
                (),
                (),
                (),
                User {
                    id: 3,
                    name: "ferris".to_owned(),
                },
            ),
        )
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 3);
}

#[tokio::test]
async fn a_streamed_body_errors_past_the_limit() {
    let client =
        ruse::test::client(Router::new().with(STREAM.handle(stream))).max_response_size(Some(5));
    let body = STREAM
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<Body, _>()
        .unwrap();
    // The first chunk is already larger than the limit.
    let error = body.collect().await.unwrap_err();
    assert!(
        error.to_string().contains("larger than its limit"),
        "{error}"
    );
}

#[tokio::test]
async fn call_raw_ignores_the_limit() {
    let client =
        ruse::test::client(Router::new().with(JSON.handle(json))).max_response_size(Some(1));
    let body = JSON
        .call_raw(
            &client,
            ruse::client::Args::new(
                (),
                (),
                (),
                User {
                    id: 4,
                    name: "ferris".to_owned(),
                },
            ),
        )
        .await
        .unwrap()
        .into_body();
    let bytes = body.collect().await.unwrap();
    let user: User = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(user.id, 4);
}

// -- HEAD and bodyless responses -------------------------------------------
//
// A response to `HEAD` never has a body (RFC 9110 §9.3.2), so the client must
// build the declared value like a bodyless declaration instead of decoding an
// empty body. Bodyless declarations (204, 304 and `no_content`) still have
// typed headers, and those come from the response rather than `H::default()`.

#[tokio::test]
async fn a_head_response_is_bodyless_and_keeps_its_typed_headers() {
    let client = ruse::test::client(Router::new().with(HEAD.handle(head)));
    let WithHeaders((), location) = HEAD
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<(), Location>, _>()
        .unwrap();
    assert_eq!(location.location, "/next");
}

#[tokio::test]
async fn a_head_response_with_a_body_does_not_decode_one() {
    let client = ruse::test::client(Router::new().with(HEAD_BODY.handle(head_body)));
    let error = HEAD_BODY
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap_err();
    // The value of a non-unit body can't be recreated without bytes. The
    // client must say so rather than reporting a JSON EOF for an empty body.
    let ClientError::Decode(message) = error else {
        panic!("expected a decode failure, got {error:?}");
    };
    assert!(message.contains("can't be recreated"), "{message}");
}

#[tokio::test]
async fn a_no_content_response_keeps_its_typed_headers() {
    let client =
        ruse::test::client(Router::new().with(NO_CONTENT_HEADERS.handle(no_content_headers)));
    let WithHeaders((), location) = NO_CONTENT_HEADERS
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<(), Location>, _>()
        .unwrap();
    assert_eq!(location.location, "/next");
}

#[tokio::test]
async fn a_not_modified_response_keeps_its_typed_headers() {
    let client = ruse::test::client(Router::new().with(NOT_MODIFIED.handle(not_modified)));
    let WithHeaders((), location) = NOT_MODIFIED
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<(), Location>, _>()
        .unwrap();
    assert_eq!(location.location, "/next");
}

#[tokio::test]
async fn a_no_content_body_is_recreated_from_its_default() {
    let client =
        ruse::test::client(Router::new().with(NO_CONTENT_DEFAULT.handle(no_content_default)));
    let WithHeaders(health, location) = NO_CONTENT_DEFAULT
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<Health, Location>, _>()
        .unwrap();
    assert_eq!(health, Health::default());
    assert_eq!(location.location, "/next");
}

// -- response header lists --------------------------------------------------
//
// The server sends a list header as one line joined with ", ". The client must
// split it back into elements instead of decoding the whole line as one value.

#[tokio::test]
async fn a_response_header_list_is_split_into_elements() {
    let client = ruse::test::client(Router::new().with(TAGS_RESPONSE.handle(tags_response)));
    let WithHeaders(_, decoded) = TAGS_RESPONSE
        .call(&client, ruse::client::Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<String, Tags>, _>()
        .unwrap();
    assert_eq!(decoded.tags, ["a".to_owned(), "b".to_owned()]);
}

// -- a declared 400 error and the default decode error ----------------------
//
// `ClientError::DecodeFailed` promises that a `400` carrying the default
// `DecodeError` body comes back as `DecodeFailed`, even when the endpoint
// declares a different `400` error whose body doesn't decode.

#[tokio::test]
async fn a_server_decode_error_wins_over_a_declared_400_error() {
    let client =
        ruse::test::client(Router::new().with(DECLARED_BAD_REQUEST.handle(declared_bad_request)))
            .map_request(|_cx, mut request| {
                *request.body_mut() = Body::from("{");
                std::future::ready(request)
            });
    let error = DECLARED_BAD_REQUEST
        .call(
            &client,
            ruse::client::Args::new((), (), (), Health { ok: true }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ClientError::DecodeFailed(_)),
        "expected DecodeFailed, got {error:?}"
    );
}

// -- the URL builder --------------------------------------------------------

#[test]
fn dot_path_segments_are_percent_encoded() {
    let endpoint = Endpoint::<Input<NamePath>>::get("dots", "/names/:name");
    assert_eq!(
        endpoint.url(
            &NamePath {
                name: ".".to_owned()
            },
            &()
        ),
        "/names/%2E"
    );
    assert_eq!(
        endpoint.url(
            &NamePath {
                name: "..".to_owned()
            },
            &()
        ),
        "/names/%2E%2E"
    );
    // Dots inside a larger segment stay as they are; only navigation is
    // escaped.
    assert_eq!(
        endpoint.url(
            &NamePath {
                name: "a.b".to_owned()
            },
            &()
        ),
        "/names/a.b"
    );
}

#[tokio::test]
async fn a_header_that_cannot_be_serialized_is_an_encode_error() {
    let client = ruse::test::client(Router::new().with(FAILING_HEADERS.handle(failing_headers)));
    let error = FAILING_HEADERS
        .call(
            &client,
            ruse::client::Args::new(
                (),
                (),
                FailingHeaders {
                    value: "value".to_owned(),
                },
                NoPayload,
            ),
        )
        .await
        .unwrap_err();
    let ClientError::Encode(message) = error else {
        panic!("expected an encoding error, got {error:?}");
    };
    assert!(message.contains("cannot be encoded"), "{message}");
}

#[test]
fn try_url_reports_a_value_it_cannot_encode() {
    let path = VecPath {
        tag: vec!["a".to_owned(), "b".to_owned()],
    };
    // `url` keeps its `String` signature and documents the empty result;
    // `try_url` reports the encoding error.
    assert_eq!(VEC_PATH.url(&path, &()), "");
    let error = VEC_PATH.try_url(&path, &()).unwrap_err();
    assert!(error.contains("not a scalar"), "{error}");
}

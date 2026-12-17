//! Router matching and runtime behaviour, driven directly with `http` values.

use http::{HeaderMap, HeaderValue, Request as HttpRequest, Response as HttpResponse, StatusCode};
use ruse::{
    Annotation, Body, Bytes, DecodeError, DecodeLocation, Endpoint, Errors, Headers, HttpStatus,
    Json, NoPayload, Path, Payload, Query, ReplyOf, Request, RequestOf, Response, Responses,
    Result, Router, WithHeaders, client::Args, response, status,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Deserialize, Type)]
struct ListQuery {
    page: Option<u32>,
    tag: Vec<String>,
}

/// Every field kind a query can have, for the absent-list rule: a list is
/// empty when its key is absent, an `Option` stays `None` and a
/// `#[serde(default)]` scalar keeps its default.
#[derive(Debug, Serialize, Deserialize, Type)]
struct SearchQuery {
    term: String,
    #[serde(default = "default_limit")]
    limit: u32,
    tags: Option<Vec<String>>,
    ids: Vec<u32>,
}

const fn default_limit() -> u32 {
    10
}

#[derive(Debug, Serialize, Deserialize, Type)]
struct Search {
    term: String,
    limit: u32,
    tags: Option<Vec<String>>,
    ids: Vec<u32>,
}

#[derive(Deserialize, Type)]
struct RequestHeaders {
    #[serde(rename = "x-request-id")]
    request_id: Option<String>,
}

#[derive(Deserialize, Type)]
struct CountHeaders {
    #[serde(rename = "x-count")]
    count: u32,
}

#[derive(Deserialize, Type)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Deserialize, Type, Default)]
struct User {
    id: u32,
    name: String,
}

#[derive(Serialize, Deserialize, Type)]
struct UserPage {
    page: u32,
    tags: Vec<String>,
}

#[derive(Serialize, Deserialize, Type)]
struct Count {
    count: u32,
}

#[derive(Serialize, Deserialize, Type)]
struct Queued {
    job_id: u32,
}

#[derive(Serialize, Deserialize, Type)]
struct Teapot {
    message: String,
}

#[derive(Serialize, Deserialize, Type)]
struct Location {
    location: String,
}

#[derive(Serialize, Deserialize, Type)]
struct NotFound {
    id: u32,
}

impl HttpStatus for NotFound {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

#[derive(Serialize, Deserialize, Type)]
struct ValidationError {
    message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

#[derive(Serialize, Deserialize, Type)]
struct Unauthorized;

type GetUserIn = (Path<UserPath>, Headers<RequestHeaders>);

const GET_USER: Endpoint<GetUserIn, (response::Ok<User>,), (response::Of<NotFound>,)> =
    Endpoint::get("getUser", "/users/:id");

type ListUsersIn = Query<ListQuery>;

const LIST_USERS: Endpoint<ListUsersIn, (response::Ok<UserPage>,)> =
    Endpoint::get("listUsers", "/users");

const SEARCH: Endpoint<Query<SearchQuery>, (response::Ok<Search>,)> =
    Endpoint::get("search", "/search");

type CreateUserApi = Endpoint<
    Json<CreateUser>,
    (
        response::Created<User, Location>,
        response::Accepted<Queued>,
    ),
    (
        response::Of<ValidationError>,
        response::Unauthorized<Unauthorized>,
    ),
>;

const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");

const DELETE_USER: Endpoint<Path<UserPath>> = Endpoint::delete("deleteUser", "/users/:id");

type CountIn = Headers<CountHeaders>;

const COUNT: Endpoint<CountIn, (response::Ok<Count>,)> = Endpoint::get("count", "/count");

const EMPTY: Endpoint<(), (response::Ok,)> = Endpoint::get("empty", "/empty");

const PROTECTED: Endpoint<(), (), (response::Unauthorized<Unauthorized>,)> =
    Endpoint::post("protected", "/protected");

/// A status type, which `cargo check` validates, unlike `status::Code<N>`.
struct ImATeapot;

impl status::Status for ImATeapot {
    const CODE: StatusCode = StatusCode::IM_A_TEAPOT;
}

const BYTES: Endpoint<(), (response::Ok<Bytes<String>>,)> = Endpoint::get("bytes", "/bytes")
    .responses((Response::new()
        .content_type("text/plain; charset=utf-8")
        .header("cache-control", "public, max-age=60"),));

const TEAPOT: Endpoint<(), (Response<ImATeapot, Teapot>,)> = Endpoint::get("teapot", "/teapot");

// A bodyless status must be a `no_content` declaration or carry `()`, so the
// value is dropped deliberately rather than silently.
const NO_CONTENT_BODY: Endpoint<(), (response::NoContent<User>,)> =
    Endpoint::get("noContentBody", "/no-content")
        .responses((response::NoContent::<User>::new().no_content(),));

async fn get_user(
    req: Request<GetUserIn>,
) -> Result<Responses<(response::Ok<User>,)>, Errors<(response::Of<NotFound>,)>> {
    if req.path.id == 0 {
        return Err(Errors::new(NotFound { id: 0 }));
    }
    Ok(Responses::new(User {
        id: req.path.id,
        name: req.headers.request_id.unwrap_or_else(|| "anonymous".into()),
    }))
}

async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(response::Ok<UserPage>,)>> {
    Ok(Responses::new(UserPage {
        page: req.query.page.unwrap_or(0),
        tags: req.query.tag,
    }))
}

#[allow(clippy::unnecessary_wraps)]
async fn search(req: Request<Query<SearchQuery>>) -> Result<Responses<(response::Ok<Search>,)>> {
    Ok(Responses::new(Search {
        term: req.query.term,
        limit: req.query.limit,
        tags: req.query.tags,
        ids: req.query.ids,
    }))
}

async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
    match req.payload.name.as_str() {
        "" => Err(Errors::new(ValidationError {
            message: "name is required".into(),
        })),
        "nobody" => Err(Errors::new(Unauthorized)),
        "queue" => Ok(Responses::new(Queued { job_id: 7 })),
        name => Ok(Responses::new(WithHeaders(
            User {
                id: 1,
                name: name.into(),
            },
            Location {
                location: "/users/1".into(),
            },
        ))),
    }
}

async fn delete_user(_req: Request<Path<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn count(req: Request<CountIn>) -> Result<Responses<(response::Ok<Count>,)>> {
    Ok(Responses::new(Count {
        count: req.headers.count,
    }))
}

async fn empty(_req: Request<()>) -> Result<Responses<(response::Ok,)>> {
    Ok(Responses::new(()))
}

async fn protected(
    _req: Request<()>,
) -> Result<Responses<()>, Errors<(response::Unauthorized<Unauthorized>,)>> {
    Err(Errors::new(Unauthorized))
}

async fn teapot(_req: Request<()>) -> Result<Responses<(Response<ImATeapot, Teapot>,)>> {
    Ok(Responses::new(Teapot {
        message: "short and stout".into(),
    }))
}

async fn no_content_body(_req: Request<()>) -> Result<Responses<(response::NoContent<User>,)>> {
    Ok(Responses::new(User {
        id: 1,
        name: "ignored".into(),
    }))
}

async fn bytes(_req: Request<()>) -> Result<Responses<(response::Ok<Bytes<String>>,)>> {
    Ok(Responses::new(String::from("hello")))
}

fn router() -> Router {
    Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
        .with(SEARCH.handle(search))
        .with(CREATE_USER.handle(create_user))
        .with(DELETE_USER.handle(delete_user))
        .with(COUNT.handle(count))
        .with(EMPTY.handle(empty))
        .with(PROTECTED.handle(protected))
        .with(TEAPOT.handle(teapot))
        .with(NO_CONTENT_BODY.handle(no_content_body))
        .with(BYTES.handle(bytes))
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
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
    let request = builder.body(Body::from(body.to_vec())).unwrap();
    let response = router.handle(request).await;
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_vec(),
    }
}

fn json<T: serde::de::DeserializeOwned>(reply: &Reply) -> T {
    serde_json::from_slice(&reply.body).unwrap_or_else(|error| {
        panic!(
            "expected JSON body, got {:?}: {error}",
            String::from_utf8_lossy(&reply.body)
        )
    })
}

#[tokio::test]
async fn routes_by_method_and_path() {
    let router = router();

    let reply = send(&router, "GET", "/users/42", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.headers.get("content-type").unwrap(),
        "application/json"
    );
    let user: User = json(&reply);
    assert_eq!(user.id, 42);
    assert_eq!(user.name, "anonymous");
}

#[tokio::test]
async fn decodes_path_percent_escapes() {
    let reply = send(&router(), "GET", "/users/4%32", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let user: User = json(&reply);
    assert_eq!(user.id, 42);
}

#[tokio::test]
async fn decodes_query_into_option_and_repeated_vec() {
    let reply = send(&router(), "GET", "/users?page=2&tag=a&tag=b", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let page: UserPage = json(&reply);
    assert_eq!(page.page, 2);
    assert_eq!(page.tags, ["a", "b"]);
}

#[tokio::test]
async fn missing_query_option_is_none_and_url_decoding_works() {
    let reply = send(&router(), "GET", "/users?tag=a+b%21", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let page: UserPage = json(&reply);
    assert_eq!(page.page, 0);
    assert_eq!(page.tags, ["a b!"]);
}

// Regression: an empty `Vec` is sent as no key at all, so an absent list
// must decode as `[]` rather than a missing field. A `#[serde(default)]`
// scalar keeps its default and an `Option` stays `None`.
#[tokio::test]
async fn an_absent_query_list_is_empty() {
    let reply = send(&router(), "GET", "/search?term=a", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let search: Search = json(&reply);
    assert_eq!(search.term, "a");
    assert_eq!(search.limit, 10);
    assert_eq!(search.tags, None);
    assert_eq!(search.ids, Vec::<u32>::new());
}

// Regression: a required scalar is still a missing field, so the absent-list
// rule doesn't hide a genuinely missing value.
#[tokio::test]
async fn an_absent_required_query_scalar_is_a_decode_error() {
    let reply = send(&router(), "GET", "/search?ids=1", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let error: DecodeError = json(&reply);
    assert_eq!(error.location, DecodeLocation::Query);
    assert!(error.message.contains("missing field `term`"), "{error}");
}

#[tokio::test]
async fn a_client_sends_an_empty_query_list_as_no_key() {
    let client = ruse::test::client(Router::new().with(SEARCH.handle(search)));
    let responses = SEARCH
        .call(
            &client,
            Args::new(
                (),
                SearchQuery {
                    term: "a".into(),
                    limit: 3,
                    tags: None,
                    ids: Vec::new(),
                },
                (),
                NoPayload,
            ),
        )
        .await
        .unwrap();
    let search = responses.take::<Search, _>().unwrap();
    assert_eq!(search.limit, 3);
    assert_eq!(search.ids, Vec::<u32>::new());
}

#[tokio::test]
async fn decodes_headers_case_insensitively() {
    let reply = send(
        &router(),
        "GET",
        "/users/1",
        &[("X-Request-Id", "abc")],
        &[],
    )
    .await;
    let user: User = json(&reply);
    assert_eq!(user.name, "abc");
}

#[tokio::test]
async fn unknown_path_is_404() {
    let reply = send(&router(), "GET", "/nope", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.body, Vec::<u8>::new());
}

#[tokio::test]
async fn wrong_method_is_405_with_allow() {
    let reply = send(&router(), "PUT", "/users", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    // `HEAD` is allowed wherever `GET` is, even without a `HEAD` endpoint.
    assert_eq!(reply.headers.get("allow").unwrap(), "GET, HEAD, POST");
}

#[tokio::test]
async fn wrong_method_on_param_route_lists_its_methods() {
    let reply = send(&router(), "POST", "/users/1", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.headers.get("allow").unwrap(), "GET, HEAD, DELETE");
}

#[tokio::test]
async fn path_decode_failure_is_400() {
    let reply = send(&router(), "GET", "/users/abc", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let raw: serde_json::Value = json(&reply);
    assert_eq!(raw["location"], "path");
    let error: DecodeError = json(&reply);
    assert_eq!(error.location, DecodeLocation::Path);
    assert!(error.message.contains("integer"));
}

#[tokio::test]
async fn query_decode_failure_is_400() {
    let reply = send(&router(), "GET", "/users?page=abc", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let error: DecodeError = json(&reply);
    assert_eq!(error.location, DecodeLocation::Query);
}

#[tokio::test]
async fn headers_decode_failure_is_400() {
    let reply = send(&router(), "GET", "/count", &[("x-count", "many")], &[]).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let error: DecodeError = json(&reply);
    assert_eq!(error.location, DecodeLocation::Headers);
}

#[tokio::test]
async fn body_decode_failure_is_400() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "application/json")],
        b"{not json",
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let error: DecodeError = json(&reply);
    assert_eq!(error.location, DecodeLocation::Body);
}

#[tokio::test]
async fn missing_content_type_is_415() {
    let reply = send(&router(), "POST", "/users", &[], b"{\"name\":\"x\"}").await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn wrong_content_type_is_415() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "text/plain")],
        b"{\"name\":\"x\"}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn accepts_json_with_parameters() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "application/json; charset=utf-8")],
        b"{\"name\":\"ferris\"}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
}

#[tokio::test]
async fn encodes_created_response_with_typed_headers() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "application/json")],
        b"{\"name\":\"ferris\"}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    assert_eq!(reply.headers.get("location").unwrap(), "/users/1");
    let user: User = json(&reply);
    assert_eq!(user.id, 1);
    assert_eq!(user.name, "ferris");
}

#[tokio::test]
async fn encodes_accepted_response() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "application/json")],
        b"{\"name\":\"queue\"}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED);
    let queued: Queued = json(&reply);
    assert_eq!(queued.job_id, 7);
}

#[tokio::test]
async fn encodes_http_status_errors() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "application/json")],
        b"{\"name\":\"\"}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let error: ValidationError = json(&reply);
    assert_eq!(error.message, "name is required");
}

#[tokio::test]
async fn encodes_explicitly_statused_errors() {
    let reply = send(&router(), "POST", "/protected", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let body: serde_json::Value = json(&reply);
    assert_eq!(body, serde_json::Value::Null);
}

#[tokio::test]
async fn declared_error_is_encoded() {
    let reply = send(&router(), "GET", "/users/0", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let error: NotFound = json(&reply);
    assert_eq!(error.id, 0);
}

#[tokio::test]
async fn endpoint_without_responses_is_204() {
    let reply = send(&router(), "DELETE", "/users/1", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(reply.body, Vec::<u8>::new());
    assert!(reply.headers.get("content-type").is_none());
}

#[tokio::test]
async fn unit_body_is_empty() {
    let reply = send(&router(), "GET", "/empty", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, Vec::<u8>::new());
}

#[tokio::test]
async fn encodes_an_explicit_status() {
    let reply = send(&router(), "GET", "/teapot", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::IM_A_TEAPOT);
    let teapot: Teapot = json(&reply);
    assert_eq!(teapot.message, "short and stout");
}

#[tokio::test]
async fn no_content_status_drops_the_body() {
    let reply = send(&router(), "GET", "/no-content", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(reply.body, Vec::<u8>::new());
    assert!(reply.headers.get("content-type").is_none());
}

#[tokio::test]
async fn encodes_the_second_declared_error() {
    let reply = send(
        &router(),
        "POST",
        "/users",
        &[("content-type", "application/json")],
        b"{\"name\":\"nobody\"}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

async fn noop(_req: Request<()>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[tokio::test]
async fn every_method_constructor_routes_its_method() {
    let router = Router::new()
        .with(Endpoint::<()>::get("mGet", "/m/get").handle(noop))
        .with(Endpoint::<()>::post("mPost", "/m/post").handle(noop))
        .with(Endpoint::<()>::put("mPut", "/m/put").handle(noop))
        .with(Endpoint::<()>::patch("mPatch", "/m/patch").handle(noop))
        .with(Endpoint::<()>::delete("mDelete", "/m/delete").handle(noop))
        .with(Endpoint::<()>::head("mHead", "/m/head").handle(noop))
        .with(Endpoint::<()>::options("mOptions", "/m/options").handle(noop));

    for (method, path) in [
        ("GET", "/m/get"),
        ("POST", "/m/post"),
        ("PUT", "/m/put"),
        ("PATCH", "/m/patch"),
        ("DELETE", "/m/delete"),
        ("HEAD", "/m/head"),
        ("OPTIONS", "/m/options"),
    ] {
        let reply = send(&router, method, path, &[], &[]).await;
        assert_eq!(
            reply.status,
            StatusCode::NO_CONTENT,
            "{method} {path} did not route"
        );
    }
}

#[tokio::test]
async fn encodes_a_byte_response_verbatim() {
    let reply = send(&router(), "GET", "/bytes", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.headers.get("content-type").unwrap(),
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        reply.headers.get("cache-control").unwrap(),
        "public, max-age=60"
    );
    assert_eq!(reply.body, b"hello");
}

#[tokio::test]
async fn merged_routers_serve_both_sides() {
    let left =
        Router::new().with(Endpoint::<(), (response::Ok,)>::get("left", "/left").handle(empty));
    let right =
        Router::new().with(Endpoint::<(), (response::Ok,)>::get("right", "/right").handle(empty));
    let router = left.merge(right);

    for path in ["/left", "/right"] {
        let reply = send(&router, "GET", path, &[], &[]).await;
        assert_eq!(reply.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn valid_router_validates() {
    router().validate().unwrap();
}

/// The key for the annotations these tests attach.
struct Note;

#[tokio::test]
async fn a_turbofish_types_an_inline_closure() {
    let router = Router::new().with(
        Endpoint::<Path<UserPath>, (response::Ok<User>,), (response::Of<NotFound>,)>::get(
            "closure",
            "/closure/:id",
        )
        .handle(|req| async move {
            match req.path.id {
                0 => Err(Errors::new(NotFound { id: 0 })),
                id => Ok(Responses::new(User {
                    id,
                    name: "closure".into(),
                })),
            }
        }),
    );

    let reply = send(&router, "GET", "/closure/7", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(json::<User>(&reply).id, 7);

    let reply = send(&router, "GET", "/closure/0", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

/// Parts in any order, and a single `Out` and `Err` without a tuple.
type PartsApi = Endpoint<
    (
        Json<CreateUser>,
        Headers<CountHeaders>,
        Path<UserPath>,
        Query<ListQuery>,
    ),
    response::Created<User>,
    response::Of<NotFound>,
>;

async fn parts(req: RequestOf<PartsApi>) -> ReplyOf<PartsApi> {
    if req.path.id == 0 {
        return Err(Errors::new(NotFound { id: 0 }));
    }
    let name = format!(
        "{}:{}:{}:{}",
        req.payload.name,
        req.headers.count,
        req.query.page.unwrap_or(0),
        req.query.tag.join(","),
    );
    Ok(Responses::new(User {
        id: req.path.id,
        name,
    }))
}

#[tokio::test]
async fn parts_decode_in_any_order_with_single_declarations() {
    const PARTS: PartsApi = Endpoint::put("parts", "/parts/:id")
        .payload(Payload::new().annotate(Annotation::str::<Note>("payload")))
        .responses(Response::new().annotate(Annotation::str::<Note>("created")));
    let endpoint = PARTS.handle(parts);

    let input = endpoint.input();
    assert!(input.path().is_some());
    assert!(input.query().is_some());
    assert!(input.headers().is_some());
    assert!(input.payload().is_some());
    assert_eq!(endpoint.responses().len(), 1);
    assert_eq!(endpoint.errors().len(), 1);

    let router = Router::new().with(endpoint);
    let json_header = [("content-type", "application/json"), ("x-count", "3")];

    let reply = send(
        &router,
        "PUT",
        "/parts/7?page=2&tag=a&tag=b",
        &json_header,
        br#"{"name":"x"}"#,
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    let user = json::<User>(&reply);
    assert_eq!((user.id, user.name.as_str()), (7, "x:3:2:a,b"));

    let reply = send(
        &router,
        "PUT",
        "/parts/0?tag=a",
        &json_header,
        br#"{"name":"x"}"#,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

/// Parts shared through an alias nest inside another tuple.
type Common = (Path<UserPath>, Headers<CountHeaders>);

#[tokio::test]
async fn nested_parts_flatten() {
    let router = Router::new().with(
        Endpoint::<(Common, Json<CreateUser>), response::Ok<User>>::post("nested", "/nested/:id")
            .handle(|req| async move {
                Ok(Responses::new(User {
                    id: req.path.id + req.headers.count,
                    name: req.payload.name,
                }))
            }),
    );
    let headers = [("content-type", "application/json"), ("x-count", "3")];
    let reply = send(&router, "POST", "/nested/7", &headers, br#"{"name":"n"}"#).await;
    assert_eq!(reply.status, StatusCode::OK);
    let user = json::<User>(&reply);
    assert_eq!((user.id, user.name.as_str()), (10, "n"));
}

#[tokio::test]
async fn unit_input_takes_nothing() {
    let router = Router::new().with(
        Endpoint::<(), response::Ok<Bytes<&'static str>>>::get("unit", "/unit")
            .handle(|_req| async { Ok(Responses::new("hi")) }),
    );
    let reply = send(&router, "GET", "/unit", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(&reply.body[..], b"hi");
}

#[test]
fn response_and_payload_annotations_reach_the_metadata() {
    const ANNOTATED: CreateUserApi = Endpoint::post("annotated", "/annotated")
        .payload(Payload::new().annotate(Annotation::str::<Note>("payload")))
        .responses((
            Response::new().annotate(Annotation::str::<Note>("created")),
            Response::new(),
        ))
        .errors((
            Response::new().annotate(Annotation::str::<Note>("invalid")),
            Response::new(),
        ))
        .annotate(Annotation::str::<Note>("endpoint"));

    let endpoint = ANNOTATED.handle(create_user);
    let note =
        |annotations: ruse::Annotations| annotations.get::<Note>().and_then(Annotation::as_str);

    assert_eq!(note(endpoint.annotations()), Some("endpoint"));
    assert_eq!(
        note(endpoint.input().payload().unwrap().annotations()),
        Some("payload")
    );
    assert_eq!(note(endpoint.responses()[0].annotations()), Some("created"));
    assert_eq!(note(endpoint.responses()[1].annotations()), None);
    assert_eq!(note(endpoint.errors()[0].annotations()), Some("invalid"));
    assert_eq!(note(endpoint.errors()[1].annotations()), None);
}

// Regression: list annotations used to require an owned, leaked copy. They
// now borrow a `'static` array, which keeps the constructor `const` and
// allocates nothing.
#[test]
fn a_list_annotation_borrows_a_static_array() {
    struct Keys;
    const NAMES: [&str; 2] = ["first", "second"];
    static STATIC_NAMES: [&str; 1] = ["static"];

    let items = |annotation: Annotation| {
        annotation
            .as_list::<&'static str>()
            .unwrap()
            .copied()
            .collect::<Vec<_>>()
    };

    assert_eq!(
        items(Annotation::list::<Keys, _, 2>(&NAMES)),
        ["first", "second"]
    );
    assert_eq!(
        items(Annotation::list::<Keys, _, 1>(&STATIC_NAMES)),
        ["static"]
    );
    assert_eq!(
        items(Annotation::list::<Keys, _, 2>(&["a", "b"])),
        ["a", "b"]
    );

    // An empty list is still a list, an element type mismatch yields nothing,
    // and another kind of annotation is not a list at all.
    let empty = Annotation::list::<Keys, &'static str, 0>(&[]);
    assert_eq!(items(empty), Vec::<&'static str>::new());
    assert!(
        Annotation::list::<Keys, _, 2>(&NAMES)
            .as_list::<u32>()
            .unwrap()
            .next()
            .is_none()
    );
    assert!(Annotation::str::<Keys>("x").as_list::<&str>().is_none());
}

#[test]
fn metadata_comes_from_the_types() {
    let endpoint = CREATE_USER.handle(create_user);

    let input = endpoint.input();
    assert!(input.path().is_none());
    assert!(input.query().is_none());
    assert!(input.headers().is_none());
    assert!(input.payload().is_some());

    let statuses = |metas: &[ruse::ResponseMeta]| {
        metas
            .iter()
            .map(|meta| (meta.status(), meta.headers().is_some()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        statuses(endpoint.responses()),
        [(StatusCode::CREATED, true), (StatusCode::ACCEPTED, false)]
    );
    assert_eq!(
        statuses(endpoint.errors()),
        [
            (StatusCode::UNPROCESSABLE_ENTITY, false),
            (StatusCode::UNAUTHORIZED, false)
        ]
    );
}

// Path parameters, typed headers and `HEAD` --------------------------------

#[derive(Deserialize, Type)]
struct NamePath {
    name: String,
}

async fn name(req: Request<Path<NamePath>>) -> Result<Responses<(response::Ok<String>,)>> {
    Ok(Responses::new(req.path.name))
}

// Regression: `codec::percent_decode` sliced the `&str` at a byte index, which
// panicked when a multi-byte character followed a `%`. It works on bytes now,
// and an invalid escape stays literal.
#[tokio::test]
async fn an_invalid_percent_escape_stays_literal_in_a_path() {
    let router = Router::new().with(
        Endpoint::<Path<NamePath>, (response::Ok<String>,)>::get("name", "/names/:name")
            .handle(name),
    );
    let reply = send(&router, "GET", "/names/%\u{20ac}", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let value: String = json(&reply);
    assert_eq!(value, "%\u{20ac}");
}

#[tokio::test]
async fn an_invalid_percent_escape_stays_literal_in_the_query() {
    let reply = send(&router(), "GET", "/users?tag=%\u{20ac}", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let page: UserPage = json(&reply);
    assert_eq!(page.tags, ["%\u{20ac}"]);
}

#[derive(Deserialize, Type)]
struct SlugPath {
    #[allow(dead_code)]
    slug: String,
}

async fn slug(_req: Request<Path<SlugPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: an empty segment used to fill a `:param`, so `/users/` matched
// `/users/:slug` and `/` matched `/:slug` with an empty value.
#[tokio::test]
async fn a_path_parameter_does_not_match_an_empty_segment() {
    let router =
        Router::new().with(Endpoint::<Path<SlugPath>>::get("user", "/users/:slug").handle(slug));
    assert_eq!(
        send(&router, "GET", "/users/", &[], &[]).await.status,
        StatusCode::NOT_FOUND
    );

    let root = Router::new().with(Endpoint::<Path<SlugPath>>::get("root", "/:slug").handle(slug));
    assert_eq!(
        send(&root, "GET", "/", &[], &[]).await.status,
        StatusCode::NOT_FOUND
    );
}

#[derive(Deserialize, Type)]
struct SecretHeader {
    #[serde(rename = "x-secret")]
    #[allow(dead_code)]
    secret: Option<String>,
}

async fn secret(_req: Request<Headers<SecretHeader>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: a non-UTF-8 header value was replaced with "", so the handler
// saw `Some("")`. When an endpoint declares `Headers`, such a value is now a
// `400` decode failure naming the `headers` location.
#[tokio::test]
async fn a_non_utf8_typed_header_is_a_decode_error() {
    let router = Router::new()
        .with(Endpoint::<Headers<SecretHeader>>::get("secret", "/secret").handle(secret));
    let request = HttpRequest::builder()
        .uri("/secret")
        .header("x-secret", HeaderValue::from_bytes(b"\xff\xfe").unwrap())
        .body(Body::empty())
        .unwrap();
    let response = router.handle(request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (_, body) = response.into_parts();
    let error: DecodeError = serde_json::from_slice(&body.collect().await.unwrap()).unwrap();
    assert_eq!(error.location, DecodeLocation::Headers);
}

#[derive(Deserialize, Type)]
struct TagHeaders {
    #[serde(rename = "x-tag")]
    tag: Vec<String>,
}

async fn tag_headers(
    req: Request<Headers<TagHeaders>>,
) -> Result<Responses<(response::Ok<String>,)>> {
    Ok(Responses::new(format!(
        "{}:{}",
        req.headers.tag.len(),
        req.headers.tag.join("|")
    )))
}

// Regression: a list header was decoded as one element. One line is split on
// commas and repeated lines are collected, so either form gives two values.
#[tokio::test]
async fn a_header_list_splits_one_line_and_collects_each_line() {
    let router = Router::new().with(
        Endpoint::<Headers<TagHeaders>, (response::Ok<String>,)>::get("tags", "/tags")
            .handle(tag_headers),
    );

    let one_line = [("x-tag", "a, b")];
    let reply = send(&router, "GET", "/tags", &one_line, &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let echoed: String = json(&reply);
    assert_eq!(echoed, "2:a|b");

    let two_lines = [("x-tag", "a"), ("x-tag", "b")];
    let reply = send(&router, "GET", "/tags", &two_lines, &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    let echoed: String = json(&reply);
    assert_eq!(echoed, "2:a|b");
}

#[derive(Serialize, Deserialize, Type)]
struct Health {
    ok: bool,
}

const HEAD: Endpoint<(), (response::Ok<Health>,)> = Endpoint::head("head", "/head");

async fn head(_req: Request<()>) -> Result<Responses<(response::Ok<Health>,)>> {
    Ok(Responses::new(Health { ok: true }))
}

// Regression: `Router::handle` sent the encoded body for a `HEAD` request.
// RFC 9110 §9.3.2 requires the body to be dropped, while the status and
// headers stay, and no `Content-Length` is invented.
#[tokio::test]
async fn a_head_response_has_no_body() {
    let router = Router::new().with(HEAD.handle(head));
    let reply = send(&router, "HEAD", "/head", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body.is_empty(), "HEAD response carried a body");
    assert_eq!(
        reply.headers.get("content-type").unwrap(),
        "application/json"
    );
    assert!(reply.headers.get("content-length").is_none());
}

// Regression: a `HEAD` request for a path with no `HEAD` endpoint answered
// `405`. RFC 9110 §9.3.2 lets the `GET` endpoint serve it; the response keeps
// the status and headers and loses its body.
#[tokio::test]
async fn an_implicit_head_is_served_by_the_get_route() {
    let router = router();

    let reply = send(&router, "HEAD", "/users/42", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body.is_empty(), "HEAD response carried a body");
    assert_eq!(
        reply.headers.get("content-type").unwrap(),
        "application/json"
    );
    assert!(reply.headers.get("content-length").is_none());

    // The `GET` handler's error status is kept too, with its body stripped.
    let reply = send(&router, "HEAD", "/users/0", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert!(reply.body.is_empty(), "HEAD response carried a body");

    let reply = send(&router, "HEAD", "/nope", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_explicit_head_route_wins_over_the_get_route() {
    let router = Router::new()
        .with(Endpoint::<(), (response::Ok<Health>,)>::get("bothGet", "/both").handle(head))
        .with(Endpoint::<()>::head("bothHead", "/both").handle(noop));

    let reply = send(&router, "GET", "/both", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(!reply.body.is_empty(), "the GET response has a body");

    // The explicit handler answers with its own status, not the `GET` one.
    let reply = send(&router, "HEAD", "/both", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(reply.body, Vec::<u8>::new());
}

#[tokio::test]
async fn head_is_not_allowed_where_no_get_is() {
    let reply = send(&router(), "HEAD", "/protected", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.headers.get("allow").unwrap(), "POST");
}

// Layers and uninterruptible endpoints take the same path as an explicit
// `GET` match, so an implicit `HEAD` reaches them too.
#[tokio::test]
async fn an_implicit_head_runs_layers_and_the_spawner() {
    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    struct Record(Arc<AtomicUsize>);

    impl ruse::ServerLayer for Record {
        fn wrap(
            &self,
            endpoint: Option<&ruse::ErasedEndpoint>,
            _request: &ruse::ServerRequest,
            next: ruse::ServerFuture,
        ) -> ruse::ServerFuture {
            if endpoint.is_some_and(|endpoint| endpoint.id() == "layered") {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            next
        }
    }

    let layers = Arc::new(AtomicUsize::new(0));
    let spawns = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&spawns);
    let spawner = ruse::Spawner::new(move |future: Pin<Box<dyn Future<Output = ()> + Send>>| {
        counter.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(future);
    });

    let router = Router::new()
        .with(
            Endpoint::<(), (response::Ok<Health>,)>::get("layered", "/layered")
                .uninterruptible()
                .handle(head),
        )
        .layer(Record(Arc::clone(&layers)));

    let mut request = HttpRequest::builder()
        .method("HEAD")
        .uri("/layered")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(spawner);
    let response = router.handle(request).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(layers.load(Ordering::SeqCst), 1);
    assert_eq!(spawns.load(Ordering::SeqCst), 1);
    let (_, body) = response.into_parts();
    assert!(
        body.collect().await.unwrap().is_empty(),
        "HEAD response carried a body"
    );
}

// Regression: `Annotations::push` wrote past its fixed array, which was an
// index panic without a clear message (and silently accepted a 17th item in
// some builds). It now asserts the capacity.
#[test]
#[should_panic(expected = "at most 16 annotations")]
fn pushing_more_than_sixteen_annotations_panics() {
    struct Note;

    let mut annotations = ruse::Annotations::EMPTY;
    for _ in 0..16 {
        annotations = annotations.push(Annotation::str::<Note>("note"));
    }
    let _ = annotations.push(Annotation::str::<Note>("seventeenth"));
}

// A raw response keeps the `Content-Length` it set, because the encoder knew
// the body's length, but the body itself is still dropped for `HEAD`.
#[tokio::test]
async fn a_head_response_keeps_a_content_length_it_set() {
    async fn raw(_req: Request<()>) -> Result<Responses<()>> {
        Ok(Responses::raw(
            HttpResponse::builder()
                .status(StatusCode::OK)
                .header("content-length", "5")
                .body(Body::from("hello"))
                .unwrap(),
        ))
    }

    let router = Router::new().with(Endpoint::<()>::head("rawHead", "/raw").handle(raw));
    let reply = send(&router, "HEAD", "/raw", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, Vec::<u8>::new());
    assert_eq!(reply.headers.get("content-length").unwrap(), "5");
}

#[tokio::test]
async fn a_static_segment_wins_over_a_parameter_whatever_the_order() {
    const BY_ID: Endpoint<Path<UserPath>, response::Ok<String>> =
        Endpoint::get("byId", "/users/:id");
    const ME: Endpoint<(), response::Ok<String>> = Endpoint::get("me", "/users/me");
    const NESTED: Endpoint<(), response::Ok<String>> = Endpoint::get("nested", "/:a/me");

    let by_id =
        || BY_ID.handle(|req| async move { Ok(Responses::new(format!("user {}", req.path.id))) });
    let me = || ME.handle(|_req| async { Ok(Responses::new("me".to_owned())) });

    for router in [
        Router::new().with(by_id()).with(me()),
        Router::new().with(me()).with(by_id()),
    ] {
        router.validate().unwrap();
        let get = |path: &'static str| HttpRequest::get(path).body(Body::empty()).unwrap();
        let body = |response: HttpResponse<Body>| async move {
            String::from_utf8(response.into_body().collect().await.unwrap().to_vec()).unwrap()
        };
        assert_eq!(body(router.handle(get("/users/me")).await).await, "\"me\"");
        assert_eq!(
            body(router.handle(get("/users/7")).await).await,
            "\"user 7\""
        );
        // An implicit `HEAD` picks the same `GET`.
        let head = HttpRequest::head("/users/me").body(Body::empty()).unwrap();
        assert_eq!(router.handle(head).await.status(), StatusCode::OK);
    }

    // Static segments are compared from the left: `/users/:id` beats `/:a/me`.
    let router = Router::new()
        .with(NESTED.handle(|_req| async { Ok(Responses::new("nested".to_owned())) }))
        .with(by_id());
    let response = router
        .handle(HttpRequest::get("/users/me").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

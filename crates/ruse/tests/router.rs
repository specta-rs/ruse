//! Router matching and runtime behaviour, driven directly with `http` values.

use http::{HeaderValue, Response as HttpResponse, StatusCode};
use ruse::{
    Annotation, Body, Bytes, DecodeError, DecodeLocation, Endpoint, Errors, HttpStatus, Input,
    Json, NoPayload, Payload, ReplyOf, Request, RequestOf, Response, Responses, Result, Router,
    WithHeaders, client::Args, response, status, test::TestRequest,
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

type GetUserIn = Input<UserPath, (), RequestHeaders>;

const GET_USER: Endpoint<GetUserIn, (response::Ok<User>,), (response::Of<NotFound>,)> =
    Endpoint::get("getUser", "/users/:id");

type ListUsersIn = Input<(), ListQuery>;

const LIST_USERS: Endpoint<ListUsersIn, (response::Ok<UserPage>,)> =
    Endpoint::get("listUsers", "/users");

const SEARCH: Endpoint<Input<(), SearchQuery>, (response::Ok<Search>,)> =
    Endpoint::get("search", "/search");

type CreateUserApi = Endpoint<
    Input<(), (), (), Json<CreateUser>>,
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

const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id");

type CountIn = Input<(), (), CountHeaders>;

const COUNT: Endpoint<CountIn, (response::Ok<Count>,)> = Endpoint::get("count", "/count");

const EMPTY: Endpoint<Input, (response::Ok,)> = Endpoint::get("empty", "/empty");

const PROTECTED: Endpoint<Input, (), (response::Unauthorized<Unauthorized>,)> =
    Endpoint::post("protected", "/protected");

/// A status type, which `cargo check` validates, unlike `status::Code<N>`.
struct ImATeapot;

impl status::Status for ImATeapot {
    const CODE: StatusCode = StatusCode::IM_A_TEAPOT;
}

const BYTES: Endpoint<Input, (response::Ok<Bytes<String>>,)> = Endpoint::get("bytes", "/bytes")
    .responses((Response::new()
        .content_type("text/plain; charset=utf-8")
        .header("cache-control", "public, max-age=60"),));

const TEAPOT: Endpoint<Input, (Response<ImATeapot, Teapot>,)> = Endpoint::get("teapot", "/teapot");

// A bodyless status must be a `no_content` declaration or carry `()`, so the
// value is dropped deliberately rather than silently.
const NO_CONTENT_BODY: Endpoint<Input, (response::NoContent<User>,)> =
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
async fn search(
    req: Request<Input<(), SearchQuery>>,
) -> Result<Responses<(response::Ok<Search>,)>> {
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

async fn delete_user(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn count(req: Request<CountIn>) -> Result<Responses<(response::Ok<Count>,)>> {
    Ok(Responses::new(Count {
        count: req.headers.count,
    }))
}

async fn empty(_req: Request<Input>) -> Result<Responses<(response::Ok,)>> {
    Ok(Responses::new(()))
}

async fn protected(
    _req: Request<Input>,
) -> Result<Responses<()>, Errors<(response::Unauthorized<Unauthorized>,)>> {
    Err(Errors::new(Unauthorized))
}

async fn teapot(_req: Request<Input>) -> Result<Responses<(Response<ImATeapot, Teapot>,)>> {
    Ok(Responses::new(Teapot {
        message: "short and stout".into(),
    }))
}

async fn no_content_body(_req: Request<Input>) -> Result<Responses<(response::NoContent<User>,)>> {
    Ok(Responses::new(User {
        id: 1,
        name: "ignored".into(),
    }))
}

async fn bytes(_req: Request<Input>) -> Result<Responses<(response::Ok<Bytes<String>>,)>> {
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

#[tokio::test]
async fn routes_by_method_and_path() {
    let router = router();

    let user: User = TestRequest::get(&router, "/users/42")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "application/json")
        .json();
    assert_eq!(user.id, 42);
    assert_eq!(user.name, "anonymous");
}

#[tokio::test]
async fn decodes_path_percent_escapes() {
    let user: User = TestRequest::get(&router(), "/users/4%32")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(user.id, 42);
}

#[tokio::test]
async fn decodes_query_into_option_and_repeated_vec() {
    let page: UserPage = TestRequest::get(&router(), "/users?page=2&tag=a&tag=b")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(page.page, 2);
    assert_eq!(page.tags, ["a", "b"]);
}

#[tokio::test]
async fn missing_query_option_is_none_and_url_decoding_works() {
    let page: UserPage = TestRequest::get(&router(), "/users?tag=a+b%21")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(page.page, 0);
    assert_eq!(page.tags, ["a b!"]);
}

// Regression: an empty `Vec` is sent as no key at all, so an absent list
// must decode as `[]` rather than a missing field. A `#[serde(default)]`
// scalar keeps its default and an `Option` stays `None`.
#[tokio::test]
async fn an_absent_query_list_is_empty() {
    let search: Search = TestRequest::get(&router(), "/search?term=a")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(search.term, "a");
    assert_eq!(search.limit, 10);
    assert_eq!(search.tags, None);
    assert_eq!(search.ids, Vec::<u32>::new());
}

// Regression: a required scalar is still a missing field, so the absent-list
// rule doesn't hide a genuinely missing value.
#[tokio::test]
async fn an_absent_required_query_scalar_is_a_decode_error() {
    let error: DecodeError = TestRequest::get(&router(), "/search?ids=1")
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST)
        .json();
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
    let user: User = TestRequest::get(&router(), "/users/1")
        .header("X-Request-Id", "abc")
        .send()
        .await
        .json();
    assert_eq!(user.name, "abc");
}

#[tokio::test]
async fn unknown_path_is_404() {
    let reply = TestRequest::get(&router(), "/nope")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn wrong_method_is_405_with_allow() {
    TestRequest::put(&router(), "/users")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED)
        // `HEAD` is allowed wherever `GET` is, even without a `HEAD` endpoint.
        .assert_header("allow", "GET, HEAD, POST");
}

#[tokio::test]
async fn wrong_method_on_param_route_lists_its_methods() {
    TestRequest::post(&router(), "/users/1")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED)
        .assert_header("allow", "GET, HEAD, DELETE");
}

#[tokio::test]
async fn path_decode_failure_is_400() {
    let reply = TestRequest::get(&router(), "/users/abc")
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(reply.json_value()["location"], "path");
    let error: DecodeError = reply.json();
    assert_eq!(error.location, DecodeLocation::Path);
    assert!(error.message.contains("integer"));
}

#[tokio::test]
async fn query_decode_failure_is_400() {
    let error: DecodeError = TestRequest::get(&router(), "/users?page=abc")
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST)
        .json();
    assert_eq!(error.location, DecodeLocation::Query);
}

#[tokio::test]
async fn headers_decode_failure_is_400() {
    let error: DecodeError = TestRequest::get(&router(), "/count")
        .header("x-count", "many")
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST)
        .json();
    assert_eq!(error.location, DecodeLocation::Headers);
}

#[tokio::test]
async fn body_decode_failure_is_400() {
    let error: DecodeError = TestRequest::post(&router(), "/users")
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST)
        .json();
    assert_eq!(error.location, DecodeLocation::Body);
}

#[tokio::test]
async fn missing_content_type_is_415() {
    TestRequest::post(&router(), "/users")
        .body("{\"name\":\"x\"}")
        .send()
        .await
        .assert_status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn wrong_content_type_is_415() {
    TestRequest::post(&router(), "/users")
        .header("content-type", "text/plain")
        .body("{\"name\":\"x\"}")
        .send()
        .await
        .assert_status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn accepts_json_with_parameters() {
    TestRequest::post(&router(), "/users")
        .header("content-type", "application/json; charset=utf-8")
        .body("{\"name\":\"ferris\"}")
        .send()
        .await
        .assert_status(StatusCode::CREATED);
}

#[tokio::test]
async fn encodes_created_response_with_typed_headers() {
    let user: User = TestRequest::post(&router(), "/users")
        .header("content-type", "application/json")
        .body("{\"name\":\"ferris\"}")
        .send()
        .await
        .assert_status(StatusCode::CREATED)
        .assert_header("location", "/users/1")
        .json();
    assert_eq!(user.id, 1);
    assert_eq!(user.name, "ferris");
}

#[tokio::test]
async fn encodes_accepted_response() {
    let queued: Queued = TestRequest::post(&router(), "/users")
        .header("content-type", "application/json")
        .body("{\"name\":\"queue\"}")
        .send()
        .await
        .assert_status(StatusCode::ACCEPTED)
        .json();
    assert_eq!(queued.job_id, 7);
}

#[tokio::test]
async fn encodes_http_status_errors() {
    let error: ValidationError = TestRequest::post(&router(), "/users")
        .header("content-type", "application/json")
        .body("{\"name\":\"\"}")
        .send()
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY)
        .json();
    assert_eq!(error.message, "name is required");
}

#[tokio::test]
async fn encodes_explicitly_statused_errors() {
    TestRequest::post(&router(), "/protected")
        .send()
        .await
        .assert_status(StatusCode::UNAUTHORIZED)
        .assert_json(&serde_json::Value::Null);
}

#[tokio::test]
async fn declared_error_is_encoded() {
    let error: NotFound = TestRequest::get(&router(), "/users/0")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND)
        .json();
    assert_eq!(error.id, 0);
}

#[tokio::test]
async fn endpoint_without_responses_is_204() {
    let reply = TestRequest::delete(&router(), "/users/1")
        .send()
        .await
        .assert_status(StatusCode::NO_CONTENT)
        .assert_no_header("content-type");
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn unit_body_is_empty() {
    let reply = TestRequest::get(&router(), "/empty")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn encodes_an_explicit_status() {
    let teapot: Teapot = TestRequest::get(&router(), "/teapot")
        .send()
        .await
        .assert_status(StatusCode::IM_A_TEAPOT)
        .json();
    assert_eq!(teapot.message, "short and stout");
}

#[tokio::test]
async fn no_content_status_drops_the_body() {
    let reply = TestRequest::get(&router(), "/no-content")
        .send()
        .await
        .assert_status(StatusCode::NO_CONTENT)
        .assert_no_header("content-type");
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn encodes_the_second_declared_error() {
    TestRequest::post(&router(), "/users")
        .header("content-type", "application/json")
        .body("{\"name\":\"nobody\"}")
        .send()
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
}

async fn noop(_req: Request<Input>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[tokio::test]
async fn every_method_constructor_routes_its_method() {
    let router = Router::new()
        .with(Endpoint::<Input>::get("mGet", "/m/get").handle(noop))
        .with(Endpoint::<Input>::post("mPost", "/m/post").handle(noop))
        .with(Endpoint::<Input>::put("mPut", "/m/put").handle(noop))
        .with(Endpoint::<Input>::patch("mPatch", "/m/patch").handle(noop))
        .with(Endpoint::<Input>::delete("mDelete", "/m/delete").handle(noop))
        .with(Endpoint::<Input>::head("mHead", "/m/head").handle(noop))
        .with(Endpoint::<Input>::options("mOptions", "/m/options").handle(noop));

    for (method, path) in [
        ("GET", "/m/get"),
        ("POST", "/m/post"),
        ("PUT", "/m/put"),
        ("PATCH", "/m/patch"),
        ("DELETE", "/m/delete"),
        ("HEAD", "/m/head"),
        ("OPTIONS", "/m/options"),
    ] {
        TestRequest::method(&router, method, path)
            .send()
            .await
            .assert_status(StatusCode::NO_CONTENT);
    }
}

#[tokio::test]
async fn encodes_a_byte_response_verbatim() {
    let reply = TestRequest::get(&router(), "/bytes")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "text/plain; charset=utf-8")
        .assert_header("cache-control", "public, max-age=60");
    assert_eq!(reply.body, "hello");
}

#[tokio::test]
async fn merged_routers_serve_both_sides() {
    let left =
        Router::new().with(Endpoint::<Input, (response::Ok,)>::get("left", "/left").handle(empty));
    let right = Router::new()
        .with(Endpoint::<Input, (response::Ok,)>::get("right", "/right").handle(empty));
    let router = left.merge(right);

    for path in ["/left", "/right"] {
        TestRequest::get(&router, path)
            .send()
            .await
            .assert_status(StatusCode::OK);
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
        Endpoint::<Input<UserPath>, (response::Ok<User>,), (response::Of<NotFound>,)>::get(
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

    let reply = TestRequest::get(&router, "/closure/7")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(reply.json::<User>().id, 7);

    TestRequest::get(&router, "/closure/0")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

/// Every part at once, and a single `Out` and `Err` without a tuple.
type PartsApi = Endpoint<
    Input<UserPath, ListQuery, CountHeaders, Json<CreateUser>>,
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
    let user: User = TestRequest::put(&router, "/parts/7?page=2&tag=a&tag=b")
        .header("content-type", "application/json")
        .header("x-count", "3")
        .body(r#"{"name":"x"}"#)
        .send()
        .await
        .assert_status(StatusCode::CREATED)
        .json();
    assert_eq!((user.id, user.name.as_str()), (7, "x:3:2:a,b"));

    TestRequest::put(&router, "/parts/0?tag=a")
        .header("content-type", "application/json")
        .header("x-count", "3")
        .body(r#"{"name":"x"}"#)
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unit_input_takes_nothing() {
    let router = Router::new().with(
        Endpoint::<Input, response::Ok<Bytes<&'static str>>>::get("unit", "/unit")
            .handle(|_req| async { Ok(Responses::new("hi")) }),
    );
    let reply = TestRequest::get(&router, "/unit")
        .send()
        .await
        .assert_status(StatusCode::OK);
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

async fn name(req: Request<Input<NamePath>>) -> Result<Responses<(response::Ok<String>,)>> {
    Ok(Responses::new(req.path.name))
}

// Regression: `codec::percent_decode` sliced the `&str` at a byte index, which
// panicked when a multi-byte character followed a `%`. It works on bytes now,
// and an invalid escape stays literal.
#[tokio::test]
async fn an_invalid_percent_escape_stays_literal_in_a_path() {
    let router = Router::new().with(
        Endpoint::<Input<NamePath>, (response::Ok<String>,)>::get("name", "/names/:name")
            .handle(name),
    );
    let value: String = TestRequest::get(&router, "/names/%\u{20ac}")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(value, "%\u{20ac}");
}

#[tokio::test]
async fn an_invalid_percent_escape_stays_literal_in_the_query() {
    let page: UserPage = TestRequest::get(&router(), "/users?tag=%\u{20ac}")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .json();
    assert_eq!(page.tags, ["%\u{20ac}"]);
}

#[derive(Deserialize, Type)]
struct SlugPath {
    #[allow(dead_code)]
    slug: String,
}

async fn slug(_req: Request<Input<SlugPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: an empty segment used to fill a `:param`, so `/users/` matched
// `/users/:slug` and `/` matched `/:slug` with an empty value.
#[tokio::test]
async fn a_path_parameter_does_not_match_an_empty_segment() {
    let router =
        Router::new().with(Endpoint::<Input<SlugPath>>::get("user", "/users/:slug").handle(slug));
    TestRequest::get(&router, "/users/")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);

    let root = Router::new().with(Endpoint::<Input<SlugPath>>::get("root", "/:slug").handle(slug));
    TestRequest::get(&root, "/")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[derive(Deserialize, Type)]
struct SecretHeader {
    #[serde(rename = "x-secret")]
    #[allow(dead_code)]
    secret: Option<String>,
}

async fn secret(_req: Request<Input<(), (), SecretHeader>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: a non-UTF-8 header value was replaced with "", so the handler
// saw `Some("")`. When an endpoint declares `Headers`, such a value is now a
// `400` decode failure naming the `headers` location.
#[tokio::test]
async fn a_non_utf8_typed_header_is_a_decode_error() {
    let router = Router::new()
        .with(Endpoint::<Input<(), (), SecretHeader>>::get("secret", "/secret").handle(secret));
    let error: DecodeError = TestRequest::get(&router, "/secret")
        .header_value("x-secret", HeaderValue::from_bytes(b"\xff\xfe").unwrap())
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST)
        .json();
    assert_eq!(error.location, DecodeLocation::Headers);
}

#[derive(Deserialize, Type)]
struct TagHeaders {
    #[serde(rename = "x-tag")]
    tag: Vec<String>,
}

async fn tag_headers(
    req: Request<Input<(), (), TagHeaders>>,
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
        Endpoint::<Input<(), (), TagHeaders>, (response::Ok<String>,)>::get("tags", "/tags")
            .handle(tag_headers),
    );

    TestRequest::get(&router, "/tags")
        .header("x-tag", "a, b")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"2:a|b");

    TestRequest::get(&router, "/tags")
        .header("x-tag", "a")
        .header("x-tag", "b")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_json(&"2:a|b");
}

#[derive(Serialize, Deserialize, Type)]
struct Health {
    ok: bool,
}

const HEAD: Endpoint<Input, (response::Ok<Health>,)> = Endpoint::head("head", "/head");

async fn head(_req: Request<Input>) -> Result<Responses<(response::Ok<Health>,)>> {
    Ok(Responses::new(Health { ok: true }))
}

// Regression: `Router::handle` sent the encoded body for a `HEAD` request.
// RFC 9110 §9.3.2 requires the body to be dropped, while the status and
// headers stay, and no `Content-Length` is invented.
#[tokio::test]
async fn a_head_response_has_no_body() {
    let router = Router::new().with(HEAD.handle(head));
    let reply = TestRequest::head(&router, "/head")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "application/json")
        .assert_no_header("content-length");
    assert!(reply.body.is_empty(), "HEAD response carried a body");
}

// Regression: a `HEAD` request for a path with no `HEAD` endpoint answered
// `405`. RFC 9110 §9.3.2 lets the `GET` endpoint serve it; the response keeps
// the status and headers and loses its body.
#[tokio::test]
async fn an_implicit_head_is_served_by_the_get_route() {
    let router = router();

    let reply = TestRequest::head(&router, "/users/42")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-type", "application/json")
        .assert_no_header("content-length");
    assert!(reply.body.is_empty(), "HEAD response carried a body");

    // The `GET` handler's error status is kept too, with its body stripped.
    let reply = TestRequest::head(&router, "/users/0")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
    assert!(reply.body.is_empty(), "HEAD response carried a body");

    TestRequest::head(&router, "/nope")
        .send()
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_explicit_head_route_wins_over_the_get_route() {
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<Health>,)>::get("bothGet", "/both").handle(head))
        .with(Endpoint::<Input>::head("bothHead", "/both").handle(noop));

    let reply = TestRequest::get(&router, "/both")
        .send()
        .await
        .assert_status(StatusCode::OK);
    assert!(!reply.body.is_empty(), "the GET response has a body");

    // The explicit handler answers with its own status, not the `GET` one.
    let reply = TestRequest::head(&router, "/both")
        .send()
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn head_is_not_allowed_where_no_get_is() {
    TestRequest::head(&router(), "/protected")
        .send()
        .await
        .assert_status(StatusCode::METHOD_NOT_ALLOWED)
        .assert_header("allow", "POST");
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
            Endpoint::<Input, (response::Ok<Health>,)>::get("layered", "/layered")
                .uninterruptible()
                .handle(head),
        )
        .layer(Record(Arc::clone(&layers)));

    let response = TestRequest::head(&router, "/layered")
        .extension(spawner)
        .send_streaming()
        .await
        .assert_status(StatusCode::OK);

    assert_eq!(layers.load(Ordering::SeqCst), 1);
    assert_eq!(spawns.load(Ordering::SeqCst), 1);
    assert!(
        response.collect().await.body.is_empty(),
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
    async fn raw(_req: Request<Input>) -> Result<Responses<()>> {
        Ok(Responses::raw(
            HttpResponse::builder()
                .status(StatusCode::OK)
                .header("content-length", "5")
                .body(Body::from("hello"))
                .unwrap(),
        ))
    }

    let router = Router::new().with(Endpoint::<Input>::head("rawHead", "/raw").handle(raw));
    let reply = TestRequest::head(&router, "/raw")
        .send()
        .await
        .assert_status(StatusCode::OK)
        .assert_header("content-length", "5");
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn a_static_segment_wins_over_a_parameter_whatever_the_order() {
    const BY_ID: Endpoint<Input<UserPath>, response::Ok<String>> =
        Endpoint::get("byId", "/users/:id");
    const ME: Endpoint<Input, response::Ok<String>> = Endpoint::get("me", "/users/me");
    const NESTED: Endpoint<Input, response::Ok<String>> = Endpoint::get("nested", "/:a/me");

    let by_id =
        || BY_ID.handle(|req| async move { Ok(Responses::new(format!("user {}", req.path.id))) });
    let me = || ME.handle(|_req| async { Ok(Responses::new("me".to_owned())) });

    for router in [
        Router::new().with(by_id()).with(me()),
        Router::new().with(me()).with(by_id()),
    ] {
        router.validate().unwrap();
        assert_eq!(
            TestRequest::get(&router, "/users/me").send().await.text(),
            "\"me\""
        );
        assert_eq!(
            TestRequest::get(&router, "/users/7").send().await.text(),
            "\"user 7\""
        );
        // An implicit `HEAD` picks the same `GET`.
        TestRequest::head(&router, "/users/me")
            .send()
            .await
            .assert_status(StatusCode::OK);
    }

    // Static segments are compared from the left: `/users/:id` beats `/:a/me`.
    let router = Router::new()
        .with(NESTED.handle(|_req| async { Ok(Responses::new("nested".to_owned())) }))
        .with(by_id());
    // `NESTED` has no path type for `:a`, so this router fails validation.
    TestRequest::get(&router, "/users/me")
        .unchecked()
        .send()
        .await
        .assert_status(StatusCode::BAD_REQUEST);
}

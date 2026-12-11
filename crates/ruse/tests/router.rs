//! Router matching and runtime behaviour, driven directly with `http` values.

use http::{HeaderMap, Request as HttpRequest, StatusCode};
use ruse::{
    DecodeError, DecodeLocation, Endpoint, Errors, HttpStatus, Input, Payload, Request, Response,
    Responses, Result, Router, WithHeaders,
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

#[derive(Serialize, Deserialize, Type)]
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

const GET_USER: Endpoint<GetUserIn, (User,), (NotFound,)> = Endpoint::get("getUser", "/users/:id")
    .path::<UserPath>()
    .headers::<RequestHeaders>()
    .responses((Response::ok::<User>(),))
    .errors((Response::of::<NotFound>(),));

type ListUsersIn = Input<(), ListQuery>;

const LIST_USERS: Endpoint<ListUsersIn, (UserPage,)> = Endpoint::get("listUsers", "/users")
    .query::<ListQuery>()
    .responses((Response::ok::<UserPage>(),));

type CreateUserIn = Input<(), (), (), CreateUser>;

type CreateUserOut = (WithHeaders<User, Location>, Queued);

const CREATE_USER: Endpoint<CreateUserIn, CreateUserOut, (ValidationError, Unauthorized)> =
    Endpoint::post("createUser", "/users")
        .payload(Payload::json::<CreateUser>())
        .responses((
            Response::created::<User>().headers::<Location>(),
            Response::accepted::<Queued>(),
        ))
        .errors((
            Response::of::<ValidationError>(),
            Response::unauthorized::<Unauthorized>(),
        ));

const DELETE_USER: Endpoint<Input<UserPath>> =
    Endpoint::delete("deleteUser", "/users/:id").path::<UserPath>();

type CountIn = Input<(), (), CountHeaders>;

const COUNT: Endpoint<CountIn, (Count,)> = Endpoint::get("count", "/count")
    .headers::<CountHeaders>()
    .responses((Response::ok::<Count>(),));

const EMPTY: Endpoint<Input<()>, ((),)> =
    Endpoint::get("empty", "/empty").responses((Response::ok::<()>(),));

const PROTECTED: Endpoint<Input<()>, (), (Unauthorized,)> =
    Endpoint::post("protected", "/protected").errors((Response::unauthorized::<Unauthorized>(),));

const TEAPOT: Endpoint<Input<()>, (Teapot,)> = Endpoint::get("teapot", "/teapot")
    .responses((Response::status::<Teapot>(StatusCode::IM_A_TEAPOT),));

const NO_CONTENT_BODY: Endpoint<Input<()>, (User,)> =
    Endpoint::get("noContentBody", "/no-content").responses((Response::no_content::<User>(),));

const BYTES: Endpoint<Input<()>, (String,)> = Endpoint::get("bytes", "/bytes").responses((
    Response::bytes::<String>(StatusCode::OK, "text/plain; charset=utf-8")
        .header("cache-control", "public, max-age=60"),
));

async fn get_user(req: Request<GetUserIn>) -> Result<Responses<(User,)>, Errors<(NotFound,)>> {
    if req.path.id == 0 {
        return Err(Errors::new(NotFound { id: 0 }));
    }
    Ok(Responses::new(User {
        id: req.path.id,
        name: req.headers.request_id.unwrap_or_else(|| "anonymous".into()),
    }))
}

async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(UserPage,)>> {
    Ok(Responses::new(UserPage {
        page: req.query.page.unwrap_or(0),
        tags: req.query.tag,
    }))
}

#[allow(clippy::unnecessary_wraps)]
async fn create_user(
    req: Request<CreateUserIn>,
) -> Result<Responses<CreateUserOut>, Errors<(ValidationError, Unauthorized)>> {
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

async fn count(req: Request<CountIn>) -> Result<Responses<(Count,)>> {
    Ok(Responses::new(Count {
        count: req.headers.count,
    }))
}

async fn empty(_req: Request<Input<()>>) -> Result<Responses<((),)>> {
    Ok(Responses::new(()))
}

async fn protected(_req: Request<Input<()>>) -> Result<Responses<()>, Errors<(Unauthorized,)>> {
    Err(Errors::new(Unauthorized))
}

async fn teapot(_req: Request<Input<()>>) -> Result<Responses<(Teapot,)>> {
    Ok(Responses::new(Teapot {
        message: "short and stout".into(),
    }))
}

async fn no_content_body(_req: Request<Input<()>>) -> Result<Responses<(User,)>> {
    Ok(Responses::new(User {
        id: 1,
        name: "ignored".into(),
    }))
}

async fn bytes(_req: Request<Input<()>>) -> Result<Responses<(String,)>> {
    Ok(Responses::new(String::from("hello")))
}

fn router() -> Router {
    Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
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
    let request = builder.body(body.to_vec()).unwrap();
    let response = router.handle(request).await;
    Reply {
        status: response.status(),
        headers: response.headers().clone(),
        body: response.body().clone(),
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
    assert_eq!(reply.headers.get("allow").unwrap(), "GET, POST");
}

#[tokio::test]
async fn wrong_method_on_param_route_lists_its_methods() {
    let reply = send(&router(), "POST", "/users/1", &[], &[]).await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.headers.get("allow").unwrap(), "GET, DELETE");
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

async fn noop(_req: Request<Input<()>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[tokio::test]
async fn every_method_constructor_routes_its_method() {
    let router = Router::new()
        .with(Endpoint::get("mGet", "/m/get").handle(noop))
        .with(Endpoint::post("mPost", "/m/post").handle(noop))
        .with(Endpoint::put("mPut", "/m/put").handle(noop))
        .with(Endpoint::patch("mPatch", "/m/patch").handle(noop))
        .with(Endpoint::delete("mDelete", "/m/delete").handle(noop))
        .with(Endpoint::head("mHead", "/m/head").handle(noop))
        .with(Endpoint::options("mOptions", "/m/options").handle(noop));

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
    let left = Router::new().with(
        Endpoint::get("left", "/left")
            .responses((Response::ok::<()>(),))
            .handle(empty),
    );
    let right = Router::new().with(
        Endpoint::get("right", "/right")
            .responses((Response::ok::<()>(),))
            .handle(empty),
    );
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

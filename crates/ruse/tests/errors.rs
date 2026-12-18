//! The predefined errors, bodyless declarations and `on_decode_error`.

use http::{HeaderMap, Request as HttpRequest, StatusCode};
use ruse::{
    Body, DecodeError, DecodeLocation, Endpoint, Errors, HttpStatus, Input, Json, Payload, ReplyOf,
    RequestOf, Response, Responses, Router, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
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
    let response = router
        .handle(builder.body(Body::from(body.to_vec())).unwrap())
        .await;
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_vec(),
    }
}

#[test]
fn every_error_uses_its_tag() {
    macro_rules! check {
        ($($error:ident),+ $(,)?) => {$(
            let value = ruse::errors::$error;
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::json!({"_tag": stringify!($error)}),
                "{} serializes to its tag",
                stringify!($error)
            );
            let decoded: ruse::errors::$error =
                serde_json::from_value(serde_json::json!({"_tag": stringify!($error)})).unwrap();
            assert_eq!(decoded, value);
            assert_eq!(ruse::errors::$error::default(), value);
        )+};
    }

    check!(
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        MethodNotAllowed,
        NotAcceptable,
        RequestTimeout,
        Conflict,
        Gone,
        UnprocessableEntity,
        InternalServerError,
        NotImplemented,
        ServiceUnavailable,
    );
}

#[test]
fn a_wrong_tag_is_rejected() {
    assert!(
        serde_json::from_value::<ruse::errors::NotFound>(serde_json::json!({"_tag": "Gone"}))
            .is_err()
    );
    assert!(serde_json::from_value::<ruse::errors::NotFound>(serde_json::json!({})).is_err());
    assert!(
        serde_json::from_value::<ruse::errors::NotFound>(serde_json::json!({"_tag": 1})).is_err()
    );
}

#[test]
fn every_error_has_its_status() {
    macro_rules! check {
        ($($error:ident => $status:ident),+ $(,)?) => {$(
            assert_eq!(
                <ruse::errors::$error as HttpStatus>::STATUS,
                StatusCode::$status,
                "{} has its status",
                stringify!($error)
            );
        )+};
    }

    check!(
        BadRequest => BAD_REQUEST,
        Unauthorized => UNAUTHORIZED,
        Forbidden => FORBIDDEN,
        NotFound => NOT_FOUND,
        MethodNotAllowed => METHOD_NOT_ALLOWED,
        NotAcceptable => NOT_ACCEPTABLE,
        RequestTimeout => REQUEST_TIMEOUT,
        Conflict => CONFLICT,
        Gone => GONE,
        UnprocessableEntity => UNPROCESSABLE_ENTITY,
        InternalServerError => INTERNAL_SERVER_ERROR,
        NotImplemented => NOT_IMPLEMENTED,
        ServiceUnavailable => SERVICE_UNAVAILABLE,
    );
}

#[derive(Debug, Deserialize, Type)]
struct ItemPath {
    id: u32,
}

#[derive(Debug, Deserialize, Type)]
struct Search {
    #[allow(dead_code)]
    page: u32,
}

#[derive(Debug, Deserialize, Type)]
struct CreateItem {
    name: String,
}

#[derive(Debug, Serialize, Type)]
struct Item {
    id: u32,
}

type TwoErrorsApi = Endpoint<
    Input,
    (),
    (
        response::Of<ruse::errors::Unauthorized>,
        response::Of<ruse::errors::NotFound>,
    ),
>;

const TWO_ERRORS: TwoErrorsApi = Endpoint::get("twoErrors", "/two-errors")
    .errors((Response::new(), ruse::errors::NotFound::no_content()));

async fn two_errors(_req: RequestOf<TwoErrorsApi>) -> ReplyOf<TwoErrorsApi> {
    Err(Errors::new(ruse::errors::NotFound))
}

type NotFoundApi = Endpoint<Input<ItemPath>, (), response::Of<ruse::errors::NotFound>>;

const NOT_FOUND: NotFoundApi =
    Endpoint::get("getItem", "/items/:id").errors(ruse::errors::NotFound::no_content());

async fn not_found(_req: RequestOf<NotFoundApi>) -> ReplyOf<NotFoundApi> {
    Err(Errors::new(ruse::errors::NotFound))
}

#[derive(Debug, Default, Serialize, Type)]
struct Deleted;

type DeleteApi = Endpoint<Input<ItemPath>, response::Ok<Deleted>>;

const DELETE: DeleteApi =
    Endpoint::delete("deleteItem", "/items/:id").responses(Response::new().no_content());

async fn delete(_req: RequestOf<DeleteApi>) -> ReplyOf<DeleteApi> {
    Ok(Responses::new(Deleted))
}

#[tokio::test]
async fn no_content_sends_only_a_status() {
    let router = Router::new()
        .with(NOT_FOUND.handle(not_found))
        .with(DELETE.handle(delete));

    let reply = send(&router, "GET", "/items/1", &[], b"").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.body.len(), 0);
    assert_eq!(reply.header("content-type"), None);

    let reply = send(&router, "DELETE", "/items/1", &[], b"").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body.len(), 0);
    assert_eq!(reply.header("content-type"), None);

    // A tuple of declarations takes `Response::new()` for the ones that
    // aren't bodyless.
    let reply = send(
        &Router::new().with(TWO_ERRORS.handle(two_errors)),
        "GET",
        "/two-errors",
        &[],
        b"",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.body.len(), 0);
}

#[derive(Debug, Deserialize, Serialize, Type)]
struct ValidationError {
    message: String,
    location: DecodeLocation,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

impl From<DecodeError> for ValidationError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
            location: error.location,
        }
    }
}

/// A second replacement, used to check endpoint precedence.
#[derive(Debug, Deserialize, Serialize, Type)]
struct EndpointError {
    message: String,
}

impl HttpStatus for EndpointError {
    const STATUS: StatusCode = StatusCode::BAD_REQUEST;
}

impl From<DecodeError> for EndpointError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

/// The `422` every endpoint that replaces the decode error with
/// [`ValidationError`] declares: a replacement must be one of the endpoint's
/// errors, so a client can recognise the status and body.
type ValidationErr = (response::Of<ValidationError>,);

type CreateApi = Endpoint<Input<(), (), (), Json<CreateItem>>, response::Ok<Item>, ValidationErr>;

const CREATE: CreateApi =
    Endpoint::post("createItem", "/items").on_decode_error::<ValidationError>();

async fn create(req: RequestOf<CreateApi>) -> ReplyOf<CreateApi> {
    Ok(Responses::new(Item {
        id: u32::try_from(req.payload.name.len()).unwrap_or(u32::MAX),
    }))
}

type PathApi = Endpoint<Input<ItemPath>, response::Ok<Item>, ValidationErr>;

const PATH: PathApi =
    Endpoint::get("getItemTyped", "/items/:id/typed").on_decode_error::<ValidationError>();

async fn path_handler(req: RequestOf<PathApi>) -> ReplyOf<PathApi> {
    Ok(Responses::new(Item { id: req.path.id }))
}

type QueryApi = Endpoint<Input<(), Search>, response::Ok<Item>, ValidationErr>;

const QUERY: QueryApi = Endpoint::get("searchItems", "/items").on_decode_error::<ValidationError>();

async fn query_handler(_req: RequestOf<QueryApi>) -> ReplyOf<QueryApi> {
    Ok(Responses::new(Item { id: 0 }))
}

#[derive(Debug, Deserialize, Type)]
struct VersionHeaders {
    #[serde(rename = "x-version")]
    #[allow(dead_code)]
    version: u32,
}

type HeadersApi = Endpoint<Input<(), (), VersionHeaders>, response::Ok<Item>, ValidationErr>;

const HEADERS: HeadersApi =
    Endpoint::get("getVersioned", "/versioned").on_decode_error::<ValidationError>();

async fn headers_handler(_req: RequestOf<HeadersApi>) -> ReplyOf<HeadersApi> {
    Ok(Responses::new(Item { id: 0 }))
}

#[tokio::test]
async fn an_endpoint_replaces_its_decode_error() {
    let router = Router::new()
        .with(CREATE.handle(create))
        .with(PATH.handle(path_handler))
        .with(QUERY.handle(query_handler))
        .with(HEADERS.handle(headers_handler));

    let reply = send(
        &router,
        "POST",
        "/items",
        &[("content-type", "application/json")],
        b"{",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    let error: ValidationError = reply.json();
    assert_eq!(error.location, DecodeLocation::Body);

    let reply = send(&router, "GET", "/items/not-a-number/typed", &[], b"").await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let error: ValidationError = reply.json();
    assert_eq!(error.location, DecodeLocation::Path);

    let reply = send(&router, "GET", "/items?page=many", &[], b"").await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let error: ValidationError = reply.json();
    assert_eq!(error.location, DecodeLocation::Query);

    let reply = send(&router, "GET", "/versioned", &[("x-version", "many")], b"").await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let error: ValidationError = reply.json();
    assert_eq!(error.location, DecodeLocation::Headers);
}

#[tokio::test]
async fn a_router_default_applies_to_endpoints_added_earlier() {
    let router = Router::new()
        .with(CREATE.handle(create))
        .on_decode_error::<ValidationError>();

    let reply = send(
        &router,
        "POST",
        "/items",
        &[("content-type", "application/json")],
        b"{",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let error: ValidationError = reply.json();
    assert_eq!(error.location, DecodeLocation::Body);
}

#[tokio::test]
async fn an_endpoint_replacement_wins_over_the_router() {
    type OwnApi = Endpoint<
        Input<(), (), (), Json<CreateItem>>,
        response::Ok<Item>,
        response::Of<EndpointError>,
    >;
    const OWN: OwnApi =
        Endpoint::post("createOwnItem", "/own-items").on_decode_error::<EndpointError>();

    let router = Router::new()
        .with(OWN.handle(|_| async { Ok(Responses::new(Item { id: 0 })) }))
        .on_decode_error::<ValidationError>();

    let reply = send(
        &router,
        "POST",
        "/own-items",
        &[("content-type", "application/json")],
        b"{",
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::BAD_REQUEST,
        "the endpoint's own 400 wins"
    );
    let error: EndpointError = reply.json();
    assert_ne!(error.message, "");
}

#[tokio::test]
async fn a_predefined_error_can_replace_the_decode_error() {
    type TaggedApi = Endpoint<
        Input<(), (), (), Json<CreateItem>>,
        response::Ok<Item>,
        response::Of<ruse::errors::UnprocessableEntity>,
    >;
    const TAGGED: TaggedApi = Endpoint::post("taggedDecode", "/tagged")
        .on_decode_error::<ruse::errors::UnprocessableEntity>();

    let router =
        Router::new().with(TAGGED.handle(|_| async { Ok(Responses::new(Item { id: 0 })) }));
    let reply = send(
        &router,
        "POST",
        "/tagged",
        &[("content-type", "application/json")],
        b"{",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.json::<serde_json::Value>(),
        serde_json::json!({"_tag": "UnprocessableEntity"})
    );
}

type EchoApi = Endpoint<Input<(), (), (), Json<CreateItem>>, response::Ok<Item>, ValidationErr>;

const ECHO: EchoApi = Endpoint::post("echo", "/echo")
    .on_decode_error::<ValidationError>()
    .payload(Payload::new().max_size(16));

async fn echo(req: RequestOf<EchoApi>) -> ReplyOf<EchoApi> {
    Ok(Responses::new(Item {
        id: u32::try_from(req.payload.name.len()).unwrap_or(u32::MAX),
    }))
}

#[tokio::test]
async fn payload_statuses_are_unaffected() {
    let router = Router::new().with(ECHO.handle(echo));

    let reply = send(
        &router,
        "POST",
        "/echo",
        &[("content-type", "text/plain")],
        b"{}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let reply = send(
        &router,
        "POST",
        "/echo",
        &[("content-type", "application/json")],
        br#"{"name":"this is far too long"}"#,
    )
    .await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[derive(Debug, Serialize, Type)]
struct OtherUnprocessable {
    reason: String,
}

#[tokio::test]
async fn a_status_collision_is_a_validation_error() {
    type CollisionApi = Endpoint<Input, (), (response::UnprocessableEntity<OtherUnprocessable>,)>;
    const COLLISION: CollisionApi =
        Endpoint::get("collision", "/collision").on_decode_error::<ValidationError>();

    async fn collision(_req: RequestOf<CollisionApi>) -> ReplyOf<CollisionApi> {
        Err(Errors::new(OtherUnprocessable {
            reason: "no".into(),
        }))
    }

    let router = Router::new().with(COLLISION.handle(collision));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ruse::ValidationErrorKind::DecodeErrorStatus
    );

    // The same body type for the replacement and the declaration is fine.
    Router::new()
        .with(SAME.handle(same))
        .validate()
        .expect("the same body type is not a collision");
}

type SameApi = Endpoint<Input, (), response::Of<ValidationError>>;
const SAME: SameApi = Endpoint::get("same", "/same").on_decode_error::<ValidationError>();

async fn same(_req: RequestOf<SameApi>) -> ReplyOf<SameApi> {
    Err(Errors::new(ValidationError {
        message: "no".into(),
        location: DecodeLocation::Body,
    }))
}

// Regression: a replacement used to be documented and typed without being
// declared, so neither client could recognise it. It must be one of the
// endpoint's errors now.
#[tokio::test]
async fn an_undeclared_replacement_is_a_validation_error() {
    type UndeclaredApi = Endpoint<Input<(), (), (), Json<CreateItem>>, response::Ok<Item>>;
    const UNDECLARED: UndeclaredApi =
        Endpoint::post("undeclaredDecode", "/undeclared").on_decode_error::<ValidationError>();

    let router =
        Router::new().with(UNDECLARED.handle(|_| async { Ok(Responses::new(Item { id: 0 })) }));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ruse::ValidationErrorKind::UndeclaredDecodeError
    );
}

// The declaration has to be at the replacement's status, not just in the
// error union: the body type alone doesn't tell a client what a `422` means.
#[tokio::test]
async fn a_replacement_at_the_wrong_status_is_a_validation_error() {
    type WrongStatusApi = Endpoint<
        Input<(), (), (), Json<CreateItem>>,
        response::Ok<Item>,
        (response::Conflict<ValidationError>,),
    >;
    const WRONG_STATUS: WrongStatusApi =
        Endpoint::post("wrongStatus", "/wrong-status").on_decode_error::<ValidationError>();

    let router =
        Router::new().with(WRONG_STATUS.handle(|_| async { Ok(Responses::new(Item { id: 0 })) }));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ruse::ValidationErrorKind::UndeclaredDecodeError
    );
}

/// A `204` replacement, which has no body whatever its serialized value.
#[derive(Debug, Default, Serialize, Type)]
struct NoContentError;

impl HttpStatus for NoContentError {
    const STATUS: StatusCode = StatusCode::NO_CONTENT;
}

impl From<DecodeError> for NoContentError {
    fn from(_: DecodeError) -> Self {
        Self
    }
}

// Regression: the replacement was always JSON-encoded with a content type,
// even when `DecodeErrorResponse::has_body` and the exporters said a `204`
// has no body.
type BodylessApi = Endpoint<
    Input<(), (), (), Json<CreateItem>>,
    response::Ok<Item>,
    (response::Of<NoContentError>,),
>;

const BODYLESS: BodylessApi = Endpoint::post("bodylessDecode", "/bodyless")
    .on_decode_error::<NoContentError>()
    .errors((Response::new().no_content(),));

async fn bodyless(_req: RequestOf<BodylessApi>) -> ReplyOf<BodylessApi> {
    Ok(Responses::new(Item { id: 0 }))
}

#[tokio::test]
async fn a_bodyless_decode_error_replacement_sends_no_body() {
    let router = Router::new().with(BODYLESS.handle(bodyless));
    let reply = send(
        &router,
        "POST",
        "/bodyless",
        &[("content-type", "application/json")],
        b"{",
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(reply.header("content-type").is_none());
    assert_eq!(reply.body, Vec::<u8>::new());
}

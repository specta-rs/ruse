//! The predefined errors and `on_decode_error` in the generated document.

use ruse::{
    DecodeError, DecodeLocation, Endpoint, Errors, HttpStatus, Input, Json, ReplyOf, Request,
    RequestOf, Response, Responses, Router, StatusCode, response,
};
use ruse_openapi::{Error, Info, OpenAPI, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

fn spec(router: &Router) -> serde_json::Value {
    generate(router, Info::new("Errors", "0.1.0"))
        .unwrap()
        .into_value()
}

#[derive(Debug, Serialize, Type)]
struct Item {
    id: u32,
}

type NoContentApi = Endpoint<Input, (), response::Of<ruse::errors::NotFound>>;

async fn no_content(_req: RequestOf<NoContentApi>) -> ReplyOf<NoContentApi> {
    Err(Errors::new(ruse::errors::NotFound))
}

#[test]
fn a_bodyless_error_has_no_content() {
    const NO_CONTENT: NoContentApi =
        Endpoint::get("getMissing", "/missing").errors(ruse::errors::NotFound::no_content());
    let router = Router::new().with(NO_CONTENT.handle(no_content));
    let spec = spec(&router);

    let response = &spec["paths"]["/missing"]["get"]["responses"]["404"];
    assert_eq!(response["description"], "Success");
    assert!(response["content"].is_null(), "{response}");
    let tag = &spec["components"]["schemas"]["NotFound"];
    assert!(
        tag.is_null(),
        "a bodyless error has nothing to put in components"
    );
}

type ConflictApi = Endpoint<Input, (), response::Of<ruse::errors::Conflict>>;

async fn conflict(_req: RequestOf<ConflictApi>) -> ReplyOf<ConflictApi> {
    Err(Errors::new(ruse::errors::Conflict))
}

#[test]
fn the_tag_is_a_constant_in_the_schema() {
    let router = Router::new().with(ConflictApi::get("conflict", "/conflict").handle(conflict));
    let spec = spec(&router);

    let schema = &spec["paths"]["/conflict"]["get"]["responses"]["409"]["content"]["application/json"]
        ["schema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["_tag"]["const"], "Conflict");
    assert_eq!(schema["required"], serde_json::json!(["_tag"]));
    assert_eq!(schema["additionalProperties"], false);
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

#[derive(Debug, Deserialize, Type)]
struct CreateItem {
    name: String,
}

// The replacement is one of the endpoint's errors, so it is documented and
// typed like any other.
type CreateApi = Endpoint<
    Input<(), (), (), Json<CreateItem>>,
    response::Ok<Item>,
    response::Of<ValidationError>,
>;

async fn create(req: RequestOf<CreateApi>) -> ReplyOf<CreateApi> {
    Ok(Responses::new(Item {
        id: u32::try_from(req.payload.name.len()).unwrap_or(u32::MAX),
    }))
}

fn replacement() -> Router {
    let router = Router::new().with(
        CreateApi::post("createItem", "/items")
            .on_decode_error::<ValidationError>()
            // The replacement is an ordinary declared error, so its
            // annotations describe the `422`.
            .errors(
                Response::new().annotate(OpenAPI::Description("The request could not be decoded.")),
            )
            .handle(create),
    );
    assert_eq!(
        router
            .on_decode_error_for(&router.endpoints()[0])
            .map(|value| value.status()),
        Some(StatusCode::UNPROCESSABLE_ENTITY)
    );
    router
}

#[test]
fn an_endpoint_replacement_is_documented() {
    let spec = spec(&replacement());
    let responses = &spec["paths"]["/items"]["post"]["responses"];

    assert!(responses["400"].is_null(), "{responses}");
    let replacement = &responses["422"];
    assert_eq!(
        replacement["description"],
        "The request could not be decoded."
    );
    assert_eq!(
        replacement["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ValidationError"
    );
    assert!(
        spec["components"]["schemas"]["DecodeError"].is_null(),
        "nothing uses the DecodeError component: {spec}"
    );
}

#[test]
fn a_router_replacement_is_documented_for_earlier_endpoints() {
    let router = Router::new()
        .with(CreateApi::post("createItem", "/items").handle(create))
        .on_decode_error::<ValidationError>();
    let spec = spec(&router);

    let responses = &spec["paths"]["/items"]["post"]["responses"];
    assert!(responses["400"].is_null());
    assert_eq!(
        responses["422"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ValidationError"
    );
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct PingQuery {
    verbose: bool,
}

async fn ping(_req: Request<Input<(), PingQuery>>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn an_unreplaced_operation_keeps_the_decode_error() {
    let router = Router::new()
        .with(Endpoint::<Input<(), PingQuery>>::get("ping", "/ping").handle(ping))
        .with(
            CreateApi::post("createItem", "/items")
                .on_decode_error::<ValidationError>()
                .handle(create),
        );
    let spec = spec(&router);

    assert_eq!(
        spec["paths"]["/ping"]["get"]["responses"]["400"]["content"]["application/json"]["schema"]
            ["$ref"],
        "#/components/schemas/DecodeError"
    );
    assert!(spec["components"]["schemas"]["DecodeError"].is_object());
    assert!(spec["paths"]["/items"]["post"]["responses"]["400"].is_null());
}

#[derive(Debug, Serialize, Type)]
struct OtherUnprocessable {
    reason: String,
}

#[test]
fn a_status_collision_fails_generation() {
    type CollisionApi = Endpoint<Input, (), (response::UnprocessableEntity<OtherUnprocessable>,)>;

    async fn collision(_req: RequestOf<CollisionApi>) -> ReplyOf<CollisionApi> {
        Err(Errors::new(OtherUnprocessable {
            reason: "no".into(),
        }))
    }

    let router = Router::new().with(
        CollisionApi::get("collision", "/collision")
            .on_decode_error::<ValidationError>()
            .handle(collision),
    );
    match generate(&router, Info::new("Errors", "0.1.0")) {
        Err(Error::Validation(error)) => {
            assert_eq!(error.kind(), ruse::ValidationErrorKind::DecodeErrorStatus);
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

#[test]
fn a_declared_replacement_is_not_duplicated() {
    type SameApi = Endpoint<Input, (), (response::Of<ValidationError>,)>;

    async fn same(_req: RequestOf<SameApi>) -> ReplyOf<SameApi> {
        Err(Errors::new(ValidationError {
            message: "no".into(),
            location: DecodeLocation::Body,
        }))
    }

    let router = Router::new().with(
        SameApi::get("same", "/same")
            .on_decode_error::<ValidationError>()
            .handle(same),
    );
    let spec = spec(&router);

    let responses = spec["paths"]["/same"]["get"]["responses"]
        .as_object()
        .unwrap();
    assert!(responses.contains_key("422"));
    assert!(!responses.contains_key("400"));
    assert_eq!(
        responses["422"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ValidationError"
    );
}

// ---------------------------------------------------------------------------
// Regression: a 204/304 `on_decode_error` replacement is bodyless — the
// document omits `content` — but the encoder still serialized the value and set
// `Content-Type: application/json`. The response now matches the document.
// ---------------------------------------------------------------------------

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

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct BodylessPayload {
    name: String,
}

type JsonApi = Endpoint<
    Input<(), (), (), Json<BodylessPayload>>,
    (response::Ok<String>,),
    (response::Of<NoContentError>,),
>;

async fn json_handler(
    _request: Request<Input<(), (), (), Json<BodylessPayload>>>,
) -> ReplyOf<JsonApi> {
    Ok(Responses::new(String::new()))
}

#[tokio::test]
async fn a_bodyless_decode_error_replacement_is_served_bodyless() {
    let router = Router::new().with(
        JsonApi::post("post", "/post")
            .on_decode_error::<NoContentError>()
            .errors((Response::new().no_content(),))
            .handle(json_handler),
    );
    let spec = spec(&router);
    let response = &spec["paths"]["/post"]["post"]["responses"]["204"];
    assert!(response.is_object(), "{spec}");
    assert!(response["content"].is_null(), "{response}");

    let request = http::Request::builder()
        .method("POST")
        .uri("/post")
        .header("content-type", "application/json")
        .body(ruse::Body::from("not json"))
        .unwrap();
    let response = router.handle(request).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        response.headers().get("content-type").is_none(),
        "a bodyless response carries a content type: {:?}",
        response.headers()
    );
    assert!(
        response.into_body().collect().await.unwrap().is_empty(),
        "a bodyless response carries a body"
    );
}

// ---------------------------------------------------------------------------
// Regression: the automatic `400` used to be documented for every operation.
// The runtime decodes only the parts the endpoint declares, and a `Raw`
// payload is handed over undecoded, so an input with nothing decodable can
// never answer `400`.
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Type)]
struct Health {
    status: String,
}

type HealthApi = Endpoint<Input, response::Ok<Health>>;

async fn health(_req: RequestOf<HealthApi>) -> ReplyOf<HealthApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

#[test]
fn an_input_that_cannot_be_decoded_has_no_decode_error() {
    let router = Router::new().with(HealthApi::get("getHealth", "/health").handle(health));
    let spec = spec(&router);

    let responses = spec["paths"]["/health"]["get"]["responses"]
        .as_object()
        .unwrap();
    assert!(responses.contains_key("200"), "{responses:?}");
    assert!(
        !responses.contains_key("400"),
        "a phantom 400: {responses:?}"
    );
    assert!(
        spec["components"]["schemas"]["DecodeError"].is_null(),
        "nothing uses the DecodeError component: {spec}"
    );
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct Upload {
    name: String,
}

type RawApi = Endpoint<Input<(), (), (), ruse::Raw<Json<Upload>>>, response::Ok<Health>>;

async fn raw(request: RequestOf<RawApi>) -> ReplyOf<RawApi> {
    let _body = request.payload.collect().await.unwrap();
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

#[test]
fn a_raw_payload_has_no_decode_error() {
    let router = Router::new().with(RawApi::post("upload", "/upload").handle(raw));
    let spec = spec(&router);

    let operation = &spec["paths"]["/upload"]["post"];
    assert!(operation["responses"]["400"].is_null(), "{operation}");
    assert_eq!(
        operation["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Upload",
        "the body is still documented: {operation}"
    );
    assert!(
        spec["components"]["schemas"]["DecodeError"].is_null(),
        "nothing uses the DecodeError component: {spec}"
    );
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct ThingPath {
    id: u32,
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct ThingQuery {
    page: Option<u32>,
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct ThingHeaders {
    #[serde(rename = "x-thing")]
    thing: Option<String>,
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct ThingBody {
    name: String,
}

async fn by_path(_req: Request<Input<ThingPath>>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn by_query(_req: Request<Input<(), ThingQuery>>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn by_headers(_req: Request<Input<(), (), ThingHeaders>>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn by_body(_req: Request<Input<(), (), (), Json<ThingBody>>>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn a_decodable_input_keeps_the_decode_error() {
    let router = Router::new()
        .with(Endpoint::<Input<ThingPath>>::get("byPath", "/path/:id").handle(by_path))
        .with(Endpoint::<Input<(), ThingQuery>>::get("byQuery", "/query").handle(by_query))
        .with(
            Endpoint::<Input<(), (), ThingHeaders>>::get("byHeaders", "/headers")
                .handle(by_headers),
        )
        .with(
            Endpoint::<Input<(), (), (), Json<ThingBody>>>::post("byBody", "/body").handle(by_body),
        );
    let spec = spec(&router);

    for (path, method) in [
        ("/path/{id}", "get"),
        ("/query", "get"),
        ("/headers", "get"),
        ("/body", "post"),
    ] {
        assert_eq!(
            spec["paths"][path][method]["responses"]["400"]["content"]["application/json"]["schema"]
                ["$ref"],
            "#/components/schemas/DecodeError",
            "{method} {path} lost its 400"
        );
    }
    assert!(spec["components"]["schemas"]["DecodeError"].is_object());
}

#[derive(Debug, Serialize, Type)]
struct Problem {
    message: String,
}

type DeclaredApi = Endpoint<Input, response::Ok<Health>, (response::BadRequest<Problem>,)>;

async fn declared(_req: RequestOf<DeclaredApi>) -> ReplyOf<DeclaredApi> {
    Err(Errors::new(Problem {
        message: "no".into(),
    }))
}

#[test]
fn an_undeclared_decode_error_frees_the_400_status() {
    let router = Router::new().with(DeclaredApi::get("declared", "/declared").handle(declared));
    let spec = spec(&router);

    let responses = &spec["paths"]["/declared"]["get"]["responses"];
    assert_eq!(responses["400"]["description"], "Success");
    assert_eq!(
        responses["400"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/Problem"
    );
    assert!(
        spec["components"]["schemas"]["DecodeError"].is_null(),
        "nothing uses the DecodeError component: {spec}"
    );
}

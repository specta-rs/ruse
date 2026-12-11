//! One test per rule in `PLAN.md`'s "Validation" section.

#![allow(dead_code)] // fields exist for their `specta` shape, not to be read

use ruse::{
    Endpoint, Errors, Input, Payload, Request, Response, Responses, Result, Router,
    ValidationErrorKind,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Deserialize, Type)]
struct OtherPath {
    name: String,
}

#[derive(Deserialize, Type)]
struct RenamedPath {
    #[serde(rename = "user-id")]
    user_id: u32,
}

#[derive(Deserialize, Type)]
struct Inner {
    value: String,
}

#[derive(Deserialize, Type)]
struct Nested {
    inner: Inner,
}

#[derive(Deserialize, Type)]
struct PlainQuery {
    page: Option<u32>,
}

#[derive(Deserialize, Type)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

#[derive(Serialize, Type)]
struct Other;

async fn unit(_req: Request<Input<()>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn path_handler(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn other_path_handler(_req: Request<Input<OtherPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn renamed_path_handler(_req: Request<Input<RenamedPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn query_handler(_req: Request<Input<(), PlainQuery>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_query_handler(_req: Request<Input<(), Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_headers_handler(_req: Request<Input<(), (), Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_path_handler(_req: Request<Input<Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn payload_handler(_req: Request<Input<(), (), (), CreateUser>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn user_handler(_req: Request<Input<()>>) -> Result<Responses<(User, User)>> {
    todo!("the body type is declared twice; this handler never runs")
}

async fn mixed_handler(_req: Request<Input<()>>) -> Result<Responses<(User, Other)>> {
    todo!("the status is declared twice; this handler never runs")
}

#[test]
fn path_params_must_match_the_path_type_both_ways() {
    let extra_param = Router::new().with(
        Endpoint::get("badParam", "/users/:id")
            .path::<OtherPath>()
            .handle(other_path_handler),
    );
    let error = extra_param.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PathParams);

    let missing_param = Router::new().with(
        Endpoint::get("missingParam", "/users")
            .path::<UserPath>()
            .handle(path_handler),
    );
    let error = missing_param.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PathParams);
}

#[test]
fn path_params_use_serde_renames() {
    let router = Router::new().with(
        Endpoint::get("renamedPath", "/users/:user-id")
            .path::<RenamedPath>()
            .handle(renamed_path_handler),
    );
    router.validate().unwrap();
}

#[test]
fn request_parts_must_be_flat_string_structs() {
    let query = Router::new().with(
        Endpoint::get("nestedQuery", "/x")
            .query::<Nested>()
            .handle(nested_query_handler),
    );
    assert_eq!(
        query.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let headers = Router::new().with(
        Endpoint::get("nestedHeaders", "/x")
            .headers::<Nested>()
            .handle(nested_headers_handler),
    );
    assert_eq!(
        headers.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let path = Router::new().with(
        Endpoint::get("nestedPath", "/x")
            .path::<Nested>()
            .handle(nested_path_handler),
    );
    assert_eq!(
        path.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );
}

#[test]
fn bodyless_methods_cannot_have_a_payload() {
    let get = Router::new().with(
        Endpoint::get("getPayload", "/x")
            .payload(Payload::json::<CreateUser>())
            .handle(payload_handler),
    );
    assert_eq!(
        get.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );

    let head = Router::new().with(
        Endpoint::head("headPayload", "/x")
            .payload(Payload::json::<CreateUser>())
            .handle(payload_handler),
    );
    assert_eq!(
        head.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );

    let options = Router::new().with(
        Endpoint::options("optionsPayload", "/x")
            .payload(Payload::json::<CreateUser>())
            .handle(payload_handler),
    );
    assert_eq!(
        options.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );
}

#[test]
fn statuses_cannot_repeat() {
    let router = Router::new().with(
        Endpoint::get("duplicateStatus", "/x")
            .responses((Response::ok::<User>(), Response::ok::<Other>()))
            .handle(mixed_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateStatus
    );
}

async fn response_and_error_handler(
    _req: Request<Input<()>>,
) -> Result<Responses<(User,)>, Errors<(Other,)>> {
    todo!("the status is declared twice; this handler never runs")
}

#[test]
fn a_status_cannot_repeat_across_responses_and_errors() {
    let router = Router::new().with(
        Endpoint::get("sharedStatus", "/x")
            .responses((Response::ok::<User>(),))
            .errors((Response::ok::<Other>(),))
            .handle(response_and_error_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateStatus
    );
}

#[test]
fn body_types_cannot_repeat() {
    let router = Router::new().with(
        Endpoint::get("duplicateBody", "/x")
            .responses((Response::ok::<User>(), Response::created::<User>()))
            .handle(user_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateBody
    );
}

#[test]
fn routes_cannot_repeat() {
    let router = Router::new()
        .with(Endpoint::get("first", "/x").handle(unit))
        .with(Endpoint::get("second", "/x").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateRoute
    );
}

#[test]
fn identifiers_cannot_repeat() {
    let router = Router::new()
        .with(Endpoint::get("same", "/x").handle(unit))
        .with(Endpoint::post("same", "/y").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateIdentifier
    );
}

#[test]
fn merged_routers_are_validated_together() {
    let first = Router::new().with(Endpoint::get("same", "/a").handle(unit));
    let second = Router::new().with(Endpoint::post("same", "/b").handle(unit));
    let error = first.merge(second).validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::DuplicateIdentifier);
}

#[test]
fn a_valid_router_passes() {
    let router = Router::new()
        .with(
            Endpoint::get("getUser", "/users/:id")
                .path::<UserPath>()
                .handle(path_handler),
        )
        .with(
            Endpoint::get("listUsers", "/users")
                .query::<PlainQuery>()
                .handle(query_handler),
        )
        .with(
            Endpoint::post("createUser", "/users")
                .payload(Payload::json::<CreateUser>())
                .handle(payload_handler),
        );
    router.validate().unwrap();
}

#[allow(dead_code)]
fn assert_error_is_std_error(error: impl std::error::Error) {
    let _ = error.to_string();
}

#[allow(dead_code)]
fn uses_errors(_: Errors<()>) {}

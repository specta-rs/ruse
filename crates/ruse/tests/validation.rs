//! One test per rule in `PLAN.md`'s "Validation" section.

#![allow(dead_code)] // fields exist for their `specta` shape, not to be read

use ruse::{
    Endpoint, Errors, Headers, Json, Path, Query, Request, Responses, Result, Router,
    ValidationErrorKind, response,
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

async fn unit(_req: Request<()>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn path_handler(_req: Request<Path<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn other_path_handler(_req: Request<Path<OtherPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn renamed_path_handler(_req: Request<Path<RenamedPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn query_handler(_req: Request<Query<PlainQuery>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_query_handler(_req: Request<Query<Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_headers_handler(_req: Request<Headers<Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_path_handler(_req: Request<Path<Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

type CreateUserIn = Json<CreateUser>;

async fn payload_handler(_req: Request<CreateUserIn>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn user_handler(
    _req: Request<()>,
) -> Result<Responses<(response::Ok<User>, response::Created<User>)>> {
    todo!("the body type is declared twice; this handler never runs")
}

async fn mixed_handler(
    _req: Request<()>,
) -> Result<Responses<(response::Ok<User>, response::Ok<Other>)>> {
    todo!("the status is declared twice; this handler never runs")
}

#[test]
fn path_params_must_match_the_path_type_both_ways() {
    let extra_param = Router::new().with(
        Endpoint::<Path<OtherPath>>::get("badParam", "/users/:id").handle(other_path_handler),
    );
    let error = extra_param.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PathParams);

    let missing_param = Router::new()
        .with(Endpoint::<Path<UserPath>>::get("missingParam", "/users").handle(path_handler));
    let error = missing_param.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PathParams);
}

#[test]
fn path_params_use_serde_renames() {
    let router = Router::new().with(
        Endpoint::<Path<RenamedPath>>::get("renamedPath", "/users/:user-id")
            .handle(renamed_path_handler),
    );
    router.validate().unwrap();
}

/// A declared part is declared even when its type is `()`, so it fails like
/// any other non-struct part instead of silently disappearing.
#[test]
fn unit_parts_are_declared_and_rejected() {
    let path = Router::new().with(
        Endpoint::<Path<()>>::get("unitPath", "/x").handle(|_req| async { Ok(Responses::empty()) }),
    );
    assert_eq!(
        path.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let query = Router::new().with(
        Endpoint::<Query<()>>::get("unitQuery", "/x")
            .handle(|_req| async { Ok(Responses::empty()) }),
    );
    assert_eq!(
        query.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let endpoint = Endpoint::<Headers<()>>::get("unitHeaders", "/x")
        .handle(|_req| async { Ok(Responses::empty()) });
    assert!(endpoint.input().headers().is_some());
}

#[test]
fn request_parts_must_be_flat_string_structs() {
    let query = Router::new()
        .with(Endpoint::<Query<Nested>>::get("nestedQuery", "/x").handle(nested_query_handler));
    assert_eq!(
        query.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let headers = Router::new().with(
        Endpoint::<Headers<Nested>>::get("nestedHeaders", "/x").handle(nested_headers_handler),
    );
    assert_eq!(
        headers.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let path = Router::new()
        .with(Endpoint::<Path<Nested>>::get("nestedPath", "/x").handle(nested_path_handler));
    assert_eq!(
        path.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );
}

#[test]
fn bodyless_methods_cannot_have_a_payload() {
    let get = Router::new()
        .with(Endpoint::<CreateUserIn>::get("getPayload", "/x").handle(payload_handler));
    assert_eq!(
        get.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );

    let head = Router::new()
        .with(Endpoint::<CreateUserIn>::head("headPayload", "/x").handle(payload_handler));
    assert_eq!(
        head.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );

    let options = Router::new()
        .with(Endpoint::<CreateUserIn>::options("optionsPayload", "/x").handle(payload_handler));
    assert_eq!(
        options.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );
}

#[test]
fn statuses_cannot_repeat() {
    let router = Router::new().with(
        Endpoint::<(), (response::Ok<User>, response::Ok<Other>)>::get("duplicateStatus", "/x")
            .handle(mixed_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateStatus
    );
}

async fn response_and_error_handler(
    _req: Request<()>,
) -> Result<Responses<(response::Ok<User>,)>, Errors<(response::Ok<Other>,)>> {
    todo!("the status is declared twice; this handler never runs")
}

#[test]
fn a_status_cannot_repeat_across_responses_and_errors() {
    let router = Router::new().with(
        Endpoint::<(), (response::Ok<User>,), (response::Ok<Other>,)>::get("sharedStatus", "/x")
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
        Endpoint::<(), (response::Ok<User>, response::Created<User>)>::get("duplicateBody", "/x")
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
        .with(Endpoint::<()>::get("first", "/x").handle(unit))
        .with(Endpoint::<()>::get("second", "/x").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateRoute
    );
}

#[test]
fn identifiers_cannot_repeat() {
    let router = Router::new()
        .with(Endpoint::<()>::get("same", "/x").handle(unit))
        .with(Endpoint::<()>::post("same", "/y").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateIdentifier
    );
}

#[test]
fn merged_routers_are_validated_together() {
    let first = Router::new().with(Endpoint::<()>::get("same", "/a").handle(unit));
    let second = Router::new().with(Endpoint::<()>::post("same", "/b").handle(unit));
    let error = first.merge(second).validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::DuplicateIdentifier);
}

#[test]
fn a_valid_router_passes() {
    let router = Router::new()
        .with(Endpoint::<Path<UserPath>>::get("getUser", "/users/:id").handle(path_handler))
        .with(Endpoint::<Query<PlainQuery>>::get("listUsers", "/users").handle(query_handler))
        .with(Endpoint::<CreateUserIn>::post("createUser", "/users").handle(payload_handler));
    router.validate().unwrap();
}

#[allow(dead_code)]
fn assert_error_is_std_error(error: impl std::error::Error) {
    let _ = error.to_string();
}

#[allow(dead_code)]
fn uses_errors(_: Errors<()>) {}

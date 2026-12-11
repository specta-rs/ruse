//! A `on_decode_error` replacement is a declared error, not a special case.

use ruse::{
    DecodeError, Endpoint, HttpStatus, Json, ReplyOf, RequestOf, Responses, Router, StatusCode,
    response,
};
use ruse_typescript::{Config, Error, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Deserialize, Serialize, Type)]
struct Payload {
    name: String,
}

#[derive(Debug, Deserialize, Serialize, Type)]
struct ValidationError {
    message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

impl From<DecodeError> for ValidationError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

/// A replacement that the endpoint declares.
type DeclaredApi = Endpoint<Json<Payload>, response::Ok<()>, response::Of<ValidationError>>;

/// A replacement that the endpoint doesn't declare, which is invalid.
type UndeclaredApi = Endpoint<Json<Payload>, response::Ok<()>>;

async fn declared(_: RequestOf<DeclaredApi>) -> ReplyOf<DeclaredApi> {
    Ok(Responses::new(()))
}

async fn undeclared(_: RequestOf<UndeclaredApi>) -> ReplyOf<UndeclaredApi> {
    Ok(Responses::new(()))
}

#[test]
fn a_declared_replacement_is_an_ordinary_error() {
    let router = Router::new().with(
        DeclaredApi::post("create", "/items")
            .on_decode_error::<ValidationError>()
            .handle(declared),
    );
    let source = generate(&router, Config::default()).expect("the router is valid");

    // The `422` comes from the declared error, so it decodes as its type and
    // the default `400` case is unreachable.
    assert!(source.contains("case 422:"), "{source}");
    assert!(
        source.contains("error: (await __response.json()) as ValidationError,"),
        "{source}"
    );
    assert!(!source.contains("case 400:"), "{source}");
}

#[test]
fn an_undeclared_replacement_is_rejected() {
    let router = Router::new().with(
        UndeclaredApi::post("create", "/items")
            .on_decode_error::<ValidationError>()
            .handle(undeclared),
    );
    match generate(&router, Config::default()) {
        Err(Error::Validation(error)) => assert_eq!(
            error.kind(),
            ruse::ValidationErrorKind::UndeclaredDecodeError
        ),
        other => panic!("expected a validation error, got {other:?}"),
    }
}

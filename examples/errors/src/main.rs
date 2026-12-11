//! Predefined errors, bodyless errors and decode error replacement.
//!
//! Run it and open <http://localhost:3000/docs>. Every endpoint answers a
//! malformed request with the same `422 ValidationError`, and the 404 has no
//! body at all.

use ruse::{
    DecodeError, DecodeLocation, Endpoint, Errors, HttpStatus, Json, Path, ReplyOf, RequestOf,
    Response, Responses, Router, StatusCode, errors, response,
};
use ruse_openapi::OpenAPI;
use serde::{Deserialize, Serialize};
use specta::Type;

// ---------------------------------------------------------------------------
// Errors
//
// `ruse::errors` has the common statuses as Effect-style tagged bodies:
//
//   NotFound        -> 404 {"_tag":"NotFound"}
//   Unauthorized    -> 401 {"_tag":"Unauthorized"}
//   Conflict        -> 409 {"_tag":"Conflict"}
//
// They are bodies, used with `response::Of<errors::NotFound>`. The aliases in
// `ruse::response` with the same names only name a status.
//
// `errors::NotFound::no_content()` declares the error without a body: the
// response is just `404`, with no body and no content type.
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Debug, Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Debug, Deserialize, Type)]
struct CreateUser {
    name: String,
}

/// The replacement for the default `400 DecodeError`.
///
/// Any type that converts from `DecodeError` works. Its `HttpStatus` picks
/// the status, and it is documented in place of the `400`.
#[derive(Debug, Serialize, Type)]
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

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------

type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>, response::Of<errors::NotFound>>;

const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id")
    .errors(errors::NotFound::no_content())
    .annotate(OpenAPI::Summary("Fetch a user by id"))
    .annotate(OpenAPI::Tags(&["users"]));

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    if req.path.id == 0 {
        // The declaration has no body, so the 404 is just the status.
        return Err(Errors::new(errors::NotFound));
    }
    Ok(Responses::new(User {
        id: req.path.id,
        name: "Ferris".into(),
    }))
}

/// A typed `422` here is the same type the router replaces decode failures
/// with, so validation allows both and the document has one `422`.
type CreateUserApi =
    Endpoint<Json<CreateUser>, response::Created<User>, response::Of<ValidationError>>;

const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users")
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Tags(&["users"]));

async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
    if req.payload.name.is_empty() {
        return Err(Errors::new(ValidationError {
            message: "name is required".into(),
            location: DecodeLocation::Body,
        }));
    }
    Ok(Responses::new(User {
        id: 1,
        name: req.payload.name,
    }))
}

/// This endpoint declares its own replacement, which wins over the router
/// default. Only the status and body differ; the decision is still the same.
#[derive(Debug, Serialize, Type)]
struct DecodeFailure {
    reason: String,
}

impl HttpStatus for DecodeFailure {
    const STATUS: StatusCode = StatusCode::BAD_REQUEST;
}

impl From<DecodeError> for DecodeFailure {
    fn from(error: DecodeError) -> Self {
        Self {
            reason: error.to_string(),
        }
    }
}

type DeleteUserApi = Endpoint<Path<UserPath>, response::Ok<()>, ()>;

const DELETE_USER: DeleteUserApi = Endpoint::delete("deleteUser", "/users/:id")
    .on_decode_error::<DecodeFailure>()
    .responses(Response::new().no_content());

async fn delete_user(_req: RequestOf<DeleteUserApi>) -> ReplyOf<DeleteUserApi> {
    Ok(Responses::new(()))
}

#[tokio::main]
async fn main() {
    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(CREATE_USER.handle(create_user))
        .with(DELETE_USER.handle(delete_user))
        // Applies to every endpoint without its own replacement, including
        // the ones added above.
        .on_decode_error::<ValidationError>();

    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Errors", "0.1.0")).unwrap();
    let router = router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));

    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
}

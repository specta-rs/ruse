//! Predefined errors, bodyless errors and decode error replacement.
//!
//! Run it and open <http://localhost:3000/docs>. Every API endpoint answers a
//! malformed request with the same `422 ValidationError`, the 404 has no
//! body at all, and a panicking handler answers with a declared
//! `500 InternalServerError`.

// Each endpoint's type is written once, on its const, rather than named by an
// alias. Clippy counts those as complex types.
#![allow(clippy::type_complexity)]

use ruse::{
    CatchPanic, CatchPanicLayer, DecodeError, DecodeLocation, Endpoint, ErasedEndpoint, Errors,
    HttpStatus, Input, Json, Response, Responses, Router, StatusCode, With, errors, response,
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

#[derive(Debug, Deserialize, Serialize, Type)]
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

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------

// The router's `on_decode_error` replacement is declared here too, so a
// client recognises the `422` as an ordinary declared error.
const GET_USER: Endpoint<
    Input<UserPath>,
    response::Ok<User>,
    (
        response::Of<errors::NotFound>,
        response::Of<ValidationError>,
    ),
> = Endpoint::get("getUser", "/users/:id")
    .errors((errors::NotFound::no_content(), Response::new()))
    .annotate(OpenAPI::Summary("Fetch a user by id"))
    .annotate(OpenAPI::Tags(&["users"]));

fn get_user() -> ErasedEndpoint {
    GET_USER.handle(|req| async move {
        if req.path.id == 0 {
            // The declaration has no body, so the 404 is just the status.
            return Err(Errors::new(errors::NotFound));
        }
        Ok(Responses::new(User {
            id: req.path.id,
            name: "Ferris".into(),
        }))
    })
}

/// A typed `422` here is the same type the router replaces decode failures
/// with, so validation allows both and the document has one `422`.
const CREATE_USER: Endpoint<
    Input<(), (), (), Json<CreateUser>>,
    response::Created<User>,
    response::Of<ValidationError>,
> = Endpoint::post("createUser", "/users")
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Tags(&["users"]));

fn create_user() -> ErasedEndpoint {
    CREATE_USER.handle(|req| async move {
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
    })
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

const DELETE_USER: Endpoint<Input<UserPath>, response::Ok<()>, response::Of<DecodeFailure>> =
    Endpoint::delete("deleteUser", "/users/:id")
        .on_decode_error::<DecodeFailure>()
        .responses(Response::new().no_content())
        .errors(Response::new());

fn delete_user() -> ErasedEndpoint {
    DELETE_USER.handle(|_req| async { Ok(Responses::new(())) })
}

// ---------------------------------------------------------------------------
// Panics
//
// Every router answers a panicking handler with an empty `500` that no
// endpoint declares. `CatchPanic` declares it instead: the error joins the
// endpoint's errors, so the document lists it and the Rust client decodes
// it. It catches panics in the middleware after it and in the handler, so
// list it first; in an `ApiDef`, it covers every endpoint.
// ---------------------------------------------------------------------------

const AVATAR: Endpoint<
    Input<UserPath>,
    response::Ok<String>,
    // The router's decode error replacement, as on the other endpoints.
    response::Of<ValidationError>,
    With<(), (CatchPanic,)>,
> = Endpoint::get("getAvatar", "/users/:id/avatar");

fn get_avatar() -> ErasedEndpoint {
    // `CatchPanicLayer::new(|panicked| ..)` builds any other error type.
    AVATAR.handle_with((CatchPanicLayer::default(),), |req| async move {
        // A bug: only user 0 has an avatar, and indexing panics for others.
        let avatars = ["ferris.png"];
        let index = usize::try_from(req.path.id).unwrap_or(usize::MAX);
        Ok(Responses::new(avatars[index].to_owned()))
    })
}

/// Builds the router the example serves.
fn build() -> Router {
    let api = Router::new()
        .with(get_user())
        .with(create_user())
        .with(delete_user())
        .with(get_avatar())
        // Applies to every endpoint without its own replacement, including
        // the ones added above. Each of them declares the `422`.
        .on_decode_error::<ValidationError>();

    let spec = ruse_openapi::generate(&api, ruse_openapi::Info::new("Errors", "0.1.0")).unwrap();
    // The documentation endpoints are merged in a router of their own, so
    // they aren't under the replacement's scope and don't declare it.
    Router::new()
        .merge(api)
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"))
}

#[tokio::main]
async fn main() {
    ruse_hyper::serve("0.0.0.0:3000", build()).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_router_is_valid() {
        // Building the document validates the API router, and this checks the
        // merged one the example serves.
        build().validate().expect("the router is valid");
    }

    #[tokio::test]
    async fn a_panicking_handler_answers_with_the_declared_error() {
        use ruse::client::{Args, ClientError};

        let client = ruse::test::client(build());
        let args = Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload);
        let Err(ClientError::Declared(error)) = AVATAR.call(&client, args).await else {
            panic!("expected a declared error");
        };
        assert!(error.is::<errors::InternalServerError, _>());
    }
}

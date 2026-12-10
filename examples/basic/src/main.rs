//! A basic Ruse application.
//!
//! This file is the design reference for the MVP in `PLAN.md`: every MVP
//! feature appears here at least once. It's a sketch of the target API, so it
//! won't compile until the plan is implemented.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use ruse::{
    Body, Endpoint, ErasedEndpoint, Errors, Input, Payload, Request, Response, Responses, Result,
    Router, StatusCode, WithHeaders,
};
use ruse_openapi::openapi;
use serde::{Deserialize, Serialize};
use specta::Type;

// ---------------------------------------------------------------------------
// Types
//
// Path, query and header types are decoded from strings. `Option<T>` makes a
// key optional and `Vec<T>` accepts a repeated key (`?tag=a&tag=b`).
// ---------------------------------------------------------------------------

/// `ruse::Params` provides `const FIELDS: &[&str]`, which is checked against
/// the `:params` in the path at compile time.
#[derive(ruse::Params, Deserialize, Serialize, Type)]
pub struct UserPath {
    id: u32,
}

#[derive(Deserialize, Serialize, Type)]
pub struct ListUsersQuery {
    page: Option<u32>,
    tag: Vec<String>,
}

/// Header names are lowercased before matching.
#[derive(Deserialize, Serialize, Type)]
pub struct CommonHeaders {
    #[serde(rename = "x-request-id")]
    request_id: Option<String>,
}

#[derive(Deserialize, Serialize, Type)]
pub struct CreateUser {
    name: String,
}

// Every type that can be a response or error body derives `Body`. The derive
// gives the type a const ID, used to check union membership at compile time
// (see "Handlers" below).

#[derive(Body, Deserialize, Serialize, Type)]
pub struct User {
    id: u32,
    name: String,
}

#[derive(Body, Deserialize, Serialize, Type)]
pub struct UserPage {
    users: Vec<User>,
    next_page: Option<u32>,
}

/// Typed response headers. A response declared with `.headers::<Location>()`
/// has the body type `WithHeaders<User, Location>`, so the handler can't leave
/// the headers out.
#[derive(Deserialize, Serialize, Type)]
pub struct Location {
    location: String,
}

#[derive(Body, Deserialize, Serialize, Type)]
pub struct Queued {
    job_id: u32,
}

// ---------------------------------------------------------------------------
// Errors
//
// `#[ruse(status = ..)]` sets a body's default status (the derive implements
// `HttpStatus`). An endpoint can override it with a named constructor
// (`Response::unauthorized::<T>()`) or `Response::status::<T>(code)`. A body
// with no status at all is `200` as a response and `500` as an error.
// ---------------------------------------------------------------------------

#[derive(Body, Deserialize, Serialize, Type)]
#[ruse(status = 404)]
pub struct UserNotFound {
    id: u32,
}

#[derive(Body, Deserialize, Serialize, Type)]
#[ruse(status = 422)]
pub struct ValidationError {
    message: String,
}

/// No default status, so endpoints give it one when they declare it.
#[derive(Body, Deserialize, Serialize, Type)]
pub struct Unauthorized;

// ---------------------------------------------------------------------------
// Endpoint definitions
//
// These are pure data and types with no handler code, so a client crate can
// depend on them later.
//
// `Endpoint<In, Out = (), Err = Infallible>`
//   - `Input<Path = (), Query = (), Headers = (), Payload = ()>` collects the
//     request parts;
//   - `Out` and `Err` are tuples of response and error bodies.
//
// The type aliases are one possible answer to the "writing const types" open
// question: the alias is shared by the const and the handler.
// ---------------------------------------------------------------------------

type GetUserIn = Input<UserPath, (), CommonHeaders>;

pub const GET_USER: Endpoint<GetUserIn, (User,), (UserNotFound,)> =
    // The identifier is required and becomes the OpenAPI `operationId`.
    Endpoint::get("getUser", "/users/:id")
        .path::<UserPath>()
        .headers::<CommonHeaders>()
        .responses((Response::ok::<User>().annotate(openapi::Description, "The user"),))
        // 404 comes from `#[ruse(status = 404)]` on `UserNotFound`.
        .errors((Response::of::<UserNotFound>(),))
        .annotate(openapi::Summary, "Fetch a user by id")
        .annotate(openapi::Tags, &["users"]);

type ListUsersIn = Input<(), ListUsersQuery>;

pub const LIST_USERS: Endpoint<ListUsersIn, (UserPage,)> = Endpoint::get("listUsers", "/users")
    .query::<ListUsersQuery>()
    .responses((Response::ok::<UserPage>(),))
    // The error type defaults to `Infallible`, so there's no `.errors(..)`.
    .annotate(openapi::Tags, &["users"])
    .annotate(openapi::Deprecated, false);

type CreateUserIn = Input<(), (), (), CreateUser>;

pub const CREATE_USER: Endpoint<
    CreateUserIn,
    (WithHeaders<User, Location>, Queued),
    (ValidationError, Unauthorized),
> = Endpoint::post("createUser", "/users")
    // JSON body. The request needs `Content-Type: application/json`,
    // otherwise it gets `415`.
    .payload(Payload::json::<CreateUser>().annotate(openapi::Description, "The new user"))
    .responses((
        Response::created::<User>().headers::<Location>(),
        // The status is set explicitly here.
        Response::status::<Queued>(StatusCode::ACCEPTED),
    ))
    .errors((
        Response::of::<ValidationError>(), // 422 from `#[ruse(status = 422)]`
        Response::unauthorized::<Unauthorized>(), // 401 set by the endpoint
    ))
    .annotate(openapi::Summary, "Create a user")
    .annotate(
        openapi::Description,
        "Creates the user immediately, or queues it when busy.",
    )
    .annotate(openapi::Tags, &["users"]);

/// With no responses declared, this responds `204 No Content`.
pub const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id")
    .path::<UserPath>()
    .annotate(openapi::Exclude, true); // routed, but left out of the spec

// Each of these is a compile error (covered by `trybuild` tests):
//
//   Endpoint::get("bad", "/users/:id").path::<ListUsersQuery>()
//       -> the path has `:id` but `ListUsersQuery` has no `id` field
//   Endpoint::get("bad", "/users").payload(Payload::json::<CreateUser>())
//       -> GET, HEAD and OPTIONS can't have a JSON body
//   .responses((Response::ok::<User>(), Response::ok::<UserPage>()))
//       -> status 200 is declared twice
//   .responses((Response::ok::<User>(), Response::created::<User>()))
//       -> `User` is declared twice, so `user.into()` would be ambiguous

// ---------------------------------------------------------------------------
// Handlers
//
// `async fn(Request<In>) -> Result<Responses<Out>, Errors<Err>>`
// The endpoint fixes the handler's types: a mismatch is a compile error.
// `ruse::Result<T, E = Errors<()>>` is std's `Result` where `E` defaults
// to "no errors".
//
// `Responses<(..)>` and `Errors<(..)>` are unions over the declared tuple.
// Any `Body` converts into them with `.into()` or `?`. If the type isn't
// in the tuple, `cargo build` fails with "this error type is not declared on
// the endpoint" (`cargo check` doesn't catch it). For example:
//
//   Err(Unauthorized.into())   // in `get_user`: build error, not declared
// ---------------------------------------------------------------------------

async fn get_user(req: Request<GetUserIn>) -> Result<Responses<(User,)>, Errors<(UserNotFound,)>> {
    // Path and headers arrive decoded. Invalid input never reaches the
    // handler; it gets a documented `400 DecodeError` instead.
    let id = req.path.id;
    let _request_id: Option<&str> = req.headers.request_id.as_deref();

    // `?` converts the `UserNotFound` into `Errors<(UserNotFound,)>`.
    let user = find_user(id)?;

    // `.into()` picks the union member by type.
    Ok(user.into())
}

fn find_user(id: u32) -> Result<User, UserNotFound> {
    match id {
        0 => Err(UserNotFound { id }),
        _ => Ok(User { id, name: "Ferris".into() }),
    }
}

async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(UserPage,)>> {
    let page = req.query.page.unwrap_or(0);
    let _tags: &[String] = &req.query.tag;

    Ok(UserPage {
        users: vec![],
        next_page: Some(page + 1),
    }
    .into())
}

async fn delete_user(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// ---------------------------------------------------------------------------
// Inline definitions
//
// An endpoint can also be defined and handled in one expression. `.handle()`
// returns an `ErasedEndpoint`, which is what `Router::with` accepts. A handler
// can serve any endpoint whose types match, so this reuses `get_user`.
// ---------------------------------------------------------------------------

fn inline_endpoint() -> ErasedEndpoint {
    Endpoint::get("getUserInline", "/inline/users/:id")
        .path::<UserPath>()
        .headers::<CommonHeaders>()
        .responses((Response::ok::<User>(),))
        .errors((Response::of::<UserNotFound>(),))
        .handle(get_user)
}

#[tokio::main]
async fn main() {
    // `.handle()` also accepts closures. In the MVP that's how handlers share
    // state (`State<T>` comes in PLAN-NEXT).
    let next_id = Arc::new(AtomicU32::new(1));

    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
        .with(DELETE_USER.handle(delete_user))
        .with(CREATE_USER.handle(move |req: Request<CreateUserIn>| {
            let next_id = next_id.clone();
            async move {
                if req.payload.name.is_empty() {
                    return Err(ValidationError {
                        message: "name is required".into(),
                    }
                    .into());
                }

                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let user = User {
                    id,
                    name: req.payload.name,
                };
                let location = Location {
                    location: format!("/users/{id}"),
                };
                Ok(WithHeaders(user, location).into())
            }
        }))
        .with(inline_endpoint());

    // The spec is generated from the router: every route, parameter, status,
    // header and schema comes from the definitions above.
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"));
    let router = router.with(ruse_openapi::json_endpoint("/openapi.json", spec));

    // `serve` validates the router first (duplicate routes or identifiers are
    // an error) and then serves it.
    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
    // All of the following should be valid too:
    // ruse_hyper::serve((Ipv4Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((Ipv6Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((IpAddr::from(Ipv4Addr::LOCALHOST), 3000), router).await.unwrap();
    // ruse_hyper::serve(
    //     tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap(),
    //     router,
    // ).await.unwrap();
}
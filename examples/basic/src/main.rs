//! A basic Ruse application.
//!
//! This is the reference for the MVP syntax in `PLAN.md`: every MVP feature
//! appears here at least once. It compiles once the MVP is implemented.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use ruse::{
    Declared, Endpoint, ErasedEndpoint, Errors, HttpStatus, Input, Payload, Request, Response,
    Responses, Result, Router, StatusCode, WithHeaders,
};
use ruse_openapi::OpenAPI;
use serde::{Deserialize, Serialize};
use specta::Type;

// ---------------------------------------------------------------------------
// Request types
//
// Path, query and header types are flat structs decoded from strings.
// `Option<T>` makes a field optional, and in a query `Vec<T>` accepts a
// repeated key (`?tag=a&tag=b`).
// ---------------------------------------------------------------------------

#[derive(Deserialize, Type)]
pub struct UserPath {
    id: u32,
}

#[derive(Deserialize, Type)]
pub struct ListUsersQuery {
    page: Option<u32>,
    tag: Vec<String>,
}

/// Header names are matched lowercase.
#[derive(Deserialize, Type)]
pub struct CommonHeaders {
    #[serde(rename = "x-request-id")]
    request_id: Option<String>,
}

#[derive(Deserialize, Type)]
pub struct CreateUser {
    name: String,
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Serialize, Type)]
pub struct User {
    id: u32,
    name: String,
}

#[derive(Serialize, Type)]
pub struct UserPage {
    users: Vec<User>,
    next_page: Option<u32>,
}

#[derive(Serialize, Type)]
pub struct Queued {
    job_id: u32,
}

/// Typed response headers. `.headers::<Location>()` makes the response's body
/// type `WithHeaders<User, Location>`, so the handler has to supply them.
#[derive(Serialize, Type)]
pub struct Location {
    location: String,
}

// ---------------------------------------------------------------------------
// Error types
//
// `HttpStatus` gives a type its default status, which `Response::of::<T>()`
// uses. An endpoint can set the status itself with a named constructor or
// `Response::status::<T>(code)`.
// ---------------------------------------------------------------------------

#[derive(Serialize, Type)]
pub struct UserNotFound {
    id: u32,
}

impl HttpStatus for UserNotFound {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

#[derive(Serialize, Type)]
pub struct ValidationError {
    message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

/// No `HttpStatus` impl: the endpoint sets the status when it declares it.
#[derive(Serialize, Type)]
pub struct Unauthorized;

// ---------------------------------------------------------------------------
// Endpoint definitions
//
// `Endpoint<In, Out = (), Err = ()>`:
//   - `In` is `Input<Path = (), Query = (), Headers = (), Payload = ()>`;
//   - `Out` and `Err` are tuples of body types.
// Each endpoint's input has a type alias, shared by the const and the handler.
// ---------------------------------------------------------------------------

type GetUserIn = Input<UserPath, (), CommonHeaders>;

pub const GET_USER: Endpoint<GetUserIn, (User,), (UserNotFound,)> =
    // The identifier becomes the OpenAPI `operationId`.
    Endpoint::get("getUser", "/users/:id")
            .path::<UserPath>()
            .headers::<CommonHeaders>()
            .responses((Response::ok::<User>().annotate(OpenAPI::Description("The user")),))
            .errors((Response::of::<UserNotFound>(),)) // 404 from `HttpStatus`
            .annotate(OpenAPI::Summary("Fetch a user by id"))
            .annotate(OpenAPI::Tags(&["users"]));

type ListUsersIn = Input<(), ListUsersQuery>;

/// A GET's input goes in `.query::<Q>()`. `.payload(..)` isn't allowed on
/// GET, HEAD or OPTIONS.
pub const LIST_USERS: Endpoint<ListUsersIn, (UserPage,)> = Endpoint::get("listUsers", "/users")
    .query::<ListUsersQuery>()
    .responses((Response::ok::<UserPage>(),))
    .annotate(OpenAPI::Tags(&["users"]))
    .annotate(OpenAPI::Deprecated(false));

type CreateUserIn = Input<(), (), (), CreateUser>;

pub const CREATE_USER: Endpoint<
    CreateUserIn,
    (WithHeaders<User, Location>, Queued),
    (ValidationError, Unauthorized),
> = Endpoint::post("createUser", "/users")
    // JSON body. The request needs `Content-Type: application/json`,
    // otherwise it gets a 415.
    .payload(Payload::json::<CreateUser>().annotate(OpenAPI::Description("The new user")))
    .responses((
        Response::created::<User>().headers::<Location>(),
        Response::status::<Queued>(StatusCode::ACCEPTED),
    ))
    .errors((
        Response::of::<ValidationError>(),        // 422 from `HttpStatus`
        Response::unauthorized::<Unauthorized>(), // 401 set by the endpoint
    ))
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Description(
        "Creates the user immediately, or queues it when busy.",
    ))
    .annotate(OpenAPI::Tags(&["users"]));

/// No responses declared, so this responds `204 No Content`.
pub const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id")
    .path::<UserPath>()
    .annotate(OpenAPI::Exclude(true)); // routed, but left out of the spec

// Router validation (in `serve`, `generate` and `Router::validate()`) rejects:
//
//   Endpoint::get("bad", "/users/:id").path::<ListUsersQuery>()
//       -> `:id` doesn't match the fields of `ListUsersQuery`
//   Endpoint::get("bad", "/users").payload(Payload::json::<CreateUser>())
//       -> GET can't take a payload
//   .responses((Response::ok::<User>(), Response::ok::<UserPage>()))
//       -> status 200 declared twice
//   .responses((Response::ok::<User>(), Response::created::<User>()))
//       -> `User` declared twice
//   two endpoints with the same identifier, or the same method and path

// ---------------------------------------------------------------------------
// Handlers
//
// `async fn(Request<In>) -> Result<Responses<Out>, Errors<Err>>`
//
// `Responses::new` and `Errors::new` only accept types declared on the
// endpoint, and `.declared()` converts an error so `?` works. Anything else
// fails `cargo check`, for example:
//
//   Err(Errors::new(Unauthorized))    // in `get_user`: not declared
//   Ok(Responses::new(user))          // if `User` were declared twice
//
// `ruse::Result<T, E = Errors<()>>` lets handlers with no errors leave out
// `E`.
// ---------------------------------------------------------------------------

async fn get_user(req: Request<GetUserIn>) -> Result<Responses<(User,)>, Errors<(UserNotFound,)>> {
    // Inputs arrive decoded. Invalid input never reaches the handler; it gets
    // a 400 `DecodeError` instead.
    let _request_id: Option<&str> = req.headers.request_id.as_deref();

    let user = find_user(req.path.id).declared()?;
    Ok(Responses::new(user))
}

fn find_user(id: u32) -> std::result::Result<User, UserNotFound> {
    match id {
        0 => Err(UserNotFound { id }),
        _ => Ok(User {
            id,
            name: "Ferris".into(),
        }),
    }
}

async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(UserPage,)>> {
    let page = req.query.page.unwrap_or(0);
    let _tags: &[String] = &req.query.tag;

    Ok(Responses::new(UserPage {
        users: vec![],
        next_page: Some(page + 1),
    }))
}

async fn delete_user(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// ---------------------------------------------------------------------------
// Inline definition
//
// An endpoint can also be defined and handled in one expression. `.handle()`
// returns an `ErasedEndpoint`, which is what `Router::with` takes. A handler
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
    // Closures are how handlers share state.
    let next_id = Arc::new(AtomicU32::new(1));

    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
        .with(DELETE_USER.handle(delete_user))
        .with(CREATE_USER.handle(move |req: Request<CreateUserIn>| {
            let next_id = next_id.clone();
            async move {
                if req.payload.name.is_empty() {
                    return Err(Errors::new(ValidationError {
                        message: "name is required".into(),
                    }));
                }

                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let user = User {
                    id,
                    name: req.payload.name,
                };
                let location = Location {
                    location: format!("/users/{id}"),
                };
                Ok(Responses::new(WithHeaders(user, location)))
            }
        }))
        .with(inline_endpoint());

    // Validates the router and generates the spec from the definitions above.
    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0")).unwrap();
    // Scalar serves the interactive docs at `/docs`, reading the spec from
    // `/openapi.json`.
    let router = router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));

    // `serve` validates the router too, then serves it.
    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
    // These all work too:
    // ruse_hyper::serve((Ipv4Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((Ipv6Addr::LOCALHOST, 3000), router).await.unwrap();
    // ruse_hyper::serve((IpAddr::from(Ipv4Addr::LOCALHOST), 3000), router).await.unwrap();
    // ruse_hyper::serve(
    //     tokio::net::TcpListener::bind("0.0.0.0:3000").await.unwrap(),
    //     router,
    // ).await.unwrap();
}

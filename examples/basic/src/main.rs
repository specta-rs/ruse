//! A basic Ruse application.
//!
//! The reference for the core syntax: endpoints, request parts, typed
//! responses and errors, handlers, the router and `OpenAPI`. Groups,
//! middleware and the other features have their own examples.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use ruse::{
    Declared, Endpoint, ErasedEndpoint, Errors, Headers, HttpStatus, Json, Path, Payload, Query,
    Reply, ReplyOf, Request, RequestOf, Response, Responses, Router, StatusCode, WithHeaders,
    response,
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

/// Typed response headers. `response::Created<User, Location>` takes a
/// `WithHeaders<User, Location>`, so the handler has to supply them.
#[derive(Serialize, Type)]
pub struct Location {
    location: String,
}

// ---------------------------------------------------------------------------
// Error types
//
// `HttpStatus` gives a type its default status, which `response::Of<T>`
// uses. An endpoint can set the status itself with one of the other
// `response::*` aliases, or with `Response<status::Code<N>, T>`.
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
// The endpoint's type declares everything:
//
//   `Endpoint<In = (), Out = (), Err = ()>`
//   - `In` lists the request parts the endpoint has, in any order:
//     `Path<T>`, `Query<T>`, `Headers<T>` and a payload such as `Json<T>`.
//     One part stands alone; several go in a tuple.
//   - `Out` and `Err` are response declarations,
//     `Response<Status, Body, Headers = NoHeaders>`: one alone, or several
//     in a tuple. The aliases in `ruse::response` name the common statuses,
//     so `response::Created<User, Location>` is
//     `Response<status::Code<201>, User, Location>`.
//
// Builder methods only attach metadata. A type alias per endpoint is shared
// by the const and its handler. `.handle()` checks the handler against the
// endpoint's types; it never infers them from the handler.
// ---------------------------------------------------------------------------

type GetUserApi = Endpoint<
    (Path<UserPath>, Headers<CommonHeaders>),
    response::Ok<User>,
    response::Of<UserNotFound>,
>;

pub const GET_USER: GetUserApi =
    // The identifier becomes the OpenAPI `operationId`.
    Endpoint::get("getUser", "/users/:id")
        // One value per declared response, in order. Each one's type comes from
        // the endpoint, so a response without annotations is `Response::new()`.
        .responses(Response::new().annotate(OpenAPI::Description("The user")))
        .annotate(OpenAPI::Summary("Fetch a user by id"))
        .annotate(OpenAPI::Tags(&["users"]));

/// A GET's input goes in the query. A payload isn't allowed on GET, HEAD or
/// OPTIONS.
pub const LIST_USERS: Endpoint<Query<ListUsersQuery>, response::Ok<UserPage>> =
    Endpoint::get("listUsers", "/users")
        .annotate(OpenAPI::Tags(&["users"]))
        .annotate(OpenAPI::Deprecated(false));

type CreateUserApi = Endpoint<
    // JSON body. The request needs `Content-Type: application/json`,
    // otherwise it gets a 415.
    Json<CreateUser>,
    (
        // Typed headers: the handler supplies `WithHeaders(user, location)`.
        response::Created<User, Location>,
        response::Accepted<Queued>,
    ),
    (
        response::Of<ValidationError>,        // 422 from `HttpStatus`
        response::Unauthorized<Unauthorized>, // 401 set by the endpoint
    ),
>;

pub const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users")
    // `Payload::new()` takes its type from the endpoint's input.
    .payload(Payload::new().annotate(OpenAPI::Description("The new user")))
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Description(
        "Creates the user immediately, or queues it when busy.",
    ))
    .annotate(OpenAPI::Tags(&["users"]));

/// No responses declared, so this responds `204 No Content`.
pub const DELETE_USER: Endpoint<Path<UserPath>> =
    Endpoint::delete("deleteUser", "/users/:id").annotate(OpenAPI::Exclude(true)); // routed, but left out of the spec

// Router validation (in `serve`, `generate` and `Router::validate()`) rejects:
//
//   Endpoint<Path<ListUsersQuery>> at "/users/:id"
//       -> `:id` doesn't match the fields of `ListUsersQuery`
//   a GET with `Json<CreateUser>`
//       -> GET can't take a payload
//   (response::Ok<User>, response::Ok<UserPage>)
//       -> status 200 declared twice
//   (response::Ok<User>, response::Created<User>)
//       -> `User` declared twice
//   two endpoints with the same identifier, or the same method and path

// ---------------------------------------------------------------------------
// Handlers
//
// `async fn(Request<In>) -> Reply<Out, Err>`, where
// `Reply<Out, Err> = Result<Responses<Out>, Errors<Err>>`. `RequestOf<E>`
// and `ReplyOf<E>` read the types off an endpoint alias.
//
// `Responses::new` and `Errors::new` only accept values a declaration takes,
// and `.declared()` converts an error so `?` works. Anything else fails
// `cargo check`, for example:
//
//   Err(Errors::new(Unauthorized))    // in `get_user`: not declared
//   Ok(Responses::new(user))          // if `User` were declared twice
// ---------------------------------------------------------------------------

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    // Inputs arrive decoded. Invalid input never reaches the handler; it gets
    // a 400 `DecodeError` instead.
    let _request_id: Option<&str> = req.headers.request_id.as_deref();

    let user = find_user(req.path.id).declared()?;
    Ok(Responses::new(user))
}

fn find_user(id: u32) -> Result<User, UserNotFound> {
    match id {
        0 => Err(UserNotFound { id }),
        _ => Ok(User {
            id,
            name: "Ferris".into(),
        }),
    }
}

async fn list_users(req: Request<Query<ListUsersQuery>>) -> Reply<response::Ok<UserPage>> {
    let page = req.query.page.unwrap_or(0);
    let _tags: &[String] = &req.query.tag;

    Ok(Responses::new(UserPage {
        users: vec![],
        next_page: Some(page + 1),
    }))
}

async fn delete_user(_req: Request<Path<UserPath>>) -> Reply {
    Ok(Responses::empty())
}

// ---------------------------------------------------------------------------
// Inline definitions
//
// An endpoint can also be defined and handled in one expression. `.handle()`
// returns an `ErasedEndpoint`, which is what `Router::with` takes.
//
// The endpoint's types come from a turbofish here instead of a `const`'s
// type. They are never inferred from the handler, so
// `Endpoint::get(..).handle(get_user)` doesn't compile.
// ---------------------------------------------------------------------------

/// A handler can serve any endpoint whose types match, so this reuses
/// `get_user` through the same alias.
fn inline_endpoint() -> ErasedEndpoint {
    GetUserApi::get("getUserInline", "/inline/users/:id")
        .annotate(OpenAPI::Summary("Fetch a user by id, again"))
        .handle(get_user)
}

/// A closure takes its argument and return types from the endpoint, so it
/// needs no annotations.
fn inline_closure_endpoint() -> ErasedEndpoint {
    Endpoint::<(), response::Ok<UserPage>>::get("listNobody", "/inline/users").handle(
        |_req| async {
            Ok(Responses::new(UserPage {
                users: vec![],
                next_page: None,
            }))
        },
    )
}

#[tokio::main]
async fn main() {
    // Closures are how handlers share state.
    let next_id = Arc::new(AtomicU32::new(1));

    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
        .with(DELETE_USER.handle(delete_user))
        // The const's type supplies the closure's types.
        .with(CREATE_USER.handle(move |req| {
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
        .with(inline_endpoint())
        .with(inline_closure_endpoint());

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

//! The reference application from `examples/basic`, shared by the tests.

#![allow(dead_code, unreachable_pub)] // each test binary uses a different subset

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use ruse::{
    Declared, Endpoint, Errors, HttpStatus, Input, Payload, Request, Response, Responses, Result,
    Router, StatusCode, WithHeaders,
};
use ruse_openapi::OpenAPI;
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
pub struct UserPath {
    pub id: u32,
}

#[derive(Deserialize, Type)]
pub struct ListUsersQuery {
    pub page: Option<u32>,
    pub tag: Vec<String>,
}

#[derive(Deserialize, Type)]
pub struct CommonHeaders {
    #[serde(rename = "x-request-id")]
    pub request_id: Option<String>,
}

#[derive(Deserialize, Type)]
pub struct CreateUser {
    pub name: String,
}

#[derive(Serialize, Type)]
pub struct User {
    pub id: u32,
    pub name: String,
}

#[derive(Serialize, Type)]
pub struct UserPage {
    pub users: Vec<User>,
    pub next_page: Option<u32>,
}

#[derive(Serialize, Type)]
pub struct Queued {
    pub job_id: u32,
}

#[derive(Serialize, Type)]
pub struct Location {
    pub location: String,
}

#[derive(Serialize, Type)]
pub struct UserNotFound {
    pub id: u32,
}

impl HttpStatus for UserNotFound {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

#[derive(Serialize, Type)]
pub struct ValidationError {
    pub message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

#[derive(Serialize, Type)]
pub struct Unauthorized;

pub type GetUserIn = Input<UserPath, (), CommonHeaders>;

pub const GET_USER: Endpoint<GetUserIn, (User,), (UserNotFound,)> =
    Endpoint::get("getUser", "/users/:id")
        .path::<UserPath>()
        .headers::<CommonHeaders>()
        .responses((Response::ok::<User>().annotate(OpenAPI::Description("The user")),))
        .errors((Response::of::<UserNotFound>(),))
        .annotate(OpenAPI::Summary("Fetch a user by id"))
        .annotate(OpenAPI::Tags(&["users"]));

pub type ListUsersIn = Input<(), ListUsersQuery>;

pub const LIST_USERS: Endpoint<ListUsersIn, (UserPage,)> = Endpoint::get("listUsers", "/users")
    .query::<ListUsersQuery>()
    .responses((Response::ok::<UserPage>(),))
    .annotate(OpenAPI::Tags(&["users"]))
    .annotate(OpenAPI::Deprecated(false));

pub type CreateUserIn = Input<(), (), (), CreateUser>;

#[allow(clippy::type_complexity)]
pub const CREATE_USER: Endpoint<
    CreateUserIn,
    (WithHeaders<User, Location>, Queued),
    (ValidationError, Unauthorized),
> = Endpoint::post("createUser", "/users")
    .payload(Payload::json::<CreateUser>().annotate(OpenAPI::Description("The new user")))
    .responses((
        Response::created::<User>().headers::<Location>(),
        Response::status::<Queued>(StatusCode::ACCEPTED),
    ))
    .errors((
        Response::of::<ValidationError>(),
        Response::unauthorized::<Unauthorized>(),
    ))
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Description(
        "Creates the user immediately, or queues it when busy.",
    ))
    .annotate(OpenAPI::Tags(&["users"]));

pub const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id")
    .path::<UserPath>()
    .annotate(OpenAPI::Exclude(true));

pub async fn get_user(
    req: Request<GetUserIn>,
) -> Result<Responses<(User,)>, Errors<(UserNotFound,)>> {
    let _request_id: Option<&str> = req.headers.request_id.as_deref();

    let user = find_user(req.path.id).declared()?;
    Ok(Responses::new(user))
}

pub fn find_user(id: u32) -> std::result::Result<User, UserNotFound> {
    match id {
        0 => Err(UserNotFound { id }),
        _ => Ok(User {
            id,
            name: "Ferris".into(),
        }),
    }
}

#[allow(clippy::no_effect_underscore_binding)]
pub async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(UserPage,)>> {
    let page = req.query.page.unwrap_or(0);
    let _tags: &[String] = &req.query.tag;

    Ok(Responses::new(UserPage {
        users: Vec::new(),
        next_page: Some(page + 1),
    }))
}

pub async fn delete_user(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

pub fn inline_endpoint() -> ruse::ErasedEndpoint {
    Endpoint::get("getUserInline", "/inline/users/:id")
        .path::<UserPath>()
        .headers::<CommonHeaders>()
        .responses((Response::ok::<User>(),))
        .errors((Response::of::<UserNotFound>(),))
        .handle(get_user)
}

/// The router `examples/basic` builds.
pub fn router() -> Router {
    let next_id = Arc::new(AtomicU32::new(1));

    Router::new()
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
        .with(inline_endpoint())
}

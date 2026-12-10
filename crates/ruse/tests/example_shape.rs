//! Reproduces the endpoint definitions and handlers from `examples/basic` so
//! the core API keeps matching the reference example.
//!
//! This is a compile test first: the assertions only exercise the parts of the
//! API that are implemented at this stage.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use ruse::{
    Annotation, Declared, Endpoint, ErasedEndpoint, Errors, HttpStatus, Input, Payload, Request,
    Response, Responses, Result, StatusCode, WithHeaders,
};
use serde::{Deserialize, Serialize};
use specta::Type;

/// The `OpenAPI` annotation namespace is normally provided by `ruse-openapi`.
/// This stand-in keeps the reference example's shape while that crate is still
/// being built.
struct OpenAPI;

#[allow(non_snake_case)]
impl OpenAPI {
    const fn Summary(value: &'static str) -> Annotation {
        Annotation::str::<keys::Summary>(value)
    }

    const fn Description(value: &'static str) -> Annotation {
        Annotation::str::<keys::Description>(value)
    }

    const fn Deprecated(value: bool) -> Annotation {
        Annotation::bool::<keys::Deprecated>(value)
    }

    const fn Tags(value: &'static [&'static str]) -> Annotation {
        Annotation::strs::<keys::Tags>(value)
    }

    const fn Exclude(value: bool) -> Annotation {
        Annotation::bool::<keys::Exclude>(value)
    }
}

mod keys {
    pub(crate) struct Summary;
    pub(crate) struct Description;
    pub(crate) struct Deprecated;
    pub(crate) struct Tags;
    pub(crate) struct Exclude;
}

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Deserialize, Type)]
struct ListUsersQuery {
    page: Option<u32>,
    tag: Vec<String>,
}

#[derive(Deserialize, Type)]
struct CommonHeaders {
    #[serde(rename = "x-request-id")]
    request_id: Option<String>,
}

#[derive(Deserialize, Type)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Serialize, Type)]
struct UserPage {
    users: Vec<User>,
    next_page: Option<u32>,
}

#[derive(Serialize, Type)]
struct Queued {
    job_id: u32,
}

#[derive(Serialize, Type)]
struct Location {
    location: String,
}

#[derive(Serialize, Type)]
struct UserNotFound {
    id: u32,
}

impl HttpStatus for UserNotFound {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

#[derive(Serialize, Type)]
struct ValidationError {
    message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

#[derive(Serialize, Type)]
struct Unauthorized;

type GetUserIn = Input<UserPath, (), CommonHeaders>;

const GET_USER: Endpoint<GetUserIn, (User,), (UserNotFound,)> =
    Endpoint::get("getUser", "/users/:id")
        .path::<UserPath>()
        .headers::<CommonHeaders>()
        .responses((Response::ok::<User>().annotate(OpenAPI::Description("The user")),))
        .errors((Response::of::<UserNotFound>(),))
        .annotate(OpenAPI::Summary("Fetch a user by id"))
        .annotate(OpenAPI::Tags(&["users"]));

type ListUsersIn = Input<(), ListUsersQuery>;

const LIST_USERS: Endpoint<ListUsersIn, (UserPage,)> = Endpoint::get("listUsers", "/users")
    .query::<ListUsersQuery>()
    .responses((Response::ok::<UserPage>(),))
    .annotate(OpenAPI::Tags(&["users"]))
    .annotate(OpenAPI::Deprecated(false));

type CreateUserIn = Input<(), (), (), CreateUser>;

#[allow(clippy::type_complexity)]
const CREATE_USER: Endpoint<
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

const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id")
    .path::<UserPath>()
    .annotate(OpenAPI::Exclude(true));

async fn get_user(req: Request<GetUserIn>) -> Result<Responses<(User,)>, Errors<(UserNotFound,)>> {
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

#[allow(clippy::no_effect_underscore_binding)]
async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(UserPage,)>> {
    let page = req.query.page.unwrap_or(0);
    let _tags: &[String] = &req.query.tag;

    Ok(Responses::new(UserPage {
        users: Vec::new(),
        next_page: Some(page + 1),
    }))
}

async fn delete_user(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

fn inline_endpoint() -> ErasedEndpoint {
    Endpoint::get("getUserInline", "/inline/users/:id")
        .path::<UserPath>()
        .headers::<CommonHeaders>()
        .responses((Response::ok::<User>(),))
        .errors((Response::of::<UserNotFound>(),))
        .handle(get_user)
}

#[test]
fn reference_endpoints_and_handlers_compile() {
    let next_id = Arc::new(AtomicU32::new(1));

    let _get_user = GET_USER.handle(get_user);
    let _list_users = LIST_USERS.handle(list_users);
    let _delete_user = DELETE_USER.handle(delete_user);
    let _create_user = CREATE_USER.handle(move |req: Request<CreateUserIn>| {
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
    });
    let _inline = inline_endpoint();
}

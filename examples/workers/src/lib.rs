//! A Ruse application on Cloudflare Workers.
//!
//! The same endpoint definitions as `examples/basic`, served through the
//! Workers `fetch` handler. Scalar is loaded from jsDelivr, so the browser
//! bundle is not part of the worker.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU32, Ordering},
};

use ruse::{
    Declared, Endpoint, Errors, HttpStatus, Input, Payload, Request, Response, Responses, Result,
    Router, StatusCode, WithHeaders,
};
use ruse_openapi::{OpenAPI, scalar};
use serde::{Deserialize, Serialize};
use specta::Type;

// Request types -------------------------------------------------------------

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

// Response types ------------------------------------------------------------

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

// Endpoints -----------------------------------------------------------------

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
    .annotate(OpenAPI::Tags(&["users"]));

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
        Response::accepted::<Queued>(),
    ))
    .errors((
        Response::of::<ValidationError>(),
        Response::unauthorized::<Unauthorized>(),
    ))
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Tags(&["users"]));

const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:id")
    .path::<UserPath>()
    .annotate(OpenAPI::Exclude(true));

// Handlers ------------------------------------------------------------------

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
    let _tags: &[String] = &req.query.tag;
    Ok(Responses::new(UserPage {
        users: Vec::new(),
        next_page: Some(req.query.page.unwrap_or(0) + 1),
    }))
}

async fn delete_user(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Application ---------------------------------------------------------------

fn router() -> Router {
    let next_id = Arc::new(AtomicU32::new(1));

    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
        .with(DELETE_USER.handle(delete_user))
        .with(CREATE_USER.handle(move |req: Request<CreateUserIn>| {
            let next_id = Arc::clone(&next_id);
            async move {
                if req.payload.name.is_empty() {
                    return Err(Errors::new(ValidationError {
                        message: "name is required".into(),
                    }));
                }

                let id = next_id.fetch_add(1, Ordering::Relaxed);
                Ok(Responses::new(WithHeaders(
                    User {
                        id,
                        name: req.payload.name,
                    },
                    Location {
                        location: format!("/users/{id}"),
                    },
                )))
            }
        }));

    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .expect("the router is valid");

    router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(scalar::docs("/docs", "/openapi.json"))
}

static APP: OnceLock<ruse_workers::App> = OnceLock::new();

fn app() -> &'static ruse_workers::App {
    APP.get_or_init(|| ruse_workers::App::new(router()).expect("the router is valid"))
}

/// The Workers fetch entry point.
///
/// The `worker` dependency enables `experimental_tokio`, so the event runs on
/// the Workers single-threaded executor without a runtime setup here.
#[worker::event(fetch)]
async fn fetch(
    request: worker::HttpRequest,
    _env: worker::Env,
    _ctx: worker::Context,
) -> worker::Result<ruse_workers::HttpResponse> {
    app().handle(request).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn builds_a_valid_router() {
        let _ = super::app();
    }
}

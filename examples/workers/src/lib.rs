//! A Ruse application on Cloudflare Workers.
//!
//! The same endpoint definitions as `examples/basic`, served through the
//! Workers `fetch` handler. Scalar is loaded from jsDelivr, so the browser
//! bundle is not part of the worker.

// Each endpoint's type is written once, on its const, rather than named by an
// alias. Clippy counts those as complex types.
#![allow(clippy::type_complexity)]

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU32, Ordering},
};

mod encodings;

use ruse::{
    Declared, Endpoint, ErasedEndpoint, Errors, HttpStatus, Input, Json, Payload, Provide,
    Response, Responses, Router, State, StatusCode, With, WithHeaders, response,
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

#[derive(Serialize, Type)]
struct Hello {
    message: String,
}

/// Values read from the Worker's `Env` when the router is built, handed to
/// the `hello` handler by a `Provide<Bindings>` middleware.
#[derive(Clone)]
struct Bindings {
    greeting: String,
}

// Endpoints -----------------------------------------------------------------

const GET_USER: Endpoint<
    Input<UserPath, (), CommonHeaders>,
    response::Ok<User>,
    response::Of<UserNotFound>,
> = Endpoint::get("getUser", "/users/:id")
    .responses(Response::new().annotate(OpenAPI::Description("The user")))
    .annotate(OpenAPI::Summary("Fetch a user by id"))
    .annotate(OpenAPI::Tags(&["users"]));

const LIST_USERS: Endpoint<Input<(), ListUsersQuery>, response::Ok<UserPage>> =
    Endpoint::get("listUsers", "/users").annotate(OpenAPI::Tags(&["users"]));

const CREATE_USER: Endpoint<
    Input<(), (), (), Json<CreateUser>>,
    (
        response::Created<User, Location>,
        response::Accepted<Queued>,
    ),
    (
        response::Of<ValidationError>,
        response::Unauthorized<Unauthorized>,
    ),
> = Endpoint::post("createUser", "/users")
    .payload(Payload::new().annotate(OpenAPI::Description("The new user")))
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Tags(&["users"]));

const DELETE_USER: Endpoint<Input<UserPath>> =
    Endpoint::delete("deleteUser", "/users/:id").annotate(OpenAPI::Exclude(true));

const HELLO: Endpoint<Input, response::Ok<Hello>, (), With<(), (Provide<Bindings>,)>> =
    Endpoint::get("hello", "/hello")
        .annotate(OpenAPI::Summary(
            "Greet the caller using a var from the Worker's Env",
        ))
        .annotate(OpenAPI::Tags(&["greeting"]));

// Handlers ------------------------------------------------------------------
//
// Each handler is a function returning its handled endpoint. The closure
// takes its request and reply types from the const.

fn get_user() -> ErasedEndpoint {
    GET_USER.handle(|req| async move {
        let _request_id: Option<&str> = req.headers.request_id.as_deref();
        let user = find_user(req.path.id).declared()?;
        Ok(Responses::new(user))
    })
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

#[allow(clippy::no_effect_underscore_binding)]
fn list_users() -> ErasedEndpoint {
    LIST_USERS.handle(|req| async move {
        let _tags: &[String] = &req.query.tag;
        Ok(Responses::new(UserPage {
            users: Vec::new(),
            next_page: Some(req.query.page.unwrap_or(0) + 1),
        }))
    })
}

fn create_user(next_id: Arc<AtomicU32>) -> ErasedEndpoint {
    CREATE_USER.handle(move |req| {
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
    })
}

fn delete_user() -> ErasedEndpoint {
    DELETE_USER.handle(|_req| async { Ok(Responses::empty()) })
}

fn hello(greeting: String) -> ErasedEndpoint {
    HELLO.handle_with((State(Bindings { greeting }),), |req| async move {
        let bindings: &Bindings = req.provided.get();
        Ok(Responses::new(Hello {
            message: format!("{}, Ferris!", bindings.greeting),
        }))
    })
}

// Application ---------------------------------------------------------------

/// The application, built from the Worker's `GREETING` var.
fn router(greeting: String) -> Router {
    let router = Router::new()
        .with(hello(greeting))
        .with(get_user())
        .with(list_users())
        .with(delete_user())
        .with(create_user(Arc::new(AtomicU32::new(1))))
        .merge(encodings::router());

    let spec = ruse_openapi::generate(&router, ruse_openapi::Info::new("Basic", "0.1.0"))
        .expect("the router is valid");

    router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(scalar::docs("/docs", "/openapi.json"))
}

static APP: OnceLock<ruse_workers::App> = OnceLock::new();

fn app() -> &'static ruse_workers::App {
    // The async builder runs once for the isolate and reads the `Env` binding
    // (`GREETING` in wrangler.jsonc, falling back when it isn't set). Every
    // request reuses the validated router.
    APP.get_or_init(|| {
        ruse_workers::App::lazy(|env| async move {
            // A `Var` is `!Send`. `App::lazy` accepts a builder future that
            // isn't `Send` (Workers run an isolate on one thread), so
            // bindings like this can be read directly.
            let greeting = env
                .var("GREETING")
                .map_or_else(|_| "Hello".to_owned(), |value| value.to_string());
            router(greeting)
        })
    })
}

/// The Workers fetch entry point.
///
/// The `worker` dependency enables `experimental_tokio`, so the event runs on
/// the Workers single-threaded executor without a runtime setup here.
#[worker::event(fetch)]
async fn fetch(
    request: worker::HttpRequest,
    env: worker::Env,
    ctx: worker::Context,
) -> worker::Result<ruse_workers::HttpResponse> {
    app().handle(request, &env, &ctx).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn builds_a_valid_router() {
        // The lazy builder needs a `worker::Env`, so this builds the router
        // from a greeting directly and checks the state wiring validates.
        super::router("Hello".to_owned())
            .validate()
            .expect("the router is valid");
    }
}

//! Composition: groups, prefixes, nested and merged routers, fallbacks,
//! state, tracing and the bundled documentation UIs.
//!
//! `examples/basic` is the MVP reference. This example shows how several
//! routers and groups fit together. Groups are types: an endpoint names its
//! group, and the group's identifier and prefix come from its `GroupDef`.
//! A server-only layer adds one tracing span per request.

// Each endpoint's type is written once, on its const, rather than named by an
// alias. Clippy counts those as complex types.
#![allow(clippy::type_complexity)]

use std::sync::Arc;

use http::{HeaderValue, StatusCode, header};
use ruse::{
    DecodeError, Endpoint, ErasedEndpoint, Group, GroupDef, Handled, HttpStatus, Path, Provide,
    Request, Responses, Router, State, StatusCode as RuseStatusCode, With, response,
};
use ruse_openapi::{Info, License, OpenAPI, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

// Request and response types ------------------------------------------------

#[derive(Deserialize, Serialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Deserialize, Serialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Serialize, Type)]
struct Health {
    status: String,
}

#[derive(Serialize, Type)]
struct Version {
    version: String,
}

/// The group-scoped state, cloned into every users handler.
#[derive(Clone)]
struct AppState {
    greeting: Arc<str>,
}

/// The version endpoint's own state.
#[derive(Clone)]
struct ServerState {
    version: &'static str,
}

#[derive(Deserialize, Serialize, Type)]
struct ValidationError {
    message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: RuseStatusCode = RuseStatusCode::UNPROCESSABLE_ENTITY;
}

impl From<DecodeError> for ValidationError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

/// The document's license, filled from a router annotation.
const LICENSE: License = License {
    name: "MIT",
    identifier: Some("MIT"),
    url: None,
};

// Groups --------------------------------------------------------------------

/// User management, under `/users`. Its operation ids are `users.*`, and
/// every handler in it reads the shared `AppState`.
struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = ();
    type Middleware = (Provide<AppState>,);
}

/// Liveness checks. A top-level group keeps plain operation ids.
struct HealthChecks;
impl GroupDef for HealthChecks {
    const ID: &'static str = "health";
    const TOP_LEVEL: bool = true;
    type Api = ();
    type Middleware = ();
}

// Endpoints -----------------------------------------------------------------

// The group's `on_decode_error` replacement is declared on each endpoint in
// it, so a client recognises the `422` as an ordinary declared error.
const LIST_USERS: Endpoint<(), response::Ok<Vec<User>>, response::Of<ValidationError>, Users> =
    Endpoint::get("list", "/");
const GET_USER: Endpoint<Path<UserPath>, response::Ok<User>, response::Of<ValidationError>, Users> =
    Endpoint::get("get", "/:id");
const HEALTH: Endpoint<(), response::Ok<Health>, (), HealthChecks> =
    Endpoint::get("health", "/health");
// An ungrouped endpoint can still take state: its own `Provide` middleware.
// An endpoint prefix composes with the router it is added to.
const VERSION: Endpoint<(), response::Ok<Version>, (), With<(), (Provide<ServerState>,)>> =
    Endpoint::get("version", "/version").prefix("/api");

// Handlers ------------------------------------------------------------------
//
// An endpoint in a group handles to a `Handled<G>`, which only that group's
// `Group::with` accepts.

fn list_users() -> Handled<Users> {
    LIST_USERS.handle(|req| async move {
        let state: &AppState = req.provided.get();
        Ok(Responses::new(vec![User {
            id: 1,
            name: state.greeting.to_string(),
        }]))
    })
}

fn get_user() -> Handled<Users> {
    GET_USER.handle(|req| async move {
        let state: &AppState = req.provided.get();
        Ok(Responses::new(User {
            id: req.path.id,
            name: format!("{}, user {}", state.greeting, req.path.id),
        }))
    })
}

fn health() -> Handled<HealthChecks> {
    HEALTH.handle(|_req| async {
        Ok(Responses::new(Health {
            status: "ok".into(),
        }))
    })
}

/// The endpoint's own middleware takes its layers here.
fn version(state: ServerState) -> ErasedEndpoint {
    VERSION.handle_with((State(state),), |req| async move {
        let state: &ServerState = req.provided.get();
        Ok(Responses::new(Version {
            version: state.version.into(),
        }))
    })
}

/// A handler without a const can serve any endpoint whose types it matches,
/// like the two `ping` endpoints below.
async fn ping(_req: Request<()>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

// Routers -------------------------------------------------------------------

fn admin() -> Router {
    Router::new()
        .with(Endpoint::<()>::get("adminPing", "/ping").handle(ping))
        // A nested router's fallback only answers paths under its prefix.
        .fallback(|_req| async { text(StatusCode::NOT_FOUND, "no such admin route") })
}

fn legacy() -> Router {
    Router::new()
        // A merged router's annotations describe its own endpoints only.
        .annotate(OpenAPI::Description("A router merged into the application"))
        .with(Endpoint::<()>::get("legacyPing", "/legacy/ping").handle(ping))
}

/// Builds the application router. Nothing in the core is async; a platform
/// adapter can await whatever it needs here.
///
/// The same consts drive the server and the client. A test can call the
/// router in memory with [`ruse::test::client`], and an application can call
/// the running server with the reqwest client:
///
/// ```ignore
/// let client = ruse_client::client("http://localhost:3000")
///     .routes(ruse_client::Routes::of(&router));
/// let responses = GET_USER
///     .call(&client, ruse::client::Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload))
///     .await?;
/// let user = responses.take::<User, _>()?;
/// ```
async fn build() -> Router {
    // A real application might load configuration or connect a database
    // here. Nothing in Ruse itself needs this to be async.
    tokio::task::yield_now().await;

    let users = Group::<Users>::new()
        // The group's own annotation describes its OpenAPI tag.
        .annotate(OpenAPI::Description("User management"))
        .annotate_endpoints(OpenAPI::Tags(&["management"]))
        .state(AppState {
            greeting: "hello".into(),
        })
        .on_decode_error::<ValidationError>()
        .with(list_users())
        .with(get_user());

    let health = Group::<HealthChecks>::new()
        .annotate(OpenAPI::Description("Liveness checks"))
        .with(health());

    let router = Router::new()
        .group(users)
        .group(health)
        .with(version(ServerState {
            version: env!("CARGO_PKG_VERSION"),
        }))
        .nest("/admin", admin())
        .merge(legacy())
        // Router annotations describe the generated document, not its
        // endpoints.
        .annotate(OpenAPI::Description(
            "Groups, prefixes, merged routers and state",
        ))
        .annotate(OpenAPI::License(&LICENSE))
        // The root fallback is the last resort for every unmatched path.
        .fallback(|_req| async { text(StatusCode::NOT_FOUND, "not found") })
        // A server-only layer: one tracing span per request, including 404s.
        // It never appears in an endpoint's type, the client or the spec.
        .layer(ruse_tracing::Tracing::new());

    let spec = generate(&router, Info::new("Composition", "0.1.0")).expect("the router is valid");
    router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        // Both UIs read the same document and stay out of it.
        .merge(ruse_openapi::scalar::docs("/scalar", "/openapi.json"))
        .merge(ruse_openapi::swagger::docs("/swagger", "/openapi.json"))
}

fn text(status: StatusCode, body: &'static str) -> http::Response<ruse::Body> {
    let mut response = http::Response::new(ruse::Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().init();
    // An async builder is just an async function; the hyper adapter takes the
    // router it produces.
    let router = build().await;
    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_example_router_is_valid() {
        // `build` generates the document, which validates the API router; the
        // documentation routers merged in afterwards are checked here.
        build().await.validate().expect("the router is valid");
    }

    #[tokio::test]
    async fn the_test_client_calls_the_router() {
        let router = build().await;
        // The reqwest client shares the same client, routes and encoding as
        // the in-memory one; it just sends over a socket.
        let _http =
            ruse_client::client("http://localhost:3000").routes(ruse_client::Routes::of(&router));
        let client = ruse::test::client(router);
        let responses = GET_USER
            .call(
                &client,
                ruse::client::Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload),
            )
            .await
            .expect("the request succeeds");
        let user = responses.take::<User, _>().expect("a user");
        assert_eq!(user.id, 7);
        assert_eq!(user.name, "hello, user 7");
    }

    #[tokio::test]
    async fn the_typescript_client_is_generated() {
        // The same router that serves and documents the API generates its
        // JavaScript client, so the group prefixes and identifiers agree.
        let router = build().await;
        // The bundled OpenAPI document is itself an endpoint, and
        // `serde_json::Value` contains 64-bit integers, so the example allows
        // them as `number`.
        let source = ruse_typescript::generate(
            &router,
            ruse_typescript::Config::new().bigint(ruse_typescript::Bigint::Number),
        )
        .expect("the router is valid");
        assert!(source.contains("export function createClient"));
        assert!(source.contains("[\"users\"]"));
        assert!(source.contains("[\"get\"]"));
    }
}

//! The reference application from `examples/basic`, shared by the tests.

#![allow(dead_code, unreachable_pub)] // each test binary uses a different subset

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use ruse::{
    Declared, Endpoint, Errors, Group, HttpStatus, Input, Json, Payload, ReplyOf, Request,
    Response, Responses, Result, Router, Schema, StatusCode, WithHeaders, response,
};
use ruse_openapi::{ExternalDocs, License, OpenAPI, Server};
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

pub type GetUserApi = Endpoint<GetUserIn, (response::Ok<User>,), (response::Of<UserNotFound>,)>;

pub const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id")
    .responses((Response::new().annotate(OpenAPI::Description("The user")),))
    .annotate(OpenAPI::Summary("Fetch a user by id"))
    .annotate(OpenAPI::Tags(&["users"]));

pub type ListUsersIn = Input<(), ListUsersQuery>;

pub const LIST_USERS: Endpoint<ListUsersIn, (response::Ok<UserPage>,)> =
    Endpoint::get("listUsers", "/users")
        .annotate(OpenAPI::Tags(&["users"]))
        .annotate(OpenAPI::Deprecated(false));

pub type CreateUserIn = Input<(), (), (), Json<CreateUser>>;

pub type CreateUserApi = Endpoint<
    CreateUserIn,
    (
        response::Created<User, Location>,
        response::Accepted<Queued>,
    ),
    (
        response::Of<ValidationError>,
        response::Unauthorized<Unauthorized>,
    ),
>;

pub const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users")
    .payload(Payload::new().annotate(OpenAPI::Description("The new user")))
    .annotate(OpenAPI::Summary("Create a user"))
    .annotate(OpenAPI::Description(
        "Creates the user immediately, or queues it when busy.",
    ))
    .annotate(OpenAPI::Tags(&["users"]));

pub const DELETE_USER: Endpoint<Input<UserPath>> =
    Endpoint::delete("deleteUser", "/users/:id").annotate(OpenAPI::Exclude(true));

pub async fn get_user(req: Request<GetUserIn>) -> ReplyOf<GetUserApi> {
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
pub async fn list_users(req: Request<ListUsersIn>) -> Result<Responses<(response::Ok<UserPage>,)>> {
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
    GetUserApi::get("getUserInline", "/inline/users/:id").handle(get_user)
}

/// The router `examples/basic` builds.
pub fn router() -> Router {
    let next_id = Arc::new(AtomicU32::new(1));

    Router::new()
        .with(GET_USER.handle(get_user))
        .with(LIST_USERS.handle(list_users))
        .with(DELETE_USER.handle(delete_user))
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
}

/// A type no endpoint references, documented with `AdditionalSchemas`.
#[derive(Serialize, Type)]
pub struct AuditEvent {
    pub id: u32,
    pub action: String,
}

/// The document metadata the annotated router uses.
pub const LICENSE: License = License {
    name: "MIT",
    identifier: Some("MIT"),
    url: None,
};

/// The servers the annotated router declares.
pub static SERVERS: [Server; 1] = [Server {
    url: "https://api.example.com",
    description: Some("Production"),
}];

/// The document's external documentation.
pub const EXTERNAL_DOCS: ExternalDocs = ExternalDocs {
    url: "https://docs.example.com",
    description: Some("The handbook"),
};

/// The additional schemas the annotated router declares.
pub const ADDITIONAL_SCHEMAS: &[Schema] = &[Schema::of::<AuditEvent>()];

async fn audit_events(_request: Request<Input>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

/// A function transform on an operation.
fn mark_audit(operation: &mut serde_json::Value) {
    operation["x-ruse-audited"] = serde_json::Value::Bool(true);
}

/// The reference router plus every document-level annotation, a tag's
/// annotations and one operation's override and transform.
pub fn annotated_router() -> Router {
    struct Audit;
    impl ruse::GroupDef for Audit {
        const ID: &'static str = "audit";
        const PREFIX: Option<&'static str> = Some("/audit");
        type Api = ();
        type Middleware = ();
    }

    let audit = Group::<Audit>::new()
        .annotate(OpenAPI::Description("Audit log"))
        .annotate(OpenAPI::ExternalDocs(&EXTERNAL_DOCS))
        .annotate(OpenAPI::Override(r#"{"x-group": true}"#))
        .with(
            Endpoint::<Input, (), (), Audit>::get("events", "/events")
                .annotate(OpenAPI::Summary("Audit events"))
                .annotate(OpenAPI::Override(r#"{"x-operation": true}"#))
                .annotate(OpenAPI::Transform(mark_audit))
                .handle(audit_events),
        );

    router()
        .annotate(OpenAPI::Description("The annotated example API"))
        .annotate(OpenAPI::Summary("Everything the example does"))
        .annotate(OpenAPI::License(&LICENSE))
        .annotate(OpenAPI::Servers(&SERVERS))
        .annotate(OpenAPI::ExternalDocs(&EXTERNAL_DOCS))
        .annotate(OpenAPI::AdditionalSchemas(ADDITIONAL_SCHEMAS))
        .annotate(OpenAPI::Override(
            r#"{"info": {"contact": {"email": "api@example.com"}}}"#,
        ))
        .group(audit)
}

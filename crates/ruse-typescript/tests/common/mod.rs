//! A router that exercises every shape the generated client supports.

use ruse::{
    Bytes as BytesBody, DecodeError, Endpoint, Form, Group, Headers, HttpStatus, Json, Path, Query,
    ReplyOf, RequestOf, Responses, Router, StatusCode, bytes::Bytes, errors, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

/// A path with one parameter.
#[derive(Deserialize, Serialize, Type)]
pub(crate) struct UserPath {
    pub(crate) id: u32,
}

/// Query parameters, including an optional one and a repeated one.
#[derive(Deserialize, Serialize, Type)]
pub(crate) struct ListQuery {
    pub(crate) limit: Option<u32>,
    pub(crate) tag: Vec<String>,
}

/// A typed request header.
#[derive(Deserialize, Serialize, Type)]
pub(crate) struct ApiHeaders {
    pub(crate) authorization: String,
    #[serde(rename = "x-trace-id")]
    pub(crate) trace_id: Option<String>,
}

/// A typed response header.
#[derive(Serialize, Type)]
pub(crate) struct LocationHeader {
    pub(crate) location: String,
}

/// Typed response headers with a number, an optional value and a list.
#[derive(Serialize, Type)]
pub(crate) struct ListHeaders {
    #[serde(rename = "x-total")]
    pub(crate) total: u32,
    #[serde(rename = "x-next")]
    pub(crate) next: Option<String>,
    #[serde(rename = "x-tag")]
    pub(crate) tags: Vec<String>,
}

/// A user.
#[derive(Deserialize, Serialize, Type)]
pub(crate) struct User {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) created_at: String,
}

/// A page of values.
#[derive(Serialize, Type)]
pub(crate) struct Page<T> {
    pub(crate) items: Vec<T>,
    pub(crate) total: u32,
}

/// The body of `POST /users`.
#[derive(Deserialize, Serialize, Type)]
pub(crate) struct CreateUser {
    pub(crate) name: String,
    pub(crate) age: Option<u32>,
}

/// The body of `POST /login`.
#[derive(Deserialize, Serialize, Type)]
pub(crate) struct Login {
    pub(crate) username: String,
    pub(crate) password: String,
}

/// A liveness response.
#[derive(Serialize, Type)]
pub(crate) struct Health {
    pub(crate) status: String,
}

/// A validation error that replaces the default `400 DecodeError`.
#[derive(Debug, Serialize, Type)]
pub(crate) struct ValidationError {
    pub(crate) message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

impl From<DecodeError> for ValidationError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

/// The `422` every endpoint in the `users` group declares: the group's
/// `on_decode_error` replacement is an ordinary declared error.
type ValidationErr = response::Of<ValidationError>;

struct Users;
impl ruse::GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = ();
    type Middleware = ();
}

struct Admin;
impl ruse::GroupDef for Admin {
    const ID: &'static str = "admin";
    const PREFIX: Option<&'static str> = Some("/admin");
    type Api = ();
    type Middleware = ();
}

struct HealthGroup;
impl ruse::GroupDef for HealthGroup {
    const ID: &'static str = "health";
    const TOP_LEVEL: bool = true;
    type Api = ();
    type Middleware = ();
}

type ListUsersApi =
    Endpoint<Query<ListQuery>, response::Ok<Page<User>, ListHeaders>, ValidationErr, Users>;
type GetUserApi = Endpoint<
    (Path<UserPath>, Headers<ApiHeaders>),
    response::Ok<User>,
    (response::Of<errors::NotFound>, ValidationErr),
    Users,
>;
type CreateUserApi = Endpoint<
    Json<CreateUser>,
    response::Created<User, LocationHeader>,
    (response::Of<errors::Conflict>, ValidationErr),
    Users,
>;
type DeleteUserApi = Endpoint<Path<UserPath>, response::NoContent, ValidationErr, Users>;
type LoginApi = Endpoint<Form<Login>, response::Ok, ValidationErr, Users>;
type RawApi = Endpoint<(), response::Ok<BytesBody>>;
type FormApi = Endpoint<(), response::Ok<Form<Login>>, ValidationErr, Users>;
/// A `Json` body declared as a vendor JSON type.
type VendoredApi = Endpoint<Json<CreateUser>, response::Ok<Json<Health>>>;
/// A `Json` body declared as a form type: the header is form, the body is
/// still JSON.
type UrlEncodedJsonApi = Endpoint<Json<CreateUser>, response::Ok<Json<Health>>>;
/// A `Json` body declared as XML: the header is XML, the body is still JSON,
/// so the endpoint isn't left out as an unsupported XML body.
type XmlJsonApi = Endpoint<Json<CreateUser>, response::Ok<Json<Health>>>;
type StatsApi = Endpoint<(), response::Ok<Health>, (), Admin>;
type HealthApi = Endpoint<(), response::Ok<Health>, (), HealthGroup>;
type VersionApi = Endpoint<(), response::Ok<Health>>;
type PingApi = Endpoint<()>;

const LIST_USERS: ListUsersApi = Endpoint::get("list", "/");
const GET_USER: GetUserApi = Endpoint::get("get", "/:id");
const CREATE_USER: CreateUserApi = Endpoint::post("create", "/");
const DELETE_USER: DeleteUserApi = Endpoint::delete("delete", "/:id");
const LOGIN: LoginApi = Endpoint::post("login", "/login");
const RAW: RawApi = Endpoint::get("raw", "/raw");
const FORM: FormApi = Endpoint::get("form", "/form");
const STATS: StatsApi = Endpoint::get("stats", "/stats");
const VENDORED: VendoredApi = Endpoint::post("vendored", "/vendored")
    .payload(ruse::Payload::new().content_type("application/vnd.api+json"))
    .responses(response::Ok::<Json<Health>>::new().content_type("application/vnd.api+json"));
const URL_ENCODED_JSON: UrlEncodedJsonApi = Endpoint::post("urlEncodedJson", "/url-encoded-json")
    .payload(ruse::Payload::new().content_type("application/x-www-form-urlencoded"))
    .responses(
        response::Ok::<Json<Health>>::new().content_type("application/x-www-form-urlencoded"),
    );
const XML_JSON: XmlJsonApi = Endpoint::post("xmlJson", "/xml-json")
    .payload(ruse::Payload::new().content_type("application/xml"))
    .responses(response::Ok::<Json<Health>>::new().content_type("application/xml"));
const HEALTH: HealthApi = Endpoint::get("health", "/health");
const VERSION: VersionApi = Endpoint::get("version", "/version");
const PING: PingApi = Endpoint::get("ping", "/ping");

async fn list_users(_: RequestOf<ListUsersApi>) -> ReplyOf<ListUsersApi> {
    Ok(Responses::new(ruse::WithHeaders(
        Page {
            items: Vec::new(),
            total: 0,
        },
        ListHeaders {
            total: 0,
            next: None,
            tags: Vec::new(),
        },
    )))
}

async fn get_user(_: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    Err(ruse::Errors::new(errors::NotFound))
}

async fn create_user(_: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
    Ok(Responses::new(ruse::WithHeaders(
        User {
            id: 1,
            name: "Ada".into(),
            created_at: "2026-01-01".into(),
        },
        LocationHeader {
            location: "/users/1".into(),
        },
    )))
}

async fn delete_user(_: RequestOf<DeleteUserApi>) -> ReplyOf<DeleteUserApi> {
    Ok(Responses::new(()))
}

async fn login(_: RequestOf<LoginApi>) -> ReplyOf<LoginApi> {
    Ok(Responses::new(()))
}

async fn raw(_: RequestOf<RawApi>) -> ReplyOf<RawApi> {
    Ok(Responses::new(Bytes::from_static(b"raw")))
}

async fn form(_: RequestOf<FormApi>) -> ReplyOf<FormApi> {
    Ok(Responses::new(Login {
        username: "ada".into(),
        password: "secret".into(),
    }))
}

async fn stats(_: RequestOf<StatsApi>) -> ReplyOf<StatsApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

async fn vendored(_: RequestOf<VendoredApi>) -> ReplyOf<VendoredApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

async fn url_encoded_json(_: RequestOf<UrlEncodedJsonApi>) -> ReplyOf<UrlEncodedJsonApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

async fn xml_json(_: RequestOf<XmlJsonApi>) -> ReplyOf<XmlJsonApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

async fn health(_: RequestOf<HealthApi>) -> ReplyOf<HealthApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

async fn version(_: RequestOf<VersionApi>) -> ReplyOf<VersionApi> {
    Ok(Responses::new(Health {
        status: "ok".into(),
    }))
}

async fn ping(_: RequestOf<PingApi>) -> ReplyOf<PingApi> {
    Ok(Responses::empty())
}

/// Builds the router every generated-client test uses.
pub(crate) fn router() -> Router {
    let users = Group::<Users>::new()
        .on_decode_error::<ValidationError>()
        .with(LIST_USERS.handle(list_users))
        .with(GET_USER.handle(get_user))
        .with(CREATE_USER.handle(create_user))
        .with(DELETE_USER.handle(delete_user))
        .with(FORM.handle(form))
        .with(LOGIN.handle(login));

    let admin = Group::<Admin>::new().with(STATS.handle(stats));

    let health = Group::<HealthGroup>::new().with(HEALTH.handle(health));

    Router::new()
        .group(users)
        .group(admin)
        .group(health)
        .with(RAW.handle(raw))
        .with(VERSION.handle(version))
        .with(VENDORED.handle(vendored))
        .with(URL_ENCODED_JSON.handle(url_encoded_json))
        .with(XML_JSON.handle(xml_json))
        .with(PING.handle(ping))
}

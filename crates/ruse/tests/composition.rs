//! Groups, prefixes, router composition, fallbacks and state.

use http::{Request as HttpRequest, Response as HttpResponse, StatusCode, header};
use ruse::{
    Annotation, Body, DecodeError, Endpoint, ErasedEndpoint, Group, GroupDef, HttpStatus, Input,
    Json, Provide, ReplyOf, Request, RequestOf, Responses, Router, State, ValidationErrorKind,
    With, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

struct Reply {
    status: StatusCode,
    body: Vec<u8>,
}

impl Reply {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(Body::from(body.to_vec())).unwrap();
    let response = router.handle(request).await;
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        body: body.collect().await.unwrap().to_vec(),
    }
}

async fn unit(_req: Request<Input>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

// Groups are types: an endpoint names its group, and the group's identity,
// prefix and middleware are its `GroupDef`.

/// A bodyless endpoint with no responses in the group `G`.
type Unit<G> = Endpoint<Input, (), (), G>;

struct G;
impl GroupDef for G {
    const ID: &'static str = "g";
    type Api = ();
    type Middleware = ();
}

struct TopLevelG;
impl GroupDef for TopLevelG {
    const ID: &'static str = "g";
    const TOP_LEVEL: bool = true;
    type Api = ();
    type Middleware = ();
}

struct BadPrefix;
impl GroupDef for BadPrefix {
    const ID: &'static str = "g";
    const PREFIX: Option<&'static str> = Some("v1");
    type Api = ();
    type Middleware = ();
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = ();
    type Middleware = ();
}

struct Health;
impl GroupDef for Health {
    const ID: &'static str = "health";
    const TOP_LEVEL: bool = true;
    type Api = ();
    type Middleware = ();
}

struct A;
impl GroupDef for A {
    const ID: &'static str = "a";
    type Api = ();
    type Middleware = ();
}

struct B;
impl GroupDef for B {
    const ID: &'static str = "b";
    type Api = ();
    type Middleware = ();
}

struct Org;
impl GroupDef for Org {
    const ID: &'static str = "org";
    const PREFIX: Option<&'static str> = Some("/org/:org");
    type Api = ();
    type Middleware = ();
}

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

type GetUserApi<G = ()> = Endpoint<Input<UserPath>, response::Ok<User>, (), G>;

#[derive(Deserialize, Type)]
struct OrgPath {
    org: String,
    id: u32,
}

type GetOrgUserApi = Endpoint<Input<OrgPath>, response::Ok<Echo>, (), Org>;

#[derive(Deserialize, Serialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Deserialize, Serialize, Type)]
struct Echo {
    org: String,
    id: u32,
}

async fn get_user(req: Request<Input<UserPath>>) -> ruse::Result<Responses<response::Ok<User>>> {
    Ok(Responses::new(User {
        id: req.path.id,
        name: "composed".into(),
    }))
}

async fn get_org_user(req: Request<Input<OrgPath>>) -> ruse::Result<Responses<response::Ok<Echo>>> {
    Ok(Responses::new(Echo {
        org: req.path.org,
        id: req.path.id,
    }))
}

// Prefixes ------------------------------------------------------------------

#[test]
fn an_endpoint_prefix_is_part_of_its_full_path() {
    let endpoint = GetUserApi::<()>::get("getUser", "/users/:id")
        .prefix("/v1")
        .handle(get_user);
    assert_eq!(endpoint.path(), "/v1/users/:id");
    assert_eq!(endpoint.path_params().collect::<Vec<_>>(), ["id"]);

    let router = Router::new().with(endpoint);
    router.validate().unwrap();
}

#[tokio::test]
async fn an_endpoint_prefix_changes_the_route() {
    let router = Router::new().with(
        GetUserApi::<()>::get("getUser", "/users/:id")
            .prefix("/v1")
            .handle(get_user),
    );
    assert_eq!(
        send(&router, "GET", "/v1/users/7", &[], b"").await.status,
        StatusCode::OK
    );
    assert_eq!(
        send(&router, "GET", "/users/7", &[], b"").await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_root_path_under_a_prefix_is_the_prefix() {
    let endpoint = Endpoint::<Input>::get("root", "/")
        .prefix("/v1")
        .handle(unit);
    assert_eq!(endpoint.path(), "/v1");
    let router = Router::new().with(endpoint);
    assert_eq!(
        send(&router, "GET", "/v1", &[], b"").await.status,
        StatusCode::NO_CONTENT
    );
}

#[test]
fn an_invalid_prefix_is_a_validation_error() {
    let no_slash = Router::new().with(Endpoint::<Input>::get("a", "/a").prefix("v1").handle(unit));
    assert_eq!(
        no_slash.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidPrefix
    );

    let trailing_slash = Router::new().with(
        Endpoint::<Input>::get("b", "/b")
            .prefix("/v1/")
            .handle(unit),
    );
    assert_eq!(
        trailing_slash.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidPrefix
    );

    let group = Router::new()
        .group(Group::<BadPrefix>::new().with(Unit::<BadPrefix>::get("c", "/c").handle(unit)));
    assert_eq!(
        group.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidPrefix
    );

    let nested = Router::new().nest("v1", Router::new());
    assert_eq!(
        nested.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidPrefix
    );
}

// Groups --------------------------------------------------------------------

#[tokio::test]
async fn a_group_prefixes_its_endpoints() {
    let endpoint = GetUserApi::<Users>::get("get", "/:id").handle(get_user);
    let group = Group::<Users>::new().with(endpoint);
    let router = Router::new().group(group);
    assert_eq!(router.endpoints()[0].path(), "/users/:id");
    assert_eq!(router.endpoints()[0].operation_id(), "users.get");
    router.validate().unwrap();
    assert_eq!(
        send(&router, "GET", "/users/7", &[], b"").await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_group_root_path_becomes_the_prefix() {
    let group = Group::<Users>::new().with(Unit::<Users>::get("list", "/").handle(unit));
    let router = Router::new().group(group);
    assert_eq!(router.endpoints()[0].path(), "/users");
    assert_eq!(
        send(&router, "GET", "/users", &[], b"").await.status,
        StatusCode::NO_CONTENT
    );
}

#[test]
fn a_top_level_group_does_not_namespace_operation_ids() {
    let group = Group::<Health>::new().with(Unit::<Health>::get("health", "/health").handle(unit));
    let router = Router::new().group(group);
    let endpoint = &router.endpoints()[0];
    assert_eq!(endpoint.operation_id(), "health");
    assert_eq!(endpoint.group().unwrap().id(), "health");
    assert!(endpoint.group().unwrap().top_level());
}

/// A marker for the annotations these tests attach.
struct Note;

fn notes(endpoint: &ErasedEndpoint) -> Vec<&'static str> {
    endpoint
        .annotation_scopes()
        .filter_map(|scope| scope.get::<Note>().and_then(Annotation::as_str))
        .collect()
}

#[tokio::test]
async fn group_builder_calls_apply_in_any_order() {
    let endpoint = GetUserApi::<Users>::get("get", "/:id").handle(get_user);
    let group = Group::<Users>::new()
        .with(endpoint)
        .annotate_endpoints(Annotation::str::<Note>("default"));
    let router = Router::new().group(group);

    let endpoint = &router.endpoints()[0];
    assert_eq!(endpoint.path(), "/users/:id");
    assert_eq!(endpoint.operation_id(), "users.get");
    assert_eq!(
        endpoint.annotation::<Note>().and_then(Annotation::as_str),
        Some("default")
    );
    router.validate().unwrap();
}

#[test]
fn group_annotations_keep_their_scope() {
    let group = Group::<Users>::new()
        .annotate(Annotation::str::<Note>("group"))
        .annotate_endpoints(Annotation::str::<Note>("endpoints"))
        .with(
            Unit::<Users>::get("ping", "/ping")
                .annotate(Annotation::str::<Note>("endpoint"))
                .handle(unit),
        );
    let router = Router::new().group(group);
    let endpoint = &router.endpoints()[0];

    assert_eq!(
        endpoint
            .group()
            .unwrap()
            .annotations()
            .get::<Note>()
            .and_then(Annotation::as_str),
        Some("group")
    );
    assert_eq!(
        endpoint
            .annotations()
            .get::<Note>()
            .and_then(Annotation::as_str),
        Some("endpoint"),
        "group defaults are not copied into the endpoint's own annotations"
    );
    assert_eq!(
        endpoint.annotation::<Note>().and_then(Annotation::as_str),
        Some("endpoint")
    );
    assert_eq!(notes(endpoint), ["endpoints", "endpoint"]);
}

#[test]
fn annotation_scopes_resolve_least_to_most_specific() {
    let endpoint = Unit::<G>::get("ping", "/ping")
        .annotate(Annotation::str::<Note>("endpoint"))
        .handle(unit);
    let group = Group::<G>::new()
        .annotate_endpoints(Annotation::str::<Note>("group"))
        .with(endpoint);
    let inner = Router::new()
        .group(group)
        .annotate(Annotation::str::<Note>("inner"));
    let outer = Router::new()
        .annotate(Annotation::str::<Note>("outer"))
        .merge(inner);
    let router = Router::new().merge(outer);

    let endpoint = &router.endpoints()[0];
    assert_eq!(
        endpoint.annotation::<Note>().and_then(Annotation::as_str),
        Some("endpoint")
    );
    assert_eq!(notes(endpoint), ["outer", "inner", "group", "endpoint"]);
}

#[test]
fn a_router_annotation_is_not_an_endpoint_annotation() {
    let router = Router::new()
        .annotate(Annotation::str::<Note>("router"))
        .with(Endpoint::<Input>::get("ping", "/ping").handle(unit));

    assert_eq!(
        router
            .annotations()
            .get::<Note>()
            .and_then(Annotation::as_str),
        Some("router")
    );
    assert!(
        router.endpoints()[0].annotation::<Note>().is_none(),
        "a router annotation describes the router, not its endpoints"
    );
}

#[test]
fn a_more_specific_group_annotation_wins() {
    let group = Group::<G>::new()
        .annotate_endpoints(Annotation::str::<Note>("group"))
        .with(Unit::<G>::get("ping", "/ping").handle(unit));
    let router = Router::new().group(group);
    assert_eq!(
        router.endpoints()[0]
            .annotation::<Note>()
            .and_then(Annotation::as_str),
        Some("group")
    );
}

// Operation ids -------------------------------------------------------------

#[test]
fn groups_namespace_operation_ids() {
    let first = Group::<A>::new().with(Unit::<A>::get("get", "/a").handle(unit));
    let second = Group::<B>::new().with(Unit::<B>::get("get", "/b").handle(unit));
    let router = Router::new()
        .group(first)
        .group(second)
        .with(Endpoint::<Input>::get("get", "/plain").handle(unit));
    router.validate().unwrap();
}

#[test]
fn a_top_level_operation_id_can_collide() {
    let top_level =
        Group::<TopLevelG>::new().with(Unit::<TopLevelG>::get("dup", "/a").handle(unit));
    let router = Router::new()
        .group(top_level)
        .with(Endpoint::<Input>::get("dup", "/b").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateIdentifier
    );
}

#[test]
fn operation_ids_are_unique_within_a_group() {
    let group = Group::<G>::new()
        .with(Unit::<G>::get("same", "/a").handle(unit))
        .with(Unit::<G>::post("same", "/b").handle(unit));
    assert_eq!(
        Router::new().group(group).validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateIdentifier
    );
}

#[test]
fn a_namespace_separates_copies_of_an_endpoint() {
    let ping = || Endpoint::<Input>::get("ping", "/ping").handle(unit);
    let router = Router::new()
        .nest("/one", Router::new().with(ping().namespace("one")))
        .nest(
            "/two",
            Router::new().with(ping().namespace(String::from("two"))),
        );
    router.validate().unwrap();
    let ids: Vec<_> = router
        .endpoints()
        .iter()
        .map(|endpoint| endpoint.operation_id().into_owned())
        .collect();
    assert_eq!(ids, ["one.ping", "two.ping"]);
    assert_eq!(router.endpoints()[0].id(), "ping");
    assert_eq!(router.endpoints()[0].id_namespace(), Some("one"));
}

#[test]
fn a_namespace_goes_before_the_group() {
    let grouped = Group::<A>::new().with(Unit::<A>::get("get", "/a").handle(unit).namespace("ns"));
    let top_level = Group::<TopLevelG>::new().with(
        Unit::<TopLevelG>::get("get", "/b")
            .handle(unit)
            .namespace("ns"),
    );
    let router = Router::new().group(grouped).group(top_level);
    router.validate().unwrap();
    assert_eq!(router.endpoints()[0].operation_id(), "ns.a.get");
    assert_eq!(router.endpoints()[1].operation_id(), "ns.get");
}

#[test]
fn the_last_namespace_wins() {
    let endpoint = Endpoint::<Input>::get("ping", "/ping")
        .handle(unit)
        .namespace("first")
        .namespace("second");
    assert_eq!(endpoint.operation_id(), "second.ping");
}

#[test]
fn operation_ids_are_unique_within_a_namespace() {
    let router = Router::new()
        .with(
            Endpoint::<Input>::get("same", "/a")
                .handle(unit)
                .namespace("ns"),
        )
        .with(
            Endpoint::<Input>::post("same", "/b")
                .handle(unit)
                .namespace("ns"),
        );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateIdentifier
    );
}

#[tokio::test]
async fn the_client_finds_a_namespaced_endpoint_by_its_id() {
    const PING: Endpoint<Input, response::Ok<String>> = Endpoint::get("ping", "/ping");
    let ping = PING
        .handle(|_req| async { Ok(Responses::new("pong".to_owned())) })
        .namespace("ns");
    let client = ruse::test::client(Router::new().nest("/v1", Router::new().with(ping)));
    let reply = PING
        .call(
            &client,
            ruse::client::Args::new((), (), (), ruse::NoPayload),
        )
        .await
        .unwrap();
    assert_eq!(reply.take::<String, _>().unwrap(), "pong");
}
// Decode error scopes -------------------------------------------------------

#[derive(Serialize, Type)]
struct InnerError {
    message: String,
}

impl HttpStatus for InnerError {
    const STATUS: StatusCode = StatusCode::IM_A_TEAPOT;
}

impl From<DecodeError> for InnerError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

#[derive(Serialize, Type)]
struct OuterError {
    message: String,
}

impl HttpStatus for OuterError {
    const STATUS: StatusCode = StatusCode::CONFLICT;
}

impl From<DecodeError> for OuterError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

#[derive(Deserialize, Type)]
struct Payload {
    #[allow(dead_code)]
    name: String,
}

/// The two replacements' declarations. A replacement must be one of the
/// endpoint's errors, so each shape carries the one its scope resolves to.
type InnerApi<G = ()> =
    Endpoint<Input<(), (), (), Json<Payload>>, (), (response::Of<InnerError>,), G>;
type OuterApi<G = ()> =
    Endpoint<Input<(), (), (), Json<Payload>>, (), (response::Of<OuterError>,), G>;

async fn inner_payload(_req: RequestOf<InnerApi>) -> ReplyOf<InnerApi> {
    Ok(Responses::empty())
}

async fn outer_payload(_req: RequestOf<OuterApi>) -> ReplyOf<OuterApi> {
    Ok(Responses::empty())
}

fn inner_payload_at(id: &'static str, path: &'static str) -> ErasedEndpoint {
    InnerApi::<()>::post(id, path).handle(inner_payload)
}

fn outer_payload_at(id: &'static str, path: &'static str) -> ErasedEndpoint {
    OuterApi::<()>::post(id, path).handle(outer_payload)
}

async fn bad_json(router: &Router, path: &str) -> Reply {
    send(
        router,
        "POST",
        path,
        &[("content-type", "application/json")],
        b"{",
    )
    .await
}

#[tokio::test]
async fn merged_router_decode_errors_are_scoped_to_their_endpoints() {
    let inner = Router::new()
        .with(inner_payload_at("inner", "/inner"))
        .on_decode_error::<InnerError>();
    let outer = Router::new()
        .with(outer_payload_at("outer", "/outer"))
        .on_decode_error::<OuterError>()
        .merge(inner);

    assert_eq!(
        bad_json(&outer, "/inner").await.status,
        StatusCode::IM_A_TEAPOT
    );
    assert_eq!(
        bad_json(&outer, "/outer").await.status,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn a_group_decode_error_sits_between_endpoint_and_router() {
    let group = Group::<G>::new()
        .on_decode_error::<InnerError>()
        .with(InnerApi::<G>::post("grouped", "/grouped").handle(inner_payload))
        .with(
            OuterApi::<G>::post("own", "/own")
                .on_decode_error::<OuterError>()
                .handle(outer_payload),
        );
    let router = Router::new().group(group);
    // The router default is the least specific, and the group's 418 beats it.
    let router = router.on_decode_error::<OuterError>();

    assert_eq!(
        bad_json(&router, "/grouped").await.status,
        StatusCode::IM_A_TEAPOT
    );
    assert_eq!(bad_json(&router, "/own").await.status, StatusCode::CONFLICT);
    assert_eq!(
        router
            .on_decode_error_for(&router.endpoints()[0])
            .unwrap()
            .status(),
        StatusCode::IM_A_TEAPOT
    );
}

// Fallbacks -----------------------------------------------------------------

fn text(status: StatusCode, body: &'static str) -> HttpResponse<Body> {
    let mut response = HttpResponse::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain"),
    );
    response
}

#[tokio::test]
async fn a_fallback_serves_unmatched_paths() {
    let router = Router::new()
        .with(Endpoint::<Input>::get("known", "/known").handle(unit))
        .fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "fallback") });

    let reply = send(&router, "GET", "/missing", &[], b"").await;
    assert_eq!(reply.status, StatusCode::NOT_ACCEPTABLE);
    assert_eq!(reply.text(), "fallback");

    let reply = send(&router, "GET", "/known", &[], b"").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);

    // A known path with the wrong method is still a 405, not a fallback.
    let reply = send(&router, "POST", "/known", &[], b"").await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn a_nested_fallback_under_a_parametrised_prefix_is_reached() {
    // Regression: a fallback's prefix was compared as a literal string, so a
    // prefix declaring `:params` like `/org/:org` never matched a real path.
    // The scope is now matched segment by segment, like the routes under it.
    let inner = Router::new().fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "inner") });
    let router = Router::new().nest("/org/:org", inner);

    assert_eq!(
        send(&router, "GET", "/org/acme/missing", &[], b"")
            .await
            .text(),
        "inner"
    );
    assert_eq!(
        send(&router, "GET", "/org/acme", &[], b"").await.text(),
        "inner",
        "the prefix itself is under the fallback"
    );
    assert_eq!(
        send(&router, "GET", "/org", &[], b"").await.status,
        StatusCode::NOT_FOUND,
        "a shorter path is outside the prefix"
    );
}

#[tokio::test]
async fn a_nested_fallback_receives_a_path_relative_to_its_prefix() {
    let inner = Router::new().fallback(|request: HttpRequest<Body>| async move {
        let mut target = request.uri().path().to_owned();
        if let Some(query) = request.uri().query() {
            target.push('?');
            target.push_str(query);
        }
        HttpResponse::new(Body::from(target))
    });
    let router = Router::new().nest("/docs", inner);

    assert_eq!(
        send(&router, "GET", "/docs/assets/app.js?v=1", &[], b"")
            .await
            .text(),
        "/assets/app.js?v=1"
    );
    assert_eq!(
        send(&router, "GET", "/docs?tab=home", &[], b"")
            .await
            .text(),
        "/?tab=home"
    );
    assert_eq!(send(&router, "GET", "/docs", &[], b"").await.text(), "/");
}

#[tokio::test]
async fn a_nested_fallback_strips_a_prefix_with_empty_segments() {
    let inner = Router::new().fallback(|request: HttpRequest<Body>| async move {
        HttpResponse::new(Body::from(request.uri().path().to_owned()))
    });
    let router = Router::new().nest("/a//b", inner);

    assert_eq!(send(&router, "GET", "/a//b/x", &[], b"").await.text(), "/x");
}

#[tokio::test]
async fn a_nested_fallback_is_scoped_to_its_prefix() {
    let inner = Router::new()
        .with(Endpoint::<Input>::get("inner", "/inner").handle(unit))
        .fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "inner") });
    let router = Router::new().nest("/v1", inner);

    assert_eq!(
        send(&router, "GET", "/v1/missing", &[], b"").await.text(),
        "inner"
    );
    assert_eq!(
        send(&router, "GET", "/missing", &[], b"").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&router, "GET", "/v1/inner", &[], b"").await.status,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn the_longest_fallback_prefix_wins() {
    let inner = Router::new().fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "inner") });
    let router = Router::new()
        .nest("/v1", inner)
        .fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "root") });

    assert_eq!(
        send(&router, "GET", "/v1/missing", &[], b"").await.text(),
        "inner"
    );
    assert_eq!(
        send(&router, "GET", "/missing", &[], b"").await.text(),
        "root"
    );
}

#[tokio::test]
async fn a_merged_fallback_applies_at_the_root() {
    let inner = Router::new().fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "merged") });
    let router = Router::new().merge(inner);
    assert_eq!(
        send(&router, "GET", "/missing", &[], b"").await.text(),
        "merged"
    );
}

#[test]
fn two_fallbacks_at_the_same_prefix_fail_validation() {
    let same_root = Router::new()
        .fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "a") })
        .fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "b") });
    assert_eq!(
        same_root.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateFallback
    );

    let merged = Router::new()
        .fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "a") })
        .merge(Router::new().fallback(|_req| async { text(StatusCode::NOT_ACCEPTABLE, "b") }));
    assert_eq!(
        merged.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateFallback
    );
}

// State ---------------------------------------------------------------------
//
// State is a `Provide<T>` middleware: declared in the stack, supplied with a
// `State<T>` layer, and read from `req.provided`.

#[derive(Clone)]
struct Config {
    name: &'static str,
}

#[derive(Deserialize, Serialize, Type)]
struct Greeting {
    name: String,
}

struct Configured;
impl GroupDef for Configured {
    const ID: &'static str = "configured";
    type Api = ();
    type Middleware = (Provide<Config>,);
}

type GreetApi = Endpoint<Input, response::Ok<Greeting>, (), Configured>;
type OwnStateApi = Endpoint<Input, response::Ok<Greeting>, (), With<(), (Provide<Config>,)>>;

async fn greet(req: RequestOf<GreetApi>) -> ReplyOf<GreetApi> {
    Ok(Responses::new(Greeting {
        name: req.provided.get::<Config, _>().name.to_owned(),
    }))
}

async fn greet_own(req: RequestOf<OwnStateApi>) -> ReplyOf<OwnStateApi> {
    Ok(Responses::new(Greeting {
        name: req.provided.get::<Config, _>().name.to_owned(),
    }))
}

fn own_state(id: &'static str, path: &'static str, name: &'static str) -> ErasedEndpoint {
    OwnStateApi::get(id, path).handle_with((State(Config { name }),), greet_own)
}

#[tokio::test]
async fn a_group_provides_state() {
    let group = Group::<Configured>::new()
        .with(GreetApi::get("grouped", "/grouped").handle(greet))
        .state(Config { name: "group" });
    let router = Router::new().group(group);
    router.validate().unwrap();

    let greeting: Greeting = send(&router, "GET", "/grouped", &[], b"").await.json();
    assert_eq!(greeting.name, "group");
}

#[tokio::test]
async fn an_endpoint_provides_its_own_state() {
    let router = Router::new()
        .with(own_state("first", "/first", "first"))
        .with(own_state("second", "/second", "second"));

    let first: Greeting = send(&router, "GET", "/first", &[], b"").await.json();
    assert_eq!(first.name, "first");
    let second: Greeting = send(&router, "GET", "/second", &[], b"").await.json();
    assert_eq!(second.name, "second");
}

#[tokio::test]
async fn merged_routers_keep_their_endpoints_state() {
    let inner = Router::new().with(own_state("inner", "/inner", "inner"));
    let router = Router::new()
        .with(own_state("outer", "/outer", "outer"))
        .merge(inner);

    let inner: Greeting = send(&router, "GET", "/inner", &[], b"").await.json();
    assert_eq!(inner.name, "inner");
    let outer: Greeting = send(&router, "GET", "/outer", &[], b"").await.json();
    assert_eq!(outer.name, "outer");
}

#[tokio::test]
async fn a_raw_handler_reads_state_and_the_body() {
    type RawStateApi =
        Endpoint<Input<(), (), (), Body>, response::Ok<Greeting>, (), With<(), (Provide<Config>,)>>;

    let router = Router::new().with(RawStateApi::post("raw", "/raw").handle_with(
        (State(Config { name: "raw" }),),
        |req| async move {
            let name = req.provided.get::<Config, _>().name;
            let bytes = req.payload.collect().await.unwrap();
            Ok(Responses::new(Greeting {
                name: format!("{name}:{}", String::from_utf8_lossy(&bytes)),
            }))
        },
    ));

    let reply = send(&router, "POST", "/raw", &[], b"hello").await;
    let greeting: Greeting = reply.json();
    assert_eq!(greeting.name, "raw:hello");
}

// Nested routers ------------------------------------------------------------

#[tokio::test]
async fn a_nested_handler_decodes_parameters_from_the_full_path() {
    let group =
        Group::<Org>::new().with(GetOrgUserApi::get("get", "/items/:id").handle(get_org_user));
    let inner = Router::new().group(group);
    let router = Router::new().nest("/v1", inner);
    router.validate().unwrap();

    assert_eq!(router.endpoints()[0].path(), "/v1/org/:org/items/:id");
    let echo: Echo = send(&router, "GET", "/v1/org/acme/items/7", &[], b"")
        .await
        .json();
    assert_eq!(echo.org, "acme");
    assert_eq!(echo.id, 7);
}

// A builder call pushes an annotation, so a later one with the same key
// replaces an earlier one for single-valued keys. `get_all` still exposes
// every value in insertion order.
#[test]
fn a_later_annotation_replaces_an_earlier_one() {
    let endpoint = Unit::<G>::get("ping", "/ping")
        .annotate(Annotation::str::<Note>("endpoint first"))
        .annotate(Annotation::str::<Note>("endpoint second"))
        .handle(unit);
    let group = Group::<G>::new()
        .annotate(Annotation::str::<Note>("group first"))
        .annotate(Annotation::str::<Note>("group second"))
        .annotate_endpoints(Annotation::str::<Note>("default first"))
        .annotate_endpoints(Annotation::str::<Note>("default second"))
        .with(endpoint);
    let router = Router::new()
        .annotate(Annotation::str::<Note>("router first"))
        .annotate(Annotation::str::<Note>("router second"))
        .group(group);

    let text = |annotation: Option<Annotation>| annotation.and_then(Annotation::as_str);

    assert_eq!(
        text(router.annotations().get::<Note>()),
        Some("router second")
    );
    let endpoint = &router.endpoints()[0];
    assert_eq!(
        text(endpoint.group().unwrap().annotations().get::<Note>()),
        Some("group second")
    );
    assert_eq!(text(endpoint.annotation::<Note>()), Some("endpoint second"));
    assert_eq!(notes(endpoint), ["default second", "endpoint second"]);

    let all = endpoint
        .annotations()
        .get_all::<Note>()
        .filter_map(Annotation::as_str)
        .collect::<Vec<_>>();
    assert_eq!(all, ["endpoint first", "endpoint second"]);
}

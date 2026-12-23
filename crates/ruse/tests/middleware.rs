//! Typed middleware: groups, APIs, layers, provided values and errors.

use std::sync::{Arc, Mutex};

use http::{HeaderValue, Response as HttpResponse};
use ruse::{
    Api, ApiDef, Body, Endpoint, Errors, Group, GroupDef, Input, Layer, LayerRequest, Middleware,
    Next, NoPayload, Provide, ReplyOf, RequestOf, Responses, Router, With,
    client::{Args, ClientError},
    errors::{Forbidden, NotFound, Unauthorized},
    response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Debug, Serialize, Deserialize, Type)]
struct UserPath {
    id: u32,
}

// Declarations ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestId(String);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Session {
    user: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tenant(String);

/// API-wide: every request gets an id.
struct Ids;
impl Middleware for Ids {
    type Provides = (RequestId,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

/// Group-wide: a session from the `authorization` header.
struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
    type Security = ();
}

/// Endpoint-level: a tenant derived from the session.
struct TenantFromSession;
impl Middleware for TenantFromSession {
    type Provides = (Tenant,);
    type Requires = (Session,);
    type Errors = response::Of<Forbidden>;
    type Security = ();
}

struct MyApi;
impl ApiDef for MyApi {
    type Middleware = (Ids,);
    type Policy = ();
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = MyApi;
    type Middleware = (SessionAuth,);
}

/// A group without an API, for `Router::group`.
struct Public;
impl GroupDef for Public {
    const ID: &'static str = "public";
    type Api = ();
    type Middleware = (SessionAuth,);
}

// Layers ---------------------------------------------------------------------

type Trace = Arc<Mutex<Vec<&'static str>>>;

struct IdsLayer(Trace);
impl Layer for IdsLayer {
    type Middleware = Ids;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Ids>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        self.0.lock().unwrap().push("ids");
        let mut response = next.run(request, (RequestId("req-1".into()),)).await;
        response
            .headers_mut()
            .insert("x-request-id", HeaderValue::from_static("req-1"));
        Ok(response)
    }
}

struct SessionAuthLayer(Trace);
impl Layer for SessionAuthLayer {
    type Middleware = SessionAuth;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<SessionAuth>,
    ) -> Result<HttpResponse<Body>, Errors<response::Of<Unauthorized>>> {
        self.0.lock().unwrap().push("auth");
        let Some(user) = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
        else {
            return Err(Errors::new(Unauthorized));
        };
        let session = Session {
            user: user.to_owned(),
        };
        Ok(next.run(request, (session,)).await)
    }
}

struct TenantLayer(Trace);
impl Layer for TenantLayer {
    type Middleware = TenantFromSession;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<TenantFromSession>,
    ) -> Result<HttpResponse<Body>, Errors<response::Of<Forbidden>>> {
        self.0.lock().unwrap().push("tenant");
        let session: &Session = next.get();
        if session.user == "mallory" {
            return Err(Errors::new(Forbidden));
        }
        let tenant = Tenant(format!("{}-org", session.user));
        Ok(next.run(request, (tenant,)).await)
    }
}

// Endpoints ------------------------------------------------------------------

type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>, response::Of<NotFound>, Users>;
const GET_USER: GetUserApi = Endpoint::get("getUser", "/:id");

type TenantApi = Endpoint<Input, response::Ok<String>, (), With<Users, (TenantFromSession,)>>;
const TENANT: TenantApi = Endpoint::get("tenant", "/me/tenant");

type WhoamiApi = Endpoint<Input, response::Ok<String>, (), Public>;
const WHOAMI: WhoamiApi = Endpoint::get("whoami", "/whoami");

type LoneApi = Endpoint<Input, response::Ok<String>, (), With<(), (SessionAuth,)>>;
const LONE: LoneApi = Endpoint::get("lone", "/lone");

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    let session: &Session = req.provided.get();
    let id: &RequestId = req.provided.get();
    assert_eq!(id.0, "req-1");
    match req.path.id {
        1 => Ok(Responses::new(User {
            id: 1,
            name: session.user.clone(),
        })),
        // A handler can fail with its middleware's errors too.
        2 => Err(Errors::new(Unauthorized)),
        _ => Err(Errors::new(NotFound)),
    }
}

fn router(trace: &Trace) -> Router {
    let users = Group::<Users>::new()
        .with(GET_USER.handle(get_user))
        .with(
            TENANT.handle_with((TenantLayer(trace.clone()),), |req| async move {
                let tenant: &Tenant = req.provided.get();
                Ok(Responses::new(tenant.0.clone()))
            }),
        )
        // Supplied after the endpoints: builder order doesn't matter.
        .middleware(SessionAuthLayer(trace.clone()));

    let public = Group::<Public>::new()
        .middleware(SessionAuthLayer(trace.clone()))
        .with(WHOAMI.handle(|req| async move {
            Ok(Responses::new(
                req.provided.get::<Session, _>().user.clone(),
            ))
        }));

    Api::<MyApi>::new()
        .group(users)
        .middleware(IdsLayer(trace.clone()))
        .into_router()
        .group(public)
        .with(
            LONE.handle_with((SessionAuthLayer(trace.clone()),), |req| async move {
                Ok(Responses::new(
                    req.provided.get::<Session, _>().user.clone(),
                ))
            }),
        )
}

fn client(
    trace: &Trace,
    user: Option<&'static str>,
) -> ruse::client::Client<ruse::test::RouterTransport> {
    let client = ruse::test::client(router(trace));
    match user {
        Some(user) => client.map_request(move |_cx, mut request| {
            request.headers_mut().insert(
                "authorization",
                HeaderValue::from_str(&format!("Bearer {user}")).unwrap(),
            );
            std::future::ready(request)
        }),
        None => client,
    }
}

fn user(id: u32) -> Args<Input<UserPath>> {
    Args::new(UserPath { id }, (), (), NoPayload)
}

fn none() -> Args<Input> {
    Args::new((), (), (), NoPayload)
}

// Tests ----------------------------------------------------------------------

#[test]
fn the_router_validates() {
    router(&Trace::default()).validate().unwrap();
}

#[test]
fn erased_endpoints_document_middleware() {
    let router = router(&Trace::default());
    let get_user = router
        .endpoints()
        .iter()
        .find(|endpoint| endpoint.id() == "getUser")
        .unwrap();
    assert_eq!(get_user.path(), "/users/:id");
    assert_eq!(get_user.operation_id(), "users.getUser");
    let statuses: Vec<u16> = get_user
        .errors()
        .iter()
        .map(|meta| meta.status().as_u16())
        .collect();
    assert_eq!(statuses, [404, 401]);
    let names: Vec<&str> = get_user.middleware().collect();
    assert!(names[0].ends_with("Ids") && names[1].ends_with("SessionAuth"));
}

#[tokio::test]
async fn middleware_provides_values_in_order() {
    let trace = Trace::default();
    let client = client(&trace, Some("alice"));

    let (user, parts) = GET_USER.call_with_raw(&client, user(1)).await.unwrap();
    assert_eq!(
        user.take::<User, _>().unwrap(),
        User {
            id: 1,
            name: "alice".into()
        }
    );
    // The API's layer is outermost and sees the response last.
    assert_eq!(parts.headers["x-request-id"], "req-1");
    assert_eq!(*trace.lock().unwrap(), ["ids", "auth"]);

    trace.lock().unwrap().clear();
    let tenant = TENANT.call(&client, none()).await.unwrap();
    assert_eq!(tenant.take::<String, _>().unwrap(), "alice-org");
    assert_eq!(*trace.lock().unwrap(), ["ids", "auth", "tenant"]);
}

#[tokio::test]
async fn middleware_errors_short_circuit_and_come_back_typed() {
    let trace = Trace::default();

    let Err(ClientError::Declared(errors)) = GET_USER.call(&client(&trace, None), user(1)).await
    else {
        panic!("expected the middleware's error");
    };
    assert!(errors.is::<Unauthorized, _>());
    assert_eq!(*trace.lock().unwrap(), ["ids", "auth"]);

    let Err(ClientError::Declared(errors)) =
        TENANT.call(&client(&trace, Some("mallory")), none()).await
    else {
        panic!("expected the endpoint-level middleware's error");
    };
    assert!(errors.is::<Forbidden, _>());
}

#[tokio::test]
async fn handlers_return_endpoint_and_middleware_errors() {
    let client = client(&Trace::default(), Some("alice"));

    let Err(ClientError::Declared(errors)) = GET_USER.call(&client, user(2)).await else {
        panic!("expected the middleware's error from the handler");
    };
    assert!(errors.is::<Unauthorized, _>());

    let Err(ClientError::Declared(errors)) = GET_USER.call(&client, user(3)).await else {
        panic!("expected the endpoint's error");
    };
    assert!(errors.is::<NotFound, _>());
}

#[tokio::test]
async fn groups_without_an_api_and_groupless_endpoints_run_middleware() {
    let trace = Trace::default();
    let client = client(&trace, Some("bob"));

    let whoami = WHOAMI.call(&client, none()).await.unwrap();
    assert_eq!(whoami.take::<String, _>().unwrap(), "bob");

    let lone = LONE.call(&client, none()).await.unwrap();
    assert_eq!(lone.take::<String, _>().unwrap(), "bob");

    let Err(ClientError::Declared(errors)) =
        LONE.call(&ruse::test::client(router(&trace)), none()).await
    else {
        panic!("expected the groupless endpoint's middleware error");
    };
    assert!(errors.is::<Unauthorized, _>());
}

#[test]
fn the_group_prefix_is_part_of_the_url() {
    assert_eq!(GET_USER.url(&UserPath { id: 7 }, &()), "/users/7");
    assert_eq!(TENANT.url(&(), &()), "/users/me/tenant");
}

#[test]
fn endpoints_without_middleware_keep_their_errors() {
    type Plain = Endpoint<Input, response::Ok<()>, response::Of<NotFound>>;
    fn same<A: ruse::Specifies<B>, B>() {}
    same::<ruse::MergedErrors<Plain>, response::Of<NotFound>>();
}

// A middleware whose `Errors` is `()`, such as `Provide<T>` for state, adds
// nothing to an endpoint's errors (#6). Before 1e57b88 it wrapped them in
// `Merge<Err, Merge<(), ()>>`, so a handler that spelled out its return type
// stopped compiling once its group gained state.

/// Compiles only when `A` and `B` are the same type.
trait Same<B> {}
impl<T> Same<T> for T {}
fn assert_same<A: Same<B>, B>() {}

#[derive(Clone)]
struct Config;

#[derive(Clone)]
struct Pool;

#[derive(Clone)]
struct Clock;

/// API-wide middleware that only provides values.
struct StatefulApi;
impl ApiDef for StatefulApi {
    type Middleware = (Ids, Provide<Config>);
    type Policy = ();
}

/// A group whose only middleware is state, under no API.
struct Stateful;
impl GroupDef for Stateful {
    const ID: &'static str = "stateful";
    type Api = ();
    type Middleware = (Provide<Pool>,);
}

/// A group with state under an API with state.
struct StatefulInApi;
impl GroupDef for StatefulInApi {
    const ID: &'static str = "stateful_in_api";
    type Api = StatefulApi;
    type Middleware = (Provide<Pool>,);
}

type FindApi = Endpoint<Input, response::Ok<String>, response::Of<NotFound>, Stateful>;
type StackedApi = Endpoint<
    Input,
    response::Ok<String>,
    response::Of<NotFound>,
    With<StatefulInApi, (Provide<Clock>,)>,
>;
type NoErrorsApi = Endpoint<Input, response::Ok<String>, (), Stateful>;

#[test]
fn unit_error_middleware_keep_a_group_endpoints_errors() {
    assert_same::<ruse::MergedErrors<FindApi>, response::Of<NotFound>>();
    assert_same::<
        ReplyOf<FindApi>,
        ruse::Result<Responses<response::Ok<String>>, Errors<response::Of<NotFound>>>,
    >();

    assert_same::<ruse::MergedErrors<NoErrorsApi>, ()>();
    assert_same::<ReplyOf<NoErrorsApi>, ruse::Result<Responses<response::Ok<String>>>>();
}

#[test]
fn unit_error_middleware_keep_an_api_group_endpoint_stacks_errors() {
    assert_same::<ruse::MergedErrors<StackedApi>, response::Of<NotFound>>();
    assert_same::<
        ReplyOf<StackedApi>,
        ruse::Result<Responses<response::Ok<String>>, Errors<response::Of<NotFound>>>,
    >();
}

// Handlers that spell out their return type instead of using `ReplyOf`.

async fn find(
    req: RequestOf<FindApi>,
) -> ruse::Result<Responses<response::Ok<String>>, Errors<response::Of<NotFound>>> {
    let _: &Pool = req.provided.get::<Pool, _>();
    Err(Errors::new(NotFound))
}

async fn no_errors(req: RequestOf<NoErrorsApi>) -> ruse::Result<Responses<response::Ok<String>>> {
    let _: &Pool = req.provided.get::<Pool, _>();
    Ok(Responses::new("ok".to_owned()))
}

#[tokio::test]
async fn handlers_in_a_stateful_group_spell_out_their_reply() {
    let group = Group::<Stateful>::new()
        .with(FindApi::get("find", "/find").handle(find))
        .with(NoErrorsApi::get("no_errors", "/no-errors").handle(no_errors))
        .state(Pool);
    let router = Router::new().group(group);
    router.validate().unwrap();

    let response = router
        .handle(http::Request::get("/find").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
    let response = router
        .handle(
            http::Request::get("/no-errors")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), http::StatusCode::OK);
}
#[tokio::test]
async fn streamed_responses_pass_through_middleware() {
    use futures_util::stream;

    struct Downloads;
    impl GroupDef for Downloads {
        const ID: &'static str = "downloads";
        type Api = ();
        type Middleware = (Provide<&'static str>,);
    }

    type DownloadApi = Endpoint<Input, response::Ok<Body>, (), Downloads>;

    let router = Router::new().group(Group::<Downloads>::new().state("chunk").with(
        DownloadApi::get("download", "/download").handle(|req| async move {
            let chunk: &'static str = req.provided.get::<&'static str, _>();
            let chunks = stream::iter([chunk, "-", chunk].map(|part| {
                Ok::<_, std::convert::Infallible>(bytes::Bytes::from_static(part.as_bytes()))
            }));
            Ok(Responses::new(Body::from_stream(chunks).with_length(11)))
        }),
    ));

    let response = router
        .handle(
            http::Request::builder()
                .uri("/download")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let mut body = response.into_body();
    assert_eq!(body.size_hint().exact(), Some(11));
    let mut chunks = Vec::new();
    while let Some(chunk) = body.chunk().await {
        chunks.push(chunk.unwrap());
    }
    assert_eq!(chunks, ["chunk", "-", "chunk"], "chunks arrive one by one");
}

// API policies and scopes ----------------------------------------------------

struct Access;
impl Middleware for Access {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = ();
    const SCOPES: &'static [&'static str] = &["things:read"];
}

/// An API whose endpoints must declare exactly `Access` as their own
/// middleware.
struct GuardedApi;
impl ApiDef for GuardedApi {
    type Middleware = ();
    type Policy = AccessOnly;
}
struct AccessOnly;
impl<Rest> ruse::middleware::Admits<ruse::middleware::list::Cons<Access, Rest>> for AccessOnly {}

struct Guarded;
impl GroupDef for Guarded {
    const ID: &'static str = "guarded";
    type Api = GuardedApi;
    type Middleware = ();
}

struct AccessLayer;
impl Layer for AccessLayer {
    type Middleware = Access;
    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Access>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, ()).await)
    }
}

#[test]
fn endpoint_scopes_are_exposed() {
    let endpoint =
        Endpoint::<Input, response::Ok<String>, (), With<Guarded, (Access,)>>::get("x", "/x")
            .handle_with((AccessLayer,), |_| async {
                Ok(Responses::new(String::new()))
            });
    let router = Api::<GuardedApi>::new().group(Group::<Guarded>::new().with(endpoint));
    let router: Router = router.into_router();
    assert_eq!(
        router.endpoints()[0].scopes().collect::<Vec<_>>(),
        vec!["things:read"]
    );
}

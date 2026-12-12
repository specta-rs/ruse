//! Typed middleware declarations: groups, merged errors and the client.
//!
//! Handlers for endpoints with middleware come with the middleware runtime,
//! so the server side here is a plain endpoint that answers the way the
//! middleware would.

use ruse::{
    ApiDef, Endpoint, EndpointTypes, Errors, GroupDef, Middleware, NoPayload, Path, ReplyOf,
    RequestOf, Responses, Router, With,
    client::{Args, ClientError},
    errors::{Forbidden, NotFound, Unauthorized},
    response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct User {
    id: u32,
}

#[derive(Debug, Serialize, Deserialize, Type)]
struct UserPath {
    id: u32,
}

struct Session;

struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
}

struct RateLimit;
impl Middleware for RateLimit {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<Forbidden>;
}

struct MyApi;
impl ApiDef for MyApi {
    type Middleware = ();
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = MyApi;
    type Middleware = (SessionAuth,);
}

type GetUserApi = Endpoint<Path<UserPath>, response::Ok<User>, response::Of<NotFound>, Users>;
const GET_USER: GetUserApi = Endpoint::get("getUser", "/:id");

type RateLimitedApi =
    Endpoint<Path<UserPath>, response::Ok<User>, response::Of<NotFound>, With<Users, (RateLimit,)>>;
const RATE_LIMITED: RateLimitedApi = Endpoint::get("getUser", "/:id");

// The server answers like `GET_USER` behind `SessionAuth` and `RateLimit`
// would: an ungrouped endpoint at the full path that declares every error.
type ServerApi = Endpoint<
    Path<UserPath>,
    response::Ok<User>,
    (
        response::Of<NotFound>,
        response::Of<Unauthorized>,
        response::Of<Forbidden>,
    ),
>;
const SERVER: ServerApi = Endpoint::get("getUser", "/users/:id");

async fn server(req: RequestOf<ServerApi>) -> ReplyOf<ServerApi> {
    match req.path.id {
        1 => Ok(Responses::new(User { id: 1 })),
        2 => Err(Errors::new(NotFound)),
        3 => Err(Errors::new(Unauthorized)),
        _ => Err(Errors::new(Forbidden)),
    }
}

fn client() -> ruse::client::Client<ruse::test::RouterTransport> {
    ruse::test::client(Router::new().with(SERVER.handle(server)))
}

fn args(id: u32) -> Args<Path<UserPath>> {
    Args::new(UserPath { id }, (), (), NoPayload)
}

#[test]
fn handlers_can_fail_with_endpoint_and_middleware_errors() {
    // `ReplyOf` includes the middleware's errors, so both build.
    let _: ReplyOf<GetUserApi> = Err(Errors::new(NotFound));
    let _: ReplyOf<GetUserApi> = Err(Errors::new(Unauthorized));
    let _: ReplyOf<RateLimitedApi> = Err(Errors::new(Forbidden));
    let _: ReplyOf<RateLimitedApi> = Err(Errors::new(Unauthorized));
}

#[test]
fn endpoints_without_middleware_keep_their_errors() {
    fn same<A: ruse::Specifies<B>, B>() {}
    same::<ruse::MergedErrors<ServerApi>, <ServerApi as EndpointTypes>::Err>();
}

#[test]
fn the_group_prefix_is_part_of_the_url() {
    assert_eq!(GET_USER.url(&UserPath { id: 7 }, &()), "/users/7");
    assert_eq!(RATE_LIMITED.url(&UserPath { id: 7 }, &()), "/users/7");
}

#[tokio::test]
async fn the_client_decodes_middleware_errors() {
    let client = client();

    let user = GET_USER.call(&client, args(1)).await.unwrap();
    assert_eq!(user.take::<User, _>().unwrap(), User { id: 1 });

    let Err(ClientError::Declared(errors)) = GET_USER.call(&client, args(2)).await else {
        panic!("expected the endpoint's error");
    };
    assert!(errors.is::<NotFound, _>());

    let Err(ClientError::Declared(errors)) = GET_USER.call(&client, args(3)).await else {
        panic!("expected the middleware's error");
    };
    assert_eq!(errors.take::<Unauthorized, _>().unwrap(), Unauthorized);

    // `GET_USER` doesn't run `RateLimit`, so its 403 is undeclared.
    let Err(ClientError::Unexpected { status, .. }) = GET_USER.call(&client, args(4)).await else {
        panic!("expected an undeclared status");
    };
    assert_eq!(status, 403);

    // The endpoint-level middleware adds it.
    let Err(ClientError::Declared(errors)) = RATE_LIMITED.call(&client, args(4)).await else {
        panic!("expected the endpoint-level middleware's error");
    };
    assert!(errors.is::<Forbidden, _>());
}

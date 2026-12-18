use http::Response as HttpResponse;
#[allow(unused_imports)]
use ruse::{
    Body, Endpoint, Errors, Group, GroupDef, Layer, LayerRequest, Middleware, Next, ReplyOf, RequestOf, Responses, Router, With, response, Input,
};

struct Session;

struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct SessionAuthLayer;
impl Layer for SessionAuthLayer {
    type Middleware = SessionAuth;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<SessionAuth>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, (Session,)).await)
    }
}

struct RateLimit;
impl Middleware for RateLimit {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct RateLimitLayer;
impl Layer for RateLimitLayer {
    type Middleware = RateLimit;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<RateLimit>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, ()).await)
    }
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = (SessionAuth,);
}

type PingApi = Endpoint<Input, response::Ok<()>, (), Users>;
const PING: PingApi = Endpoint::get("ping", "/ping");

type LimitedApi = Endpoint<Input, response::Ok<()>, (), With<Users, (RateLimit,)>>;
const LIMITED: LimitedApi = Endpoint::get("limited", "/limited");

async fn ping(_req: RequestOf<PingApi>) -> ReplyOf<PingApi> {
    Ok(Responses::new(()))
}

#[allow(dead_code)]
async fn limited(_req: RequestOf<LimitedApi>) -> ReplyOf<LimitedApi> {
    Ok(Responses::new(()))
}

fn main() {
    // `SessionAuth` has no layer, so the group isn't complete.
    let _ = Router::new().group(Group::<Users>::new().with(PING.handle(ping)));
}

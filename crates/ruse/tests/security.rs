//! Security schemes: decoding credentials and describing them.

// Most test layers check credentials without awaiting anything.
#![allow(clippy::unused_async_trait_impl)]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use http::{Request as HttpRequest, Response as HttpResponse, StatusCode};
use ruse::{
    Body, Endpoint, Errors, Group, GroupDef, Input, Layer, LayerRequest, Middleware, Next,
    Responses, Router,
    errors::{Forbidden, NotFound, Unauthorized},
    one_of::Two,
    response,
    security::{
        self, ApiKey, ApiKeyIn, ApiKeyName, AuthCx, AuthResult, Basic, Bearer, CredentialOf,
        Credentials, Name, Redacted, Scheme, SchemeKind, SchemeMeta, SecurityLayer,
    },
};

// Schemes --------------------------------------------------------------------

struct SessionToken;
impl Name for SessionToken {
    const NAME: &'static str = "session";
    const DESCRIPTION: Option<&'static str> = Some("A session token");
    const FORMAT: Option<&'static str> = Some("JWT");
}

struct Login;
impl Name for Login {
    const NAME: &'static str = "login";
}

struct HeaderKey;
impl Name for HeaderKey {
    const NAME: &'static str = "headerKey";
}
impl ApiKeyName for HeaderKey {
    const KEY: &'static str = "x-api-key";
    const LOCATION: ApiKeyIn = ApiKeyIn::Header;
}

struct QueryKey;
impl Name for QueryKey {
    const NAME: &'static str = "queryKey";
}
impl ApiKeyName for QueryKey {
    const KEY: &'static str = "key";
    const LOCATION: ApiKeyIn = ApiKeyIn::Query;
}

struct CookieKey;
impl Name for CookieKey {
    const NAME: &'static str = "cookieKey";
}
impl ApiKeyName for CookieKey {
    const KEY: &'static str = "session";
    const LOCATION: ApiKeyIn = ApiKeyIn::Cookie;
}

// Middleware -----------------------------------------------------------------

/// Who the layer saw, handed to the handler.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Who(String);

/// Declares a security middleware for `$schemes` whose layer turns the
/// credential into a `Who` with `$describe`, or fails with `401` when it's
/// empty.
macro_rules! secured {
    ($middleware:ident, $layer:ident, $schemes:ty, |$credential:ident| $describe:expr) => {
        struct $middleware;
        impl Middleware for $middleware {
            type Provides = (Who,);
            type Requires = ();
            type Errors = response::Of<Unauthorized>;
            type Security = $schemes;
        }

        struct $layer;
        impl SecurityLayer for $layer {
            type Middleware = $middleware;

            async fn authenticate(
                &self,
                $credential: CredentialOf<$middleware>,
                _cx: &mut AuthCx<'_, $middleware>,
            ) -> AuthResult<$middleware> {
                let who: Option<String> = $describe;
                match who {
                    Some(who) => Ok((Who(who),)),
                    None => Err(Errors::new(Unauthorized)),
                }
            }
        }
    };
}

fn non_empty(value: &Redacted<String>) -> Option<String> {
    (!value.expose().is_empty()).then(|| value.expose().clone())
}

secured!(BearerAuth, BearerLayer, (Bearer<SessionToken>,), |token| {
    non_empty(&token)
});
secured!(BasicAuth, BasicLayer, (Basic<Login>,), |credentials| {
    let Credentials { username, password } = credentials;
    (!username.is_empty()).then(|| format!("{username}:{}", password.expose()))
});
secured!(HeaderAuth, HeaderLayer, (ApiKey<HeaderKey>,), |key| {
    non_empty(&key)
});
secured!(QueryAuth, QueryLayer, (ApiKey<QueryKey>,), |key| non_empty(
    &key
));
secured!(CookieAuth, CookieLayer, (ApiKey<CookieKey>,), |key| {
    non_empty(&key)
});
secured!(
    EitherAuth,
    EitherLayer,
    (Bearer<SessionToken>, ApiKey<HeaderKey>),
    |credential| {
        match credential {
            Two::A(token) => non_empty(&token).map(|token| format!("bearer {token}")),
            Two::B(key) => non_empty(&key).map(|key| format!("key {key}")),
        }
    }
);

macro_rules! group {
    ($group:ident, $id:literal, $middleware:ident) => {
        struct $group;
        impl GroupDef for $group {
            const ID: &'static str = $id;
            type Api = ();
            type Middleware = ($middleware,);
        }
    };
}

group!(BearerGroup, "bearer", BearerAuth);
group!(BasicGroup, "basic", BasicAuth);
group!(HeaderGroup, "header", HeaderAuth);
group!(QueryGroup, "query", QueryAuth);
group!(CookieGroup, "cookie", CookieAuth);
group!(EitherGroup, "either", EitherAuth);

type WhoApi<G> = Endpoint<Input, response::Ok<String>, (), G>;

fn router() -> Router {
    Router::new()
        .group(Group::<BearerGroup>::new().middleware(BearerLayer).with(
            WhoApi::<BearerGroup>::get("who", "/bearer").handle(|req| async move {
                Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
            }),
        ))
        .group(Group::<BasicGroup>::new().middleware(BasicLayer).with(
            WhoApi::<BasicGroup>::get("who", "/basic").handle(|req| async move {
                Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
            }),
        ))
        .group(Group::<HeaderGroup>::new().middleware(HeaderLayer).with(
            WhoApi::<HeaderGroup>::get("who", "/header").handle(|req| async move {
                Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
            }),
        ))
        .group(Group::<QueryGroup>::new().middleware(QueryLayer).with(
            WhoApi::<QueryGroup>::get("who", "/query").handle(|req| async move {
                Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
            }),
        ))
        .group(Group::<CookieGroup>::new().middleware(CookieLayer).with(
            WhoApi::<CookieGroup>::get("who", "/cookie").handle(|req| async move {
                Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
            }),
        ))
        .group(Group::<EitherGroup>::new().middleware(EitherLayer).with(
            WhoApi::<EitherGroup>::get("who", "/either").handle(|req| async move {
                Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
            }),
        ))
}

async fn send(uri: &str, headers: &[(&str, &str)]) -> (StatusCode, String) {
    let mut builder = HttpRequest::builder().method("GET").uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router().handle(builder.body(Body::empty()).unwrap()).await;
    let status = response.status();
    let body = response.into_body().collect().await.unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    // The handler's `String` is JSON; the 401 is a tagged object.
    let text = serde_json::from_str::<String>(&text).unwrap_or(text);
    (status, text)
}

// Tests ----------------------------------------------------------------------

#[test]
fn the_router_validates() {
    router().validate().unwrap();
}

#[tokio::test]
async fn bearer_tokens_are_read_case_insensitively() {
    assert_eq!(
        send("/bearer", &[("authorization", "Bearer abc")]).await,
        (StatusCode::OK, "abc".into())
    );
    assert_eq!(
        send("/bearer", &[("authorization", "bEaReR   abc")])
            .await
            .1,
        "abc"
    );
    assert_eq!(
        send("/bearer", &[("authorization", "Basic abc")]).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(send("/bearer", &[]).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send("/bearer", &[]).await.1, r#"{"_tag":"Unauthorized"}"#);
}

#[tokio::test]
async fn basic_credentials_split_at_the_first_colon() {
    // `alice:pa:ss`
    assert_eq!(
        send("/basic", &[("authorization", "Basic YWxpY2U6cGE6c3M=")])
            .await
            .1,
        "alice:pa:ss"
    );
    assert_eq!(
        send("/basic", &[("authorization", "Basic not-base64!")])
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    // `alice` has no colon, so it isn't a credential.
    assert_eq!(
        send("/basic", &[("authorization", "Basic YWxpY2U=")])
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn api_keys_are_read_from_headers_queries_and_cookies() {
    assert_eq!(send("/header", &[("x-api-key", "k1")]).await.1, "k1");
    assert_eq!(send("/query?key=k%202", &[]).await.1, "k 2");
    assert_eq!(
        send("/cookie", &[("cookie", "other=x; session=k3")])
            .await
            .1,
        "k3"
    );
    assert_eq!(send("/header", &[]).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send("/query", &[]).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send("/cookie", &[]).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn several_schemes_try_credentials_in_declaration_order() {
    assert_eq!(
        send("/either", &[("authorization", "Bearer t")]).await.1,
        "bearer t"
    );
    assert_eq!(send("/either", &[("x-api-key", "k")]).await.1, "key k");
    assert_eq!(
        send(
            "/either",
            &[("authorization", "Bearer t"), ("x-api-key", "k")]
        )
        .await
        .1,
        "bearer t",
        "declaration order wins"
    );
    // An empty bearer token isn't present, so the key is tried.
    assert_eq!(
        send(
            "/either",
            &[("authorization", "Bearer "), ("x-api-key", "k")]
        )
        .await
        .1,
        "key k"
    );
    assert_eq!(send("/either", &[]).await.0, StatusCode::UNAUTHORIZED);
}

#[test]
fn endpoints_describe_their_security() {
    let router = router();
    let bearer = router
        .endpoints()
        .iter()
        .find(|e| e.path() == "/bearer")
        .unwrap();
    let requirements: Vec<_> = bearer.security().collect();
    assert_eq!(requirements.len(), 1);
    assert_eq!(requirements[0][0].name, "session");
    assert_eq!(requirements[0][0].description, Some("A session token"));
    assert_eq!(
        requirements[0][0].kind,
        SchemeKind::Bearer {
            format: Some("JWT")
        }
    );

    let either = router
        .endpoints()
        .iter()
        .find(|e| e.path() == "/either")
        .unwrap();
    let names: Vec<_> = either
        .security()
        .flat_map(|schemes| schemes.iter().map(|s| s.name))
        .collect();
    assert_eq!(names, ["session", "headerKey"]);

    let statuses: Vec<u16> = bearer
        .errors()
        .iter()
        .map(|meta| meta.status().as_u16())
        .collect();
    assert_eq!(statuses, [401]);
}

#[test]
fn redacted_values_stay_out_of_debug_output() {
    let secret = Redacted::new("hunter2".to_owned());
    assert_eq!(format!("{secret:?}"), "Redacted(..)");
    let credentials = Credentials {
        username: "alice".into(),
        password: Redacted::new("hunter2".into()),
    };
    assert!(!format!("{credentials:?}").contains("hunter2"));
}

#[test]
fn api_key_cookies_are_http_only_and_secure() {
    let cookie = ApiKey::<CookieKey>::cookie("k3");
    let header = cookie.to_header_value();
    let header = header.to_str().unwrap();
    assert!(header.starts_with("session=k3"), "{header}");
    assert!(header.contains("HttpOnly"), "{header}");
    assert!(header.contains("Secure"), "{header}");
}

// Client ---------------------------------------------------------------------

fn none() -> ruse::client::Args<Input> {
    ruse::client::Args::new((), (), (), ruse::NoPayload)
}

const BEARER: WhoApi<BearerGroup> = Endpoint::get("who", "/bearer");
const BASIC: WhoApi<BasicGroup> = Endpoint::get("who", "/basic");
const HEADER: WhoApi<HeaderGroup> = Endpoint::get("who", "/header");
const QUERY: WhoApi<QueryGroup> = Endpoint::get("who", "/query");
const COOKIE: WhoApi<CookieGroup> = Endpoint::get("who", "/cookie");
const EITHER: WhoApi<EitherGroup> = Endpoint::get("who", "/either");

#[tokio::test]
async fn the_client_sends_each_middlewares_credential() {
    let client = ruse::test::client(router())
        .authenticate::<BearerAuth>(Redacted::new("abc".into()))
        .authenticate::<BasicAuth>(Credentials {
            username: "alice".into(),
            password: Redacted::new("pa:ss".into()),
        })
        .authenticate::<HeaderAuth>(Redacted::new("k1".into()))
        .authenticate::<QueryAuth>(Redacted::new("k 2".into()))
        .authenticate::<CookieAuth>(Redacted::new("k;3".into()))
        .authenticate::<EitherAuth>(Two::B(Redacted::new("k4".into())));

    let read = |responses: Responses<response::Ok<String>>| responses.take::<String, _>().unwrap();
    assert_eq!(read(BEARER.call(&client, none()).await.unwrap()), "abc");
    assert_eq!(
        read(BASIC.call(&client, none()).await.unwrap()),
        "alice:pa:ss"
    );
    assert_eq!(read(HEADER.call(&client, none()).await.unwrap()), "k1");
    assert_eq!(read(QUERY.call(&client, none()).await.unwrap()), "k 2");
    assert_eq!(read(COOKIE.call(&client, none()).await.unwrap()), "k;3");
    assert_eq!(read(EITHER.call(&client, none()).await.unwrap()), "key k4");
}

#[tokio::test]
async fn credentials_only_go_to_endpoints_behind_their_middleware() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let client = ruse::test::client(router())
        .authenticate::<HeaderAuth>(Redacted::new("k1".into()))
        .map_request(move |_cx, request| {
            log.lock()
                .unwrap()
                .push(request.headers().contains_key("x-api-key"));
            std::future::ready(request)
        });

    HEADER.call(&client, none()).await.unwrap();
    // An endpoint without security can be called by any client, and gets no
    // credential it didn't ask for.
    let open = Router::new().with(
        Endpoint::<Input, response::Ok<()>>::get("open", "/open")
            .handle(|_| async { Ok(Responses::new(())) }),
    );
    let open_client =
        ruse::test::client(open).authenticate::<HeaderAuth>(Redacted::new("k1".into()));
    Endpoint::<Input, response::Ok<()>>::get("open", "/open")
        .call(&open_client, none())
        .await
        .unwrap();

    assert_eq!(*seen.lock().unwrap(), [true]);
}

// Trying each credential ---------------------------------------------------

/// A session cookie, tried before the bearer token.
struct SessionCookie;
impl Name for SessionCookie {
    const NAME: &'static str = "sessionCookie";
}
impl ApiKeyName for SessionCookie {
    const KEY: &'static str = "sid";
    const LOCATION: ApiKeyIn = ApiKeyIn::Cookie;
}

/// Why a credential was rejected: which scheme and what it carried.
#[derive(Debug, serde::Serialize, serde::Deserialize, specta::Type)]
struct Rejected {
    scheme: String,
}

impl ruse::HttpStatus for Rejected {
    const STATUS: StatusCode = StatusCode::UNAUTHORIZED;
}

/// Accepts a cookie or a bearer token. Only `good` is valid; the layer
/// counts its calls and names the scheme it rejected.
struct Fallthrough;
impl Middleware for Fallthrough {
    type Provides = (Who,);
    type Requires = ();
    type Errors = response::Of<Rejected>;
    type Security = (ApiKey<SessionCookie>, Bearer<SessionToken>);
}

#[derive(Default)]
struct FallthroughLayer {
    attempts: Arc<AtomicUsize>,
}

impl SecurityLayer for FallthroughLayer {
    type Middleware = Fallthrough;

    async fn authenticate(
        &self,
        credential: CredentialOf<Fallthrough>,
        cx: &mut AuthCx<'_, Fallthrough>,
    ) -> AuthResult<Fallthrough> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let (scheme, value) = match &credential {
            Two::A(cookie) => ("cookie", cookie.expose().clone()),
            Two::B(token) => ("bearer", token.expose().clone()),
        };
        // Every attempt registers a hook; only the returned outcome's survive.
        cx.on_response(move |parts| {
            parts
                .headers
                .append("x-attempt", http::HeaderValue::from_static(scheme));
        });
        if value == "good" {
            return Ok((Who(scheme.to_owned()),));
        }
        cx.on_response(|parts| {
            parts.headers.insert(
                http::header::WWW_AUTHENTICATE,
                http::HeaderValue::from_static("Bearer"),
            );
        });
        Err(Errors::new(Rejected {
            scheme: if value.is_empty() {
                format!("{scheme} (missing)")
            } else {
                scheme.to_owned()
            },
        }))
    }
}

struct FallthroughGroup;
impl GroupDef for FallthroughGroup {
    const ID: &'static str = "fallthrough";
    type Api = ();
    type Middleware = (Fallthrough,);
}

const FALLTHROUGH: WhoApi<FallthroughGroup> = Endpoint::get("who", "/fallthrough");

struct Counted {
    router: Router,
    attempts: Arc<AtomicUsize>,
    handled: Arc<AtomicUsize>,
}

fn fallthrough_router() -> Counted {
    let layer = FallthroughLayer::default();
    let attempts = layer.attempts.clone();
    let handled = Arc::new(AtomicUsize::new(0));
    let count = handled.clone();
    let router = Router::new().group(Group::<FallthroughGroup>::new().middleware(layer).with(
        FALLTHROUGH.handle(move |req| {
            count.fetch_add(1, Ordering::SeqCst);
            let who = req.provided.get::<Who, _>().0.clone();
            async move { Ok(Responses::new(who)) }
        }),
    ));
    Counted {
        router,
        attempts,
        handled,
    }
}

async fn send_to(
    router: &Router,
    headers: &[(&str, &str)],
) -> (StatusCode, http::HeaderMap, String) {
    let mut builder = HttpRequest::builder().method("GET").uri("/fallthrough");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router.handle(builder.body(Body::empty()).unwrap()).await;
    let (parts, body) = response.into_parts();
    let body = String::from_utf8(body.collect().await.unwrap().to_vec()).unwrap();
    (parts.status, parts.headers, body)
}

fn attempts(headers: &http::HeaderMap) -> Vec<&str> {
    headers
        .get_all("x-attempt")
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_failing_credential_falls_through_to_the_next() {
    let app = fallthrough_router();
    let (status, headers, body) = send_to(
        &app.router,
        &[("cookie", "sid=expired"), ("authorization", "Bearer good")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, r#""bearer""#);
    assert_eq!(app.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        app.handled.load(Ordering::SeqCst),
        1,
        "the handler runs once"
    );
    // The cookie attempt's hooks are dropped with its failure.
    assert_eq!(attempts(&headers), ["bearer"]);
    assert!(!headers.contains_key(http::header::WWW_AUTHENTICATE));
}

#[tokio::test]
async fn the_first_success_wins_and_later_credentials_are_not_tried() {
    let app = fallthrough_router();
    let (status, headers, body) = send_to(
        &app.router,
        &[("cookie", "sid=good"), ("authorization", "Bearer good")],
    )
    .await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, r#""cookie""#));
    assert_eq!(app.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(app.handled.load(Ordering::SeqCst), 1);
    assert_eq!(attempts(&headers), ["cookie"]);
}

#[tokio::test]
async fn when_every_credential_fails_the_last_failure_is_returned() {
    let app = fallthrough_router();
    let (status, headers, body) = send_to(
        &app.router,
        &[
            ("cookie", "sid=expired"),
            ("authorization", "Bearer forged"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, r#"{"scheme":"bearer"}"#);
    assert_eq!(app.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(app.handled.load(Ordering::SeqCst), 0);
    // The returned failure keeps its hooks, on the error response.
    assert_eq!(attempts(&headers), ["bearer"]);
    assert_eq!(headers[http::header::WWW_AUTHENTICATE], "Bearer");
}

#[tokio::test]
async fn without_credentials_the_first_scheme_is_tried_empty() {
    let app = fallthrough_router();
    let (status, headers, body) = send_to(&app.router, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, r#"{"scheme":"cookie (missing)"}"#);
    assert_eq!(app.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(attempts(&headers), ["cookie"]);
}

#[tokio::test]
async fn absent_schemes_are_skipped() {
    let app = fallthrough_router();
    let (status, _, body) = send_to(&app.router, &[("authorization", "Bearer good")]).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, r#""bearer""#));
    assert_eq!(
        app.attempts.load(Ordering::SeqCst),
        1,
        "the absent cookie isn't tried"
    );
}

#[tokio::test]
async fn the_client_falls_through_too() {
    let client = ruse::test::client(fallthrough_router().router)
        .authenticate::<Fallthrough>(Two::B(Redacted::new("good".into())));
    let who = FALLTHROUGH.call(&client, none()).await.unwrap();
    assert_eq!(who.take::<String, _>().unwrap(), "bearer");

    let client = ruse::test::client(fallthrough_router().router)
        .authenticate::<Fallthrough>(Two::B(Redacted::new("forged".into())));
    let Err(ruse::client::ClientError::Declared(errors)) = FALLTHROUGH.call(&client, none()).await
    else {
        panic!("expected a 401");
    };
    assert_eq!(errors.take::<Rejected, _>().unwrap().scheme, "bearer");
}
// Response hooks from plain layers -----------------------------------------

/// Stamps every response produced inside it.
struct Stamp;
impl Middleware for Stamp {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct StampLayer;
impl Layer for StampLayer {
    type Middleware = Stamp;

    async fn call(
        &self,
        mut request: LayerRequest,
        next: Next<Stamp>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        request.on_response(|parts| {
            parts
                .headers
                .append("x-hooks", http::HeaderValue::from_static("first"));
        });
        request.on_response(|parts| {
            parts
                .headers
                .append("x-hooks", http::HeaderValue::from_static("second"));
        });
        Ok(next.run(request, ()).await)
    }
}

/// Rejects requests with `x-deny`, after `Stamp` registered its hooks.
struct Deny;
impl Middleware for Deny {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<Forbidden>;
    type Security = ();
}

struct DenyLayer;
impl Layer for DenyLayer {
    type Middleware = Deny;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Deny>,
    ) -> Result<HttpResponse<Body>, Errors<response::Of<Forbidden>>> {
        if request.headers().contains_key("x-deny") {
            return Err(Errors::new(Forbidden));
        }
        Ok(next.run(request, ()).await)
    }
}

struct Stamped;
impl GroupDef for Stamped {
    const ID: &'static str = "stamped";
    type Api = ();
    type Middleware = (Stamp, Deny);
}

const STAMPED: Endpoint<Input, response::Ok<String>, response::Of<NotFound>, Stamped> =
    Endpoint::get("stamped", "/stamped");

fn stamped_router() -> Router {
    Router::new().group(
        Group::<Stamped>::new()
            .middleware(StampLayer)
            .middleware(DenyLayer)
            .with(STAMPED.handle(|req| {
                let missing = req.raw().headers.contains_key("x-missing");
                async move {
                    if missing {
                        return Err(Errors::new(NotFound));
                    }
                    Ok(Responses::new("ok".to_owned()))
                }
            })),
    )
}

async fn stamped(headers: &[(&str, &str)]) -> (StatusCode, Vec<String>) {
    let mut builder = HttpRequest::builder().method("GET").uri("/stamped");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = stamped_router()
        .handle(builder.body(Body::empty()).unwrap())
        .await;
    let hooks = response
        .headers()
        .get_all("x-hooks")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect();
    (response.status(), hooks)
}

#[tokio::test]
async fn response_hooks_run_in_order_on_every_response_after_registration() {
    let order = vec!["first".to_owned(), "second".to_owned()];
    assert_eq!(stamped(&[]).await, (StatusCode::OK, order.clone()));
    // An inner middleware's error, which never reached the handler.
    assert_eq!(
        stamped(&[("x-deny", "1")]).await,
        (StatusCode::FORBIDDEN, order.clone())
    );
    // The handler's declared error.
    assert_eq!(
        stamped(&[("x-missing", "1")]).await,
        (StatusCode::NOT_FOUND, order)
    );
}

// A custom scheme ----------------------------------------------------------

/// A DPoP-bound token (RFC 9449): `Authorization: DPoP <token>` and a `DPoP`
/// proof header. The "proof" here is just `METHOD path`, standing in for a
/// signed JWT.
#[derive(Clone)]
struct DpopToken {
    token: Redacted<String>,
    proof: Redacted<String>,
}

struct Dpop;
impl Scheme for Dpop {
    const META: SchemeMeta = SchemeMeta {
        name: "dpop",
        description: Some("A DPoP-bound access token"),
        kind: SchemeKind::Http { scheme: "DPoP" },
    };
    type Credential = DpopToken;

    fn decode(request: &LayerRequest) -> DpopToken {
        let token = security::authorization(request.headers(), "dpop").unwrap_or_default();
        let proof = request
            .headers()
            .get("dpop")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        DpopToken {
            token: Redacted::new(token.to_owned()),
            proof: Redacted::new(proof.to_owned()),
        }
    }

    fn present(credential: &DpopToken) -> bool {
        !credential.token.expose().is_empty()
    }

    fn apply(credential: &DpopToken, request: &mut http::Request<Body>) {
        security::set_authorization(request, "DPoP", credential.token.expose());
        if let Ok(proof) = http::HeaderValue::from_str(credential.proof.expose()) {
            request.headers_mut().insert("dpop", proof);
        }
    }
}

/// A `DPoP` token, falling back to a plain bearer token.
struct DpopAuth;
impl Middleware for DpopAuth {
    type Provides = (Who,);
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
    type Security = (Dpop, Bearer<SessionToken>);
}

struct DpopLayer;
impl SecurityLayer for DpopLayer {
    type Middleware = DpopAuth;

    async fn authenticate(
        &self,
        credential: CredentialOf<DpopAuth>,
        cx: &mut AuthCx<'_, DpopAuth>,
    ) -> AuthResult<DpopAuth> {
        match credential {
            Two::A(dpop) => {
                let expected = format!("{} {}", cx.method(), cx.uri().path());
                if dpop.proof.expose() != &expected {
                    return Err(Errors::new(Unauthorized));
                }
                Ok((Who(format!("dpop {}", dpop.token.expose())),))
            }
            Two::B(token) => non_empty(&token)
                .map(|token| (Who(format!("bearer {token}")),))
                .ok_or_else(|| Errors::new(Unauthorized)),
        }
    }
}

struct DpopGroup;
impl GroupDef for DpopGroup {
    const ID: &'static str = "dpop";
    type Api = ();
    type Middleware = (DpopAuth,);
}

const DPOP: WhoApi<DpopGroup> = Endpoint::get("who", "/dpop");

fn dpop_router() -> Router {
    Router::new().group(Group::<DpopGroup>::new().middleware(DpopLayer).with(
        DPOP.handle(
            |req| async move { Ok(Responses::new(req.provided.get::<Who, _>().0.clone())) },
        ),
    ))
}

#[tokio::test]
async fn a_custom_scheme_decodes_and_is_sent_by_the_client() {
    dpop_router().validate().unwrap();
    let client = ruse::test::client(dpop_router()).authenticate::<DpopAuth>(Two::A(DpopToken {
        token: Redacted::new("t1".into()),
        proof: Redacted::new("GET /dpop".into()),
    }));
    let who = DPOP.call(&client, none()).await.unwrap();
    assert_eq!(who.take::<String, _>().unwrap(), "dpop t1");

    // A proof for another request is rejected.
    let client = ruse::test::client(dpop_router()).authenticate::<DpopAuth>(Two::A(DpopToken {
        token: Redacted::new("t1".into()),
        proof: Redacted::new("POST /elsewhere".into()),
    }));
    assert!(DPOP.call(&client, none()).await.is_err());

    let router = dpop_router();
    let endpoint = router
        .endpoints()
        .iter()
        .find(|e| e.path() == "/dpop")
        .unwrap();
    let schemes: Vec<_> = endpoint.security().flatten().map(|s| s.kind).collect();
    assert_eq!(
        schemes,
        [
            SchemeKind::Http { scheme: "DPoP" },
            SchemeKind::Bearer {
                format: Some("JWT")
            }
        ]
    );
}

// Required values ----------------------------------------------------------

/// The tenant, provided outside the security middleware.
struct Tenant(String);

struct Tenancy;
impl Middleware for Tenancy {
    type Provides = (Tenant,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct TenancyLayer;
impl Layer for TenancyLayer {
    type Middleware = Tenancy;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Tenancy>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, (Tenant("acme".into()),)).await)
    }
}

/// A bearer token scoped to the tenant `Tenancy` provides.
struct TenantAuth;
impl Middleware for TenantAuth {
    type Provides = (Who,);
    type Requires = (Tenant,);
    type Errors = response::Of<Unauthorized>;
    type Security = (Bearer<SessionToken>,);
}

struct TenantAuthLayer;
impl SecurityLayer for TenantAuthLayer {
    type Middleware = TenantAuth;

    async fn authenticate(
        &self,
        token: CredentialOf<TenantAuth>,
        cx: &mut AuthCx<'_, TenantAuth>,
    ) -> AuthResult<TenantAuth> {
        let tenant: &Tenant = cx.get();
        match token.expose().strip_prefix(&format!("{}:", tenant.0)) {
            Some(user) => Ok((Who(user.to_owned()),)),
            None => Err(Errors::new(Unauthorized)),
        }
    }
}

struct TenantGroup;
impl GroupDef for TenantGroup {
    const ID: &'static str = "tenant";
    type Api = ();
    type Middleware = (Tenancy, TenantAuth);
}

#[tokio::test]
async fn a_security_layer_reads_required_values() {
    let router = Router::new().group(
        Group::<TenantGroup>::new()
            .middleware(TenancyLayer)
            .middleware(TenantAuthLayer)
            .with(
                WhoApi::<TenantGroup>::get("who", "/tenant").handle(|req| async move {
                    Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
                }),
            ),
    );
    let client =
        ruse::test::client(router).authenticate::<TenantAuth>(Redacted::new("acme:ferris".into()));
    let who = WhoApi::<TenantGroup>::get("who", "/tenant")
        .call(&client, none())
        .await
        .unwrap();
    assert_eq!(who.take::<String, _>().unwrap(), "ferris");
}

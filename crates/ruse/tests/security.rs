//! Security schemes: decoding credentials and describing them.

use http::{Request as HttpRequest, Response as HttpResponse, StatusCode};
use ruse::{
    Body, Endpoint, Errors, Group, GroupDef, Input, LayerRequest, Middleware, Next, Responses,
    Router,
    errors::Unauthorized,
    one_of::Two,
    response,
    security::{
        ApiKey, ApiKeyIn, ApiKeyName, Basic, Bearer, CredentialOf, Credentials, Name, Redacted,
        SchemeKind, SecurityLayer,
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
/// credential into a `Who` with `$describe`, or answers `401` when it's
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
                request: LayerRequest,
                next: Next<$middleware>,
            ) -> Result<HttpResponse<Body>, Errors<response::Of<Unauthorized>>> {
                let who: Option<String> = $describe;
                match who {
                    Some(who) => Ok(next.run(request, (Who(who),)).await),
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
async fn several_schemes_take_the_first_the_request_carries() {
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
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let client = ruse::test::client(router())
        .authenticate::<HeaderAuth>(Redacted::new("k1".into()))
        .map_request(move |request| {
            log.lock()
                .unwrap()
                .push(request.headers().contains_key("x-api-key"));
            request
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

//! Typed middleware, state and security.
//!
//! Middleware here works like Effect's `HttpApiMiddleware`: a middleware is
//! declared once as a type, an API, a group or an endpoint lists it, and its
//! implementation (a layer) is supplied separately. An endpoint names only
//! its group, `Endpoint<In, Out, Err, Users>`; everything the group's and the
//! API's middleware provide, fail with or require is part of the endpoint's
//! type, so the handler, the client and `OpenAPI` all see it.
//!
//! The application:
//!
//! - `MyApi` gives every request an id (`RequestIds`), and echoes it in an
//!   `x-request-id` header;
//! - `Users` reads the shared `AppState` (`Provide<AppState>`) and needs a
//!   session (`SessionAuth`: a bearer token or a session cookie, tried in
//!   that order), which its handlers receive;
//! - renaming yourself is rate limited (`RateLimit`, endpoint-level), which
//!   reads the session `SessionAuth` provided;
//! - `Public` has the login endpoint that hands out tokens.
//!
//! The tests show the client side: `authenticate` for a fixed token,
//! `authenticate_scheme` for a token read on every request, and a
//! `ClientLayer` for `RequestIds` that collects the server's request ids.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use http::{HeaderValue, Response as HttpResponse, header};
use ruse::{
    Api, ApiDef, Body, Endpoint, Errors, Group, GroupDef, Handled, HttpStatus, Input, Json,
    LayerRequest, Middleware, Next, Provide, Responses, Router, StatusCode, With, errors,
    one_of::Two,
    response,
    security::{
        ApiKey, ApiKeyIn, ApiKeyName, AuthCx, AuthResult, Bearer, CredentialOf, Name, SecurityLayer,
    },
};
use ruse_openapi::{Info, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

// Types -----------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize, Type)]
struct User {
    name: String,
}

#[derive(Deserialize, Serialize, Type)]
struct Login {
    name: String,
}

#[derive(Deserialize, Serialize, Type)]
struct Token {
    token: String,
}

#[derive(Deserialize, Serialize, Type)]
struct Rename {
    name: String,
}

/// Sent when a user renames themselves too often.
#[derive(Debug, Deserialize, Serialize, Type)]
struct TooManyRequests {
    limit: u32,
}

impl HttpStatus for TooManyRequests {
    const STATUS: StatusCode = StatusCode::TOO_MANY_REQUESTS;
}

/// The request's id, provided by `RequestIds`.
#[derive(Clone, Debug)]
struct RequestId(u64);

/// The signed-in user, provided by `SessionAuth`.
#[derive(Clone, Debug)]
struct Session {
    token: String,
    user: String,
}

/// State shared by the `Users` handlers. Cloned per request, so it's
/// `Arc`-backed.
#[derive(Clone, Default)]
struct AppState {
    sessions: Arc<Mutex<HashMap<String, String>>>,
}

// Middleware declarations -------------------------------------------------------
//
// A declaration is a type with no behaviour: what it provides, what it reads
// from middleware outside it, what it fails with, and which security schemes
// it accepts. Every associated type is written out; `()` means none.

struct RequestIds;
impl Middleware for RequestIds {
    type Provides = (RequestId,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

/// Names the bearer scheme in `OpenAPI`.
struct SessionToken;
impl Name for SessionToken {
    const NAME: &'static str = "session";
    const DESCRIPTION: Option<&'static str> = Some("A token from `POST /login`");
}

/// The same token in a `sid` cookie, for browsers.
struct SessionCookie;
impl Name for SessionCookie {
    const NAME: &'static str = "sessionCookie";
}
impl ApiKeyName for SessionCookie {
    const KEY: &'static str = "sid";
    const LOCATION: ApiKeyIn = ApiKeyIn::Cookie;
}

/// Either scheme is enough. A request carrying both is let in by whichever
/// is valid, bearer first: a stale cookie doesn't block a good token.
struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = response::Of<errors::Unauthorized>;
    type Security = (Bearer<SessionToken>, ApiKey<SessionCookie>);
}

struct RateLimit;
impl Middleware for RateLimit {
    type Provides = ();
    // Checked at compile time: `SessionAuth` runs outside `RateLimit`.
    type Requires = (Session,);
    type Errors = response::Of<TooManyRequests>;
    type Security = ();
}

// The API and its groups --------------------------------------------------------

struct MyApi;
impl ApiDef for MyApi {
    type Middleware = (RequestIds,);
    type Policy = ();
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    const PREFIX: Option<&'static str> = Some("/users");
    type Api = MyApi;
    type Middleware = (Provide<AppState>, SessionAuth);
}

struct Public;
impl GroupDef for Public {
    const ID: &'static str = "public";
    const TOP_LEVEL: bool = true;
    type Api = MyApi;
    type Middleware = ();
}

// Endpoints ---------------------------------------------------------------------
//
// Each endpoint names its group. `ME` can fail with `Unauthorized` and
// `RENAME` with `TooManyRequests` too, though neither lists them.

const ME: Endpoint<Input, response::Ok<User>, (), Users> = Endpoint::get("me", "/me");
#[allow(clippy::type_complexity)]
const RENAME: Endpoint<
    Input<(), (), (), Json<Rename>>,
    response::Ok<User>,
    (),
    With<Users, (RateLimit,)>,
> = Endpoint::post("rename", "/me/name");
#[allow(clippy::type_complexity)]
const LOGIN: Endpoint<Input<(), (), (), Json<Login>>, response::Ok<Token>, (), Public> =
    Endpoint::post("login", "/login");

// Handlers ----------------------------------------------------------------------
//
// An endpoint in a group handles to a `Handled<G>`, which only that group's
// `Group::with` accepts, so its middleware can't be skipped.

fn me() -> Handled<Users> {
    ME.handle(|req| async move {
        let session: &Session = req.provided.get();
        Ok(Responses::new(User {
            name: session.user.clone(),
        }))
    })
}

/// `RateLimit` is the endpoint's own middleware, so its layer is supplied
/// here rather than by the group.
fn rename(limit: u32) -> Handled<Users> {
    let rate_limit = RateLimitLayer {
        limit,
        counts: Mutex::default(),
    };
    RENAME.handle_with((rate_limit,), |req| async move {
        let session: &Session = req.provided.get();
        let state: &AppState = req.provided.get();
        let name = req.payload.name;
        state
            .sessions
            .lock()
            .unwrap()
            .insert(session.token.clone(), name.clone());
        Ok(Responses::new(User { name }))
    })
}

/// A demo login: every name gets a fresh token. The handler can read the
/// request id the API's middleware provided.
fn login(state: AppState) -> Handled<Public> {
    LOGIN.handle(move |req| {
        let id: &RequestId = req.provided.get();
        let token = format!("token-{}", id.0);
        state
            .sessions
            .lock()
            .unwrap()
            .insert(token.clone(), req.payload.name);
        async move { Ok(Responses::new(Token { token })) }
    })
}

// Layers --------------------------------------------------------------------------
//
// A layer implements one declaration. Its dependencies are fields; what it
// provides goes to `next.run`, and it can only fail with the declaration's
// errors.

#[derive(Default)]
struct RequestIdsLayer {
    next: AtomicU64,
}

impl ruse::Layer for RequestIdsLayer {
    type Middleware = RequestIds;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<RequestIds>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut response = next.run(request, (RequestId(id),)).await;
        response
            .headers_mut()
            .insert("x-request-id", HeaderValue::from(id));
        Ok(response)
    }
}

/// A security layer checks one decoded credential at a time and returns what
/// the middleware provides; ruse runs the rest of the stack. It's called once
/// per credential the request carries, until one succeeds. A request with
/// neither gets one call with an empty bearer token.
struct SessionAuthLayer {
    state: AppState,
}

impl SecurityLayer for SessionAuthLayer {
    type Middleware = SessionAuth;

    // A real session store would be awaited here.
    #[allow(clippy::unused_async_trait_impl)]
    async fn authenticate(
        &self,
        credential: CredentialOf<SessionAuth>,
        cx: &mut AuthCx<'_, SessionAuth>,
    ) -> AuthResult<SessionAuth> {
        let (Two::A(token) | Two::B(token)) = credential;
        let user = self
            .state
            .sessions
            .lock()
            .unwrap()
            .get(token.expose())
            .cloned();
        let Some(user) = user else {
            // Tell the client how to authenticate. A hook from a failed
            // attempt is dropped if a later credential succeeds.
            cx.on_response(|parts| {
                parts
                    .headers
                    .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            });
            return Err(Errors::new(errors::Unauthorized));
        };
        Ok((Session {
            token: token.into_inner(),
            user,
        },))
    }
}

struct RateLimitLayer {
    limit: u32,
    counts: Mutex<HashMap<String, u32>>,
}

impl ruse::Layer for RateLimitLayer {
    type Middleware = RateLimit;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<RateLimit>,
    ) -> Result<HttpResponse<Body>, Errors<response::Of<TooManyRequests>>> {
        let session: &Session = next.get();
        let over = {
            let mut counts = self.counts.lock().unwrap();
            let count = counts.entry(session.token.clone()).or_default();
            *count += 1;
            *count > self.limit
        };
        if over {
            return Err(Errors::new(TooManyRequests { limit: self.limit }));
        }
        Ok(next.run(request, ()).await)
    }
}

// The router --------------------------------------------------------------------

fn build(rename_limit: u32) -> Router {
    let state = AppState::default();

    // Every layer the group's type declares must be supplied before the
    // group can be added; a missing or extra one fails to compile.
    let users = Group::<Users>::new()
        .state(state.clone())
        .middleware(SessionAuthLayer {
            state: state.clone(),
        })
        .with(me())
        .with(rename(rename_limit));

    let public = Group::<Public>::new().with(login(state));

    let router = Api::<MyApi>::new()
        .middleware(RequestIdsLayer::default())
        .group(users)
        .group(public)
        .into_router();

    let spec = generate(&router, Info::new("Middleware", "0.1.0")).expect("the router is valid");
    router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"))
}

#[tokio::main]
async fn main() {
    ruse_hyper::serve("0.0.0.0:3000", build(5)).await.unwrap();
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use ruse::{
        Input,
        client::{Args, ClientCx, ClientError, ClientLayer, ClientLayerError, ClientNext},
        security::Redacted,
    };

    use super::*;

    fn none() -> Args<Input> {
        Args::new((), (), (), ruse::NoPayload)
    }

    #[test]
    fn the_router_is_valid() {
        build(5).validate().unwrap();
    }

    #[tokio::test]
    async fn a_client_signs_in_and_calls_the_users_group() {
        let client = ruse::test::client(build(2));

        // `Public` needs no credentials.
        let token = LOGIN
            .call(
                &client,
                Args::new(
                    (),
                    (),
                    (),
                    Login {
                        name: "ferris".into(),
                    },
                ),
            )
            .await
            .unwrap()
            .take::<Token, _>()
            .unwrap()
            .token;

        // `ME.call(&client, ..)` wouldn't compile yet: `Users` has
        // `SessionAuth`, and the client hasn't authenticated for it.
        let client = client.authenticate::<SessionAuth>(Two::A(Redacted::new(token)));

        let (me, parts) = ME.call_with_raw(&client, none()).await.unwrap();
        assert_eq!(me.take::<User, _>().unwrap().name, "ferris");
        assert!(parts.headers.contains_key("x-request-id"));

        let rename = |name: &str| Args::new((), (), (), Rename { name: name.into() });
        let renamed = RENAME.call(&client, rename("crab")).await.unwrap();
        assert_eq!(renamed.take::<User, _>().unwrap().name, "crab");
        RENAME.call(&client, rename("ferris")).await.unwrap();

        // The third rename is over the limit: a declared, typed error.
        let Err(ClientError::Declared(errors)) = RENAME.call(&client, rename("again")).await else {
            panic!("expected the rate limit");
        };
        assert_eq!(errors.take::<TooManyRequests, _>().unwrap().limit, 2);
    }

    /// Collects the `x-request-id` of every response from an endpoint behind
    /// `RequestIds`: a client layer for an ordinary middleware.
    struct CollectRequestIds(Arc<Mutex<Vec<String>>>);

    impl ClientLayer<RequestIds> for CollectRequestIds {
        type Error = Infallible;

        async fn call(
            &self,
            _cx: &ClientCx,
            request: http::Request<Body>,
            next: ClientNext<'_>,
        ) -> Result<HttpResponse<Body>, ClientLayerError<Infallible>> {
            let response = next.run(request).await?;
            if let Some(id) = response.headers().get("x-request-id") {
                self.0
                    .lock()
                    .unwrap()
                    .push(id.to_str().unwrap_or_default().to_owned());
            }
            Ok(response)
        }
    }

    #[tokio::test]
    async fn a_client_reads_its_token_per_request() {
        let token = Arc::new(Mutex::new(String::new()));
        let ids = Arc::new(Mutex::new(Vec::new()));
        let current = Arc::clone(&token);
        // One provider covers every middleware that accepts the bearer
        // scheme. It runs before each request, so a new token is used at once.
        let client = ruse::test::client(build(5))
            .authenticate_scheme::<Bearer<SessionToken>>(move |_cx: ClientCx| {
                let token = current.lock().unwrap().clone();
                async move { Ok::<_, Infallible>(Redacted::new(token)) }
            })
            .layer::<RequestIds>(CollectRequestIds(Arc::clone(&ids)));

        // No token yet.
        let Err(ClientError::Declared(errors)) = ME.call(&client, none()).await else {
            panic!("expected a 401");
        };
        assert!(errors.is::<errors::Unauthorized, _>());

        let login = Args::new(
            (),
            (),
            (),
            Login {
                name: "ferris".into(),
            },
        );
        *token.lock().unwrap() = LOGIN
            .call(&client, login)
            .await
            .unwrap()
            .take::<Token, _>()
            .unwrap()
            .token;
        let me = ME.call(&client, none()).await.unwrap();
        assert_eq!(me.take::<User, _>().unwrap().name, "ferris");
        // `RequestIds` is API-wide, so every call went through the layer.
        assert_eq!(ids.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_wrong_token_is_unauthorized() {
        let client = ruse::test::client(build(5))
            .authenticate::<SessionAuth>(Two::A(Redacted::new("nope".to_owned())));
        let Err(ClientError::Declared(errors)) = ME.call(&client, none()).await else {
            panic!("expected a 401");
        };
        assert!(errors.is::<errors::Unauthorized, _>());
    }

    #[tokio::test]
    async fn a_stale_cookie_falls_through_to_a_valid_token() {
        let router = build(5);
        let login = http::Request::post("/login")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"name":"ferris"}"#))
            .unwrap();
        let body = router
            .handle(login)
            .await
            .into_body()
            .collect()
            .await
            .unwrap();
        let token: Token = serde_json::from_slice(&body).unwrap();

        let me = |headers: &[(&str, String)]| {
            let mut request = http::Request::get("/users/me");
            for (name, value) in headers {
                request = request.header(*name, value);
            }
            router.handle(request.body(Body::empty()).unwrap())
        };
        let response = me(&[
            ("cookie", "sid=stale".to_owned()),
            ("authorization", format!("Bearer {}", token.token)),
        ])
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::WWW_AUTHENTICATE));

        let response = me(&[("cookie", "sid=stale".to_owned())]).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }

    #[test]
    fn the_document_describes_security_and_middleware_errors() {
        let router = Api::<MyApi>::new()
            .middleware(RequestIdsLayer::default())
            .group(
                Group::<Users>::new()
                    .state(AppState::default())
                    .middleware(SessionAuthLayer {
                        state: AppState::default(),
                    })
                    .with(me())
                    .with(rename(1)),
            )
            .into_router();
        let spec = generate(&router, Info::new("Middleware", "0.1.0"))
            .unwrap()
            .into_value();
        assert_eq!(
            spec["components"]["securitySchemes"]["session"]["scheme"],
            "bearer"
        );
        assert_eq!(
            spec["paths"]["/users/me"]["get"]["security"],
            // Either scheme satisfies `SessionAuth`.
            serde_json::json!([{"session": []}, {"sessionCookie": []}])
        );
        let rename = &spec["paths"]["/users/me/name"]["post"]["responses"];
        assert!(rename["401"].is_object() && rename["429"].is_object());
    }
}

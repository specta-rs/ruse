//! Client layers: what a typed client does for the middleware in an
//! endpoint's stack. The scenario mirrors an API with many permission
//! middleware that share a session cookie, a DPoP-bound token and a CI bearer
//! token.

// Most test layers check credentials without awaiting anything.
#![allow(clippy::unused_async_trait_impl)]

use std::{
    convert::Infallible,
    fmt,
    marker::PhantomData,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use http::{HeaderValue, Response as HttpResponse};
use ruse::{
    Body, Endpoint, Errors, Group, GroupDef, Input, Layer, LayerRequest, Middleware, Next,
    Responses, Router, With,
    client::{Args, ByScheme, ClientCx, ClientError, ClientLayer, ClientLayerError, ClientNext},
    errors::{BadRequest, Forbidden, ServiceUnavailable, Unauthorized},
    one_of::{Three, Two},
    response,
    security::{
        self, ApiKey, ApiKeyIn, ApiKeyName, AuthCx, AuthResult, Bearer, ClientOptional,
        ClientRequired, CredentialOf, Name, Redacted, Scheme, SchemeKind, SchemeMeta,
        SecurityLayer,
    },
};

// Schemes --------------------------------------------------------------------

struct SessionCookie;
impl Name for SessionCookie {
    const NAME: &'static str = "sessionCookie";
}
impl ApiKeyName for SessionCookie {
    const KEY: &'static str = "session";
    const LOCATION: ApiKeyIn = ApiKeyIn::Cookie;
}

struct CiToken;
impl Name for CiToken {
    const NAME: &'static str = "ciToken";
}

/// A `DPoP`-bound token and its proof, which signs the request's method and
/// path. A real proof is a JWT signed with the client's key.
struct DpopCredential {
    token: Redacted<String>,
    proof: Redacted<String>,
}

struct Dpop;
impl Scheme for Dpop {
    const META: SchemeMeta = SchemeMeta {
        name: "dpop",
        description: None,
        kind: SchemeKind::Http { scheme: "DPoP" },
    };
    type Credential = DpopCredential;

    fn decode(request: &LayerRequest) -> DpopCredential {
        let token = security::authorization(request.headers(), "dpop").unwrap_or_default();
        let proof = request
            .headers()
            .get("dpop")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        DpopCredential {
            token: Redacted::new(token.to_owned()),
            proof: Redacted::new(proof.to_owned()),
        }
    }

    fn present(credential: &DpopCredential) -> bool {
        !credential.token.expose().is_empty()
    }

    fn apply(credential: &DpopCredential, request: &mut http::Request<Body>) {
        security::set_authorization(request, "DPoP", credential.token.expose());
        request.headers_mut().insert(
            "dpop",
            HeaderValue::from_str(credential.proof.expose()).unwrap(),
        );
    }
}

/// The proof for a request: `METHOD path`.
fn proof(method: &http::Method, uri: &http::Uri) -> String {
    format!("{method} {}", uri.path())
}

// Server middleware ------------------------------------------------------------

/// Who a security layer let in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Who(String);

/// Checks one credential of any of the three schemes.
fn check(
    credential: Three<Redacted<String>, DpopCredential, Redacted<String>>,
    method: &http::Method,
    uri: &http::Uri,
) -> Option<Who> {
    match credential {
        Three::A(cookie) if cookie.expose() == "cookie-ok" => Some(Who("cookie".to_owned())),
        Three::B(dpop)
            if dpop.token.expose().starts_with("tok-")
                && *dpop.proof.expose() == proof(method, uri) =>
        {
            Some(Who(dpop.token.into_inner()))
        }
        Three::C(token) if token.expose() == "ci-ok" => Some(Who("ci".to_owned())),
        _ => None,
    }
}

/// A signed-in session: a cookie or a `DPoP` token.
struct Session;
impl Middleware for Session {
    type Provides = (Who,);
    type Requires = ();
    type Errors = response::Of<Unauthorized>;
    type Security = (ApiKey<SessionCookie>, Dpop);
}

struct SessionLayer;
impl SecurityLayer for SessionLayer {
    type Middleware = Session;

    async fn authenticate(
        &self,
        credential: CredentialOf<Session>,
        cx: &mut AuthCx<'_, Session>,
    ) -> AuthResult<Session> {
        let credential = match credential {
            Two::A(cookie) => Three::A(cookie),
            Two::B(dpop) => Three::B(dpop),
        };
        check(credential, cx.method(), cx.uri())
            .map(|who| (who,))
            .ok_or_else(|| Errors::new(Unauthorized))
    }
}

/// Who a permission check let in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Granted(String);

/// A permission in a tenant: a cookie, a `DPoP` token or a CI token.
struct Permission<P>(PhantomData<fn() -> P>);
impl<P: 'static> Middleware for Permission<P> {
    type Provides = (Granted,);
    type Requires = ();
    type Errors = response::Of<Forbidden>;
    type Security = (ApiKey<SessionCookie>, Dpop, Bearer<CiToken>);
}

struct Read;
struct Write;

struct PermissionLayer<P>(PhantomData<fn() -> P>);
impl<P: 'static> SecurityLayer for PermissionLayer<P> {
    type Middleware = Permission<P>;

    async fn authenticate(
        &self,
        credential: CredentialOf<Permission<P>>,
        cx: &mut AuthCx<'_, Permission<P>>,
    ) -> AuthResult<Permission<P>> {
        check(credential, cx.method(), cx.uri())
            .map(|who| (Granted(who.0),))
            .ok_or_else(|| Errors::new(Forbidden))
    }
}

fn permission<P>() -> PermissionLayer<P> {
    PermissionLayer(PhantomData)
}

/// Every request must be signed; the server can't do without it, so a client
/// must cover it.
struct Signed;
impl Middleware for Signed {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<BadRequest>;
    type Security = ClientRequired;
}

fn signature(method: &http::Method, uri: &http::Uri) -> String {
    format!("sig:{}", proof(method, uri))
}

struct SignedLayer;
impl Layer for SignedLayer {
    type Middleware = Signed;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Signed>,
    ) -> Result<HttpResponse<Body>, Errors<response::Of<BadRequest>>> {
        let expected = signature(request.method(), request.uri());
        match request.headers().get("x-signature") {
            Some(value) if value == expected.as_str() => Ok(next.run(request, ()).await),
            _ => Err(Errors::new(BadRequest)),
        }
    }
}

/// An ordinary middleware a client may add a layer for.
struct Traced;
impl Middleware for Traced {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct TracedLayer;
impl Layer for TracedLayer {
    type Middleware = Traced;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Traced>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        Ok(next.run(request, ()).await)
    }
}

/// Personalises a page when a token is present, and lets everyone in.
struct MaybeSignedIn;
impl Middleware for MaybeSignedIn {
    type Provides = (Who,);
    type Requires = ();
    type Errors = ();
    type Security = ClientOptional<(Bearer<CiToken>,)>;
}

struct MaybeSignedInLayer;
impl SecurityLayer for MaybeSignedInLayer {
    type Middleware = MaybeSignedIn;

    async fn authenticate(
        &self,
        token: CredentialOf<MaybeSignedIn>,
        _cx: &mut AuthCx<'_, MaybeSignedIn>,
    ) -> AuthResult<MaybeSignedIn> {
        Ok((Who(if token.expose() == "ci-ok" {
            "ci".to_owned()
        } else {
            "anonymous".to_owned()
        }),))
    }
}

// Endpoints --------------------------------------------------------------------

type WhoApi<G> = Endpoint<Input, response::Ok<String>, (), G>;

const ME: WhoApi<With<(), (Session,)>> = Endpoint::get("me", "/me");
const DEVICES: WhoApi<With<(), (Permission<Read>,)>> = Endpoint::get("devices", "/devices");
/// Behind two middleware that both accept `DPoP`.
const UPDATE: WhoApi<With<(), (Session, Permission<Write>)>> =
    Endpoint::post("update", "/devices/update");
const HOME: WhoApi<With<(), (MaybeSignedIn,)>> = Endpoint::get("home", "/home");

struct Payments;
impl GroupDef for Payments {
    const ID: &'static str = "payments";
    type Api = ();
    type Middleware = (Signed,);
}

const PAY: Endpoint<Input, response::Ok<String>, (), Payments> = Endpoint::post("pay", "/pay");
const TRACED_PAY: Endpoint<Input, response::Ok<String>, (), With<Payments, (Traced,)>> =
    Endpoint::post("tracedPay", "/traced-pay");

static FLAKY_CALLS: AtomicUsize = AtomicUsize::new(0);

const FLAKY: Endpoint<
    Input,
    response::Ok<String>,
    response::Of<ServiceUnavailable>,
    With<(), (Traced,)>,
> = Endpoint::get("flaky", "/flaky");

async fn who(
    req: ruse::RequestOf<WhoApi<With<(), (Session,)>>>,
) -> ruse::ReplyOf<WhoApi<With<(), (Session,)>>> {
    Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
}

fn router() -> Router {
    Router::new()
        .with(ME.handle_with((SessionLayer,), who))
        .with(
            DEVICES.handle_with((permission::<Read>(),), |req| async move {
                Ok(Responses::new(req.provided.get::<Granted, _>().0.clone()))
            }),
        )
        .with(
            UPDATE.handle_with((SessionLayer, permission::<Write>()), |req| async move {
                Ok(Responses::new(req.provided.get::<Granted, _>().0.clone()))
            }),
        )
        .with(HOME.handle_with((MaybeSignedInLayer,), |req| async move {
            Ok(Responses::new(req.provided.get::<Who, _>().0.clone()))
        }))
        .group(
            Group::<Payments>::new()
                .middleware(SignedLayer)
                .with(PAY.handle(|_req| async { Ok(Responses::new("paid".to_owned())) }))
                .with(TRACED_PAY.handle_with((TracedLayer,), |_req| async {
                    Ok(Responses::new("paid".to_owned()))
                })),
        )
        .with(FLAKY.handle_with((TracedLayer,), |_req| async {
            if FLAKY_CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(Errors::new(ServiceUnavailable))
            } else {
                Ok(Responses::new("recovered".to_owned()))
            }
        }))
}

#[test]
fn the_router_validates() {
    router().validate().unwrap();
}

// Client layers ----------------------------------------------------------------

/// Signs every request to an endpoint behind `Signed`.
struct Signer;
impl ClientLayer<Signed> for Signer {
    type Error = Infallible;

    async fn call(
        &self,
        cx: &ClientCx,
        mut request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<HttpResponse<Body>, ClientLayerError<Infallible>> {
        let signature = signature(cx.method(), cx.uri());
        request
            .headers_mut()
            .insert("x-signature", HeaderValue::from_str(&signature).unwrap());
        Ok(next.run(request).await?)
    }
}

/// Records when a layer sees the request and the response.
struct Recorder<M> {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
    inner: M,
}

impl<T: 'static, M: ClientLayer<T>> ClientLayer<T> for Recorder<M> {
    type Error = M::Error;

    async fn call(
        &self,
        cx: &ClientCx,
        request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<HttpResponse<Body>, ClientLayerError<M::Error>> {
        self.log.lock().unwrap().push(format!("{}>", self.name));
        let response = self.inner.call(cx, request, next).await;
        self.log.lock().unwrap().push(format!("<{}", self.name));
        response
    }
}

/// Passes requests on unchanged.
struct PassThrough;
impl<T: 'static> ClientLayer<T> for PassThrough {
    type Error = Infallible;

    async fn call(
        &self,
        _cx: &ClientCx,
        request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<HttpResponse<Body>, ClientLayerError<Infallible>> {
        Ok(next.run(request).await?)
    }
}

#[derive(Debug)]
struct TokenExpired;
impl fmt::Display for TokenExpired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the session token expired")
    }
}
impl std::error::Error for TokenExpired {}

/// A `DPoP` credential for the request: the current token, and a proof of its
/// method and path.
fn dpop_for(cx: &ClientCx, token: &str) -> DpopCredential {
    DpopCredential {
        token: Redacted::new(token.to_owned()),
        proof: Redacted::new(proof(cx.method(), cx.uri())),
    }
}

// Tests ------------------------------------------------------------------------

#[tokio::test]
async fn one_scheme_provider_covers_every_middleware_that_accepts_it() {
    let token = Arc::new(Mutex::new("tok-1".to_owned()));
    let calls = Arc::new(AtomicUsize::new(0));
    let (current, counter) = (Arc::clone(&token), Arc::clone(&calls));
    // `Session`, `Permission<Read>` and `Permission<Write>` all accept DPoP:
    // one provider covers them, with no credentials for the other schemes.
    let client = ruse::test::client(router()).authenticate_scheme::<Dpop>(move |cx: ClientCx| {
        counter.fetch_add(1, Ordering::SeqCst);
        let token = current.lock().unwrap().clone();
        async move { Ok::<_, Infallible>(dpop_for(&cx, &token)) }
    });

    let me = ME.call(&client, Args::default()).await.unwrap();
    assert_eq!(me.take::<String, _>().unwrap(), "tok-1");
    let devices = DEVICES.call(&client, Args::default()).await.unwrap();
    assert_eq!(devices.take::<String, _>().unwrap(), "tok-1");
    // Two middleware accept DPoP here; the provider still runs once.
    let updated = UPDATE.call(&client, Args::default()).await.unwrap();
    assert_eq!(updated.take::<String, _>().unwrap(), "tok-1");
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // The provider runs per request, so a rotated token is used at once.
    *token.lock().unwrap() = "tok-2".to_owned();
    let me = ME.call(&client, Args::default()).await.unwrap();
    assert_eq!(me.take::<String, _>().unwrap(), "tok-2");
}

/// Chooses a credential at run time: a CI token when there is one, otherwise
/// the `DPoP` session.
struct RuntimeCredentials {
    ci: Option<&'static str>,
}

impl ClientLayer<ByScheme<Dpop>> for RuntimeCredentials {
    type Error = Infallible;

    async fn call(
        &self,
        cx: &ClientCx,
        mut request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<HttpResponse<Body>, ClientLayerError<Infallible>> {
        match self.ci {
            Some(token) => security::set_authorization(&mut request, "Bearer", token),
            None => Dpop::apply(&dpop_for(cx, "tok-session"), &mut request),
        }
        Ok(next.run(request).await?)
    }
}

#[tokio::test]
async fn a_scheme_layer_can_choose_the_credential_at_run_time() {
    let ci = ruse::test::client(router())
        .layer::<ByScheme<Dpop>>(RuntimeCredentials { ci: Some("ci-ok") });
    let devices = DEVICES.call(&ci, Args::default()).await.unwrap();
    assert_eq!(devices.take::<String, _>().unwrap(), "ci");

    let session =
        ruse::test::client(router()).layer::<ByScheme<Dpop>>(RuntimeCredentials { ci: None });
    let devices = DEVICES.call(&session, Args::default()).await.unwrap();
    assert_eq!(devices.take::<String, _>().unwrap(), "tok-session");
}

#[tokio::test]
async fn authenticate_with_asks_for_a_credential_per_request() {
    let client = ruse::test::client(router())
        .authenticate_with::<Session>(|cx: ClientCx| async move {
            Ok::<_, Infallible>(Two::B(dpop_for(&cx, "tok-me")))
        })
        .authenticate::<Permission<Read>>(Three::A(Redacted::new("cookie-ok".to_owned())));
    let me = ME.call(&client, Args::default()).await.unwrap();
    assert_eq!(me.take::<String, _>().unwrap(), "tok-me");
    let devices = DEVICES.call(&client, Args::default()).await.unwrap();
    assert_eq!(devices.take::<String, _>().unwrap(), "cookie");
}

#[tokio::test]
async fn a_required_signing_layer_signs_each_request() {
    let client = ruse::test::client(router()).layer::<Signed>(Signer);
    let paid = PAY.call(&client, Args::default()).await.unwrap();
    assert_eq!(paid.take::<String, _>().unwrap(), "paid");
}

#[tokio::test]
async fn a_layer_error_fails_the_call_before_it_is_sent() {
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&sent);
    let client = ruse::test::client(router())
        .authenticate_scheme::<Dpop>(|_cx: ClientCx| async {
            Err::<DpopCredential, _>(TokenExpired)
        })
        .map_request(move |_cx, request| {
            counter.fetch_add(1, Ordering::SeqCst);
            std::future::ready(request)
        });

    let error = ME.call(&client, Args::default()).await.unwrap_err();
    assert!(matches!(error, ClientError::Layer(_)), "{error:?}");
    assert!(error.layer_error::<TokenExpired>().is_some());
    assert_eq!(
        error.to_string(),
        "a client layer failed: the session token expired"
    );
    assert_eq!(sent.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn layers_run_outermost_first_and_only_for_their_middleware() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let hook_log = Arc::clone(&log);
    let client = ruse::test::client(router())
        // Added in the opposite order to the stack: the stack decides.
        .layer::<Traced>(Recorder {
            name: "traced",
            log: Arc::clone(&log),
            inner: PassThrough,
        })
        .layer::<Signed>(Recorder {
            name: "signed",
            log: Arc::clone(&log),
            inner: Signer,
        })
        .map_request(move |_cx, request| {
            hook_log.lock().unwrap().push("map".to_owned());
            std::future::ready(request)
        });

    // `Signed` comes from the group, `Traced` from the endpoint, inside it.
    TRACED_PAY.call(&client, Args::default()).await.unwrap();
    assert_eq!(
        std::mem::take(&mut *log.lock().unwrap()),
        ["signed>", "traced>", "map", "<traced", "<signed"]
    );

    // `PAY` has no `Traced`, so its layer doesn't run.
    PAY.call(&client, Args::default()).await.unwrap();
    assert_eq!(
        std::mem::take(&mut *log.lock().unwrap()),
        ["signed>", "map", "<signed"]
    );

    // `ME` has neither, so only the hook runs. `Session` is covered by a
    // cookie.
    let client = client.authenticate::<Session>(Two::A(Redacted::new("cookie-ok".to_owned())));
    ME.call(&client, Args::default()).await.unwrap();
    assert_eq!(std::mem::take(&mut *log.lock().unwrap()), ["map"]);
}

/// Retries a `503` once.
struct RetryOnce;
impl ClientLayer<Traced> for RetryOnce {
    type Error = Infallible;

    async fn call(
        &self,
        _cx: &ClientCx,
        request: http::Request<Body>,
        next: ClientNext<'_>,
    ) -> Result<HttpResponse<Body>, ClientLayerError<Infallible>> {
        let (parts, _body) = request.into_parts();
        let attempt = || {
            let mut request = http::Request::new(Body::empty());
            *request.method_mut() = parts.method.clone();
            *request.uri_mut() = parts.uri.clone();
            *request.headers_mut() = parts.headers.clone();
            request
        };
        let response = next.run(attempt()).await?;
        if response.status() == http::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(next.run(attempt()).await?);
        }
        Ok(response)
    }
}

#[tokio::test]
async fn a_layer_can_retry() {
    let client = ruse::test::client(router()).layer::<Traced>(RetryOnce);
    let reply = FLAKY.call(&client, Args::default()).await.unwrap();
    assert_eq!(reply.take::<String, _>().unwrap(), "recovered");
    assert_eq!(FLAKY_CALLS.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_context_describes_the_endpoint() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let client = ruse::test::client(router())
        .layer::<Signed>(Signer)
        .map_request(move |cx: ClientCx, request| {
            let middleware: Vec<_> = cx
                .middleware()
                .iter()
                .map(|middleware| {
                    format!(
                        "{}:{}",
                        middleware.name().rsplit("::").next().unwrap(),
                        middleware.is_client_required()
                    )
                })
                .collect();
            record.lock().unwrap().push(format!(
                "{} {} {} {:?} {} {} [{}]",
                cx.operation_id(),
                cx.id(),
                cx.path(),
                cx.group(),
                cx.method(),
                cx.uri().path(),
                middleware.join(", ")
            ));
            assert!(cx.has_middleware::<Signed>());
            assert!(!cx.has_middleware::<Session>());
            std::future::ready(request)
        });
    TRACED_PAY.call(&client, Args::default()).await.unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "payments.tracedPay tracedPay /traced-pay Some(\"payments\") POST /traced-pay [Signed:true, Traced:false]"
        ]
    );
}

#[tokio::test]
async fn an_optional_security_middleware_needs_no_credentials() {
    // `HOME` compiles without any credentials.
    let anonymous = ruse::test::client(router());
    let home = HOME.call(&anonymous, Args::default()).await.unwrap();
    assert_eq!(home.take::<String, _>().unwrap(), "anonymous");

    // A client that covers it anyway sends its credential.
    let signed_in = ruse::test::client(router())
        .authenticate::<MaybeSignedIn>(Redacted::new("ci-ok".to_owned()));
    let home = HOME.call(&signed_in, Args::default()).await.unwrap();
    assert_eq!(home.take::<String, _>().unwrap(), "ci");
}

#[test]
fn client_required_only_changes_the_client() {
    use ruse::middleware::{
        ClientRequiredOf,
        list::{Cons, Nil},
    };
    use security::SchemeList;

    fn same<T>(_: PhantomData<T>, _: PhantomData<T>) {}

    // The wrappers keep the schemes they wrap for `OpenAPI`.
    assert_eq!(<ClientRequired as SchemeList>::METAS, &[]);
    const { assert!(<ClientRequired as SchemeList>::CLIENT_REQUIRED) };
    assert_eq!(
        <ClientOptional<(Bearer<CiToken>,)> as SchemeList>::METAS.len(),
        1
    );
    const { assert!(!<ClientOptional<(Bearer<CiToken>,)> as SchemeList>::CLIENT_REQUIRED) };

    same(
        PhantomData::<ClientRequiredOf<With<Payments, (Traced,)>>>,
        PhantomData::<Cons<Signed, Nil>>,
    );
    same(
        PhantomData::<ClientRequiredOf<With<(), (MaybeSignedIn,)>>>,
        PhantomData::<Nil>,
    );
}

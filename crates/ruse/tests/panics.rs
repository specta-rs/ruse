//! Panics: the router's catch, `Panicked`, and the typed `CatchPanic`.

use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

use futures_util::stream;
use http::{HeaderValue, Response as HttpResponse};
use ruse::{
    Api, ApiDef, Body, CatchPanic, CatchPanicLayer, Endpoint, ErasedEndpoint, Errors, Group,
    GroupDef, HttpStatus, Input, Layer, LayerRequest, Middleware, Next, NoPayload, Panicked,
    ReplyOf, RequestOf, Responses, Router, ServerFuture, ServerLayer, ServerRequest, StatusCode,
    With,
    client::{Args, ClientError},
    errors::InternalServerError,
    response,
};
use serde::{Deserialize, Deserializer, Serialize};
use specta::Type;

type PlainApi = Endpoint<Input, response::Ok<String>>;
const OK: PlainApi = Endpoint::get("ok", "/ok");
const BOOM: PlainApi = Endpoint::get("boom", "/boom");

async fn ok(_req: RequestOf<PlainApi>) -> ReplyOf<PlainApi> {
    Ok(Responses::new("ok".to_owned()))
}

async fn boom(_req: RequestOf<PlainApi>) -> ReplyOf<PlainApi> {
    panic!("the handler exploded")
}

fn get(path: &str) -> http::Request<Body> {
    http::Request::get(path).body(Body::empty()).unwrap()
}

/// Asserts `response` is the router's panic `500` and returns its message.
async fn assert_panicked(response: HttpResponse<Body>) -> Option<String> {
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let message = response
        .extensions()
        .get::<Panicked>()
        .expect("the response carries `Panicked`")
        .message()
        .map(str::to_owned);
    let body = response.into_body().collect().await.unwrap();
    assert!(body.is_empty(), "the panic isn't sent: {body:?}");
    message
}

#[tokio::test]
async fn a_panicking_handler_gets_an_empty_500_and_the_router_keeps_serving() {
    let router = Router::new().with(OK.handle(ok)).with(BOOM.handle(boom));

    for _ in 0..3 {
        let message = assert_panicked(router.handle(get("/boom")).await).await;
        assert_eq!(message.as_deref(), Some("the handler exploded"));
        let response = router.handle(get("/ok")).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn formatted_and_non_string_payloads() {
    let id = 7;
    let router = Router::new()
        .with(OK.handle(move |_req| async move {
            assert!(id != 7, "user {id} exploded");
            Ok(Responses::new(String::new()))
        }))
        .with(BOOM.handle(|_req| async {
            if true {
                std::panic::panic_any(42_u32);
            }
            Ok(Responses::new(String::new()))
        }));

    let message = assert_panicked(router.handle(get("/ok")).await).await;
    assert_eq!(message.as_deref(), Some("user 7 exploded"));
    assert_eq!(
        assert_panicked(router.handle(get("/boom")).await).await,
        None
    );
}

#[derive(Deserialize, Type)]
struct ExplodingQuery {
    #[serde(deserialize_with = "explode")]
    #[allow(dead_code)]
    value: u32,
}

fn explode<'de, D: Deserializer<'de>>(_: D) -> Result<u32, D::Error> {
    panic!("decoding exploded")
}

type QueryApi = Endpoint<Input<(), ExplodingQuery>, response::Ok<String>>;
const QUERY: QueryApi = Endpoint::get("query", "/query");

#[tokio::test]
async fn panics_before_the_handler_future_is_polled_are_caught() {
    // A closure's synchronous part runs when the router builds the future.
    let sync = Router::new().with(BOOM.handle(
        |_req: RequestOf<PlainApi>| -> std::future::Ready<ReplyOf<PlainApi>> {
            panic!("the closure exploded")
        },
    ));
    let message = assert_panicked(sync.handle(get("/boom")).await).await;
    assert_eq!(message.as_deref(), Some("the closure exploded"));

    // Decoding runs before the handler too.
    let decoding =
        Router::new().with(QUERY.handle(|_req| async { Ok(Responses::new(String::new())) }));
    let message = assert_panicked(decoding.handle(get("/query?value=1")).await).await;
    assert_eq!(message.as_deref(), Some("decoding exploded"));
}

/// Records the status and `Panicked` message of every response it wraps.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Seen>>>);

/// A response's status and its `Panicked` message, if any.
type Seen = (u16, Option<String>);

impl ServerLayer for Recorder {
    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        _request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let seen = Arc::clone(&self.0);
        Box::pin(async move {
            let response = next.await;
            let panicked = response
                .extensions()
                .get::<Panicked>()
                .map(|panicked| panicked.message().unwrap_or_default().to_owned());
            seen.lock()
                .unwrap()
                .push((response.status().as_u16(), panicked));
            response
        })
    }
}

#[tokio::test]
async fn server_layers_see_the_panic_response() {
    let recorder = Recorder::default();
    let router = Router::new()
        .with(OK.handle(ok))
        .with(BOOM.handle(boom))
        .with(QUERY.handle(|_req| async { Ok(Responses::new(String::new())) }))
        .layer(recorder.clone());

    assert_panicked(router.handle(get("/boom")).await).await;
    assert_panicked(router.handle(get("/query?value=1")).await).await;
    router.handle(get("/ok")).await;

    assert_eq!(
        *recorder.0.lock().unwrap(),
        [
            (500, Some("the handler exploded".to_owned())),
            (500, Some("decoding exploded".to_owned())),
            (200, None),
        ]
    );
}

struct PanickingLayer;

impl ServerLayer for PanickingLayer {
    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        _request: &ServerRequest,
        _next: ServerFuture,
    ) -> ServerFuture {
        panic!("the server layer exploded")
    }
}

async fn exploding_fallback(_request: http::Request<Body>) -> HttpResponse<Body> {
    panic!("the fallback exploded")
}

#[tokio::test]
async fn a_panicking_server_layer_or_fallback_gets_a_500() {
    let router = Router::new().with(OK.handle(ok)).layer(PanickingLayer);
    let message = assert_panicked(router.handle(get("/ok")).await).await;
    assert_eq!(message.as_deref(), Some("the server layer exploded"));

    let recorder = Recorder::default();
    let router = Router::new()
        .fallback(exploding_fallback)
        .layer(recorder.clone());
    let message = assert_panicked(router.handle(get("/anything")).await).await;
    assert_eq!(message.as_deref(), Some("the fallback exploded"));
    assert_eq!(
        *recorder.0.lock().unwrap(),
        [(500, Some("the fallback exploded".to_owned()))]
    );
}

type StreamApi = Endpoint<Input, response::Ok<String>>;
const STREAM: StreamApi = Endpoint::get("stream", "/stream");

fn exploding_body() -> Body {
    let mut sent = false;
    Body::from_stream(stream::poll_fn(move |_| {
        assert!(!sent, "the stream exploded");
        sent = true;
        std::task::Poll::Ready(Some(Ok::<_, Infallible>("first chunk")))
    }))
}

#[tokio::test]
async fn a_body_stream_that_panics_ends_with_a_panicked_error() {
    let router = Router::new().with(
        STREAM.handle(|_req| async { Ok(Responses::raw(HttpResponse::new(exploding_body()))) }),
    );

    // The head was ready before the body ran, so the status stands.
    let response = router.handle(get("/stream")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    assert_eq!(body.chunk().await.unwrap().unwrap(), "first chunk");
    let error = body.chunk().await.unwrap().unwrap_err();
    let panicked = error
        .downcast_ref::<Panicked>()
        .expect("a `Panicked` error");
    assert_eq!(panicked.message(), Some("the stream exploded"));
    assert!(
        body.chunk().await.is_none(),
        "the body ends after the panic"
    );
}

// Middleware ------------------------------------------------------------------

/// Panics when the request has an `x-boom` header.
struct Volatile;
impl Middleware for Volatile {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct VolatileLayer;
impl Layer for VolatileLayer {
    type Middleware = Volatile;

    async fn call(
        &self,
        request: LayerRequest,
        next: Next<Volatile>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        assert!(
            !request.headers().contains_key("x-boom"),
            "the middleware exploded"
        );
        Ok(next.run(request, ()).await)
    }
}

/// Adds `x-hooked` to the final response with `on_response`.
struct Hooked;
impl Middleware for Hooked {
    type Provides = ();
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct HookedLayer;
impl Layer for HookedLayer {
    type Middleware = Hooked;

    async fn call(
        &self,
        mut request: LayerRequest,
        next: Next<Hooked>,
    ) -> Result<HttpResponse<Body>, Errors<()>> {
        request.on_response(|parts| {
            parts
                .headers
                .insert("x-hooked", HeaderValue::from_static("1"));
        });
        Ok(next.run(request, ()).await)
    }
}

type MiddlewareApi = Endpoint<Input, response::Ok<String>, (), With<(), (Hooked, Volatile)>>;
const GUARDED: MiddlewareApi = Endpoint::get("guarded", "/guarded");

#[tokio::test]
async fn a_panic_in_middleware_is_caught_and_hooks_still_run() {
    let router = Router::new().with(
        GUARDED.handle_with((HookedLayer, VolatileLayer), |_req| async {
            Ok(Responses::new("ok".to_owned()))
        }),
    );

    let request = http::Request::get("/guarded")
        .header("x-boom", "1")
        .body(Body::empty())
        .unwrap();
    let response = router.handle(request).await;
    assert_eq!(
        response.headers()["x-hooked"],
        "1",
        "hooks run on the panic 500"
    );
    let message = assert_panicked(response).await;
    assert_eq!(message.as_deref(), Some("the middleware exploded"));

    let response = router.handle(get("/guarded")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-hooked"], "1");
}

type HandlerBehindMiddlewareApi = Endpoint<Input, response::Ok<String>, (), With<(), (Hooked,)>>;
const BEHIND: HandlerBehindMiddlewareApi = Endpoint::get("behind", "/behind");

#[tokio::test]
async fn a_handler_panic_behind_middleware_reaches_the_middleware_as_a_500() {
    let router = Router::new().with(BEHIND.handle_with(
        (HookedLayer,),
        |_req: RequestOf<HandlerBehindMiddlewareApi>| -> std::future::Ready<
            ReplyOf<HandlerBehindMiddlewareApi>,
        > { panic!("the closure exploded") },
    ));
    let response = router.handle(get("/behind")).await;
    assert_eq!(response.headers()["x-hooked"], "1");
    assert_eq!(
        assert_panicked(response).await.as_deref(),
        Some("the closure exploded")
    );
}

// CatchPanic -----------------------------------------------------------------

type CaughtApi = Endpoint<Input, response::Ok<String>, (), With<(), (CatchPanic,)>>;
const CAUGHT: CaughtApi = Endpoint::get("caught", "/caught");

async fn caught_boom(_req: RequestOf<CaughtApi>) -> ReplyOf<CaughtApi> {
    panic!("the handler exploded")
}

#[tokio::test]
async fn catch_panic_sends_internal_server_error_by_default() {
    let router = Router::new().with(CAUGHT.handle_with((CatchPanicLayer::default(),), caught_boom));
    let response = router.handle(get("/caught")).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(
        response
            .extensions()
            .get::<Panicked>()
            .and_then(Panicked::message),
        Some("the handler exploded"),
        "the typed error keeps `Panicked` for the server layers"
    );
    assert_eq!(
        response.into_body().collect().await.unwrap(),
        r#"{"_tag":"InternalServerError"}"#
    );

    let client = ruse::test::client(router);
    let Err(ClientError::Declared(errors)) =
        CAUGHT.call(&client, Args::new((), (), (), NoPayload)).await
    else {
        panic!("expected a declared error");
    };
    assert!(errors.is::<InternalServerError, _>());
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Crashed {
    detail: Option<String>,
}

impl HttpStatus for Crashed {
    const STATUS: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
}

type CustomApi =
    Endpoint<Input, response::Ok<String>, (), With<(), (CatchPanic<Crashed>, Hooked, Volatile)>>;
const CUSTOM: CustomApi = Endpoint::get("custom", "/custom");

fn custom_router() -> Router {
    let layer = CatchPanicLayer::new(|panicked: &Panicked| Crashed {
        detail: panicked.message().map(str::to_owned),
    });
    Router::new().with(
        CUSTOM.handle_with((layer, HookedLayer, VolatileLayer), |_req| async {
            Ok(Responses::new("ok".to_owned()))
        }),
    )
}

#[tokio::test]
async fn catch_panic_turns_a_middleware_panic_into_a_custom_error() {
    let boom = ruse::test::client(custom_router()).map_request(|_cx, mut request| {
        request
            .headers_mut()
            .insert("x-boom", HeaderValue::from_static("1"));
        std::future::ready(request)
    });
    let Err(ClientError::Declared(errors)) =
        CUSTOM.call(&boom, Args::new((), (), (), NoPayload)).await
    else {
        panic!("expected a declared error");
    };
    assert_eq!(
        errors.take::<Crashed, _>().unwrap(),
        Crashed {
            detail: Some("the middleware exploded".to_owned())
        }
    );

    let client = ruse::test::client(custom_router());
    let ok = CUSTOM
        .call(&client, Args::new((), (), (), NoPayload))
        .await
        .unwrap();
    assert_eq!(ok.take::<String, _>().unwrap(), "ok");
}

#[tokio::test]
async fn catch_panic_errors_get_their_status_and_hooks() {
    let request = http::Request::get("/custom")
        .header("x-boom", "1")
        .body(Body::empty())
        .unwrap();
    let response = custom_router().handle(request).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()["x-hooked"], "1");
    assert!(response.extensions().get::<Panicked>().is_some());
    assert_eq!(
        response.into_body().collect().await.unwrap(),
        r#"{"detail":"the middleware exploded"}"#
    );
}

struct PanicApi;
impl ApiDef for PanicApi {
    type Middleware = (CatchPanic,);
    type Policy = ();
}

struct Things;
impl GroupDef for Things {
    const ID: &'static str = "things";
    type Api = PanicApi;
    type Middleware = ();
}

type ThingApi = Endpoint<Input, response::Ok<String>, (), Things>;
const THING: ThingApi = Endpoint::get("thing", "/thing");

async fn thing_boom(_req: RequestOf<ThingApi>) -> ReplyOf<ThingApi> {
    panic!("the grouped handler exploded")
}

#[tokio::test]
async fn catch_panic_declared_api_wide_covers_grouped_endpoints() {
    let router: Router = Api::<PanicApi>::new()
        .group(Group::<Things>::new().with(THING.handle(thing_boom)))
        .middleware(CatchPanicLayer::default())
        .into_router();
    router.validate().unwrap();

    let client = ruse::test::client(router);
    let Err(ClientError::Declared(errors)) =
        THING.call(&client, Args::new((), (), (), NoPayload)).await
    else {
        panic!("expected a declared error");
    };
    assert!(errors.is::<InternalServerError, _>());
}

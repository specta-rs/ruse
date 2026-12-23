//! Request spans, asserted with a small capturing `tracing` subscriber.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use ruse::{Endpoint, Input, ReplyOf, RequestOf, Responses, Router, response};
use ruse_openapi::OpenAPI;
use ruse_tracing::Tracing;
use serde::{Deserialize, Serialize};
use specta::Type;
use tracing::{
    Event, Id, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Record},
};
use tracing_subscriber::{
    Layer,
    layer::{Context, SubscriberExt},
    registry::LookupSpan,
};

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>>;

const GET_USER: GetUserApi =
    Endpoint::get("getUser", "/users/:id").annotate(OpenAPI::Summary("Fetch a user by id"));

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    tracing::info!("handler ran");
    Ok(Responses::new(User { id: req.path.id }))
}

fn router(tracing: Tracing) -> Router {
    Router::new().with(GET_USER.handle(get_user)).layer(tracing)
}

async fn call(router: &Router, path: &str) -> http::Response<ruse::Body> {
    router
        .handle(
            http::Request::builder()
                .uri(path)
                .header("authorization", "Bearer secret")
                .header("x-test", "1")
                .body(ruse::Body::empty())
                .unwrap(),
        )
        .await
}

/// A subscriber layer recording spans and events in memory.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    spans: Vec<SpanRecord>,
    events: Vec<EventRecord>,
    ids: HashMap<Id, usize>,
}

struct SpanRecord {
    name: String,
    fields: HashMap<String, String>,
}

struct EventRecord {
    message: String,
    level: tracing::Level,
    fields: HashMap<String, String>,
    span: Option<usize>,
}

impl Capture {
    fn layer(&self) -> CaptureLayer {
        CaptureLayer(self.clone())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
}

struct CaptureLayer(Capture);

impl<S> Layer<S> for CaptureLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        let mut fields = HashMap::new();
        attrs.record(&mut Fields(&mut fields));
        let mut state = self.0.state();
        let index = state.spans.len();
        state.spans.push(SpanRecord {
            name: attrs.metadata().name().to_owned(),
            fields,
        });
        state.ids.insert(id.clone(), index);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        let mut state = self.0.state();
        if let Some(&index) = state.ids.get(id) {
            let mut fields = std::mem::take(&mut state.spans[index].fields);
            values.record(&mut Fields(&mut fields));
            state.spans[index].fields = fields;
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = HashMap::new();
        event.record(&mut Fields(&mut fields));
        let span = ctx.event_span(event).map(|span| span.id());
        let mut state = self.0.state();
        let span = span.and_then(|id| state.ids.get(&id).copied());
        state.events.push(EventRecord {
            message: fields.remove("message").unwrap_or_default(),
            level: *event.metadata().level(),
            fields,
            span,
        });
    }
}

struct Fields<'a>(&'a mut HashMap<String, String>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }
}

/// Runs `Tracing` inside a subscriber that records into `capture`.
fn install(capture: &Capture) -> tracing::subscriber::DefaultGuard {
    let subscriber = tracing_subscriber::registry()
        .with(tracing_subscriber::filter::LevelFilter::TRACE)
        .with(capture.layer());
    tracing::subscriber::set_default(subscriber)
}

fn field<'a>(span: &'a SpanRecord, name: &str) -> Option<&'a str> {
    span.fields.get(name).map(String::as_str)
}

#[tokio::test]
async fn records_a_matched_request() {
    let capture = Capture::default();
    let _guard = install(&capture);

    let response = call(&router(Tracing::new()), "/users/7").await;
    assert_eq!(response.status(), 200);

    let state = capture.state();
    assert_eq!(state.spans.len(), 1, "one span per request");
    let span = &state.spans[0];
    assert_eq!(span.name, "request");
    assert_eq!(field(span, "http.request.method"), Some("GET"));
    assert_eq!(field(span, "url.path"), Some("/users/7"));
    assert_eq!(field(span, "http.route"), Some("/users/:id"));
    assert_eq!(field(span, "ruse.operation_id"), Some("getUser"));
    assert_eq!(field(span, "otel.name"), Some("GET /users/:id"));
    assert_eq!(field(span, "http.response.status_code"), Some("200"));
    #[cfg(feature = "openapi")]
    assert_eq!(field(span, "ruse.summary"), Some("Fetch a user by id"));
    #[cfg(not(feature = "openapi"))]
    assert_eq!(field(span, "ruse.summary"), None);
    assert_eq!(field(span, "ruse.group"), None);
    assert_eq!(field(span, "http.request.headers"), None, "headers are off");

    let event = state
        .events
        .iter()
        .find(|event| event.message.contains("handler ran"))
        .expect("the handler's event was recorded");
    assert_eq!(event.span, Some(0), "the event is inside the request span");
}

#[tokio::test]
async fn records_an_unmatched_request() {
    let capture = Capture::default();
    let _guard = install(&capture);

    let response = call(&router(Tracing::new()), "/missing").await;
    assert_eq!(response.status(), 404);

    let state = capture.state();
    assert_eq!(state.spans.len(), 1);
    let span = &state.spans[0];
    assert_eq!(span.name, "request");
    assert_eq!(field(span, "http.request.method"), Some("GET"));
    assert_eq!(field(span, "url.path"), Some("/missing"));
    assert_eq!(field(span, "http.route"), None);
    assert_eq!(field(span, "ruse.operation_id"), None);
    assert_eq!(field(span, "otel.name"), Some("GET"));
    assert_eq!(field(span, "http.response.status_code"), Some("404"));
    assert!(state.events.is_empty());
}

#[tokio::test]
async fn redacts_sensitive_headers() {
    let capture = Capture::default();
    let _guard = install(&capture);

    call(&router(Tracing::new().headers(true)), "/users/7").await;

    let state = capture.state();
    let span = &state.spans[0];
    let request = field(span, "http.request.headers").expect("request headers are recorded");
    assert!(request.contains("<redacted>"), "{request}");
    assert!(!request.contains("secret"), "{request}");
    assert!(request.contains("x-test"), "{request}");
    assert!(
        field(span, "http.response.headers").is_some(),
        "response headers are recorded"
    );
}

#[tokio::test]
async fn records_at_the_configured_level() {
    let capture = Capture::default();
    let _guard = install(&capture);

    call(
        &router(Tracing::new().level(tracing::Level::DEBUG)),
        "/users/7",
    )
    .await;

    let state = capture.state();
    assert_eq!(state.spans.len(), 1);
}

const BOOM: GetUserApi = Endpoint::get("boom", "/boom/:id");

async fn boom(_req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    panic!("the handler exploded")
}

#[tokio::test]
async fn records_a_caught_panic() {
    let capture = Capture::default();
    let _guard = install(&capture);

    let router = Router::new().with(BOOM.handle(boom)).layer(Tracing::new());
    let response = call(&router, "/boom/1").await;
    assert_eq!(response.status(), 500);

    let state = capture.state();
    assert_eq!(state.spans.len(), 1);
    let span = &state.spans[0];
    assert_eq!(field(span, "http.response.status_code"), Some("500"));
    assert_eq!(field(span, "panic.message"), Some("the handler exploded"));

    let event = state
        .events
        .iter()
        .find(|event| event.message == "request panicked")
        .expect("the panic was recorded as an event");
    assert_eq!(event.level, tracing::Level::ERROR);
    assert_eq!(event.span, Some(0), "the event is inside the request span");
    assert_eq!(
        event.fields.get("panic.message").map(String::as_str),
        Some("the handler exploded")
    );
}

#[tokio::test]
async fn leaves_the_panic_field_empty_without_a_panic() {
    let capture = Capture::default();
    let _guard = install(&capture);

    call(&router(Tracing::new()), "/users/7").await;

    let state = capture.state();
    assert_eq!(field(&state.spans[0], "panic.message"), None);
    assert!(
        state
            .events
            .iter()
            .all(|event| event.level != tracing::Level::ERROR)
    );
}

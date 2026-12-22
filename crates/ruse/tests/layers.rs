//! Server layers: which endpoints they wrap and in what order.

use std::sync::{Arc, Mutex};

use ruse::{
    Body, Endpoint, ErasedEndpoint, Input, Request, Responses, Router, ServerFuture, ServerLayer,
    ServerRequest,
};

#[derive(Clone)]
struct Record {
    name: &'static str,
    log: Arc<Mutex<Vec<String>>>,
}

impl Record {
    fn new(name: &'static str, log: &Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            name,
            log: Arc::clone(log),
        }
    }
}

impl ServerLayer for Record {
    fn wrap(
        &self,
        endpoint: Option<&ErasedEndpoint>,
        _request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let entry = match endpoint {
            Some(endpoint) => format!("{}:{}", self.name, endpoint.id()),
            None => format!("{}:none", self.name),
        };
        let log = Arc::clone(&self.log);
        Box::pin(async move {
            log.lock().unwrap().push(entry);
            next.await
        })
    }
}

async fn ping(_request: Request<Input>) -> ruse::Result<Responses<()>> {
    Ok(Responses::empty())
}

fn endpoint(id: &'static str, path: &'static str) -> ErasedEndpoint {
    Endpoint::<Input>::get(id, path).handle(ping)
}

async fn call(router: &Router, path: &str) -> http::Response<Body> {
    router
        .handle(
            http::Request::builder()
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
}

#[tokio::test]
async fn wraps_endpoints_added_before_and_after_the_layer() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .with(endpoint("first", "/first"))
        .layer(Record::new("before", &log))
        .with(endpoint("second", "/second"))
        .layer(Record::new("after", &log));

    call(&router, "/first").await;
    call(&router, "/second").await;

    // The last layer is the outermost, so it runs first.
    assert_eq!(
        log.lock().unwrap().as_slice(),
        [
            "after:first",
            "before:first",
            "after:second",
            "before:second"
        ]
    );
}

#[tokio::test]
async fn wraps_unmatched_requests_with_no_endpoint() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .with(endpoint("ping", "/ping"))
        .layer(Record::new("outer", &log));

    assert_eq!(call(&router, "/missing").await.status(), 404);
    assert_eq!(call(&router, "/ping").await.status(), 204);
    assert_eq!(log.lock().unwrap().as_slice(), ["outer:none", "outer:ping"]);
}

#[tokio::test]
async fn a_merged_router_wraps_only_its_own_endpoints() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let inner = Router::new()
        .with(endpoint("inner", "/inner"))
        .layer(Record::new("inner", &log));
    let router = Router::new()
        .with(endpoint("outer", "/outer"))
        .merge(inner)
        .layer(Record::new("outer", &log));

    call(&router, "/outer").await;
    call(&router, "/inner").await;

    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["outer:outer", "outer:inner", "inner:inner"]
    );
}

#[tokio::test]
async fn a_nested_router_layer_does_not_see_unmatched_paths() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let inner = Router::new()
        .with(endpoint("inner", "/"))
        .layer(Record::new("inner", &log));
    let router = Router::new()
        .nest("/v1", inner)
        .layer(Record::new("outer", &log));

    call(&router, "/v1").await;
    call(&router, "/v1/missing").await;

    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["outer:inner", "inner:inner", "outer:none"]
    );
}

/// Records the request headers each layered request shows its layers.
type SeenHeaders = Vec<Vec<(String, String)>>;

#[derive(Clone)]
struct Headers(Arc<Mutex<SeenHeaders>>);

impl ServerLayer for Headers {
    fn wrap(
        &self,
        _endpoint: Option<&ErasedEndpoint>,
        request: &ServerRequest,
        next: ServerFuture,
    ) -> ServerFuture {
        let seen = request
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
            .collect();
        self.0.lock().unwrap().push(seen);
        next
    }
}

#[tokio::test]
async fn layers_see_only_their_requests_headers() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .with(endpoint("ping", "/ping"))
        .layer(Headers(Arc::clone(&seen)));
    let requests: [&[(&str, &str)]; 4] = [
        &[("a", "1"), ("b", "2"), ("c", "3"), ("d", "4")],
        &[("x", "9"), ("y", "8")],
        &[("only", "one")],
        &[("p", "1"), ("p", "2"), ("q", "3")],
    ];
    for headers in requests {
        let mut builder = http::Request::builder().uri("/ping");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        router.handle(builder.body(Body::empty()).unwrap()).await;
    }
    let expected: SeenHeaders = requests
        .iter()
        .map(|headers| {
            headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        })
        .collect();
    assert_eq!(*seen.lock().unwrap(), expected);
}

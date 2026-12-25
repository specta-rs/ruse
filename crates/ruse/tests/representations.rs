//! Responses with several representations, each with its own type, picked by
//! `Accept`.

use http::{HeaderMap, Request as HttpRequest, StatusCode};
use ruse::{
    Accepts, Body, Endpoint, Errors, HttpStatus, Input, Json, Negotiated, ReplyOf, Representations,
    RequestOf, Responses, Router, Text,
    client::{Args, ClientError},
    codec,
    one_of::{Three, Two},
    response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
struct Report {
    title: String,
    rows: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
struct Summary {
    total: u32,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Type)]
struct Missing {
    id: u32,
}

impl HttpStatus for Missing {
    const STATUS: StatusCode = StatusCode::NOT_FOUND;
}

fn report() -> Report {
    Report {
        title: "Weekly".into(),
        rows: vec![1, 2, 3],
    }
}

/// JSON (the full report), form (a summary) and text (a sentence).
type ReportBody = Representations<(Json<Report>, ruse::Form<Summary>, Text)>;
type ReportApi = Endpoint<Input, response::Ok<ReportBody>, response::Of<Missing>>;
const REPORT: ReportApi = Endpoint::get("getReport", "/report");

async fn get_report(req: RequestOf<ReportApi>) -> ReplyOf<ReportApi> {
    if req.raw().headers.contains_key("x-missing") {
        return Err(Errors::new(Missing { id: 7 }));
    }
    let report = report();
    Ok(Responses::new(
        match req.negotiated::<ReportBody>().index() {
            0 => Three::A(report),
            1 => Three::B(Summary {
                total: report.rows.iter().sum(),
            }),
            _ => Three::C(format!("{}: {:?}", report.title, report.rows)),
        },
    ))
}

fn router() -> Router {
    let router = Router::new().with(REPORT.handle(get_report));
    router.validate().unwrap();
    router
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn get(router: &Router, accept: Option<&str>) -> Reply {
    let mut builder = HttpRequest::get("/report");
    if let Some(accept) = accept {
        builder = builder.header("accept", accept);
    }
    let response = router.handle(builder.body(Body::empty()).unwrap()).await;
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: String::from_utf8(body.collect().await.unwrap().to_vec()).unwrap(),
    }
}

#[tokio::test]
async fn the_accept_header_picks_the_representation() {
    let router = router();
    let json = get(&router, Some("application/json")).await;
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(json.headers["content-type"], "application/json");
    assert_eq!(json.headers["vary"], "accept");
    assert_eq!(json.body, r#"{"title":"Weekly","rows":[1,2,3]}"#);

    let form = get(&router, Some("application/x-www-form-urlencoded")).await;
    assert_eq!(
        form.headers["content-type"],
        "application/x-www-form-urlencoded"
    );
    assert_eq!(form.body, "total=6");

    let text = get(&router, Some("text/plain")).await;
    assert_eq!(text.headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(text.body, "Weekly: [1, 2, 3]");
}

#[tokio::test]
async fn q_values_and_ties_follow_the_accepts_rules() {
    let router = router();
    // The highest q wins.
    let reply = get(&router, Some("application/json;q=0.4, text/plain;q=0.9")).await;
    assert_eq!(reply.headers["content-type"], "text/plain; charset=utf-8");
    // A tie goes to the earlier entry, whatever the header's order.
    let reply = get(&router, Some("text/plain, application/json")).await;
    assert_eq!(reply.headers["content-type"], "application/json");
    // Wildcards match by type.
    let reply = get(&router, Some("text/*")).await;
    assert_eq!(reply.headers["content-type"], "text/plain; charset=utf-8");
    // `q=0` rules an entry out.
    let reply = get(&router, Some("*/*, application/json;q=0")).await;
    assert_eq!(
        reply.headers["content-type"],
        "application/x-www-form-urlencoded"
    );
}

#[tokio::test]
async fn without_a_usable_accept_the_first_representation_is_sent() {
    let router = router();
    for accept in [None, Some("image/png"), Some("not a media type")] {
        let reply = get(&router, accept).await;
        assert_eq!(reply.status, StatusCode::OK, "{accept:?}");
        assert_eq!(
            reply.headers["content-type"], "application/json",
            "{accept:?}"
        );
    }
}

#[tokio::test]
async fn errors_are_not_negotiated() {
    let router = router();
    let request = HttpRequest::get("/report")
        .header("accept", "text/plain")
        .header("x-missing", "1")
        .body(Body::empty())
        .unwrap();
    let response = router.handle(request).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.headers()["content-type"], "application/json");
}

#[tokio::test]
async fn the_server_can_send_a_representation_that_was_not_asked_for() {
    type Api = Endpoint<Input, response::Ok<Representations<(Json<Report>, Text)>>>;
    let router = Router::new().with(
        Api::get("text", "/text").handle(|_| async { Ok(Responses::new(Two::B("hi".to_owned()))) }),
    );
    let request = HttpRequest::get("/text")
        .header("accept", "application/json")
        .body(Body::empty())
        .unwrap();
    let response = router.handle(request).await;
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
}

#[test]
fn negotiated_uses_the_response_encoders_rules() {
    let pick = |accept: &str| {
        let mut headers = HeaderMap::new();
        headers.insert("accept", accept.parse().unwrap());
        Negotiated::<ReportBody>::from_headers(&headers)
    };
    assert_eq!(pick("text/plain").index(), 2);
    assert!(pick("text/plain").is::<codec::Text, _>());
    assert!(pick("application/x-www-form-urlencoded").is::<codec::Form, _>());
    assert!(pick("application/problem+json").is::<codec::Json, _>());
    assert_eq!(
        pick("text/plain;q=0.1, application/json;q=0.2")
            .media_type()
            .content_type(),
        "application/json"
    );
    // A codec tuple negotiates the same way.
    let mut headers = HeaderMap::new();
    headers.insert("accept", "text/plain".parse().unwrap());
    let tuple = Negotiated::<(codec::Json, codec::Form, codec::Text)>::from_headers(&headers);
    assert_eq!(tuple.index(), 2);
}

#[tokio::test]
async fn the_client_sends_every_declared_media_type_by_default() {
    let client = ruse::test::client(router());
    let (reply, parts) = REPORT
        .call_with_raw(&client, Args::default())
        .await
        .unwrap();
    assert_eq!(parts.headers["content-type"], "application/json");
    match reply.take::<Three<Report, Summary, String>, _>().unwrap() {
        Three::A(report) => assert_eq!(report, self::report()),
        other => panic!("expected the JSON report, got {other:?}"),
    }
}

#[tokio::test]
async fn the_default_accept_header_lists_the_declared_media_types() {
    type Api = Endpoint<Input, response::Ok<ReportBody>>;
    const API: Api = Endpoint::get("getReport", "/report");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let router = Router::new().with(API.handle(move |req| {
        let captured = captured.clone();
        async move {
            *captured.lock().unwrap() = req.raw().headers.get("accept").cloned();
            Ok(Responses::new(Three::C(String::new())))
        }
    }));
    let client = ruse::test::client(router);
    API.call(&client, Args::default()).await.unwrap();
    assert_eq!(
        seen.lock().unwrap().take().unwrap(),
        "application/json, application/x-www-form-urlencoded, text/plain; charset=utf-8"
    );
    API.call(&client, Args::default().accept::<codec::Text>())
        .await
        .unwrap();
    assert_eq!(
        seen.lock().unwrap().take().unwrap(),
        "text/plain; charset=utf-8"
    );
}

#[tokio::test]
async fn a_single_media_type_endpoint_sends_no_accept_header() {
    type Api = Endpoint<Input, response::Ok<Report>>;
    const API: Api = Endpoint::get("plain", "/plain");
    let router = Router::new().with(API.handle(|req| async move {
        let accept = req.raw().headers.get("accept").cloned();
        Ok(Responses::new(Report {
            title: format!("{accept:?}"),
            rows: Vec::new(),
        }))
    }));
    let client = ruse::test::client(router);
    let reply = API.call(&client, Args::default()).await.unwrap();
    assert_eq!(reply.take::<Report, _>().unwrap().title, "None");
    // `codec::Json` is still a codec this endpoint declares.
    let reply = API
        .call(&client, Args::default().accept::<codec::Json>())
        .await
        .unwrap();
    assert_eq!(
        reply.take::<Report, _>().unwrap().title,
        r#"Some("application/json")"#
    );
}

#[tokio::test]
async fn the_client_asks_for_one_representation_and_takes_it_by_codec() {
    let client = ruse::test::client(router());

    let reply = REPORT
        .call(&client, Args::default().accept::<codec::Form>())
        .await
        .unwrap();
    assert_eq!(
        reply.take_representation::<codec::Form, _>().unwrap(),
        Summary { total: 6 }
    );

    let reply = REPORT
        .call(&client, Args::default().accept::<codec::Text>())
        .await
        .unwrap();
    // Asking for another entry hands the response back.
    let reply = reply.take_representation::<codec::Json, _>().unwrap_err();
    assert_eq!(
        reply.take_representation::<codec::Text, _>().unwrap(),
        "Weekly: [1, 2, 3]"
    );
}

#[tokio::test]
async fn declared_errors_still_decode() {
    let client = ruse::test::client(router());
    let args = Args::default().accept::<codec::Text>();
    let client = client.map_request(|_cx, mut request| {
        request
            .headers_mut()
            .insert("x-missing", "1".parse().unwrap());
        std::future::ready(request)
    });
    match REPORT.call(&client, args).await {
        Err(ClientError::Declared(errors)) => {
            assert_eq!(errors.take::<Missing, _>().unwrap(), Missing { id: 7 });
        }
        other => panic!("expected the declared 404, got {other:?}"),
    }
}

#[tokio::test]
async fn an_undeclared_content_type_is_a_decode_error() {
    use ruse::client::{Client, Transport, TransportFuture};

    struct Wrong;
    impl Transport for Wrong {
        fn send(&self, _: http::Request<Body>) -> TransportFuture<'_> {
            Box::pin(async {
                Ok(http::Response::builder()
                    .header("content-type", "image/png")
                    .body(Body::from("png"))
                    .unwrap())
            })
        }
    }

    let client = Client::new(Wrong);
    match REPORT.call(&client, Args::default()).await {
        Err(ClientError::Decode(message)) => {
            assert!(
                message.contains("none of the declared representations"),
                "{message}"
            );
        }
        other => panic!("expected a decode error, got {other:?}"),
    }
}

#[tokio::test]
async fn representations_are_tracked_per_declaration() {
    // A second success declaration, so the representation is found by
    // position in the response set.
    type Api = Endpoint<
        Input,
        (
            response::Accepted<Summary>,
            response::Ok<Representations<(Json<Report>, Text)>>,
        ),
    >;
    const API: Api = Endpoint::get("tuple", "/tuple");
    let router = Router::new().with(API.handle(|req| async move {
        if req
            .negotiated::<(codec::Json, codec::Text)>()
            .is::<codec::Text, _>()
        {
            Ok(Responses::new(Two::<Report, String>::B("text".to_owned())))
        } else {
            Ok(Responses::new(Summary { total: 1 }))
        }
    }));
    let client = ruse::test::client(router);
    let reply = API
        .call(&client, Args::default().accept::<codec::Text>())
        .await
        .unwrap();
    assert_eq!(
        reply.take_representation::<codec::Text, _>().unwrap(),
        "text"
    );
    let reply = API.call(&client, Args::default()).await.unwrap();
    let reply = reply.take_representation::<codec::Json, _>().unwrap_err();
    assert_eq!(reply.take::<Summary, _>().unwrap(), Summary { total: 1 });
}

#[tokio::test]
async fn accepts_responses_are_asked_for_by_codec_too() {
    type Api = Endpoint<Input, response::Ok<Accepts<Summary, (codec::Json, codec::Form)>>>;
    const API: Api = Endpoint::get("accepts", "/accepts");
    let router =
        Router::new().with(API.handle(|_| async { Ok(Responses::new(Summary { total: 3 })) }));
    let client = ruse::test::client(router);
    let (reply, parts) = API
        .call_with_raw(&client, Args::default().accept::<codec::Form>())
        .await
        .unwrap();
    assert_eq!(
        parts.headers["content-type"],
        "application/x-www-form-urlencoded"
    );
    assert_eq!(reply.take::<Summary, _>().unwrap(), Summary { total: 3 });
}

#[cfg(feature = "yaml")]
mod yaml {
    //! A configuration resource: the full value as JSON, and a pruned YAML
    //! projection without defaults, on one endpoint.

    use super::*;
    use ruse::Yaml;

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
    struct Config {
        name: String,
        replicas: u32,
        labels: Vec<String>,
        owner: Option<String>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize, Type)]
    struct PrunedConfig {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replicas: Option<u32>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
    }

    impl From<Config> for PrunedConfig {
        fn from(config: Config) -> Self {
            Self {
                name: config.name,
                replicas: (config.replicas != 1).then_some(config.replicas),
                labels: config.labels,
            }
        }
    }

    type ConfigBody = Representations<(Json<Config>, Yaml<PrunedConfig>)>;
    type ConfigApi = Endpoint<Input, response::Ok<ConfigBody>>;
    const CONFIG: ConfigApi = Endpoint::get("getConfig", "/config");

    async fn get_config(req: RequestOf<ConfigApi>) -> ReplyOf<ConfigApi> {
        let config = Config {
            name: "api".into(),
            replicas: 1,
            labels: Vec::new(),
            owner: None,
        };
        if req.negotiated::<ConfigBody>().is::<codec::Yaml, _>() {
            Ok(Responses::new(Two::B(PrunedConfig::from(config))))
        } else {
            Ok(Responses::new(Two::A(config)))
        }
    }

    #[tokio::test]
    async fn json_is_full_and_yaml_is_pruned() {
        let router = Router::new().with(CONFIG.handle(get_config));
        router.validate().unwrap();
        let client = ruse::test::client(router);

        let reply = CONFIG
            .call(&client, Args::default().accept::<codec::Yaml>())
            .await
            .unwrap();
        assert_eq!(
            reply.take_representation::<codec::Yaml, _>().unwrap(),
            PrunedConfig {
                name: "api".into(),
                replicas: None,
                labels: Vec::new()
            }
        );

        let (reply, parts) = CONFIG
            .call_with_raw(&client, Args::default())
            .await
            .unwrap();
        assert_eq!(parts.headers["content-type"], "application/json");
        assert_eq!(
            reply.take_representation::<codec::Json, _>().unwrap().owner,
            None
        );

        let raw = CONFIG
            .call_raw(&client, Args::default().accept::<codec::Yaml>())
            .await
            .unwrap();
        assert_eq!(raw.headers()["content-type"], "application/yaml");
        assert_eq!(raw.into_body().collect().await.unwrap(), "name: api\n");
    }
}

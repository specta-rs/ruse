//! Responses whose body is tagged with its status type.

use ruse::{
    Body, DecodeError, Endpoint, Errors, HttpStatus, Input, Json, ResponseExt, Responses, Router,
    StatusCode, Text, WithHeaders, WithStatus,
    client::{Args, ClientError},
    response,
    status::Code,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Type)]
struct Payload {
    value: String,
}

impl HttpStatus for Payload {
    const STATUS: StatusCode = StatusCode::OK;
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Type)]
struct Problem {
    detail: String,
}

type Outcome = (
    response::Tagged<Code<200>, Payload>,
    response::Tagged<Code<202>, Payload>,
);
const CHECK: Endpoint<Input, Outcome> = Endpoint::get("check", "/check");

type Failure = (
    response::Tagged<Code<400>, Problem>,
    response::Tagged<Code<404>, Problem>,
);
type FailureApi = Endpoint<Input, response::Ok<()>, Failure>;
const FAIL: FailureApi = Endpoint::get("fail", "/fail");

type CreatedApi = Endpoint<Input, response::Tagged<Code<201>, Payload, response::Location>>;
const CREATE: CreatedApi = Endpoint::post("create", "/create");

type JsonApi = Endpoint<Input, response::Tagged<Code<200>, Json<Payload>>>;
const GET_JSON: JsonApi = Endpoint::get("getJson", "/json");

type TextApi = Endpoint<Input, response::Tagged<Code<400>, Text>>;
const GET_TEXT: TextApi = Endpoint::get("getText", "/text");

type BytesApi = Endpoint<Input, response::Tagged<Code<200>, ruse::Bytes>>;
const GET_BYTES: BytesApi = Endpoint::get("getBytes", "/bytes");

type StreamApi = Endpoint<Input, response::Tagged<Code<200>, Body>>;
const GET_STREAM: StreamApi = Endpoint::get("getStream", "/stream");

type NoContentApi = Endpoint<Input, response::Tagged<Code<204>, ()>>;
const NO_CONTENT: NoContentApi = Endpoint::get("taggedNoContent", "/no-content");

type HeadApi = Endpoint<Input, response::Tagged<Code<200>, ()>>;
const HEAD: HeadApi = Endpoint::head("taggedHead", "/head");

type OfApi = Endpoint<Input, response::Tagged<ruse::status::Of, Payload>>;
const GET_OF: OfApi = Endpoint::get("taggedOf", "/of");

type Redirects = (
    response::Tagged<Code<302>, (), response::Location>,
    response::Tagged<Code<303>, (), response::Location>,
);
type RedirectApi = Endpoint<Input, Redirects>;
const REDIRECT: RedirectApi = Endpoint::get("taggedRedirect", "/redirect");

#[derive(Deserialize, Type)]
struct ItemPath {
    #[allow(dead_code)]
    id: u32,
}

#[derive(Debug, Deserialize, Serialize, Type)]
struct ValidationError {
    message: String,
}

impl HttpStatus for ValidationError {
    const STATUS: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
}

impl From<DecodeError> for ValidationError {
    fn from(error: DecodeError) -> Self {
        Self {
            message: error.message,
        }
    }
}

type DecodeApi =
    Endpoint<Input<ItemPath>, response::Ok<()>, response::Tagged<Code<422>, ValidationError>>;

fn decode_route() -> ruse::ErasedEndpoint {
    const ROUTE: DecodeApi =
        Endpoint::get("taggedDecode", "/tagged-decode/:id").on_decode_error::<ValidationError>();
    ROUTE.handle(|_req| async { Ok(Responses::new(())) })
}

#[tokio::test]
async fn same_body_at_two_statuses_round_trips() {
    let router = Router::new().with(CHECK.handle(|_req| async {
        Ok(Responses::new(WithStatus::<Code<202>, _>::new(Payload {
            value: "queued".into(),
        })))
    }));
    let client = ruse::test::client(router);

    let response = CHECK.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.status(), 202);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(
        response.into_body().collect().await.unwrap(),
        r#"{"value":"queued"}"#
    );

    let responses = CHECK.call(&client, Args::default()).await.unwrap();
    assert!(!responses.is::<WithStatus<Code<200>, Payload>, _>());
    assert_eq!(
        responses.take_tagged::<Code<202>, Payload, _>().unwrap(),
        Payload {
            value: "queued".into()
        }
    );

    let responses = CHECK.call(&client, Args::default()).await.unwrap();
    let tagged = responses
        .take::<WithStatus<Code<202>, Payload>, _>()
        .unwrap();
    assert_eq!(tagged.body.value, "queued");
}

#[tokio::test]
async fn tagged_errors_with_the_same_body_type_are_distinct() {
    let router = Router::new().with(FAIL.handle(|_req| async {
        Err(Errors::new(WithStatus::<Code<404>, _>::new(Problem {
            detail: "missing".into(),
        })))
    }));
    let client = ruse::test::client(router);

    let response = FAIL.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.status(), 404);

    let error = FAIL.call(&client, Args::default()).await.unwrap_err();
    let ClientError::Declared(errors) = error else {
        panic!("expected a declared error, got {error:?}");
    };
    assert!(!errors.is::<WithStatus<Code<400>, Problem>, _>());
    assert_eq!(
        errors.take_tagged::<Code<404>, Problem, _>().unwrap(),
        Problem {
            detail: "missing".into()
        }
    );

    let error = FAIL.call(&client, Args::default()).await.unwrap_err();
    let ClientError::Declared(errors) = error else {
        panic!("expected a declared error, got {error:?}");
    };
    let error = errors
        .take::<WithStatus<Code<400>, Problem>, _>()
        .unwrap_err();
    assert_eq!(
        error
            .take::<WithStatus<Code<404>, Problem>, _>()
            .unwrap()
            .body,
        Problem {
            detail: "missing".into()
        }
    );
}

#[tokio::test]
async fn tagged_bodies_combine_with_typed_headers() {
    let router = Router::new().with(CREATE.handle(|_req| async {
        Ok(Responses::new(WithHeaders(
            WithStatus::<Code<201>, _>::new(Payload {
                value: "created".into(),
            }),
            response::Location::new("/items/1"),
        )))
    }));
    let client = ruse::test::client(router);

    let (responses, parts) = CREATE
        .call_with_raw(&client, Args::default())
        .await
        .unwrap();
    assert_eq!(parts.status, 201);
    assert_eq!(parts.headers["location"], "/items/1");

    let response = responses
        .take::<WithHeaders<WithStatus<Code<201>, Payload>, response::Location>, _>()
        .unwrap();
    assert_eq!(response.1.location, "/items/1");
    assert_eq!(response.0.body.value, "created");
}

#[tokio::test]
async fn tagged_bodies_keep_their_codec() {
    let router = Router::new()
        .with(GET_JSON.handle(|_req| async {
            Ok(Responses::new(WithStatus::<Code<200>, _>::new(Payload {
                value: "json".into(),
            })))
        }))
        .with(GET_TEXT.handle(|_req| async {
            Ok(Responses::new(WithStatus::<Code<400>, _>::new(
                "bad request".to_owned(),
            )))
        }))
        .with(GET_BYTES.handle(|_req| async {
            Ok(Responses::new(WithStatus::<Code<200>, _>::new(
                bytes::Bytes::from_static(b"bytes"),
            )))
        }))
        .with(GET_STREAM.handle(|_req| async {
            Ok(Responses::new(WithStatus::<Code<200>, _>::new(Body::from(
                "stream",
            ))))
        }));
    let client = ruse::test::client(router);

    let raw = GET_JSON.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(raw.headers()["content-type"], "application/json");
    assert_eq!(
        GET_JSON
            .call(&client, Args::default())
            .await
            .unwrap()
            .take_tagged::<Code<200>, Payload, _>()
            .unwrap(),
        Payload {
            value: "json".into()
        }
    );

    let raw = GET_TEXT.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(raw.status(), 400);
    assert_eq!(raw.headers()["content-type"], "text/plain; charset=utf-8");
    assert_eq!(raw.into_body().collect().await.unwrap(), "bad request");
    assert_eq!(
        GET_TEXT
            .call(&client, Args::default())
            .await
            .unwrap()
            .take_tagged::<Code<400>, String, _>()
            .unwrap(),
        "bad request"
    );

    let raw = GET_BYTES.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(raw.headers()["content-type"], "application/octet-stream");
    assert_eq!(raw.into_body().collect().await.unwrap(), "bytes");
    assert_eq!(
        GET_BYTES
            .call(&client, Args::default())
            .await
            .unwrap()
            .take_tagged::<Code<200>, bytes::Bytes, _>()
            .unwrap(),
        bytes::Bytes::from_static(b"bytes")
    );

    let raw = GET_STREAM.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(raw.headers()["content-type"], "application/octet-stream");
    let body = GET_STREAM
        .call(&client, Args::default())
        .await
        .unwrap()
        .take_tagged::<Code<200>, Body, _>()
        .unwrap();
    assert_eq!(body.collect().await.unwrap(), "stream");
}

#[tokio::test]
async fn tagged_status_of_uses_the_body_status() {
    let router = Router::new().with(GET_OF.handle(|_req| async {
        Ok(Responses::new(WithStatus::<ruse::status::Of, _>::new(
            Payload { value: "of".into() },
        )))
    }));
    let client = ruse::test::client(router);

    let raw = GET_OF.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(raw.status(), 200);
    assert_eq!(
        GET_OF
            .call(&client, Args::default())
            .await
            .unwrap()
            .take_tagged::<ruse::status::Of, Payload, _>()
            .unwrap(),
        Payload { value: "of".into() }
    );
}

#[tokio::test]
async fn tagged_unit_bodies_are_bodyless() {
    let router = Router::new()
        .with(
            NO_CONTENT
                .handle(|_req| async { Ok(Responses::new(WithStatus::<Code<204>, _>::new(()))) }),
        )
        .with(
            HEAD.handle(|_req| async { Ok(Responses::new(WithStatus::<Code<200>, _>::new(()))) }),
        );
    router.validate().unwrap();
    let client = ruse::test::client(router);

    let response = NO_CONTENT.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.status(), 204);
    assert!(response.headers().get("content-type").is_none());
    assert!(response.into_body().collect().await.unwrap().is_empty());
    assert_eq!(
        NO_CONTENT
            .call(&client, Args::default())
            .await
            .unwrap()
            .take_tagged::<Code<204>, (), _>()
            .unwrap(),
        ()
    );

    let response = HEAD.call_raw(&client, Args::default()).await.unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("content-type").is_none());
    assert_eq!(
        HEAD.call(&client, Args::default())
            .await
            .unwrap()
            .take_tagged::<Code<200>, (), _>()
            .unwrap(),
        ()
    );
}

#[tokio::test]
async fn tagged_redirects_can_share_a_response_set() {
    let router = Router::new().with(REDIRECT.handle(|_req| async {
        Ok(Responses::new(WithHeaders(
            WithStatus::<Code<303>, _>::new(()),
            response::Location::new("/next"),
        )))
    }));
    router.validate().unwrap();
    let response = ruse::test::TestRequest::get(&router, "/redirect")
        .send()
        .await;
    assert_eq!(response.status, 303);
    assert_eq!(response.header("location"), Some("/next"));
}

#[tokio::test]
async fn tagged_errors_work_with_on_decode_error() {
    let router = Router::new().with(decode_route());
    router.validate().unwrap();

    let response = router
        .handle(
            http::Request::get("/tagged-decode/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), 422);
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = response.into_body().collect().await.unwrap();
    let decoded: ValidationError = serde_json::from_slice(&body).unwrap();
    assert_ne!(decoded.message, "");
}

#[test]
fn tagged_extra_headers_still_work() {
    let _ = Responses::<response::Tagged<Code<200>, Payload>>::new(
        WithStatus::<Code<200>, _>::new(Payload { value: "ok".into() }),
    )
    .set_cookie(ruse::Cookie::new("session", "abc"));
}

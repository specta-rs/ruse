//! Responses whose body is tagged with its status type.

use ruse::{
    Endpoint, Errors, Input, ResponseExt, Responses, Router, WithHeaders, WithStatus,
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

#[test]
fn with_status_serializes_transparently() {
    let tagged = WithStatus::<Code<404>, _>::new(Problem {
        detail: "missing".into(),
    });
    assert_eq!(
        serde_json::to_value(&tagged).unwrap(),
        serde_json::json!({"detail": "missing"})
    );
    let decoded: WithStatus<Code<404>, Problem> =
        serde_json::from_value(serde_json::json!({"detail": "missing"})).unwrap();
    assert_eq!(decoded.into_inner(), tagged.into_inner());
}

#[test]
fn tagged_extra_headers_still_work() {
    let _ = Responses::<response::Tagged<Code<200>, Payload>>::new(
        WithStatus::<Code<200>, _>::new(Payload { value: "ok".into() }),
    )
    .set_cookie(ruse::Cookie::new("session", "abc"));
}

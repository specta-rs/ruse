//! Generation failures.

use ruse::{Endpoint, Input, Request, Response, Responses, Result, Router};
use ruse_openapi::{Error, Info, generate};

mod a {
    use serde::Serialize;
    use specta::Type;

    #[derive(Serialize, Type)]
    pub(crate) struct Thing {
        pub(crate) value: String,
    }
}

mod b {
    use serde::Serialize;
    use specta::Type;

    #[derive(Serialize, Type)]
    pub(crate) struct Thing {
        pub(crate) value: String,
    }
}

async fn a_handler(_request: Request<Input<()>>) -> Result<Responses<(a::Thing,)>> {
    Ok(Responses::new(a::Thing {
        value: String::new(),
    }))
}

async fn b_handler(_request: Request<Input<()>>) -> Result<Responses<(b::Thing,)>> {
    Ok(Responses::new(b::Thing {
        value: String::new(),
    }))
}

async fn unit_handler(_request: Request<Input<()>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn two_types_with_the_same_name_are_an_error() {
    let router = Router::new()
        .with(
            Endpoint::get("a", "/a")
                .responses((Response::ok::<a::Thing>(),))
                .handle(a_handler),
        )
        .with(
            Endpoint::get("b", "/b")
                .responses((Response::ok::<b::Thing>(),))
                .handle(b_handler),
        );

    match generate(&router, Info::new("Basic", "0.1.0")) {
        Err(Error::DuplicateSchemaName {
            name,
            first,
            second,
        }) => {
            assert_eq!(name, "Thing");
            assert_ne!(first, second);
        }
        other => panic!("expected a duplicate name error, got {other:?}"),
    }
}

#[test]
fn an_invalid_router_is_rejected() {
    let router = Router::new()
        .with(Endpoint::get("same", "/a").handle(unit_handler))
        .with(Endpoint::get("same", "/b").handle(unit_handler));

    match generate(&router, Info::new("Basic", "0.1.0")) {
        Err(Error::Validation(error)) => {
            assert_eq!(error.kind(), ruse::ValidationErrorKind::DuplicateIdentifier);
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

#[derive(serde::Serialize, specta::Type)]
struct Problem;

#[derive(serde::Deserialize, specta::Type)]
struct Body;

async fn problem_handler(
    _request: Request<Input<()>>,
) -> Result<Responses<()>, ruse::Errors<(Problem,)>> {
    Err(ruse::Errors::new(Problem))
}

async fn payload_problem_handler(
    _request: Request<Input<(), (), (), Body>>,
) -> Result<Responses<()>, ruse::Errors<(Problem,)>> {
    Err(ruse::Errors::new(Problem))
}

#[test]
fn reserved_statuses_cannot_be_declared() {
    let bad_request = Router::new().with(
        Endpoint::get("bad400", "/bad")
            .errors((Response::bad_request::<Problem>(),))
            .handle(problem_handler),
    );
    match generate(&bad_request, Info::new("Basic", "0.1.0")) {
        Err(Error::UnsupportedType { message }) => {
            assert!(message.contains("400"), "{message}");
        }
        other => panic!("expected a reserved status error, got {other:?}"),
    }

    let unsupported_media_type = Router::new().with(
        Endpoint::post("bad415", "/bad")
            .payload(ruse::Payload::json::<Body>())
            .errors((Response::status::<Problem>(
                ruse::StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),))
            .handle(payload_problem_handler),
    );
    match generate(&unsupported_media_type, Info::new("Basic", "0.1.0")) {
        Err(Error::UnsupportedType { message }) => {
            assert!(message.contains("415"), "{message}");
        }
        other => panic!("expected a reserved status error, got {other:?}"),
    }
}

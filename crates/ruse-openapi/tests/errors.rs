//! Generation failures.

use ruse::{Endpoint, Input, Json, Request, Response, Responses, Result, Router, response, status};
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

async fn a_handler(_request: Request<Input>) -> Result<Responses<(response::Ok<a::Thing>,)>> {
    Ok(Responses::new(a::Thing {
        value: String::new(),
    }))
}

async fn b_handler(_request: Request<Input>) -> Result<Responses<(response::Ok<b::Thing>,)>> {
    Ok(Responses::new(b::Thing {
        value: String::new(),
    }))
}

async fn unit_handler(_request: Request<Input>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn two_types_with_the_same_name_are_an_error() {
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<a::Thing>,)>::get("a", "/a").handle(a_handler))
        .with(Endpoint::<Input, (response::Ok<b::Thing>,)>::get("b", "/b").handle(b_handler));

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
        .with(Endpoint::<Input>::get("same", "/a").handle(unit_handler))
        .with(Endpoint::<Input>::get("same", "/b").handle(unit_handler));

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
    _request: Request<Input<(), (), (), Json<Body>>>,
) -> Result<Responses<()>, ruse::Errors<(response::BadRequest<Problem>,)>> {
    Err(ruse::Errors::new(Problem))
}

async fn payload_problem_handler(
    _request: Request<Input<(), (), (), Json<Body>>>,
) -> Result<Responses<()>, ruse::Errors<(Response<status::Code<415>, Problem>,)>> {
    Err(ruse::Errors::new(Problem))
}

#[test]
fn reserved_statuses_cannot_be_declared() {
    // The endpoint decodes its body, so `400` is always the DecodeError
    // response and cannot also be declared.
    let bad_request = Router::new().with(
        Endpoint::<Input<(), (), (), Json<Body>>, (), (response::BadRequest<Problem>,)>::post(
            "bad400", "/bad",
        )
        .handle(problem_handler),
    );
    match generate(&bad_request, Info::new("Basic", "0.1.0")) {
        Err(Error::UnsupportedType { message }) => {
            assert!(message.contains("400"), "{message}");
        }
        other => panic!("expected a reserved status error, got {other:?}"),
    }

    let unsupported_media_type = Router::new().with(
        Endpoint::<Input<(), (), (), Json<Body>>, (), (Response<status::Code<415>, Problem>,)>::post("bad415", "/bad")
            .handle(payload_problem_handler),
    );
    match generate(&unsupported_media_type, Info::new("Basic", "0.1.0")) {
        Err(Error::UnsupportedType { message }) => {
            assert!(message.contains("415"), "{message}");
        }
        other => panic!("expected a reserved status error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Regression: an `Exclude`d endpoint used to have its types collected before
// the exclusion was honoured, so two excluded-equal names still failed
// generation. Exclusion now happens before type collection, so an excluded
// endpoint cannot affect the document at all.
// ---------------------------------------------------------------------------

#[test]
fn an_excluded_endpoint_does_not_contribute_types() {
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<a::Thing>,)>::get("a", "/a").handle(a_handler))
        .with(
            Endpoint::<Input, (response::Ok<b::Thing>,)>::get("b", "/b")
                .annotate(ruse_openapi::OpenAPI::Exclude(true))
                .handle(b_handler),
        );

    let spec = generate(&router, Info::new("Basic", "0.1.0"))
        .unwrap()
        .into_value();
    assert!(spec["paths"].get("/b").is_none());
    assert!(spec["paths"].get("/a").is_some());
    assert!(spec["components"]["schemas"]["Thing"].is_object());
}

// ---------------------------------------------------------------------------
// Regression: `License` documents `identifier` and `url` as mutually
// exclusive in OpenAPI 3.1, but both were written, producing a document the
// official schema rejects. Generation now fails instead.
// ---------------------------------------------------------------------------

#[test]
fn a_license_with_an_identifier_and_a_url_is_an_error() {
    const LICENSE: ruse_openapi::License = ruse_openapi::License {
        name: "MIT",
        identifier: Some("MIT"),
        url: Some("https://opensource.org/license/mit"),
    };
    let router = Router::new()
        .annotate(ruse_openapi::OpenAPI::License(&LICENSE))
        .with(Endpoint::<Input>::get("ping", "/ping").handle(unit_handler));

    match generate(&router, Info::new("Basic", "0.1.0")) {
        Err(Error::License { message }) => {
            assert!(message.contains("mutually exclusive"), "{message}");
        }
        other => panic!("expected a license error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Regression: `/users/:id` and `/users/:name` match the same requests, and the
// router now rejects them as duplicate routes rather than documenting two
// unreachable operations.
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize, specta::Type)]
#[allow(dead_code)]
struct IdA {
    id: u32,
}

#[derive(serde::Deserialize, specta::Type)]
#[allow(dead_code)]
struct IdB {
    name: u32,
}

async fn id_a(_request: Request<Input<IdA>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn id_b(_request: Request<Input<IdB>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn two_names_for_the_same_path_are_a_validation_error() {
    let router = Router::new()
        .with(Endpoint::<Input<IdA>>::get("a", "/users/:id").handle(id_a))
        .with(Endpoint::<Input<IdB>>::get("b", "/users/:name").handle(id_b));

    match generate(&router, Info::new("Basic", "0.1.0")) {
        Err(Error::Validation(error)) => {
            assert_eq!(error.kind(), ruse::ValidationErrorKind::DuplicateRoute);
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Regression: a literal `{id}` segment used to be a valid route that rendered
// as `/users/{id}` and silently overwrote the `/users/:id` operation in
// `paths`. A path pattern can no longer contain braces.
// ---------------------------------------------------------------------------

#[test]
fn a_literal_brace_path_is_a_validation_error() {
    let router = Router::new()
        .with(endpoint_with_id("by_id", "/users/:id"))
        .with(endpoint_with_id("literal", "/users/{id}"));

    match generate(&router, Info::new("Basic", "0.1.0")) {
        Err(Error::Validation(error)) => {
            assert_eq!(error.kind(), ruse::ValidationErrorKind::PathPattern);
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

async fn id_handler(_request: Request<Input<IdA>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

fn endpoint_with_id(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
    Endpoint::<Input<IdA>>::get(id, path).handle(id_handler)
}

// ---------------------------------------------------------------------------
// Regression: `/things/:id/:id` produced two identical OpenAPI path
// parameters, and the router could never decode it. The router now rejects a
// repeated path parameter.
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize, specta::Type)]
#[allow(dead_code)]
struct Dup {
    id: u32,
}

async fn dup_handler(_request: Request<Input<Dup>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[test]
fn a_duplicated_path_parameter_is_a_validation_error() {
    let router = Router::new()
        .with(Endpoint::<Input<Dup>>::get("dup", "/things/:id/:id").handle(dup_handler));

    match generate(&router, Info::new("Basic", "0.1.0")) {
        Err(Error::Validation(error)) => {
            assert_eq!(error.kind(), ruse::ValidationErrorKind::DuplicatePathParam);
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

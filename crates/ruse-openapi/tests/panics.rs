//! `CatchPanic` errors are documented like any middleware error.

use ruse::{
    CatchPanic, CatchPanicLayer, Endpoint, HttpStatus, Input, Responses, Router, StatusCode, With,
    response,
};
use ruse_openapi::{Info, generate};
use serde::Serialize;
use serde_json::json;
use specta::Type;

#[derive(Serialize, Type)]
struct Crashed {
    detail: Option<String>,
}

impl HttpStatus for Crashed {
    const STATUS: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
}

type DefaultApi = Endpoint<Input, response::Ok<String>, (), With<(), (CatchPanic,)>>;
type CustomApi = Endpoint<Input, response::Ok<String>, (), With<(), (CatchPanic<Crashed>,)>>;

#[test]
fn catch_panic_errors_are_documented() {
    let default: DefaultApi = Endpoint::get("default", "/default");
    let custom: CustomApi = Endpoint::get("custom", "/custom");
    let router = Router::new()
        .with(
            default.handle_with((CatchPanicLayer::default(),), |_req| async {
                Ok(Responses::new(String::new()))
            }),
        )
        .with(custom.handle_with(
            (CatchPanicLayer::new(|_: &ruse::Panicked| Crashed {
                detail: None,
            }),),
            |_req| async { Ok(Responses::new(String::new())) },
        ));
    let spec = generate(&router, Info::new("Panics", "0.1.0"))
        .unwrap()
        .into_value();

    let default = &spec["paths"]["/default"]["get"]["responses"];
    assert!(default.get("200").is_some(), "{default:#}");
    let error = &default["500"]["content"]["application/json"]["schema"];
    assert!(!error.is_null(), "the 500 is documented: {default:#}");

    let custom = &spec["paths"]["/custom"]["get"]["responses"];
    let error = &custom["503"]["content"]["application/json"]["schema"];
    assert!(!error.is_null(), "the 503 is documented: {custom:#}");
    let crashed = &spec["components"]["schemas"]["Crashed"];
    assert_eq!(crashed["type"], json!("object"), "{crashed:#}");
}

//! Endpoints the client leaves out, `OpenAPI::Exclude`, big integers and the
//! file header.

use ruse::{Endpoint, ReplyOf, RequestOf, Responses, Router, response};
use ruse_openapi::OpenAPI;
use ruse_typescript::{Bigint, Config, Error, generate};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct Counter {
    big: i64,
}

type UploadApi = Endpoint<ruse::Body, response::Ok<()>>;
type CounterApi = Endpoint<(), response::Ok<Counter>>;
type PlainApi = Endpoint<(), response::Ok<()>>;

const UPLOAD: UploadApi = Endpoint::post("upload", "/upload");
const COUNTER: CounterApi = Endpoint::get("counter", "/counter");
const EXCLUDED: PlainApi = Endpoint::get("excluded", "/excluded").annotate(OpenAPI::Exclude(true));

async fn upload(_: RequestOf<UploadApi>) -> ReplyOf<UploadApi> {
    Ok(Responses::new(()))
}

async fn counter(_: RequestOf<CounterApi>) -> ReplyOf<CounterApi> {
    Ok(Responses::new(Counter { big: 1 }))
}

async fn plain(_: RequestOf<PlainApi>) -> ReplyOf<PlainApi> {
    Ok(Responses::new(()))
}

#[test]
fn unsupported_endpoints_are_omitted_with_a_note() {
    let router = Router::new()
        .with(UPLOAD.handle(upload))
        .with(Endpoint::<(), response::Ok<()>>::get("ping", "/ping").handle(plain));
    let source = generate(&router, Config::default()).expect("the rest is supported");
    assert!(source.contains("streamed payloads aren't supported"));
    assert!(!source.contains("[\"upload\"]"));
    assert!(source.contains("[\"ping\"]"));
}

#[test]
fn openapi_exclude_does_not_remove_an_endpoint() {
    let router = Router::new().with(EXCLUDED.handle(plain));
    let source = generate(&router, Config::default()).expect("the endpoint is supported");
    assert!(source.contains("[\"excluded\"]"));
}

#[test]
fn big_integers_need_a_configuration() {
    let router = Router::new().with(COUNTER.handle(counter));
    assert!(matches!(
        generate(&router, Config::default()),
        Err(Error::Typescript(_))
    ));

    let number = generate(&router, Config::new().bigint(Bigint::Number)).expect("configured");
    assert!(number.contains("big: number"));
    let bigint = generate(&router, Config::new().bigint(Bigint::BigInt)).expect("configured");
    assert!(bigint.contains("big: bigint"));
}

#[test]
fn the_header_is_prepended() {
    let router = Router::new().with(EXCLUDED.handle(plain));
    let source =
        generate(&router, Config::new().header("// a header")).expect("the endpoint is supported");
    assert!(source.starts_with("// a header\n"));
}

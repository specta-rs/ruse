//! The generated client's URL encoding.

use ruse::{Endpoint, Path, ReplyOf, RequestOf, Responses, Router, response};
use ruse_typescript::{Config, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Serialize, Type)]
struct NamePath {
    name: String,
}

type NameApi = Endpoint<Path<NamePath>, response::Ok<()>>;
const NAME: NameApi = Endpoint::get("name", "/names/:name");

async fn name(_: RequestOf<NameApi>) -> ReplyOf<NameApi> {
    Ok(Responses::new(()))
}

#[test]
fn dot_path_segments_are_percent_encoded() {
    let router = Router::new().with(NAME.handle(name));
    let source = generate(&router, Config::default()).expect("the router is valid");
    // `encodeURIComponent` leaves `.` alone, so a `.` or `..` parameter would
    // be resolved as path navigation by the browser or a proxy. The generated
    // helper must encode the dots to keep the value one literal segment.
    assert!(
        source.contains(r#"if (text === "." || text === "..") return text.replace(/\./g, "%2E");"#),
        "the path helper does not escape `.` and `..`:\n{source}"
    );
}

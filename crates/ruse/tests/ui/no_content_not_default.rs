use ruse::{Response, response};
use serde::Serialize;
use specta::Type;

// `no_content` is only for bodies a client could recreate from nothing, so
// the body type must implement `Default`.
#[derive(Serialize, Type)]
struct Body {
    value: String,
}

const RESPONSE: response::Ok<Body> = Response::new().no_content();

fn main() {
    let _ = RESPONSE;
}

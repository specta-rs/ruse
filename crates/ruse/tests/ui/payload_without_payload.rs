use ruse::{Endpoint, Input, Payload, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

// The endpoint has no payload, so there's nothing to annotate.
const ENDPOINT: Endpoint<Input, (response::Ok<User>,)> =
    Endpoint::get("getUser", "/users").payload(Payload::new());

fn main() {
    let _ = ENDPOINT;
}

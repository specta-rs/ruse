use ruse::{Endpoint, Payload, Input};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

// `Out` holds body types instead of response declarations.
const ENDPOINT: Endpoint<Input, (User,)> = Endpoint::get("getUser", "/users");

fn main() {
    let _ = (ENDPOINT, Payload::<()>::new());
}

use ruse::{Endpoint, Response, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

// The annotation tuple must match `Out`: here it names a different status.
const WRONG_STATUS: Endpoint<(), (response::Ok<User>,)> =
    Endpoint::get("getUser", "/users").responses((response::Created::<User>::new(),));

// ...and here it has the wrong number of declarations.
const WRONG_COUNT: Endpoint<(), (response::Ok<User>,)> =
    Endpoint::get("getUser", "/users").responses((Response::new(), Response::new()));

fn main() {
    let _ = (WRONG_STATUS, WRONG_COUNT);
}

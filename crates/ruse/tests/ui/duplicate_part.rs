use ruse::{Endpoint, Path, Query, response};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct A {
    id: u32,
}

#[derive(Deserialize, Type)]
struct B {
    id: u32,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

// Two path parts.
const ENDPOINT: Endpoint<(Path<A>, Query<B>, Path<B>), response::Ok<User>> =
    Endpoint::get("getUser", "/users/:id");

fn main() {
    let _ = ENDPOINT;
}

use ruse::{Endpoint, InputParts, Unset, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

struct Cookies;

// Input parts are sealed, so new part kinds can be added to Ruse later.
impl InputParts for Cookies {
    type Path = Unset;
    type Query = Unset;
    type Headers = Unset;
    type Payload = Unset;
}

const ENDPOINT: Endpoint<Cookies, response::Ok<User>> = Endpoint::get("getUser", "/users");

fn main() {
    let _ = ENDPOINT;
}

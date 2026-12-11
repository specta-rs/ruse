use ruse::{Endpoint, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

#[derive(Type)]
struct NotSerialize;

const ENDPOINT: Endpoint<(), (response::Of<User>,)> = Endpoint::get("getUser", "/users");

fn main() {
    let _ = ENDPOINT;
}

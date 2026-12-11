use ruse::{Endpoint, Input, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

#[derive(Type)]
struct NotSerialize;

const ENDPOINT: Endpoint<Input, (response::Created<User, NotSerialize>,)> = Endpoint::get("getUser", "/users");

fn main() {
    let _ = ENDPOINT;
}

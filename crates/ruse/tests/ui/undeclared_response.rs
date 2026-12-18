use ruse::{Endpoint, Request, Responses, Result, response, Input};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

#[derive(Serialize, Type)]
struct Other;

#[derive(Serialize, Type)]
struct NotFound;

#[derive(Serialize, Type)]
struct Unauthorized;

const ENDPOINT: Endpoint<Input, (response::Ok<User>,)> = Endpoint::get("getUser", "/users");

async fn handler(_req: Request<Input>) -> Result<Responses<(response::Ok<User>,)>> {
    Ok(Responses::new(Other))
}

fn main() {
    let _ = ENDPOINT.handle(handler);
}

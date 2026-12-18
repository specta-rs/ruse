use ruse::{Endpoint, Request, Responses, Result, response, Input};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

async fn handler(_req: Request<Input>) -> Result<Responses<(response::Ok<User>,)>> {
    Ok(Responses::new(User { id: 1 }))
}

fn main() {
    // The endpoint's types must come from a const or a turbofish, not the handler.
    let _ = Endpoint::get("getUser", "/users").handle(handler);
}

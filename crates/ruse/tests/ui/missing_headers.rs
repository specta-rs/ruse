use ruse::{Endpoint, Input, Request, Responses, Result, response};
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

#[derive(Serialize, Type)]
struct Location {
    location: String,
}

type Out = (response::Created<User, Location>,);

const ENDPOINT: Endpoint<Input, Out> = Endpoint::post("createUser", "/users");

async fn handler(_req: Request<Input>) -> Result<Responses<Out>> {
    Ok(Responses::new(User { id: 1 }))
}

fn main() {
    let _ = ENDPOINT.handle(handler);
}

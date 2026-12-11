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

type Out = (response::Ok<User>, response::Created<User>);

const ENDPOINT: Endpoint<Input, Out> = Endpoint::get("getUser", "/users");

async fn handler(_req: Request<Input>) -> Result<Responses<Out>> {
    let user = User { id: 1 };
    let _responses: Responses<Out> = Responses::new(user);
    todo!()
}

fn main() {
    let _ = ENDPOINT.handle(handler);
}

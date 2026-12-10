use ruse::{Endpoint, Input, Request, Response, Responses, Result};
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

type In = Input<()>;

const ENDPOINT: Endpoint<In, (User,)> = Endpoint::get("getUser", "/users")
    .responses((Response::ok::<User>(),));

async fn handler(_req: Request<In>) -> Result<Responses<(User,)>> {
    Ok(Responses::new(Other))
}

fn main() {
    let _ = ENDPOINT.handle(handler);
}

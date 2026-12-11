use ruse::{Endpoint, Errors, ReplyOf, Request, response};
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

type Api = Endpoint<(), (response::Ok<User>,), (response::NotFound<NotFound>,)>;

const ENDPOINT: Api = Endpoint::get("getUser", "/users");

async fn handler(_req: Request<()>) -> ReplyOf<Api> {
    Err(Errors::new(Unauthorized))
}

fn main() {
    let _ = ENDPOINT.handle(handler);
}

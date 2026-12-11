use ruse::{Endpoint, Input, Request, Responses, Result, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

fn main() {
    // An annotated closure doesn't supply the endpoint's types either.
    let _ = Endpoint::get("getUser", "/users").handle(
        |_req: Request<Input>| async { Result::<Responses<(response::Ok<User>,)>>::Ok(Responses::new(User { id: 1 })) },
    );
}

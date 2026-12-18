use ruse::{Endpoint, Reply, Request, Responses, response, Input};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

async fn get_user(req: Request<Input<UserPath>>) -> Reply<response::Ok<User>> {
    Ok(Responses::new(User { id: req.path.id }))
}

fn main() {
    // The endpoint's types never come from the handler, parts or not.
    let _ = Endpoint::get("getUser", "/users/:id").handle(get_user);
}

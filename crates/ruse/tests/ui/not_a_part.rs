use ruse::{Endpoint, Path, response};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Deserialize, Type)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

// A bare payload type isn't a part: it needs `Json<CreateUser>`.
const ENDPOINT: Endpoint<(Path<UserPath>, CreateUser), response::Ok<User>> =
    Endpoint::put("putUser", "/users/:id");

fn main() {
    let _ = ENDPOINT;
}

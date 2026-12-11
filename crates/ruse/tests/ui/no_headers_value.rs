use ruse::{NoHeaders, Responses, WithHeaders, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

fn main() {
    // A response without headers takes the bare body, not `WithHeaders`.
    let _ = Responses::<(response::Ok<User>,)>::new(WithHeaders(User { id: 1 }, NoHeaders));
}

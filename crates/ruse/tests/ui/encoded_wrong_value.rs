use ruse::{Endpoint, Form, Input, ReplyOf, RequestOf, Responses, response};
use serde::Serialize;
use specta::Type;

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

type UserApi = Endpoint<Input, (response::Ok<Form<User>>,)>;

// A `Form<User>` response is answered with a plain `User`, nothing else.
async fn user(_: RequestOf<UserApi>) -> ReplyOf<UserApi> {
    Ok(Responses::new(String::from("user")))
}

fn main() {
    let _ = UserApi::get("user", "/user").handle(user);
}

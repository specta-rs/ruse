use ruse::{Endpoint, Errors, GroupDef, Middleware, ReplyOf, errors, response, Input};

struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<errors::Unauthorized>;
    type Security = ();
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = (SessionAuth,);
}

type GetUserApi = Endpoint<Input, response::Ok<()>, response::Of<errors::NotFound>, Users>;

fn main() {
    // Neither the endpoint nor `SessionAuth` declares `Conflict`.
    let _: ReplyOf<GetUserApi> = Err(Errors::new(errors::Conflict));
}

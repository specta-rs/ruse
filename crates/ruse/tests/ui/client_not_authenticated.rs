use ruse::{
    Endpoint, GroupDef, Middleware, Router, errors, response, security::{Bearer, Name}, Input,
};

struct Session;
impl Name for Session {
    const NAME: &'static str = "session";
}

struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<errors::Unauthorized>;
    type Security = (Bearer<Session>,);
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = (SessionAuth,);
}

const ME: Endpoint<Input, response::Ok<()>, (), Users> = Endpoint::get("me", "/me");

async fn call() {
    // The client never authenticated for `SessionAuth`.
    let client = ruse::test::client(Router::new());
    let _ = ME.call(&client, ruse::client::Args::default()).await;
}

fn main() {
    let _ = call();
}

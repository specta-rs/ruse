use std::convert::Infallible;

use ruse::{
    Endpoint, Input, Middleware, Router, With, client::ClientCx, errors, response,
    security::{Bearer, Name, Redacted},
};

struct Token;
impl Name for Token {
    const NAME: &'static str = "token";
}

struct TokenAuth;
impl Middleware for TokenAuth {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<errors::Unauthorized>;
    type Security = (Bearer<Token>,);
}

const ME: Endpoint<Input, response::Ok<()>, (), With<(), (TokenAuth,)>> = Endpoint::get("me", "/me");

async fn call() {
    // `TokenAuth` is covered twice: directly and through its scheme.
    let client = ruse::test::client(Router::new())
        .authenticate::<TokenAuth>(Redacted::new("a".to_owned()))
        .authenticate_scheme::<Bearer<Token>>(|_cx: ClientCx| async {
            Ok::<_, Infallible>(Redacted::new("b".to_owned()))
        });
    let _ = ME.call(&client, ruse::client::Args::default()).await;
}

fn main() {
    let _ = call();
}

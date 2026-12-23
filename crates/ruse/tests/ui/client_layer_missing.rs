use ruse::{Endpoint, GroupDef, Input, Middleware, Router, errors, response, security::ClientRequired};

/// The server rejects unsigned requests, so a client must sign them.
struct Signed;
impl Middleware for Signed {
    type Provides = ();
    type Requires = ();
    type Errors = response::Of<errors::BadRequest>;
    type Security = ClientRequired;
}

struct Payments;
impl GroupDef for Payments {
    const ID: &'static str = "payments";
    type Api = ();
    type Middleware = (Signed,);
}

const PAY: Endpoint<Input, response::Ok<()>, (), Payments> = Endpoint::post("pay", "/pay");

async fn call() {
    // The client has no layer for `Signed`.
    let client = ruse::test::client(Router::new());
    let _ = PAY.call(&client, ruse::client::Args::default()).await;
}

fn main() {
    let _ = call();
}

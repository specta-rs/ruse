use ruse::{Endpoint, GroupDef, Middleware, RequestOf, response, Input};

struct Session;
struct Tenant;

struct SessionAuth;
impl Middleware for SessionAuth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = (SessionAuth,);
}

type GetUserApi = Endpoint<Input, response::Ok<()>, (), Users>;

fn read(req: RequestOf<GetUserApi>) {
    let _: &Session = req.provided.get();
    // Nothing in `Users`' stack provides a `Tenant`.
    let _: &Tenant = req.provided.get();
    let _ = req.provided.get::<Tenant, _>();
}

fn main() {}

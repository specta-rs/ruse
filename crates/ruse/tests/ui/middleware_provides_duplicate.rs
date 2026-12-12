use ruse::{
    GroupDef, Middleware, Stack,
    middleware::{Chain, list::Nil},
};

struct Session;

struct Auth;
impl Middleware for Auth {
    type Provides = (Session,);
    type Requires = ();
    type Errors = ();
    type Security = ();
}

struct NeedsSession;
impl Middleware for NeedsSession {
    type Provides = ();
    type Requires = (Session,);
    type Errors = ();
    type Security = ();
}

fn well_formed<S: Stack, Idx>()
where
    S::Middleware: Chain<Nil, Idx>,
{
}
// Two middleware provide `Session`, so `req.provided.get::<Session>()` would be ambiguous.
struct Users;
impl GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = (Auth, Auth);
}

fn main() {
    well_formed::<Users, _>();
}

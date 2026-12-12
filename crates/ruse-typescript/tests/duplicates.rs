//! Failures the generator reports instead of emitting a wrong client.

use ruse::{Endpoint, ReplyOf, RequestOf, Responses, Router, response};
use ruse_typescript::{Config, Error, generate};

mod first {
    use serde::Serialize;
    use specta::Type;

    #[derive(Serialize, Type)]
    pub(crate) struct Item {
        pub(crate) id: u32,
    }
}

mod second {
    use serde::Serialize;
    use specta::Type;

    #[derive(Serialize, Type)]
    pub(crate) struct Item {
        pub(crate) name: String,
    }
}

type FirstApi = Endpoint<(), response::Ok<first::Item>>;
type SecondApi = Endpoint<(), response::Ok<second::Item>>;
struct Users;
impl ruse::GroupDef for Users {
    const ID: &'static str = "users";
    type Api = ();
    type Middleware = ();
}

type DuplicateApi = Endpoint<(), response::Ok<()>, (), Users>;

const FIRST: FirstApi = Endpoint::get("first", "/first");
const SECOND: SecondApi = Endpoint::get("second", "/second");
const DUPLICATE: DuplicateApi = Endpoint::get("users", "/duplicate");

async fn first(_: RequestOf<FirstApi>) -> ReplyOf<FirstApi> {
    Ok(Responses::new(first::Item { id: 1 }))
}

async fn second(_: RequestOf<SecondApi>) -> ReplyOf<SecondApi> {
    Ok(Responses::new(second::Item { name: "two".into() }))
}

async fn duplicate(_: RequestOf<DuplicateApi>) -> ReplyOf<DuplicateApi> {
    Ok(Responses::new(()))
}

#[test]
fn duplicate_type_names_are_an_error() {
    let router = Router::new()
        .with(FIRST.handle(first))
        .with(SECOND.handle(second));
    let error = generate(&router, Config::default()).expect_err("the names collide");
    assert!(matches!(
        error,
        Error::DuplicateTypeName { name, .. } if name == "Item"
    ));
}

#[test]
fn an_endpoint_and_a_group_cannot_share_a_key() {
    let group = ruse::Group::<Users>::new().with(DUPLICATE.handle(duplicate));
    let router = Router::new()
        .with(
            Endpoint::<(), response::Ok<()>>::get("users", "/root")
                .handle(|_| async { Ok(Responses::new(())) }),
        )
        .group(group);
    let error = generate(&router, Config::default()).expect_err("the keys collide");
    assert!(matches!(error, Error::NameCollision { name, .. } if name == "users"));
}

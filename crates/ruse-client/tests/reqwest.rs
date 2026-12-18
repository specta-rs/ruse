//! The reqwest transport against a real hyper server.

use http::StatusCode;
use ruse::{
    Endpoint, Errors, Input, Json, ReplyOf, RequestOf, Responses, Router, client::ClientError,
    response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct User {
    id: u32,
    name: String,
}

#[derive(Debug, Serialize, Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct NotFoundBody {
    message: String,
}

type GetUserApi = Endpoint<Input<UserPath>, response::Ok<User>, response::NotFound<NotFoundBody>>;
const GET_USER: GetUserApi = Endpoint::get("getUser", "/users/:id");

type CreateUserApi = Endpoint<Input<(), (), (), Json<User>>, response::Created<User>>;
const CREATE_USER: CreateUserApi = Endpoint::post("createUser", "/users");

async fn get_user(req: RequestOf<GetUserApi>) -> ReplyOf<GetUserApi> {
    if req.path.id == 404 {
        return Err(Errors::new(NotFoundBody {
            message: "missing".to_owned(),
        }));
    }
    Ok(Responses::new(User {
        id: req.path.id,
        name: "ferris".to_owned(),
    }))
}

async fn create_user(req: RequestOf<CreateUserApi>) -> ReplyOf<CreateUserApi> {
    Ok(Responses::new(req.payload))
}

#[tokio::test]
async fn a_real_server_round_trips() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .with(GET_USER.handle(get_user))
        .with(CREATE_USER.handle(create_user));
    let table = ruse_client::Routes::of(&router);
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let client = ruse_client::client(format!("http://{address}")).routes(table);

    let user = GET_USER
        .call(
            &client,
            ruse_client::Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload),
        )
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 7);

    let created = CREATE_USER
        .call(
            &client,
            ruse_client::Args::new(
                (),
                (),
                (),
                User {
                    id: 0,
                    name: "posted".to_owned(),
                },
            ),
        )
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(
        created,
        User {
            id: 0,
            name: "posted".to_owned()
        }
    );

    let error = GET_USER
        .call(
            &client,
            ruse_client::Args::new(UserPath { id: 404 }, (), (), ruse::NoPayload),
        )
        .await
        .unwrap_err();
    let ClientError::Declared(errors) = error else {
        panic!("expected a declared error, got {error:?}");
    };
    assert_eq!(errors.take::<NotFoundBody, _>().unwrap().message, "missing");

    let raw = GET_USER
        .call_raw(
            &client,
            ruse_client::Args::new(UserPath { id: 1 }, (), (), ruse::NoPayload),
        )
        .await
        .unwrap();
    assert_eq!(raw.status(), StatusCode::OK);

    server.abort();
}

#[tokio::test]
async fn the_response_limit_applies_over_a_real_server() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().with(GET_USER.handle(get_user));
    let table = ruse_client::Routes::of(&router);
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let client = ruse_client::client(format!("http://{address}"))
        .routes(table)
        .max_response_size(Some(8));

    let error = GET_USER
        .call(
            &client,
            ruse_client::Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ClientError::TooLarge { limit: 8 }),
        "got {error:?}"
    );

    // A larger limit decodes the same response.
    let client = client.max_response_size(Some(1024));
    let user = GET_USER
        .call(
            &client,
            ruse_client::Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload),
        )
        .await
        .unwrap()
        .take::<User, _>()
        .unwrap();
    assert_eq!(user.id, 7);

    // Raw mode returns the response untouched.
    let client = client.max_response_size(Some(1));
    let raw = GET_USER
        .call_raw(
            &client,
            ruse_client::Args::new(UserPath { id: 7 }, (), (), ruse::NoPayload),
        )
        .await
        .unwrap();
    assert_eq!(raw.status(), StatusCode::OK);

    server.abort();
}

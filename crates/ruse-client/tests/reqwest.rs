//! The reqwest transport against a real hyper server.

use http::StatusCode;
use ruse::{
    Endpoint, Errors, Input, Json, ReplyOf, RequestOf, Responses, Router, WithHeaders,
    client::ClientError, response,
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

type RedirectApi = Endpoint<Input, response::Redirect>;
const REDIRECT: RedirectApi = Endpoint::get("redirect", "/redirect");

async fn redirect(_req: RequestOf<RedirectApi>) -> ReplyOf<RedirectApi> {
    Ok(Responses::redirect("/next"))
}

#[tokio::test]
async fn declared_redirects_are_not_followed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().with(REDIRECT.handle(redirect));
    let table = ruse_client::Routes::of(&router);
    let server = tokio::spawn(ruse_hyper::serve(listener, router));

    let client = ruse_client::client(format!("http://{address}")).routes(table);

    let response = REDIRECT
        .call(&client, ruse_client::Args::default())
        .await
        .unwrap();
    let WithHeaders((), location) = response
        .take::<WithHeaders<(), response::Location>, _>()
        .unwrap();
    assert_eq!(location.location, "/next");

    let raw = REDIRECT
        .call_raw(&client, ruse_client::Args::default())
        .await
        .unwrap();
    assert_eq!(raw.status(), StatusCode::SEE_OTHER);
    assert_eq!(raw.headers()["location"], "/next");

    server.abort();
}

type ReportBody = ruse::Representations<(Json<User>, ruse::Text)>;
type ReportApi = Endpoint<Input, response::Ok<ReportBody>>;
const REPORT: ReportApi = Endpoint::get("getReport", "/report");

async fn report(req: RequestOf<ReportApi>) -> ReplyOf<ReportApi> {
    let user = User {
        id: 1,
        name: "ferris".to_owned(),
    };
    if req.negotiated::<ReportBody>().is::<ruse::codec::Text, _>() {
        Ok(Responses::new(ruse::one_of::Two::B(format!(
            "{}#{}",
            user.name, user.id
        ))))
    } else {
        Ok(Responses::new(ruse::one_of::Two::A(user)))
    }
}

#[tokio::test]
async fn representations_round_trip_over_a_real_server() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().with(REPORT.handle(report));
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let client = ruse_client::client(format!("http://{address}"));

    let reply = REPORT
        .call(
            &client,
            ruse_client::Args::default().accept::<ruse::codec::Text>(),
        )
        .await
        .unwrap();
    assert_eq!(
        reply.take_representation::<ruse::codec::Text, _>().unwrap(),
        "ferris#1"
    );

    let (reply, parts) = REPORT
        .call_with_raw(&client, ruse_client::Args::default())
        .await
        .unwrap();
    assert_eq!(parts.headers["content-type"], "application/json");
    assert_eq!(parts.headers["vary"], "accept");
    assert_eq!(
        reply
            .take_representation::<ruse::codec::Json, _>()
            .unwrap()
            .name,
        "ferris"
    );

    server.abort();
}

#[tokio::test]
async fn a_multipart_form_round_trips_over_a_real_server() {
    use ruse::{File, Multipart, Text};

    #[derive(Serialize, Deserialize, Type)]
    struct Upload {
        title: String,
        files: Vec<File>,
    }

    type UploadApi = Endpoint<Input<(), (), (), Multipart<Upload>>, response::Created<Text>>;
    const UPLOAD: UploadApi = Endpoint::post("upload", "/upload");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().with(UPLOAD.handle(|req| async move {
        let Upload { title, files } = req.payload;
        let files = files
            .iter()
            .map(|file| {
                format!(
                    "{}:{}:{}",
                    file.file_name().unwrap_or_default(),
                    file.content_type().unwrap_or_default(),
                    file.len()
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        Ok(Responses::new(format!("{title} {files}")))
    }));
    let server = tokio::spawn(ruse_hyper::serve(listener, router));
    let client = ruse_client::client(format!("http://{address}"));

    let upload = Upload {
        title: "Holiday".to_owned(),
        files: vec![
            File::new("a.png", "image/png", vec![0_u8; 70_000]),
            File::new("b.txt", "text/plain", "hello"),
        ],
    };
    let summary = UPLOAD
        .call(&client, ruse_client::Args::new((), (), (), upload))
        .await
        .unwrap()
        .take::<String, _>()
        .unwrap();
    assert_eq!(summary, "Holiday a.png:image/png:70000,b.txt:text/plain:5");

    server.abort();
}

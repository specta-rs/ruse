//! `serve` tests over a real TCP connection.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ruse::{Endpoint, Input, Request, Responses, Result, Router, Text, response};
use ruse_hyper::{IntoListener, ServeError, serve};
use serde::Serialize;
use specta::Type;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[derive(Serialize, Type)]
struct Hello {
    message: String,
}

async fn hello(_request: Request<Input>) -> Result<Responses<(response::Ok<Hello>,)>> {
    Ok(Responses::new(Hello {
        message: "hi".into(),
    }))
}

fn router() -> Router {
    Router::new()
        .with(Endpoint::<Input, (response::Ok<Hello>,)>::get("hello", "/hello").handle(hello))
}

type EchoTextApi = Endpoint<Input<(), (), (), Text>, (response::Ok<Text>,)>;
const ECHO_TEXT: EchoTextApi = Endpoint::post("echoText", "/echo-text");

fn text_router() -> Router {
    Router::new().with(ECHO_TEXT.handle(|req| async move { Ok(Responses::new(req.payload)) }))
}

async fn round_trip(router: Router, request: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(serve(listener, router));

    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();

    server.abort();
    response
}

#[tokio::test]
async fn serves_a_real_request() {
    let response = round_trip(
        router(),
        "GET /hello HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;

    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(
        response
            .to_ascii_lowercase()
            .contains("content-type: application/json"),
        "{response}"
    );
    assert!(response.contains(r#"{"message":"hi"}"#), "{response}");
}

#[tokio::test]
async fn serves_404s_and_405s() {
    let response = round_trip(
        router(),
        "GET /missing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 404 Not Found"), "{response}");

    let response = round_trip(
        router(),
        "POST /hello HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(
        response.starts_with("HTTP/1.1 405 Method Not Allowed"),
        "{response}"
    );
    assert!(
        response.to_ascii_lowercase().contains("allow: get"),
        "{response}"
    );
}

#[tokio::test]
async fn rejects_a_huge_declared_body_without_reading_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(serve(listener, text_router()));

    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            b"POST /echo-text HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\n\
              Content-Length: 1099511627776\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_to_string(&mut response),
    )
    .await
    .expect("the server answered without waiting for the body")
    .unwrap();
    server.abort();
    assert!(
        response.starts_with("HTTP/1.1 413 Payload Too Large"),
        "{response}"
    );
}

#[tokio::test]
async fn rejects_an_invalid_router_before_binding() {
    let router = Router::new()
        .with(Endpoint::<Input, (response::Ok<Hello>,)>::get("hello", "/hello").handle(hello))
        .with(Endpoint::<Input, (response::Ok<Hello>,)>::get("hello", "/hello").handle(hello));

    let error = serve("127.0.0.1:0", router).await.unwrap_err();
    assert!(matches!(error, ServeError::Validation(_)), "{error}");
}

#[tokio::test]
async fn binds_every_listener_shape() {
    assert!(IntoListener::into_listener("127.0.0.1:0").await.is_ok());
    assert!(
        IntoListener::into_listener(String::from("127.0.0.1:0"))
            .await
            .is_ok()
    );
    assert!(
        IntoListener::into_listener((Ipv4Addr::LOCALHOST, 0))
            .await
            .is_ok()
    );
    assert!(
        IntoListener::into_listener((Ipv6Addr::LOCALHOST, 0))
            .await
            .is_ok()
    );
    assert!(
        IntoListener::into_listener((IpAddr::from(Ipv4Addr::LOCALHOST), 0))
            .await
            .is_ok()
    );

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    assert!(IntoListener::into_listener(listener).await.is_ok());
}

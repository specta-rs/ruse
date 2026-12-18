//! Streaming bodies, server-sent events and `WebSocket`s over real TCP.

use std::net::SocketAddr;

use futures_util::{SinkExt, StreamExt};
use ruse::{
    Body, Endpoint, Errors, HttpStatus, Input, ReplyOf, RequestOf, Responses, Router, Sse,
    StatusCode, WebSocket, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

#[derive(Serialize, Type)]
struct Size {
    bytes: u64,
}

type UploadApi = Endpoint<Input<(), (), (), Body>, (response::Ok<Size>,)>;

async fn upload(req: RequestOf<UploadApi>) -> ReplyOf<UploadApi> {
    let mut body = req.payload;
    let mut bytes = 0;
    while let Some(Ok(chunk)) = body.chunk().await {
        bytes += chunk.len() as u64;
    }
    Ok(Responses::new(Size { bytes }))
}

#[derive(Serialize, Type)]
struct Tick {
    n: u32,
}

type TicksApi = Endpoint<Input, (response::Ok<Sse<Tick>>,)>;

#[derive(Deserialize, Type)]
struct Shout {
    text: String,
}

#[derive(Serialize, Type)]
struct Echo {
    text: String,
}

#[derive(Deserialize, Type)]
struct Room {
    room: String,
}

#[derive(Serialize, Type)]
struct Closed;

impl HttpStatus for Closed {
    const STATUS: StatusCode = StatusCode::FORBIDDEN;
}

/// Naming the socket lets the handler's closure know its message types.
type Chat = WebSocket<Shout, Echo>;

type ChatApi =
    Endpoint<Input<Room>, (response::SwitchingProtocols<Chat>,), (response::Of<Closed>,)>;

async fn chat(req: RequestOf<ChatApi>) -> ReplyOf<ChatApi> {
    if req.path.room == "closed" {
        return Err(Errors::new(Closed));
    }
    Ok(Responses::new(Chat::on_upgrade(|socket| async move {
        let (mut sender, mut receiver) = socket.split();
        while let Some(Ok(shout)) = receiver.recv().await {
            let text = shout.text.to_uppercase();
            if sender.send(Echo { text }).await.is_err() {
                break;
            }
        }
    })))
}

async fn start() -> SocketAddr {
    let router = Router::new()
        .with(UploadApi::post("upload", "/upload").handle(upload))
        .with(TicksApi::get("ticks", "/ticks").handle(|_| async {
            let ticks = futures_util::stream::iter((1..=3).map(|n| Tick { n }));
            Ok(Responses::new(Sse::new(ticks)))
        }))
        .with(ChatApi::get("chat", "/rooms/:room").handle(chat))
        .with(TicksApi::get("quiet", "/quiet").handle(|_| async {
            let ticks = futures_util::stream::unfold(0, |n| async move {
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                (n < 1).then_some((Tick { n }, n + 1))
            });
            Ok(Responses::new(
                Sse::new(ticks).keep_alive(std::time::Duration::from_millis(50)),
            ))
        }))
        .with(
            ChatApi::get("versioned", "/versioned/:room").handle(|_| async {
                Ok(Responses::new(
                    Chat::on_upgrade(|mut socket| async move {
                        let text = socket.protocol().unwrap_or("none").to_owned();
                        let _ = socket.send(Echo { text }).await;
                    })
                    .protocols(&["chat.v2", "chat.v1"]),
                ))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(ruse_hyper::serve(listener, router));
    address
}

async fn raw(address: SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test]
async fn streams_a_chunked_upload_into_the_handler() {
    let address = start().await;
    let mut request = b"POST /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    let chunk = vec![b'x'; 64 * 1024];
    for _ in 0..16 {
        request.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        request.extend_from_slice(&chunk);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"0\r\n\r\n");

    let response = raw(address, &request).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains(r#"{"bytes":1048576}"#), "{response}");
}

#[tokio::test]
async fn streams_server_sent_events() {
    let address = start().await;
    let response = raw(
        address,
        b"GET /ticks HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    let lower = response.to_ascii_lowercase();
    assert!(
        lower.contains("content-type: text/event-stream"),
        "{response}"
    );
    assert!(lower.contains("transfer-encoding: chunked"), "{response}");
    for n in 1..=3 {
        assert!(
            response.contains(&format!("data: {{\"n\":{n}}}\n\n")),
            "{response}"
        );
    }
}

#[tokio::test]
async fn upgrades_a_websocket_and_echoes_typed_messages() {
    let address = start().await;
    let request = format!("ws://{address}/rooms/lobby")
        .into_client_request()
        .unwrap();
    let (mut socket, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);

    socket
        .send(Message::text(r#"{"text":"hello"}"#))
        .await
        .unwrap();
    let reply = socket.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text(r#"{"text":"HELLO"}"#));

    socket
        .send(Message::text(r#"{"text":"again"}"#))
        .await
        .unwrap();
    let reply = socket.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text(r#"{"text":"AGAIN"}"#));
    socket.close(None).await.unwrap();
}

#[tokio::test]
async fn a_websocket_endpoint_can_refuse_before_upgrading() {
    let address = start().await;
    let request = format!("ws://{address}/rooms/closed")
        .into_client_request()
        .unwrap();
    let error = tokio_tungstenite::connect_async(request).await.unwrap_err();
    let tokio_tungstenite::tungstenite::Error::Http(response) = error else {
        panic!("expected an HTTP error, got {error}");
    };
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn sse_keep_alive_uses_tokios_timer() {
    let address = start().await;
    let response = raw(
        address,
        b"GET /quiet HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    let body = &response[response.find("\r\n\r\n").unwrap()..];
    assert!(body.matches(":\n\n").count() >= 2, "{response}");
    assert!(body.contains("data: {\"n\":0}"), "{response}");
}

#[tokio::test]
async fn negotiates_a_subprotocol() {
    let address = start().await;
    let mut request = format!("ws://{address}/versioned/x")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("sec-websocket-protocol", "chat.v1".parse().unwrap());
    let (mut socket, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(response.headers()["sec-websocket-protocol"], "chat.v1");
    let reply = socket.next().await.unwrap().unwrap();
    assert_eq!(reply, Message::text(r#"{"text":"chat.v1"}"#));
}

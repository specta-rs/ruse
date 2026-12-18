//! Streamed bodies, server-sent events and `WebSocket`s.

use std::{
    collections::VecDeque,
    convert::Infallible,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use futures_core::Stream;
use futures_sink::Sink;
use futures_util::stream;
use http::{Request as HttpRequest, StatusCode};
use ruse::{
    Body, Endpoint, Event, Input, Payload, ReplyOf, RequestOf, Responses, Router, Sse,
    ValidationErrorKind, WebSocket, response,
    sse::FAILURE_EVENT,
    ws::{Message, OnUpgrade, SocketError},
};
use serde::{Deserialize, Serialize};
use specta::Type;

fn request(method: &str, uri: &str, headers: &[(&str, &str)], body: Body) -> HttpRequest<Body> {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(body).unwrap()
}

#[derive(Serialize, Deserialize, Type)]
struct Count {
    bytes: u64,
    chunks: u32,
}

type UploadApi = Endpoint<Input<(), (), (), Body>, (response::Ok<Count>,)>;

async fn count(req: RequestOf<UploadApi>) -> ReplyOf<UploadApi> {
    let mut body = req.payload;
    let mut count = Count {
        bytes: 0,
        chunks: 0,
    };
    while let Some(chunk) = body.chunk().await {
        // A streamed payload's errors reach the handler; treat them as the end.
        let Ok(chunk) = chunk else { break };
        count.bytes += chunk.len() as u64;
        count.chunks += 1;
    }
    Ok(Responses::new(count))
}

const LIMITED_UPLOAD: UploadApi =
    Endpoint::post("limitedUpload", "/limited-upload").payload(Payload::new().max_size(4));

type DownloadApi = Endpoint<Input, (response::Ok<Body>,)>;

async fn download(_: RequestOf<DownloadApi>) -> ReplyOf<DownloadApi> {
    let chunks = stream::iter(["hello", " ", "world"].map(Ok::<_, Infallible>));
    Ok(Responses::new(Body::from_stream(chunks).with_length(11)))
}

#[derive(Serialize, Type)]
struct Tick {
    n: u32,
}

#[derive(Serialize, Type)]
struct Overheated {
    celsius: u32,
}

type TicksApi = Endpoint<Input, (response::Ok<Sse<Tick>>,)>;

type FailingApi = Endpoint<Input, (response::Ok<Sse<Tick, Overheated>>,)>;

fn chunked(chunks: &'static [&'static str]) -> Body {
    Body::from_stream(stream::iter(
        chunks.iter().map(|chunk| Ok::<_, Infallible>(*chunk)),
    ))
}

fn router() -> Router {
    Router::new()
        .with(UploadApi::post("upload", "/upload").handle(count))
        .with(LIMITED_UPLOAD.handle(count))
        .with(DownloadApi::get("download", "/download").handle(download))
        .with(TicksApi::get("ticks", "/ticks").handle(|_| async {
            let ticks = stream::iter([
                Event::new(Tick { n: 1 }).event("tick").id("1"),
                Event::new(Tick { n: 2 })
                    .event("multi\nline")
                    .retry(Duration::from_millis(1500)),
            ]);
            Ok(Responses::new(Sse::new(ticks)))
        }))
        .with(FailingApi::get("failing", "/failing").handle(|_| async {
            let items = stream::iter([
                Ok(Tick { n: 1 }),
                Err(Overheated { celsius: 90 }),
                Ok(Tick { n: 3 }),
            ]);
            Ok(Responses::new(Sse::new(items)))
        }))
}

#[tokio::test]
async fn a_streamed_payload_arrives_chunk_by_chunk() {
    let response = router()
        .handle(request(
            "POST",
            "/upload",
            &[],
            chunked(&["ab", "cde", "f"]),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap();
    let count: Count = serde_json::from_slice(&body).unwrap();
    assert_eq!((count.bytes, count.chunks), (6, 3));
}

#[tokio::test]
async fn a_streamed_payload_stops_at_its_limit() {
    let response = router()
        .handle(request(
            "POST",
            "/limited-upload",
            &[],
            chunked(&["ab", "cde", "f"]),
        ))
        .await;
    let body = response.into_body().collect().await.unwrap();
    let count: Count = serde_json::from_slice(&body).unwrap();
    assert_eq!(count.bytes, 2, "the chunk that crosses the limit fails");
}

#[tokio::test]
async fn a_streamed_response_keeps_its_chunks_and_length() {
    let response = router()
        .handle(request("GET", "/download", &[], Body::empty()))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    let mut body = response.into_body();
    assert_eq!(body.size_hint().exact(), Some(11));
    let mut chunks = Vec::new();
    while let Some(chunk) = body.chunk().await {
        chunks.push(chunk.unwrap());
    }
    assert_eq!(chunks, ["hello", " ", "world"]);
}

#[tokio::test]
async fn sse_sends_one_chunk_per_event() {
    let response = router()
        .handle(request("GET", "/ticks", &[], Body::empty()))
        .await;
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-cache");
    let mut body = response.into_body();
    let first = body.chunk().await.unwrap().unwrap();
    assert_eq!(first, "event: tick\nid: 1\ndata: {\"n\":1}\n\n");
    let second = body.chunk().await.unwrap().unwrap();
    assert_eq!(second, "event: multiline\nretry: 1500\ndata: {\"n\":2}\n\n");
    assert!(body.chunk().await.is_none());
}

#[tokio::test]
async fn an_sse_failure_is_the_last_event() {
    let response = router()
        .handle(request("GET", "/failing", &[], Body::empty()))
        .await;
    let body = response.into_body().collect().await.unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        format!("data: {{\"n\":1}}\n\nevent: {FAILURE_EVENT}\ndata: {{\"celsius\":90}}\n\n")
    );
}

// ---------------------------------------------------------------------------
// WebSockets
// ---------------------------------------------------------------------------

#[derive(Deserialize, Type)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ClientMessage {
    Say { text: String },
}

#[derive(Serialize, Type)]
struct ServerMessage {
    echo: String,
}

#[derive(Deserialize, Type)]
struct RoomPath {
    room: String,
}

type Chat = WebSocket<ClientMessage, ServerMessage>;

type ChatApi = Endpoint<Input<RoomPath>, (response::SwitchingProtocols<Chat>,)>;

async fn chat(req: RequestOf<ChatApi>) -> ReplyOf<ChatApi> {
    let room = req.path.room;
    Ok(Responses::new(WebSocket::on_upgrade(
        move |mut socket| async move {
            while let Some(message) = socket.recv().await {
                let echo = match message {
                    Ok(ClientMessage::Say { text }) => format!("{room}: {text}"),
                    Err(_) => "invalid".into(),
                };
                socket.send(ServerMessage { echo }).await.unwrap();
            }
        },
    )))
}

/// A transport that replays `incoming` and records what's sent.
struct Memory {
    incoming: VecDeque<Message>,
    sent: Arc<Mutex<Vec<Message>>>,
}

impl Stream for Memory {
    type Item = Result<Message, SocketError>;

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.get_mut().incoming.pop_front().map(Ok))
    }
}

impl Sink<Message> for Memory {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), SocketError> {
        self.sent.lock().unwrap().push(message);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }
}

const HANDSHAKE: &[(&str, &str)] = &[
    ("connection", "keep-alive, Upgrade"),
    ("upgrade", "websocket"),
    ("sec-websocket-version", "13"),
    ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
];

#[tokio::test]
async fn a_websocket_upgrades_and_exchanges_typed_messages() {
    let router = Router::new().with(ChatApi::get("chat", "/rooms/:room").handle(chat));
    router.validate().unwrap();

    let mut response = router
        .handle(request("GET", "/rooms/lobby", HANDSHAKE, Body::empty()))
        .await;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(response.headers()["upgrade"], "websocket");
    let upgrade = response.extensions_mut().remove::<OnUpgrade>().unwrap();

    let sent = Arc::new(Mutex::new(Vec::new()));
    let transport = Memory {
        incoming: VecDeque::from([
            Message::Text(r#"{"type":"say","text":"hi"}"#.into()),
            Message::Ping(bytes::Bytes::new()),
            Message::Binary(r#"{"type":"shout"}"#.into()),
            Message::Close(None),
        ]),
        sent: sent.clone(),
    };
    upgrade.run(transport).await;

    assert_eq!(
        *sent.lock().unwrap(),
        [
            Message::Text(r#"{"echo":"lobby: hi"}"#.into()),
            Message::Text(r#"{"echo":"invalid"}"#.into()),
        ]
    );
}

#[tokio::test]
async fn a_plain_request_to_a_websocket_is_426() {
    let router = Router::new().with(ChatApi::get("chat", "/rooms/:room").handle(chat));
    let response = router
        .handle(request("GET", "/rooms/lobby", &[], Body::empty()))
        .await;
    assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
    assert_eq!(response.headers()["sec-websocket-version"], "13");
}

type StreamedError = Endpoint<Input, (), (response::InternalServerError<Body>,)>;

#[test]
fn streams_are_rejected_where_they_cant_work() {
    let post_socket = Router::new().with(ChatApi::post("chat", "/rooms/:room").handle(chat));
    assert_eq!(
        post_socket.validate().unwrap_err().kind(),
        ValidationErrorKind::UnsupportedBody
    );

    let head_stream =
        Router::new().with(DownloadApi::head("download", "/download").handle(download));
    assert_eq!(
        head_stream.validate().unwrap_err().kind(),
        ValidationErrorKind::UnsupportedBody
    );

    let error_stream = Router::new().with(
        StreamedError::get("streamedError", "/x").handle(|_| async { Ok(Responses::empty()) }),
    );
    assert_eq!(
        error_stream.validate().unwrap_err().kind(),
        ValidationErrorKind::UnsupportedBody
    );
}

type ProtocolsApi = Endpoint<Input<RoomPath>, (response::SwitchingProtocols<Chat>,)>;

#[tokio::test]
async fn a_websocket_picks_the_servers_preferred_protocol() {
    let router = Router::new().with(
        ProtocolsApi::get("protocols", "/p/:room").handle(|_| async {
            Ok(Responses::new(
                Chat::on_upgrade(|socket| async move {
                    assert_eq!(socket.protocol(), Some("chat.v2"));
                })
                .protocols(&["chat.v2", "chat.v1"]),
            ))
        }),
    );
    let mut headers = HANDSHAKE.to_vec();
    headers.push(("sec-websocket-protocol", "chat.v1, chat.v2"));
    let mut response = router
        .handle(request("GET", "/p/x", &headers, Body::empty()))
        .await;
    assert_eq!(response.headers()["sec-websocket-protocol"], "chat.v2");
    let upgrade = response.extensions_mut().remove::<OnUpgrade>().unwrap();
    assert_eq!(upgrade.protocol(), Some("chat.v2"));
    upgrade
        .run(Memory {
            incoming: VecDeque::new(),
            sent: Arc::default(),
        })
        .await;

    let mut response = router
        .handle(request("GET", "/p/x", HANDSHAKE, Body::empty()))
        .await;
    assert!(response.headers().get("sec-websocket-protocol").is_none());
    assert_eq!(
        response
            .extensions_mut()
            .remove::<OnUpgrade>()
            .unwrap()
            .protocol(),
        None
    );
}

type QuietApi = Endpoint<Input, (response::Ok<Sse<Tick>>,)>;

#[tokio::test(start_paused = true)]
async fn sse_keep_alive_fills_quiet_gaps() {
    let router = Router::new().with(QuietApi::get("quiet", "/quiet").handle(|_| async {
        let ticks = stream::unfold(0, |n| async move {
            tokio::time::sleep(Duration::from_secs(25)).await;
            (n < 1).then_some((Tick { n }, n + 1))
        });
        Ok(Responses::new(
            Sse::new(ticks).keep_alive(Duration::from_secs(10)),
        ))
    }));
    let mut request = request("GET", "/quiet", &[], Body::empty());
    request
        .extensions_mut()
        .insert(ruse::Timer::new(tokio::time::sleep));
    let body = router
        .handle(request)
        .await
        .into_body()
        .collect()
        .await
        .unwrap();
    assert_eq!(body, ":\n\n:\n\ndata: {\"n\":0}\n\n:\n\n:\n\n");
}

#[tokio::test]
async fn sse_keep_alive_needs_a_timer() {
    let router = Router::new().with(QuietApi::get("quiet", "/quiet").handle(|_| async {
        let ticks = stream::iter([Tick { n: 0 }]);
        Ok(Responses::new(
            Sse::new(ticks).keep_alive(Duration::from_millis(1)),
        ))
    }));
    let body = router
        .handle(request("GET", "/quiet", &[], Body::empty()))
        .await
        .into_body()
        .collect()
        .await
        .unwrap();
    assert_eq!(body, "data: {\"n\":0}\n\n");
}

#[tokio::test]
async fn a_websocket_upgrade_passes_through_middleware() {
    struct Rooms;
    impl ruse::GroupDef for Rooms {
        const ID: &'static str = "rooms";
        type Api = ();
        type Middleware = (ruse::Provide<&'static str>,);
    }

    type GroupedChatApi =
        Endpoint<Input<RoomPath>, (response::SwitchingProtocols<Chat>,), (), Rooms>;

    let router = Router::new().group(ruse::Group::<Rooms>::new().state("greeting").with(
        GroupedChatApi::get("chat", "/rooms/:room").handle(|req| async move {
            let greeting: &'static str = req.provided.get::<&'static str, _>();
            Ok(Responses::new(WebSocket::on_upgrade(
                move |mut socket| async move {
                    while let Some(Ok(ClientMessage::Say { text })) = socket.recv().await {
                        let echo = format!("{greeting}: {text}");
                        socket.send(ServerMessage { echo }).await.unwrap();
                    }
                },
            )))
        }),
    ));

    let mut response = router
        .handle(request("GET", "/rooms/lobby", HANDSHAKE, Body::empty()))
        .await;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    let upgrade = response.extensions_mut().remove::<OnUpgrade>().unwrap();

    let sent = Arc::new(Mutex::new(Vec::new()));
    upgrade
        .run(Memory {
            incoming: VecDeque::from([Message::Text(r#"{"type":"say","text":"hi"}"#.into())]),
            sent: sent.clone(),
        })
        .await;
    assert_eq!(
        *sent.lock().unwrap(),
        [Message::Text(r#"{"echo":"greeting: hi"}"#.into())]
    );
}

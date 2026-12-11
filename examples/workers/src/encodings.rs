//! Encodings, uploads, streams, server-sent events and `WebSocket`s on
//! Workers. The same shapes as `examples/encodings`, through the Workers
//! runtime.

use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use futures_util::stream;
use ruse::{
    Accepts, Body, Endpoint, Event, File, Form, Input, Json, Multipart, MultipartStream, OneOf,
    ReplyOf, RequestOf, Response, Responses, Router, Sse, Text, WebSocket, codec, one_of::Two,
    response,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use worker::{Delay, send::SendWrapper};

#[derive(Deserialize, Serialize, Type)]
struct Signup {
    email: String,
    interests: Vec<String>,
}

type SignupApi = Endpoint<
    Input<(), (), (), Accepts<Signup, (codec::Form, codec::Json)>>,
    (response::Created<Accepts<Signup, (codec::Json, codec::Form)>>,),
>;

#[derive(Deserialize, Type)]
struct Avatar {
    username: String,
    image: File,
    extra: Vec<File>,
}

#[derive(Serialize, Type)]
struct Stored {
    bytes: u64,
    parts: u32,
}

type AvatarApi = Endpoint<Input<(), (), (), Multipart<Avatar>>, (response::Created<Stored>,)>;

type VideoApi = Endpoint<Input<(), (), (), MultipartStream<Avatar>>, (response::Created<Stored>,)>;

type CountApi = Endpoint<Input<(), (), (), Body>, (response::Ok<Stored>,)>;

type DownloadApi = Endpoint<Input, (response::Ok<Body>,)>;

const DOWNLOAD: DownloadApi = Endpoint::get("download", "/download")
    .responses((Response::new().content_type("application/zip"),));

#[derive(Deserialize, Type)]
struct Note {
    text: String,
}

type NoteApi = Endpoint<Input<(), (), (), OneOf<(Json<Note>, Text)>>, (response::Ok<Text>,)>;

#[derive(Serialize, Type)]
struct Tick {
    n: u32,
}

#[derive(Serialize, Type)]
struct Done {
    after: u32,
}

type TicksApi = Endpoint<Input, (response::Ok<Sse<Tick, Done>>,)>;

#[derive(Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ClientMessage {
    Say { text: String },
}

#[derive(Serialize, Type)]
struct ServerMessage {
    protocol: Option<&'static str>,
    text: String,
}

type Chat = WebSocket<ClientMessage, ServerMessage>;

type ChatApi = Endpoint<Input, (response::SwitchingProtocols<Chat>,)>;

/// A Workers `Delay`, which never leaves the runtime's single thread.
struct Sleep(SendWrapper<Pin<Box<Delay>>>);

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.get_mut().0.as_mut().poll(cx)
    }
}

fn sleep(duration: Duration) -> Sleep {
    Sleep(SendWrapper::new(Box::pin(Delay::from(duration))))
}

async fn video(req: RequestOf<VideoApi>) -> ReplyOf<VideoApi> {
    let mut parts = req.payload;
    let mut stored = Stored { bytes: 0, parts: 0 };
    while let Ok(Some(mut part)) = parts.next_part().await {
        stored.parts += 1;
        while let Ok(Some(chunk)) = part.chunk().await {
            stored.bytes += chunk.len() as u64;
        }
    }
    Ok(Responses::new(stored))
}

async fn count(req: RequestOf<CountApi>) -> ReplyOf<CountApi> {
    let mut body = req.payload;
    let mut stored = Stored { bytes: 0, parts: 0 };
    while let Some(Ok(chunk)) = body.chunk().await {
        stored.parts += 1;
        stored.bytes += chunk.len() as u64;
    }
    Ok(Responses::new(stored))
}

async fn ticks(_: RequestOf<TicksApi>) -> ReplyOf<TicksApi> {
    let ticks = stream::unfold(0, |n| async move {
        sleep(Duration::from_millis(300)).await;
        let item = if n < 3 {
            Ok(Event::new(Tick { n }).event("tick").id(n.to_string()))
        } else {
            Err(Done { after: n })
        };
        (n <= 3).then_some((item, n + 1))
    });
    Ok(Responses::new(
        Sse::new(ticks).keep_alive(Duration::from_millis(100)),
    ))
}

async fn chat(_: RequestOf<ChatApi>) -> ReplyOf<ChatApi> {
    Ok(Responses::new(
        Chat::on_upgrade(|socket| async move {
            let protocol = socket.protocol();
            let (mut sender, mut receiver) = socket.split();
            while let Some(message) = receiver.recv().await {
                let text = match message {
                    Ok(ClientMessage::Say { text }) => text.to_uppercase(),
                    Err(error) => format!("invalid: {error}"),
                };
                if sender.send(ServerMessage { protocol, text }).await.is_err() {
                    break;
                }
            }
        })
        .protocols(&["chat.v2", "chat.v1"]),
    ))
}

/// The encoding endpoints, merged into the example's router.
pub(crate) fn router() -> Router {
    Router::new()
        .with(
            SignupApi::post("signup", "/signup")
                .handle(|req| async move { Ok(Responses::new(req.payload)) }),
        )
        .with(
            AvatarApi::post("uploadAvatar", "/avatar").handle(|req| async move {
                let Avatar {
                    username,
                    image,
                    extra,
                } = req.payload;
                let bytes =
                    image.len() + extra.iter().map(File::len).sum::<usize>() + username.len();
                Ok(Responses::new(Stored {
                    bytes: bytes as u64,
                    parts: 2 + u32::try_from(extra.len()).unwrap_or(u32::MAX),
                }))
            }),
        )
        .with(VideoApi::post("uploadVideo", "/videos").handle(video))
        .with(CountApi::post("count", "/count").handle(count))
        .with(DOWNLOAD.handle(|_| async {
            let chunks = stream::iter((0..64).map(|_| Ok::<_, Infallible>(vec![7u8; 16 * 1024])));
            Ok(Responses::new(
                Body::from_stream(chunks).with_length(64 * 16 * 1024),
            ))
        }))
        .with(NoteApi::post("note", "/note").handle(|req| async move {
            Ok(Responses::new(match req.payload {
                Two::A(note) => format!("json: {}", note.text),
                Two::B(text) => format!("text: {text}"),
            }))
        }))
        .with(
            Endpoint::<Input<(), (), (), Form<Signup>>, (response::Ok<Text>,)>::post(
                "shout", "/shout",
            )
            .handle(|req| async move { Ok(Responses::new(req.payload.email.to_uppercase())) }),
        )
        .with(TicksApi::get("ticks", "/ticks").handle(ticks))
        .with(ChatApi::get("chat", "/chat").handle(chat))
}

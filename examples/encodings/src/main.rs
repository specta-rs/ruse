//! Encodings, uploads, streams, server-sent events and `WebSocket`s.
//!
//! The companion to `examples/basic`: every encoding feature appears here at
//! least once. Run it and open <http://localhost:3000/docs>.

// Each endpoint's type is written once, on its const, rather than named by an
// alias. Clippy counts those as complex types.
#![allow(clippy::type_complexity)]

use std::{convert::Infallible, time::Duration};

use futures_util::stream;
use http::{StatusCode, header};
use ruse::{
    Accepts, Body, BoxError, Cookie, Encoded, Endpoint, ErasedEndpoint, Event, File, Form, Format,
    Input, Json, MediaType, Multipart, MultipartStream, Payload, Raw, Representations, Response,
    ResponseExt, Responses, Router, SameSite, Sse, Text, WebSocket, Yaml, bytes, codec,
    one_of::Two, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

// ---------------------------------------------------------------------------
// Encodings
//
// A body with no wrapper is JSON. A wrapper picks another codec, but only in
// the endpoint's type: the handler still reads and returns the plain value.
//
//   Endpoint<Input<(), (), (), Form<T>>, ..>     req.payload: T, from a urlencoded form
//   response::Ok<Text>        Responses::new(string)
//   Accepts<T, (A, B)>        decoded by Content-Type, encoded by Accept
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize, Type)]
struct Signup {
    email: String,
    interests: Vec<String>,
}

/// The browser posts a plain HTML form; API clients can send JSON instead,
/// and get JSON or a form back depending on their `Accept` header.
const SIGNUP: Endpoint<
    Input<(), (), (), Accepts<Signup, (codec::Form, codec::Json)>>,
    response::Created<Accepts<Signup, (codec::Json, codec::Form)>>,
> = Endpoint::post("signup", "/signup");

fn signup() -> ErasedEndpoint {
    SIGNUP.handle(|req| async move {
        let signup: Signup = req.payload;
        Ok(Responses::new(signup))
    })
}

const SHOUT: Endpoint<Input<(), (), (), Form<Signup>>, response::Ok<Text>> =
    Endpoint::post("shout", "/shout");

fn shout() -> ErasedEndpoint {
    SHOUT.handle(|req| async move { Ok(Responses::new(req.payload.email.to_uppercase())) })
}

/// `Text` responses can carry any content type.
const EXPORT: Endpoint<Input, response::Ok<Text<&'static str>>> =
    Endpoint::get("export", "/export.csv").responses(
        Response::new()
            .content_type("text/csv")
            .header("content-disposition", "attachment; filename=\"export.csv\""),
    );

fn export() -> ErasedEndpoint {
    EXPORT.handle(|_req| async { Ok(Responses::new("email\nferris@example.com\n")) })
}

// ---------------------------------------------------------------------------
// Representations
//
// One resource, two shapes: a deployment's configuration as JSON is the full
// resolved value, and as YAML it is a pruned projection a person edits, with
// defaults and empty fields left out. `Accept` picks between them on one
// endpoint; there is no `?format=yaml`.
//
// There are two ways to write it. `Representations` declares one type per
// representation, so OpenAPI and the typed client see both shapes. A codec of
// your own keeps one type and does the projection while encoding, which is
// less to write but documents the YAML with the full schema.
// ---------------------------------------------------------------------------

#[derive(Clone, Deserialize, Serialize, Type)]
struct DeploymentPath {
    id: u32,
}

/// The resolved configuration, every field present.
#[derive(Clone, Deserialize, Serialize, Type)]
struct DeploymentConfig {
    image: String,
    replicas: u32,
    env: Vec<String>,
    /// Set by the client that created the deployment; not for editing.
    created_by: Option<String>,
}

impl DeploymentConfig {
    fn load(_id: u32) -> Self {
        Self {
            image: "ghcr.io/example/api:1.4".into(),
            replicas: 1,
            env: Vec::new(),
            created_by: Some("cli".into()),
        }
    }
}

/// What a person edits: defaults, empty lists and client-owned fields are
/// left out.
#[derive(Deserialize, Serialize, Type)]
struct EditableConfig {
    image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replicas: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    env: Vec<String>,
}

impl From<DeploymentConfig> for EditableConfig {
    fn from(config: DeploymentConfig) -> Self {
        Self {
            image: config.image,
            replicas: (config.replicas != 1).then_some(config.replicas),
            env: config.env,
        }
    }
}

type ConfigBody = Representations<(Json<DeploymentConfig>, Yaml<EditableConfig>)>;

/// `GET /deployments/7/config` with `Accept: application/yaml` gets the
/// editable YAML; anything else gets the full JSON.
const DEPLOYMENT_CONFIG: Endpoint<Input<DeploymentPath>, response::Ok<ConfigBody>> =
    Endpoint::get("getDeploymentConfig", "/deployments/:id/config");

fn deployment_config() -> ErasedEndpoint {
    DEPLOYMENT_CONFIG.handle(|req| async move {
        let config = DeploymentConfig::load(req.path.id);
        if req.negotiated::<ConfigBody>().is::<codec::Yaml, _>() {
            Ok(Responses::new(Two::B(EditableConfig::from(config))))
        } else {
            Ok(Responses::new(Two::A(config)))
        }
    })
}

/// The same projection as a codec: `DeploymentConfig` is encoded as
/// `EditableConfig` YAML. The handler doesn't need to know about it.
struct EditableYaml;

impl codec::Codec for EditableYaml {
    const MEDIA_TYPE: MediaType = MediaType::new("application/yaml", Format::Structured);
}

impl codec::Encoder<DeploymentConfig> for EditableYaml {
    fn encode(config: DeploymentConfig) -> Result<bytes::Bytes, BoxError> {
        <codec::Yaml as codec::Encoder<_>>::encode(EditableConfig::from(config))
    }
}

const DEPLOYMENT_CONFIG_VIA_CODEC: Endpoint<
    Input<DeploymentPath>,
    response::Ok<Accepts<DeploymentConfig, (codec::Json, EditableYaml)>>,
> = Endpoint::get(
    "getDeploymentConfigViaCodec",
    "/deployments/:id/config-via-codec",
);

fn deployment_config_via_codec() -> ErasedEndpoint {
    DEPLOYMENT_CONFIG_VIA_CODEC
        .handle(|req| async move { Ok(Responses::new(DeploymentConfig::load(req.path.id))) })
}

// `Encoded` names a codec of your own directly, for one representation.
const EDITABLE_ONLY: Endpoint<
    Input<DeploymentPath>,
    response::Ok<Encoded<EditableYaml, DeploymentConfig>>,
> = Endpoint::get("getEditableConfig", "/deployments/:id/config.yaml");

fn editable_only() -> ErasedEndpoint {
    EDITABLE_ONLY
        .handle(|req| async move { Ok(Responses::new(DeploymentConfig::load(req.path.id))) })
}

// ---------------------------------------------------------------------------
// Uploads
//
// `Multipart<T>` buffers the form and decodes it with serde; `File` fields
// take the files. `MultipartStream<T>` hands over the parts as they arrive
// instead, so large files never sit in memory. Limits answer 413, and a file
// whose content type its field doesn't allow answers 415. With `Serialize`
// too, the typed client can send the form (`File::new(name, type, bytes)`).
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize, Type)]
struct Avatar {
    username: String,
    image: File,
    extra: Vec<File>,
}

#[derive(Serialize, Type)]
struct Stored {
    bytes: u64,
}

const AVATAR: Endpoint<Input<(), (), (), Multipart<Avatar>>, response::Created<Stored>> =
    Endpoint::post("uploadAvatar", "/avatar").payload(
        Payload::new()
            .max_size(8 * 1024 * 1024)
            .max_file_size(4 * 1024 * 1024)
            .max_parts(8)
            .file_content_types(&[("image", &["image/png", "image/jpeg", "image/webp"])]),
    );

fn avatar() -> ErasedEndpoint {
    AVATAR.handle(|req| async move {
        let Avatar {
            username,
            image,
            extra,
        } = req.payload;
        let bytes = image.len() + extra.iter().map(File::len).sum::<usize>();
        println!(
            "{username} uploaded {:?} ({bytes} bytes)",
            image.file_name()
        );
        Ok(Responses::new(Stored {
            bytes: bytes as u64,
        }))
    })
}

/// Only documents the form: the handler reads the parts itself.
#[derive(Type)]
#[allow(dead_code)]
struct Video {
    title: String,
    video: File,
}

const VIDEO: Endpoint<Input<(), (), (), MultipartStream<Video>>, response::Created<Stored>> =
    Endpoint::post("uploadVideo", "/videos").payload(Payload::new().max_size(1 << 30));

fn video() -> ErasedEndpoint {
    VIDEO.handle(|req| async move {
        let mut parts = req.payload;
        let mut bytes = 0;
        while let Ok(Some(mut part)) = parts.next_part().await {
            // Write each chunk to storage here.
            while let Ok(Some(chunk)) = part.chunk().await {
                bytes += chunk.len() as u64;
            }
        }
        Ok(Responses::new(Stored { bytes }))
    })
}

// ---------------------------------------------------------------------------
// Raw streams
//
// `Body` as the payload is the request body as it arrives; as a response it
// is sent as it's produced. A declared length becomes `Content-Length`.
// ---------------------------------------------------------------------------

const ECHO: Endpoint<Input<(), (), (), Body>, response::Ok<Body>> = Endpoint::post("echo", "/echo");

fn echo() -> ErasedEndpoint {
    ECHO.handle(|req| async move { Ok(Responses::new(req.payload)) })
}

const DOWNLOAD: Endpoint<Input, response::Ok<Body>> = Endpoint::get("download", "/download")
    .responses(Response::new().content_type("application/zip"));

fn download() -> ErasedEndpoint {
    DOWNLOAD.handle(|_req| async {
        let chunks = stream::iter((0..64).map(|_| Ok::<_, Infallible>(vec![0u8; 16 * 1024])));
        Ok(Responses::new(
            Body::from_stream(chunks).with_length(64 * 16 * 1024),
        ))
    })
}

// ---------------------------------------------------------------------------
// Server-sent events
//
// Items are `T`, `Event<T>` or `Result<T, E>`. An `Err` is sent as a final
// `ruse/failure` event and ends the stream.
// ---------------------------------------------------------------------------

#[derive(Serialize, Type)]
struct Price {
    symbol: &'static str,
    cents: u64,
}

#[derive(Serialize, Type)]
struct MarketClosed {
    reopens_in_secs: u64,
}

const PRICES: Endpoint<Input, response::Ok<Sse<Price, MarketClosed>>> =
    Endpoint::get("prices", "/prices");

fn prices() -> ErasedEndpoint {
    PRICES.handle(|_req| async {
        let ticks = stream::unfold(0u64, |n| async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let item = if n < 10 {
                Ok(Event::new(Price {
                    symbol: "RUSE",
                    cents: 1000 + n,
                })
                .event("price")
                .id(n.to_string()))
            } else {
                Err(MarketClosed {
                    reopens_in_secs: 60,
                })
            };
            (n <= 10).then_some((item, n + 1))
        });
        Ok(Responses::new(Sse::new(ticks)))
    })
}

// ---------------------------------------------------------------------------
// WebSockets
//
// The upgrade is the endpoint's success response, so the request is decoded
// as usual and the handler can still answer with a typed error. Name the
// socket with an alias so the closure knows its message types.
// ---------------------------------------------------------------------------

#[derive(Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ClientMessage {
    Say { text: String },
}

#[derive(Serialize, Type)]
struct ServerMessage {
    room: String,
    text: String,
}

#[derive(Deserialize, Type)]
struct RoomPath {
    room: String,
}

type Chat = WebSocket<ClientMessage, ServerMessage>;

const CHAT: Endpoint<Input<RoomPath>, response::SwitchingProtocols<Chat>> =
    Endpoint::get("chat", "/rooms/:room");

fn chat() -> ErasedEndpoint {
    CHAT.handle(|req| async move {
        let room = req.path.room;
        Ok(Responses::new(Chat::on_upgrade(
            move |mut socket| async move {
                while let Some(message) = socket.recv().await {
                    let Ok(ClientMessage::Say { text }) = message else {
                        continue;
                    };
                    let reply = ServerMessage {
                        room: room.clone(),
                        text,
                    };
                    if socket.send(reply).await.is_err() {
                        break;
                    }
                }
            },
        )))
    })
}

// ---------------------------------------------------------------------------
// Escape hatches and cookies
//
// `Raw` decodes the parts but hands over the body as it arrived, so a webhook
// can verify its signature before parsing. `req.raw()` reaches the
// method, URI, headers and extensions; `req.cookie(name)` reads a cookie.
// `Responses::raw` sends a response the schema doesn't describe, and
// `ResponseExt` adds headers and `Set-Cookie` values the schema doesn't
// describe either.
// ---------------------------------------------------------------------------

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct Webhook {
    event: String,
}

const WEBHOOK: Endpoint<Input<(), (), (), Raw<Json<Webhook>>>, response::Ok<Text>> =
    Endpoint::post("webhook", "/webhooks/github");

fn webhook() -> ErasedEndpoint {
    WEBHOOK.handle(|req| async move {
        let signature = req.raw().headers.contains_key("x-hub-signature-256");
        let who = req.cookie("session").unwrap_or("anonymous").to_owned();
        let body = req.payload.collect().await.unwrap_or_default();
        Ok(Responses::new(format!(
            "{} bytes from {who}, signature present: {signature}",
            body.len()
        )))
    })
}

const OLD: Endpoint<Input, response::Ok<Text>> = Endpoint::get("old", "/old");

fn old() -> ErasedEndpoint {
    OLD.handle(|_req| async {
        Ok(Responses::raw(
            http::Response::builder()
                .status(StatusCode::PERMANENT_REDIRECT)
                .header(header::LOCATION, "/new")
                .body(Body::from("moved"))
                .unwrap(),
        ))
    })
}

const THEME: Endpoint<Input, response::Ok<Text>> = Endpoint::get("theme", "/theme");

fn theme() -> ErasedEndpoint {
    THEME.handle(|req| async move {
        let theme = req.cookie("theme").unwrap_or("light");
        Ok(Responses::new(theme.to_owned()).set_cookie(
            Cookie::new("theme", theme)
                .path("/")
                .max_age(Duration::from_hours(24))
                .same_site(SameSite::Lax),
        ))
    })
}

#[tokio::main]
async fn main() {
    let router = Router::new()
        .with(signup())
        .with(shout())
        .with(export())
        .with(deployment_config())
        .with(deployment_config_via_codec())
        .with(editable_only())
        .with(avatar())
        .with(video())
        .with(echo())
        .with(download())
        .with(prices())
        .with(chat())
        .with(webhook())
        .with(old())
        .with(theme());

    let spec =
        ruse_openapi::generate(&router, ruse_openapi::Info::new("Encodings", "0.1.0")).unwrap();
    let router = router
        .with(ruse_openapi::json_endpoint("/openapi.json", spec))
        .merge(ruse_openapi::scalar::docs("/docs", "/openapi.json"));

    ruse_hyper::serve("0.0.0.0:3000", router).await.unwrap();
}

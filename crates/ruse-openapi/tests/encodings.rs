//! How each encoding, stream and upgrade is documented.

use ruse::{
    Accepts, Body, Endpoint, File, Form, Input, Multipart, MultipartStream, OneOf, Responses,
    Router, Sse, Text, WebSocket, codec, response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;

#[derive(Deserialize, Serialize, Type)]
struct Profile {
    name: String,
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct Upload {
    title: String,
    avatar: File,
    attachments: Vec<File>,
}

#[derive(Serialize, Type)]
struct Tick {
    n: u32,
}

#[derive(Serialize, Type)]
struct Overheated {
    celsius: u32,
}

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct ClientMessage {
    text: String,
}

#[derive(Serialize, Type)]
struct ServerMessage {
    echo: String,
}

fn router() -> Router {
    type FormApi = Endpoint<
        Input<(), (), (), Form<Profile>>,
        (response::Ok<Accepts<Profile, (codec::Json, codec::Form)>>,),
    >;
    type UploadApi = Endpoint<Input<(), (), (), Multipart<Upload>>, (response::Created<Text>,)>;
    type StreamUploadApi =
        Endpoint<Input<(), (), (), MultipartStream<Upload>>, (response::Created,)>;
    type RawApi = Endpoint<Input<(), (), (), Body>, (response::Ok<Body>,)>;
    type TicksApi = Endpoint<Input, (response::Ok<Sse<Tick, Overheated>>,)>;
    type ChatApi =
        Endpoint<Input, (response::SwitchingProtocols<WebSocket<ClientMessage, ServerMessage>>,)>;

    type PostApi = Endpoint<
        Input<(), (), (), OneOf<(Form<Profile>, Multipart<Upload>)>>,
        (response::Created,),
    >;

    Router::new()
        .with(PostApi::post("post", "/post").handle(|_| async { Ok(Responses::new(())) }))
        .with(
            FormApi::post("form", "/form")
                .handle(|req| async move { Ok(Responses::new(req.payload)) }),
        )
        .with(
            UploadApi::post("upload", "/upload")
                .handle(|req| async move { Ok(Responses::new(req.payload.title)) }),
        )
        .with(
            StreamUploadApi::post("streamUpload", "/stream-upload")
                .handle(|_| async { Ok(Responses::new(())) }),
        )
        .with(
            RawApi::put("raw", "/raw").handle(|req| async move { Ok(Responses::new(req.payload)) }),
        )
        .with(TicksApi::get("ticks", "/ticks").handle(|_| async {
            Ok(Responses::new(Sse::new(
                futures_util::stream::empty::<Tick>(),
            )))
        }))
        .with(
            ChatApi::get("chat", "/chat").handle(|_| async {
                Ok(Responses::new(WebSocket::on_upgrade(|_socket| async {})))
            }),
        )
}

fn spec() -> Value {
    ruse_openapi::generate(&router(), ruse_openapi::Info::new("Encodings", "0.1.0"))
        .unwrap()
        .into_value()
}

fn assert_valid(document: &Value) {
    let schema: Value = serde_json::from_str(include_str!("schemas/openapi-3.1.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors = validator
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    assert!(
        errors.is_empty(),
        "invalid OpenAPI 3.1:\n{}",
        errors.join("\n")
    );
}

#[test]
fn the_document_is_valid_openapi() {
    assert_valid(&spec());
}

#[test]
fn every_media_type_gets_a_content_entry() {
    let spec = spec();
    let form = &spec["paths"]["/form"]["post"];
    assert_eq!(
        form["requestBody"]["content"]["application/x-www-form-urlencoded"]["schema"],
        json!({"$ref": "#/components/schemas/Profile"})
    );
    let content = form["responses"]["200"]["content"].as_object().unwrap();
    assert_eq!(
        content.keys().collect::<Vec<_>>(),
        ["application/json", "application/x-www-form-urlencoded"]
    );
    assert_eq!(
        form["responses"]["415"]["description"],
        "The request body is not `application/x-www-form-urlencoded`."
    );
}

#[test]
fn every_one_of_alternative_is_documented() {
    let spec = spec();
    let post = &spec["paths"]["/post"]["post"];
    let content = post["requestBody"]["content"].as_object().unwrap();
    assert_eq!(
        content.keys().collect::<Vec<_>>(),
        ["application/x-www-form-urlencoded", "multipart/form-data"]
    );
    assert_eq!(
        post["responses"]["415"]["description"],
        "The request body is not `application/x-www-form-urlencoded` or `multipart/form-data`."
    );
}

#[test]
fn multipart_files_are_binary() {
    let spec = spec();
    let upload = &spec["paths"]["/upload"]["post"];
    assert_eq!(
        upload["requestBody"]["content"]["multipart/form-data"]["schema"],
        json!({"$ref": "#/components/schemas/Upload"})
    );
    assert_eq!(
        spec["components"]["schemas"]["File"],
        json!({"type": "string", "format": "binary"})
    );
    assert_eq!(
        upload["responses"]["201"]["content"]["text/plain; charset=utf-8"]["schema"],
        json!({"type": "string"})
    );
    assert!(
        spec["paths"]["/stream-upload"]["post"]["requestBody"]["content"]["multipart/form-data"]
            .is_object()
    );
}

#[test]
fn streams_are_binary() {
    let spec = spec();
    let raw = &spec["paths"]["/raw"]["put"];
    let expected = json!({
        "schema": {"type": "string", "format": "binary"},
        "x-ruse-stream": {"encoding": "bytes"},
    });
    assert_eq!(
        raw["requestBody"]["content"]["application/octet-stream"],
        expected
    );
    assert_eq!(
        raw["responses"]["200"]["content"]["application/octet-stream"],
        expected
    );
}

#[test]
fn sse_documents_its_events_and_failure() {
    let spec = spec();
    assert_eq!(
        spec["paths"]["/ticks"]["get"]["responses"]["200"]["content"]["text/event-stream"],
        json!({
            "schema": {"type": "string"},
            "x-ruse-stream": {
                "encoding": "sse",
                "data": {"$ref": "#/components/schemas/Tick"},
                "failureEvent": "ruse/failure",
                "failure": {"$ref": "#/components/schemas/Overheated"},
            },
        })
    );
}

#[test]
fn a_websocket_documents_its_messages() {
    let spec = spec();
    let responses = &spec["paths"]["/chat"]["get"]["responses"];
    assert_eq!(
        responses["101"]["x-ruse-websocket"],
        json!({
            "contentType": "application/json",
            "incoming": {"$ref": "#/components/schemas/ClientMessage"},
            "outgoing": {"$ref": "#/components/schemas/ServerMessage"},
        })
    );
    assert!(responses["101"].get("content").is_none());
    assert!(responses["426"].is_object());
}

//! How each encoding, stream and upgrade is documented.

use ruse::{
    Accepts, Body, Bytes, Endpoint, File, Form, Input, Multipart, MultipartStream, OneOf, Payload,
    Request, Responses, Router, Sse, StatusCode, Text, WebSocket, codec, response,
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
            UploadApi::post("pickyUpload", "/picky-upload")
                .payload(Payload::new().file_content_types(&[
                    ("avatar", &["image/png", "image/jpeg"]),
                    ("attachments", &["application/pdf", "text/*"]),
                ]))
                .handle(|req| async move { Ok(Responses::new(req.payload.title)) }),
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
fn allowed_file_content_types_are_the_form_encoding() {
    let spec = spec();
    assert_valid(&spec);
    let content = &spec["paths"]["/picky-upload"]["post"]["requestBody"]["content"];
    assert_eq!(
        content["multipart/form-data"],
        json!({
            "schema": {"$ref": "#/components/schemas/Upload"},
            "encoding": {
                "avatar": {"contentType": "image/png, image/jpeg"},
                "attachments": {"contentType": "application/pdf, text/*"},
            },
        })
    );
    // A form without restrictions has no `encoding`.
    assert!(
        spec["paths"]["/upload"]["post"]["requestBody"]["content"]["multipart/form-data"]
            .get("encoding")
            .is_none()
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

// ---------------------------------------------------------------------------
// Regression: `413` and `415` were documented from `has_payload` alone. A
// binary (`Bytes`) or streamed (`Body`) payload accepts any `Content-Type`
// unless it declares one, so `415` can never be produced; and a streamed
// payload has no size limit unless one is declared, so `413` can't either.
// Documenting them also reserved the statuses, rejecting a real error.
// ---------------------------------------------------------------------------

type BinaryApi = Endpoint<Input<(), (), (), Bytes>, (response::Ok<String>,)>;
type RawApi = Endpoint<Input<(), (), (), Body>, (response::Ok<Body>,)>;
type StreamedUploadApi = Endpoint<Input<(), (), (), MultipartStream<Upload>>, (response::Created,)>;

async fn upload_binary(
    _request: Request<Input<(), (), (), Bytes>>,
) -> ruse::Result<Responses<(response::Ok<String>,)>> {
    Ok(Responses::new(String::new()))
}

async fn upload_raw(
    _request: Request<Input<(), (), (), Body>>,
) -> ruse::Result<Responses<(response::Ok<Body>,)>> {
    Ok(Responses::new(Body::empty()))
}

async fn upload_stream(
    _request: Request<Input<(), (), (), MultipartStream<Upload>>>,
) -> ruse::Result<Responses<(response::Created,)>> {
    Ok(Responses::new(()))
}

#[tokio::test]
async fn a_binary_payload_accepts_any_content_type_and_documents_no_415() {
    let router = Router::new().with(BinaryApi::post("upload", "/upload").handle(upload_binary));
    let document = spec_of(&router);
    let responses = &document["paths"]["/upload"]["post"]["responses"];
    assert!(
        responses["415"].is_null(),
        "the router never answers 415 for this payload: {document}"
    );
    assert!(
        responses["413"].is_object(),
        "a buffered payload always has a limit: {document}"
    );

    let request = http::Request::builder()
        .method("POST")
        .uri("/upload")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        router.handle(request).await.status(),
        StatusCode::OK,
        "a binary payload accepts every content type"
    );
}

#[test]
fn a_streamed_payload_documents_413_only_with_a_limit() {
    let unlimited = Router::new().with(RawApi::put("raw", "/raw").handle(upload_raw));
    let document = spec_of(&unlimited);
    let responses = &document["paths"]["/raw"]["put"]["responses"];
    assert!(responses["413"].is_null(), "{document}");
    assert!(responses["415"].is_null(), "{document}");

    let limited = Router::new().with(
        RawApi::put("raw", "/raw")
            .payload(Payload::new().max_size(1024))
            .handle(upload_raw),
    );
    let document = spec_of(&limited);
    assert!(
        document["paths"]["/raw"]["put"]["responses"]["413"].is_object(),
        "a limited stream answers 413: {document}"
    );
}

#[test]
fn a_streamed_multipart_documents_413_only_with_a_part_limit() {
    let unlimited =
        Router::new().with(StreamedUploadApi::post("upload", "/upload").handle(upload_stream));
    let document = spec_of(&unlimited);
    assert!(
        document["paths"]["/upload"]["post"]["responses"]["413"].is_null(),
        "{document}"
    );

    let limited = Router::new().with(
        StreamedUploadApi::post("upload", "/upload")
            .payload(Payload::new().max_parts(4))
            .handle(upload_stream),
    );
    let document = spec_of(&limited);
    assert!(
        document["paths"]["/upload"]["post"]["responses"]["413"].is_object(),
        "a part limit answers 413: {document}"
    );
    assert!(
        document["paths"]["/upload"]["post"]["responses"]["415"].is_object(),
        "a multipart payload only accepts multipart/form-data: {document}"
    );
}

fn spec_of(router: &Router) -> Value {
    ruse_openapi::generate(router, ruse_openapi::Info::new("Encodings", "0.1.0"))
        .unwrap()
        .into_value()
}

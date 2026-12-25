//! `multipart/form-data` payloads.
#![cfg(feature = "multipart")]

use http::{Request as HttpRequest, StatusCode};
use ruse::{
    Body, DecodeError, Endpoint, File, Input, Multipart, MultipartStream, Payload, ReplyOf,
    RequestOf, Responses, Router, Text, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

const BOUNDARY: &str = "ruse-boundary";

enum Part<'a> {
    Text(&'a str, &'a str),
    File(&'a str, &'a str, &'a str, &'a [u8]),
}

fn form(parts: &[Part<'_>]) -> Vec<u8> {
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        match part {
            Part::Text(name, value) => {
                body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                        .as_bytes(),
                );
            }
            Part::File(name, file_name, content_type, bytes) => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\n\
                         Content-Type: {content_type}\r\n\r\n"
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(bytes);
                body.extend_from_slice(b"\r\n");
            }
        }
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn send(router: &Router, uri: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
    let request = HttpRequest::builder()
        .method("POST")
        .uri(uri)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let response = router.handle(request).await;
    let status = response.status();
    (
        status,
        response.into_body().collect().await.unwrap().to_vec(),
    )
}

#[derive(Serialize, Deserialize, Type)]
struct Upload {
    title: String,
    tags: Vec<String>,
    count: u32,
    avatar: File,
    attachments: Vec<File>,
    cover: Option<File>,
}

#[derive(Serialize, Deserialize, Type, Debug, PartialEq)]
struct Summary {
    title: String,
    tags: Vec<String>,
    count: u32,
    avatar: (Option<String>, Option<String>, String),
    attachments: Vec<usize>,
    cover: bool,
}

type UploadApi = Endpoint<Input<(), (), (), Multipart<Upload>>, (response::Ok<Summary>,)>;

async fn upload(req: RequestOf<UploadApi>) -> ReplyOf<UploadApi> {
    let upload = req.payload;
    Ok(Responses::new(Summary {
        title: upload.title,
        tags: upload.tags,
        count: upload.count,
        avatar: (
            upload.avatar.file_name().map(str::to_owned),
            upload.avatar.content_type().map(str::to_owned),
            String::from_utf8(upload.avatar.into_bytes().to_vec()).unwrap(),
        ),
        attachments: upload.attachments.iter().map(File::len).collect(),
        cover: upload.cover.is_some(),
    }))
}

const LIMITED: UploadApi = Endpoint::post("limited", "/limited").payload(
    Payload::new()
        .max_parts(6)
        .max_field_size(8)
        .max_file_size(4),
);

#[derive(Serialize, Deserialize, Type)]
struct Streamed {
    parts: Vec<(String, u64)>,
}

/// Documents the form; the handler reads the parts itself.
#[derive(Type)]
#[allow(dead_code)]
struct StreamForm {
    file: File,
}

type StreamApi =
    Endpoint<Input<(), (), (), MultipartStream<StreamForm>>, (response::Ok<Streamed>,)>;

async fn stream(req: RequestOf<StreamApi>) -> ReplyOf<StreamApi> {
    let mut parts = req.payload;
    let mut seen = Vec::new();
    while let Some(mut part) = parts.next_part().await.unwrap() {
        let name = part.name().unwrap_or_default().to_owned();
        let mut size = 0;
        while let Some(chunk) = part.chunk().await.unwrap() {
            size += chunk.len() as u64;
        }
        seen.push((name, size));
    }
    Ok(Responses::new(Streamed { parts: seen }))
}

type LimitedStreamApi =
    Endpoint<Input<(), (), (), MultipartStream<StreamForm>>, (response::Ok<Text>,)>;

const LIMITED_STREAM: LimitedStreamApi =
    Endpoint::post("limitedStream", "/limited-stream").payload(Payload::new().max_size(64));

async fn limited_stream(req: RequestOf<LimitedStreamApi>) -> ReplyOf<LimitedStreamApi> {
    let mut parts = req.payload;
    let mut total = 0u64;
    let result = 'read: loop {
        match parts.next_part().await {
            Ok(Some(mut part)) => loop {
                match part.chunk().await {
                    Ok(Some(chunk)) => total += chunk.len() as u64,
                    Ok(None) => break,
                    Err(error) => break 'read Err(error),
                }
            },
            Ok(None) => break Ok(total),
            Err(error) => break Err(error),
        }
    };
    Ok(Responses::new(match result {
        Ok(total) => total.to_string(),
        Err(ruse::multipart::MultipartError::TooLarge) => "too large".to_owned(),
        Err(_) => "invalid".to_owned(),
    }))
}

const UPLOAD: UploadApi = Endpoint::post("upload", "/upload");

/// Only images for the avatar, any file for the attachments, and only text
/// for the cover.
const PICKY: UploadApi =
    Endpoint::post("picky", "/picky").payload(Payload::new().file_content_types(&[
        ("avatar", &["image/png", "image/jpeg"]),
        ("cover", &["text/*"]),
    ]));

const PICKY_STREAM: LimitedStreamApi = Endpoint::post("pickyStream", "/picky-stream")
    .payload(Payload::new().file_content_types(&[("file", &["image/*"])]));

async fn picky_stream(req: RequestOf<LimitedStreamApi>) -> ReplyOf<LimitedStreamApi> {
    let mut parts = req.payload;
    let mut names = Vec::new();
    loop {
        match parts.next_part().await {
            Ok(Some(part)) => names.push(part.file_name().unwrap_or_default().to_owned()),
            Ok(None) => return Ok(Responses::new(names.join(","))),
            Err(error) => return Ok(Responses::new(error.to_string())),
        }
    }
}

fn router() -> Router {
    Router::new()
        .with(UPLOAD.handle(upload))
        .with(PICKY.handle(upload))
        .with(PICKY_STREAM.handle(picky_stream))
        .with(LIMITED.handle(upload))
        .with(StreamApi::post("stream", "/stream").handle(stream))
        .with(LIMITED_STREAM.handle(limited_stream))
}

fn valid_form() -> Vec<u8> {
    form(&[
        Part::Text("title", "Hello"),
        Part::Text("tags", "a"),
        Part::Text("tags", "b"),
        Part::Text("count", "3"),
        Part::File("avatar", "me.txt", "text/plain", b"face"),
        Part::File("attachments", "1.bin", "application/octet-stream", b"12"),
        Part::File("attachments", "2.bin", "application/octet-stream", b"123"),
    ])
}

#[tokio::test]
async fn decodes_a_typed_form_with_files() {
    let (status, body) = send(&router(), "/upload", valid_form()).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let summary: Summary = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        summary,
        Summary {
            title: "Hello".into(),
            tags: vec!["a".into(), "b".into()],
            count: 3,
            avatar: (
                Some("me.txt".into()),
                Some("text/plain".into()),
                "face".into()
            ),
            attachments: vec![2, 3],
            cover: false,
        }
    );
}

#[tokio::test]
async fn a_text_field_for_a_file_is_a_decode_error() {
    let body = form(&[
        Part::Text("title", "Hello"),
        Part::Text("tags", "a"),
        Part::Text("count", "3"),
        Part::Text("avatar", "not a file"),
    ]);
    let (status, body) = send(&router(), "/upload", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error: DecodeError = serde_json::from_slice(&body).unwrap();
    assert!(
        error.message.contains("expected a file"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_file_for_a_text_field_is_a_decode_error() {
    let body = form(&[Part::File("title", "x", "text/plain", b"x")]);
    let (status, body) = send(&router(), "/upload", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error: DecodeError = serde_json::from_slice(&body).unwrap();
    assert!(error.message.contains("found a file"), "{}", error.message);
}

#[tokio::test]
async fn multipart_limits_are_413() {
    let router = router();
    let file_too_large = form(&[
        Part::Text("title", "t"),
        Part::File("avatar", "a", "text/plain", b"12345"),
    ]);
    assert_eq!(
        send(&router, "/limited", file_too_large).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let field_too_large = form(&[Part::Text("title", "123456789")]);
    assert_eq!(
        send(&router, "/limited", field_too_large).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let too_many_parts = valid_form();
    assert_eq!(
        send(&router, "/limited", too_many_parts).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn a_missing_boundary_is_a_decode_error() {
    let request = HttpRequest::builder()
        .method("POST")
        .uri("/upload")
        .header("content-type", "multipart/form-data")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router().handle(request).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn streams_parts_in_order() {
    let big = vec![b'x'; 256 * 1024];
    let body = form(&[
        Part::Text("note", "hi"),
        Part::File("file", "big.bin", "application/octet-stream", &big),
    ]);
    let (status, body) = send(&router(), "/stream", body).await;
    assert_eq!(status, StatusCode::OK);
    let streamed: Streamed = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        streamed.parts,
        [("note".into(), 2), ("file".into(), 256 * 1024)]
    );
}

#[tokio::test]
async fn a_streamed_form_over_its_max_size_is_too_large() {
    let big = vec![b'x'; 256];
    let body = form(&[Part::File(
        "file",
        "big.bin",
        "application/octet-stream",
        &big,
    )]);
    let (status, body) = send(&router(), "/limited-stream", body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"too large");
}

#[tokio::test]
async fn an_absent_list_is_empty() {
    let body = form(&[
        Part::Text("title", "Hello"),
        Part::Text("count", "1"),
        Part::File("avatar", "me.txt", "text/plain", b"face"),
    ]);
    let (status, body) = send(&router(), "/upload", body).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let summary: Summary = serde_json::from_slice(&body).unwrap();
    assert_eq!(summary.tags, Vec::<String>::new());
    assert_eq!(summary.attachments, Vec::<usize>::new());
    assert!(!summary.cover);

    // A missing scalar or file is still a decode error.
    let body = form(&[Part::Text("title", "Hello"), Part::Text("count", "1")]);
    let (status, _) = send(&router(), "/upload", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn upload_value() -> Upload {
    Upload {
        title: "Hello".into(),
        tags: vec!["a".into(), "b".into()],
        count: 3,
        avatar: File::new("me.png", "image/png", "face"),
        attachments: vec![
            File::new("1.bin", "application/octet-stream", vec![1, 2]),
            File::new("2.bin", "application/octet-stream", vec![1, 2, 3]),
        ],
        cover: None,
    }
}

#[tokio::test]
async fn the_client_sends_a_typed_form() {
    let client = ruse::test::client(router());
    let summary = UPLOAD
        .call(&client, ruse::client::Args::new((), (), (), upload_value()))
        .await
        .unwrap()
        .take::<Summary, _>()
        .unwrap();
    assert_eq!(
        summary,
        Summary {
            title: "Hello".into(),
            tags: vec!["a".into(), "b".into()],
            count: 3,
            avatar: (
                Some("me.png".into()),
                Some("image/png".into()),
                "face".into()
            ),
            attachments: vec![2, 3],
            cover: false,
        }
    );
}

#[tokio::test]
async fn the_client_sends_optional_and_empty_fields() {
    let client = ruse::test::client(router());
    let upload = Upload {
        tags: Vec::new(),
        attachments: Vec::new(),
        cover: Some(File::new("cover.txt", "text/plain", "")),
        ..upload_value()
    };
    let summary = UPLOAD
        .call(&client, ruse::client::Args::new((), (), (), upload))
        .await
        .unwrap()
        .take::<Summary, _>()
        .unwrap();
    assert_eq!(summary.tags, Vec::<String>::new());
    assert_eq!(summary.attachments, Vec::<usize>::new());
    assert!(summary.cover);
}

#[tokio::test]
async fn the_client_escapes_field_and_file_names() {
    #[derive(Serialize, Deserialize, Type)]
    struct Named {
        file: File,
    }
    type NamedApi = Endpoint<Input<(), (), (), Multipart<Named>>, (response::Ok<Text>,)>;
    const NAMED: NamedApi = Endpoint::post("named", "/named");

    let router = Router::new().with(NAMED.handle(|req| async move {
        Ok(Responses::new(
            req.payload.file.file_name().unwrap_or_default().to_owned(),
        ))
    }));
    let client = ruse::test::client(router);
    let file = File::new("a\"\r\nX-Injected: 1.txt", "text/plain", "x");
    let name = NAMED
        .call(&client, ruse::client::Args::new((), (), (), Named { file }))
        .await
        .unwrap()
        .take::<String, _>()
        .unwrap();
    // The quote and line break are escaped, so they can't end the header.
    assert!(!name.contains(['"', '\r', '\n']), "{name:?}");
    assert!(name.ends_with("X-Injected: 1.txt"), "{name:?}");
}

#[test]
fn a_file_only_serializes_into_a_form() {
    let error = serde_json::to_string(&File::new("a", "text/plain", "x")).unwrap_err();
    assert!(error.to_string().contains("multipart"), "{error}");
}

#[tokio::test]
async fn a_disallowed_file_content_type_is_415() {
    let router = router();
    let form_with = |avatar_type: &'static str, cover_type: Option<&'static str>| {
        let mut parts = vec![
            Part::Text("title", "t"),
            Part::Text("count", "1"),
            Part::File("avatar", "a", avatar_type, b"x"),
            // Unlisted fields take anything.
            Part::File("attachments", "x", "application/x-anything", b"x"),
        ];
        if let Some(cover_type) = cover_type {
            parts.push(Part::File("cover", "c", cover_type, b"x"));
        }
        form(&parts)
    };

    let (status, body) = send(
        &router,
        "/picky",
        form_with("image/png", Some("text/markdown")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    // Case and parameters don't matter.
    let (status, _) = send(&router, "/picky", form_with("IMAGE/JPEG; q=1", None)).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send(&router, "/picky", form_with("image/gif", None)).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body, b"");
    let (status, _) = send(&router, "/picky", form_with("image/png", Some("image/png"))).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn the_client_gets_415_for_a_disallowed_file() {
    let client = ruse::test::client(router());
    let upload = Upload {
        avatar: File::new("me.gif", "image/gif", "x"),
        ..upload_value()
    };
    let error = PICKY
        .call(&client, ruse::client::Args::new((), (), (), upload))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            ruse::client::ClientError::Unexpected { status, .. }
                if status == StatusCode::UNSUPPORTED_MEDIA_TYPE
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_streamed_form_reports_a_disallowed_file() {
    let body = form(&[
        Part::File("file", "a.png", "image/png", b"x"),
        Part::File("file", "b.txt", "text/plain", b"x"),
    ]);
    let (status, body) = send(&router(), "/picky-stream", body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "the file in `file` has the unsupported content type `text/plain`"
    );
}

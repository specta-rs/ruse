//! Regression tests for resource-exhaustion limits on untrusted requests.

use std::{
    convert::Infallible,
    fmt::Write as _,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use futures_util::stream;
use http::{Request as HttpRequest, StatusCode};
use http_body::{Frame, SizeHint};
use ruse::{Body, Endpoint, Input, Json, Payload, Responses, Router, Text, response};
use serde::Deserialize;
use specta::Type;

#[derive(Deserialize, Type)]
#[allow(dead_code)]
struct PayloadBody {
    name: String,
}

#[derive(Deserialize, Type)]
struct SearchQuery {
    q: String,
    tags: Vec<String>,
}

type JsonApi = Endpoint<Input<(), (), (), Json<PayloadBody>>, (response::Ok<Text>,)>;

const JSON_API: JsonApi =
    Endpoint::post("jsonLimit", "/json-limit").payload(Payload::new().max_size(16));

type TextUploadApi = Endpoint<Input<(), (), (), Text>, (response::Ok<Text>,)>;

const TEXT_UPLOAD: TextUploadApi =
    Endpoint::post("textLimit", "/text-limit").payload(Payload::new().max_size(16));

type SearchApi = Endpoint<Input<(), SearchQuery>, (response::Ok<Text>,)>;

const SEARCH: SearchApi = Endpoint::get("search", "/search");

/// A body whose declared size is huge and that records whether it was polled.
struct DeclaredBody {
    len: u64,
    polls: Arc<AtomicUsize>,
}

impl http_body::Body for DeclaredBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(Some(Err(io::Error::other("the body must not be read"))))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.len)
    }
}

async fn search(req: ruse::RequestOf<SearchApi>) -> ruse::ReplyOf<SearchApi> {
    Ok(Responses::new(format!(
        "{}:{}:{}",
        req.query.q,
        req.query.tags.len(),
        req.query.tags.join(",")
    )))
}

fn router() -> Router {
    Router::new()
        .with(JSON_API.handle(|_| async { Ok(Responses::new(String::new())) }))
        .with(TEXT_UPLOAD.handle(|req| async move { Ok(Responses::new(req.payload)) }))
        .with(SEARCH.handle(search))
}

#[tokio::test]
async fn a_huge_declared_body_is_413_without_being_polled() {
    let polls = Arc::new(AtomicUsize::new(0));
    let request = HttpRequest::post("/json-limit")
        .header("content-type", "application/json")
        .body(DeclaredBody {
            len: u64::MAX,
            polls: Arc::clone(&polls),
        })
        .unwrap();
    let response = router().handle(request).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(polls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_huge_declared_body_is_413_without_being_polled_for_multipart() {
    #[cfg(feature = "multipart")]
    {
        #[derive(Deserialize, Type)]
        #[allow(dead_code)]
        struct Form {
            name: String,
        }

        type FormApi = Endpoint<Input<(), (), (), ruse::Multipart<Form>>, (response::Ok<Text>,)>;
        const FORM_API: FormApi =
            Endpoint::post("formLimit", "/form-limit").payload(Payload::new().max_size(64));
        let router =
            Router::new().with(FORM_API.handle(|_| async { Ok(Responses::new(String::new())) }));

        let polls = Arc::new(AtomicUsize::new(0));
        let request = HttpRequest::post("/form-limit")
            .header("content-type", "multipart/form-data; boundary=XYZ")
            .body(DeclaredBody {
                len: u64::MAX,
                polls: Arc::clone(&polls),
            })
            .unwrap();
        let response = router.handle(request).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn a_chunked_buffered_body_over_its_limit_is_413() {
    let at_limit = vec![
        Ok::<_, Infallible>(Bytes::from(vec![b'a'; 8])),
        Ok(Bytes::from(vec![b'a'; 8])),
    ];
    let request = HttpRequest::post("/text-limit")
        .header("content-type", "text/plain")
        .body(Body::from_stream(stream::iter(at_limit)))
        .unwrap();
    let response = router().handle(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.into_body().collect().await.unwrap(),
        "aaaaaaaaaaaaaaaa"
    );

    let over_limit = vec![
        Ok::<_, Infallible>(Bytes::from(vec![b'a'; 8])),
        Ok(Bytes::from(vec![b'a'; 8])),
        Ok(Bytes::from_static(b"b")),
    ];
    let request = HttpRequest::post("/text-limit")
        .header("content-type", "text/plain")
        .body(Body::from_stream(stream::iter(over_limit)))
        .unwrap();
    let response = router().handle(request).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_query_with_many_distinct_and_repeated_keys_decodes() {
    let mut uri = String::from("/search?q=ok");
    for index in 0..2_000 {
        write!(uri, "&k{index}=v").unwrap();
    }
    let mut tags = Vec::new();
    for index in 0..40 {
        write!(uri, "&tags={index}").unwrap();
        tags.push(index.to_string());
    }
    let request = HttpRequest::get(uri).body(Body::empty()).unwrap();
    let response = router().handle(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        format!("ok:40:{}", tags.join(","))
    );
}

#[cfg(feature = "multipart")]
#[tokio::test]
async fn a_buffered_form_with_many_distinct_fields_decodes() {
    #[derive(Deserialize, Type)]
    struct Form {
        title: String,
    }

    type FormApi = Endpoint<Input<(), (), (), ruse::Multipart<Form>>, (response::Ok<Text>,)>;
    const FORM_API: FormApi = Endpoint::post("manyFields", "/many-fields");

    let mut body = Vec::new();
    for index in 0..64 {
        body.extend_from_slice(
            format!("--XYZ\r\nContent-Disposition: form-data; name=\"k{index}\"\r\n\r\nv\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(
        b"--XYZ\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nhello\r\n--XYZ--\r\n",
    );
    let router = Router::new()
        .with(FORM_API.handle(|req| async move { Ok(Responses::new(req.payload.title)) }));
    let request = HttpRequest::post("/many-fields")
        .header("content-type", "multipart/form-data; boundary=XYZ")
        .body(Body::from(body))
        .unwrap();
    let response = router.handle(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.into_body().collect().await.unwrap(), "hello");
}

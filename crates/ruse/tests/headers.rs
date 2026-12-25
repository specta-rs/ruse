//! Typed header lists: one line joined with `, ` and repeated lines both
//! decode into every element, and an empty list omits its header.

use http::HeaderValue;
use ruse::{
    Endpoint, Input, NoPayload, ReplyOf, RequestOf, Responses, Router, Text, WithHeaders,
    client::{Args, ClientError},
    response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
struct Tags {
    #[serde(rename = "x-tag")]
    tags: Vec<String>,
}

// Regression: the server decoded `x-tag: a, b` as one element, and a response
// list was decoded as one element too, so a list only survived a round trip
// when it had exactly one value.
type EchoTagsApi = Endpoint<Input<(), (), Tags>, response::Ok<Text>>;
const ECHO_TAGS: EchoTagsApi = Endpoint::get("echoTags", "/tags");

async fn echo_tags(req: RequestOf<EchoTagsApi>) -> ReplyOf<EchoTagsApi> {
    Ok(Responses::new(format!(
        "{}:{}",
        req.headers.tags.len(),
        req.headers.tags.join("|")
    )))
}

#[tokio::test]
async fn a_request_header_list_keeps_its_elements() {
    let client = ruse::test::client(Router::new().with(ECHO_TAGS.handle(echo_tags)));
    let echoed = ECHO_TAGS
        .call(
            &client,
            Args::new(
                (),
                (),
                Tags {
                    tags: vec!["a".to_owned(), "b".to_owned()],
                },
                NoPayload,
            ),
        )
        .await
        .unwrap()
        .take::<String, _>()
        .unwrap();
    assert_eq!(echoed, "2:a|b");
}

// Regression: an empty list is sent as no header, so an absent list header
// must decode as `[]` rather than a missing field.
#[tokio::test]
async fn an_absent_request_header_list_is_empty() {
    let client = ruse::test::client(Router::new().with(ECHO_TAGS.handle(echo_tags)));
    let echoed = ECHO_TAGS
        .call(
            &client,
            Args::new((), (), Tags { tags: Vec::new() }, NoPayload),
        )
        .await
        .unwrap()
        .take::<String, _>()
        .unwrap();
    assert_eq!(echoed, "0:");
}

type TagsResponseApi = Endpoint<Input, response::Ok<Text, Tags>>;
const TAGS_RESPONSE: TagsResponseApi = Endpoint::get("tagsResponse", "/tags-response");

async fn tags_response(_: RequestOf<TagsResponseApi>) -> ReplyOf<TagsResponseApi> {
    Ok(Responses::new(WithHeaders(
        "ok".to_owned(),
        Tags {
            tags: vec!["a".to_owned(), "b".to_owned()],
        },
    )))
}

#[tokio::test]
async fn a_response_header_list_keeps_its_elements() {
    let client = ruse::test::client(Router::new().with(TAGS_RESPONSE.handle(tags_response)));
    let WithHeaders(_, decoded) = TAGS_RESPONSE
        .call(&client, Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<String, Tags>, _>()
        .unwrap();
    assert_eq!(decoded.tags, ["a".to_owned(), "b".to_owned()]);
}

type EmptyTagsResponseApi = Endpoint<Input, response::Ok<Text, Tags>>;
const EMPTY_TAGS_RESPONSE: EmptyTagsResponseApi =
    Endpoint::get("emptyTagsResponse", "/empty-tags-response");

async fn empty_tags_response(_: RequestOf<EmptyTagsResponseApi>) -> ReplyOf<EmptyTagsResponseApi> {
    Ok(Responses::new(WithHeaders(
        "ok".to_owned(),
        Tags { tags: Vec::new() },
    )))
}

#[tokio::test]
async fn an_empty_header_list_has_no_elements() {
    let client =
        ruse::test::client(Router::new().with(EMPTY_TAGS_RESPONSE.handle(empty_tags_response)));
    let WithHeaders(_, decoded) = EMPTY_TAGS_RESPONSE
        .call(&client, Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<String, Tags>, _>()
        .unwrap();
    assert_eq!(decoded.tags, Vec::<String>::new());
}

// -- only the declared headers -------------------------------------------------
//
// A typed headers struct decodes the headers it declares, not every header the
// request or response carries. `deny_unknown_fields` makes the difference
// visible: `content-type`, `content-length` and other transport headers are
// not fields of `StrictHeaders`.

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(deny_unknown_fields)]
struct StrictHeaders {
    #[serde(rename = "x-token")]
    token: String,
}

type StrictRequestApi = Endpoint<Input<(), (), StrictHeaders>, response::Ok<Text>>;
const STRICT_REQUEST: StrictRequestApi = Endpoint::get("strictRequest", "/strict-request");

async fn strict_request(req: RequestOf<StrictRequestApi>) -> ReplyOf<StrictRequestApi> {
    Ok(Responses::new(req.headers.token.clone()))
}

#[tokio::test]
async fn a_request_decodes_only_its_declared_headers() {
    let client = ruse::test::client(Router::new().with(STRICT_REQUEST.handle(strict_request)))
        .map_request(|_cx, mut request| {
            request.headers_mut().insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            std::future::ready(request)
        });
    let token = STRICT_REQUEST
        .call(
            &client,
            Args::new(
                (),
                (),
                StrictHeaders {
                    token: "secret".to_owned(),
                },
                NoPayload,
            ),
        )
        .await
        .unwrap()
        .take::<String, _>()
        .unwrap();
    assert_eq!(token, "secret");
}

type StrictResponseApi = Endpoint<Input, response::Ok<Text, StrictHeaders>>;
const STRICT_RESPONSE: StrictResponseApi = Endpoint::get("strictResponse", "/strict-response");

async fn strict_response(_: RequestOf<StrictResponseApi>) -> ReplyOf<StrictResponseApi> {
    Ok(Responses::new(WithHeaders(
        "ok".to_owned(),
        StrictHeaders {
            token: "secret".to_owned(),
        },
    )))
}

#[tokio::test]
async fn a_response_decodes_only_its_declared_headers() {
    let client = ruse::test::client(Router::new().with(STRICT_RESPONSE.handle(strict_response)));
    let WithHeaders(_, decoded) = STRICT_RESPONSE
        .call(&client, Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<String, StrictHeaders>, _>()
        .unwrap();
    assert_eq!(decoded.token, "secret");
}

// -- non-UTF-8 header values ---------------------------------------------------
//
// A declared header whose value isn't UTF-8 can't be decoded, so it's a
// `ClientError::Decode` rather than an empty string. A header the declaration
// doesn't read is ignored, so a binary transport header doesn't fail the call.

#[tokio::test]
async fn a_non_utf8_declared_header_is_a_decode_error() {
    let client = ruse::test::client(Router::new().with(TAGS_RESPONSE.handle(tags_response)))
        .map_response(|_cx, mut response| {
            response
                .headers_mut()
                .insert("x-tag", HeaderValue::from_bytes(b"\xff").unwrap());
            std::future::ready(response)
        });
    let error = TAGS_RESPONSE
        .call(&client, Args::default())
        .await
        .unwrap_err();
    let ClientError::Decode(message) = error else {
        panic!("expected a decode error, got {error:?}");
    };
    assert!(message.contains("not valid UTF-8"), "{message}");
}

#[tokio::test]
async fn an_undeclared_non_utf8_header_is_ignored() {
    let client = ruse::test::client(Router::new().with(TAGS_RESPONSE.handle(tags_response)))
        .map_response(|_cx, mut response| {
            response
                .headers_mut()
                .insert("x-binary", HeaderValue::from_bytes(b"\xff").unwrap());
            std::future::ready(response)
        });
    let WithHeaders(_, decoded) = TAGS_RESPONSE
        .call(&client, Args::default())
        .await
        .unwrap()
        .take::<WithHeaders<String, Tags>, _>()
        .unwrap();
    assert_eq!(decoded.tags, ["a".to_owned(), "b".to_owned()]);
}

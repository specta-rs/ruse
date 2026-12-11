//! Typed header lists: one line joined with `, ` and repeated lines both
//! decode into every element, and an empty list omits its header.

use ruse::{
    Endpoint, Headers, NoPayload, ReplyOf, RequestOf, Responses, Router, Text, WithHeaders,
    client::Args, response,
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
type EchoTagsApi = Endpoint<Headers<Tags>, response::Ok<Text>>;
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
        .take::<String, 0>()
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
        .take::<String, 0>()
        .unwrap();
    assert_eq!(echoed, "0:");
}

type TagsResponseApi = Endpoint<(), response::Ok<Text, Tags>>;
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
        .take::<WithHeaders<String, Tags>, 0>()
        .unwrap();
    assert_eq!(decoded.tags, ["a".to_owned(), "b".to_owned()]);
}

type EmptyTagsResponseApi = Endpoint<(), response::Ok<Text, Tags>>;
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
        .take::<WithHeaders<String, Tags>, 0>()
        .unwrap();
    assert_eq!(decoded.tags, Vec::<String>::new());
}

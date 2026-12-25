//! Payload and response encodings: JSON, forms, XML, text, bytes and
//! content negotiation.

use http::{HeaderMap, Request as HttpRequest, StatusCode};
use ruse::{
    Accepts, Body, Bytes, DecodeError, DecodeLocation, Endpoint, Form, Input, Json, Payload,
    ReplyOf, RequestOf, Response, Responses, Router, Text, codec, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, PartialEq, Serialize, Deserialize, Type)]
struct CreateUser {
    name: String,
    tags: Vec<String>,
    age: Option<u32>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename = "user")]
struct User {
    id: u32,
    name: String,
}

pub(crate) struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .handle(builder.body(Body::from(body.to_vec())).unwrap())
        .await;
    let (parts, body) = response.into_parts();
    Reply {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_vec(),
    }
}

type FormApi = Endpoint<Input<(), (), (), Form<CreateUser>>, (response::Ok<CreateUser>,)>;

const FORM_API: FormApi = Endpoint::post("form", "/form");

async fn echo_form(req: RequestOf<FormApi>) -> ReplyOf<FormApi> {
    // The payload arrives as the plain type, not a wrapper.
    let user: CreateUser = req.payload;
    Ok(Responses::new(user))
}

type AcceptsApi = Endpoint<
    Input<(), (), (), Accepts<CreateUser, (codec::Json, codec::Form)>>,
    (response::Ok<Accepts<CreateUser, (codec::Json, codec::Form)>>,),
>;

async fn echo_accepts(req: RequestOf<AcceptsApi>) -> ReplyOf<AcceptsApi> {
    Ok(Responses::new(req.payload))
}

type TextApi = Endpoint<Input<(), (), (), Text>, (response::Ok<Text>,)>;

async fn shout(req: RequestOf<TextApi>) -> ReplyOf<TextApi> {
    Ok(Responses::new(req.payload.to_uppercase()))
}

type CsvApi = Endpoint<Input, (response::Ok<Text<&'static str>>,)>;

const CSV: CsvApi =
    Endpoint::get("csv", "/csv").responses((Response::new().content_type("text/csv"),));

type BytesApi = Endpoint<Input<(), (), (), Bytes>, (response::Ok<Bytes<Vec<u8>>>,)>;

async fn reverse(req: RequestOf<BytesApi>) -> ReplyOf<BytesApi> {
    let mut bytes = req.payload.to_vec();
    bytes.reverse();
    Ok(Responses::new(bytes))
}

type PngApi = Endpoint<Input<(), (), (), Bytes>, (response::Ok,)>;

const PNG: PngApi = Endpoint::post("png", "/png").payload(Payload::new().content_type("image/png"));

type LimitedApi = Endpoint<Input<(), (), (), Json<CreateUser>>, (response::Ok,)>;

const LIMITED: LimitedApi =
    Endpoint::post("limited", "/limited").payload(Payload::new().max_size(16));

type JsonApi = Endpoint<Input<(), (), (), Json<CreateUser>>, (response::Created<Json<User>>,)>;

const PROBLEM: Endpoint<Input, (response::Ok<User>,)> = Endpoint::get("problem", "/problem")
    .responses((Response::new().content_type("application/problem+json"),));

fn router() -> Router {
    Router::new()
        .with(FORM_API.handle(echo_form))
        .with(AcceptsApi::post("accepts", "/accepts").handle(echo_accepts))
        .with(TextApi::post("text", "/text").handle(shout))
        .with(CSV.handle(|_| async { Ok(Responses::new("a,b\n1,2\n")) }))
        .with(BytesApi::post("bytes", "/bytes").handle(reverse))
        .with(PNG.handle(|_| async { Ok(Responses::new(())) }))
        .with(LIMITED.handle(|_| async { Ok(Responses::new(())) }))
        .with(JsonApi::post("json", "/json").handle(|req| async move {
            Ok(Responses::new(User {
                id: 1,
                name: req.payload.name,
            }))
        }))
        .with(PROBLEM.handle(|_| async {
            Ok(Responses::new(User {
                id: 2,
                name: "problem".into(),
            }))
        }))
}

const FORM: &str = "application/x-www-form-urlencoded";

#[tokio::test]
async fn decodes_a_form_payload_with_repeated_keys() {
    let reply = send(
        &router(),
        "POST",
        "/form",
        &[("content-type", FORM)],
        b"name=Ferris+Crab&tags=a&tags=b%21&age=7",
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let user: CreateUser = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(
        user,
        CreateUser {
            name: "Ferris Crab".into(),
            tags: vec!["a".into(), "b!".into()],
            age: Some(7),
        }
    );
}

// Regression: an empty `Vec` is sent as no key at all, so an absent form
// list must decode as `[]` rather than a missing field.
#[tokio::test]
async fn an_absent_form_list_is_empty() {
    let reply = send(
        &router(),
        "POST",
        "/form",
        &[("content-type", FORM)],
        b"name=x&age=7",
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let user: CreateUser = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(
        user,
        CreateUser {
            name: "x".into(),
            tags: Vec::new(),
            age: Some(7),
        }
    );
}

#[tokio::test]
async fn a_client_sends_an_empty_form_list_as_no_key() {
    let client = ruse::test::client(Router::new().with(FORM_API.handle(echo_form)));
    let responses = FORM_API
        .call(
            &client,
            ruse::client::Args::new(
                (),
                (),
                (),
                CreateUser {
                    name: "x".into(),
                    tags: Vec::new(),
                    age: None,
                },
            ),
        )
        .await
        .unwrap();
    let user = responses.take::<CreateUser, _>().unwrap();
    assert_eq!(user.tags, Vec::<String>::new());
}

#[tokio::test]
async fn a_form_endpoint_rejects_json() {
    let reply = send(
        &router(),
        "POST",
        "/form",
        &[("content-type", "application/json")],
        b"{}",
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn a_bad_form_is_a_body_decode_error() {
    let reply = send(
        &router(),
        "POST",
        "/form",
        &[("content-type", FORM)],
        b"name=x&age=old",
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let error: DecodeError = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(error.location, DecodeLocation::Body);
}

#[tokio::test]
async fn accepts_decodes_either_content_type() {
    let router = router();
    let json = send(
        &router,
        "POST",
        "/accepts",
        &[("content-type", "application/json")],
        br#"{"name":"json","tags":[],"age":null}"#,
    )
    .await;
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(json.header("content-type"), Some("application/json"));
    assert_eq!(json.header("vary"), Some("accept"));

    let form = send(
        &router,
        "POST",
        "/accepts",
        &[("content-type", FORM)],
        b"name=form&tags=a",
    )
    .await;
    assert_eq!(form.status, StatusCode::OK, "{}", form.text());
    assert!(form.text().contains(r#""name":"form""#));
}

#[tokio::test]
async fn accepts_negotiates_the_response_encoding() {
    let reply = send(
        &router(),
        "POST",
        "/accepts",
        &[
            ("content-type", "application/json"),
            (
                "accept",
                "application/json;q=0.5, application/x-www-form-urlencoded",
            ),
        ],
        br#"{"name":"a b","tags":["x","y"]}"#,
    )
    .await;
    assert_eq!(reply.header("content-type"), Some(FORM));
    assert_eq!(reply.text(), "name=a+b&tags=x&tags=y");
}

#[tokio::test]
async fn text_round_trips() {
    let reply = send(
        &router(),
        "POST",
        "/text",
        &[("content-type", "text/plain")],
        b"hello",
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(reply.text(), "HELLO");
}

#[tokio::test]
async fn a_declared_content_type_replaces_the_codecs() {
    let reply = send(&router(), "GET", "/csv", &[], &[]).await;
    assert_eq!(reply.header("content-type"), Some("text/csv"));
    assert_eq!(reply.text(), "a,b\n1,2\n");

    let reply = send(&router(), "GET", "/problem", &[], &[]).await;
    assert_eq!(
        reply.header("content-type"),
        Some("application/problem+json")
    );
}

#[tokio::test]
async fn bytes_accept_any_content_type_until_one_is_declared() {
    let router = router();
    let reply = send(&router, "POST", "/bytes", &[], b"abc").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(reply.body, b"cba");

    let wrong = send(
        &router,
        "POST",
        "/png",
        &[("content-type", "image/jpeg")],
        b"x",
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let right = send(
        &router,
        "POST",
        "/png",
        &[("content-type", "image/png")],
        b"x",
    )
    .await;
    assert_eq!(right.status, StatusCode::OK);
}

#[tokio::test]
async fn json_accepts_structured_suffixes() {
    let reply = send(
        &router(),
        "POST",
        "/json",
        &[("content-type", "application/vnd.ruse+json")],
        br#"{"name":"suffix","tags":[]}"#,
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
}

#[tokio::test]
async fn a_payload_over_its_limit_is_413() {
    let router = router();
    let json = [("content-type", "application/json")];
    let over = send(
        &router,
        "POST",
        "/limited",
        &json,
        br#"{"name":"a","tags":[]}"#,
    )
    .await;
    assert_eq!(over.status, StatusCode::PAYLOAD_TOO_LARGE);

    // Under the limit the body is decoded, and this one is missing `name`.
    let under = send(&router, "POST", "/limited", &json, br#"{"tags":[]}"#).await;
    assert_eq!(under.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_default_limit_applies_to_buffered_payloads() {
    let body = format!(r#"{{"name":"{}","tags":[]}}"#, "x".repeat(3 * 1024 * 1024));
    let reply = send(
        &router(),
        "POST",
        "/json",
        &[("content-type", "application/json")],
        body.as_bytes(),
    )
    .await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[cfg(feature = "xml")]
mod xml {
    use super::*;
    use ruse::Xml;

    type XmlApi = Endpoint<Input<(), (), (), Xml<User>>, (response::Ok<Xml<User>>,)>;

    #[tokio::test]
    async fn round_trips_xml() {
        let router = Router::new().with(XmlApi::post("xml", "/xml").handle(|req| async move {
            Ok(Responses::new(User {
                id: req.payload.id + 1,
                name: req.payload.name,
            }))
        }));
        let reply = send(
            &router,
            "POST",
            "/xml",
            &[("content-type", "text/xml")],
            b"<user><id>1</id><name>Ferris</name></user>",
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(reply.header("content-type"), Some("application/xml"));
        assert_eq!(reply.text(), "<user><id>2</id><name>Ferris</name></user>");
    }
}

#[cfg(feature = "yaml")]
mod yaml {
    use super::*;
    use ruse::Yaml;

    type YamlApi = Endpoint<Input<(), (), (), Yaml<User>>, (response::Ok<Yaml<User>>,)>;

    fn router() -> Router {
        Router::new().with(YamlApi::post("yaml", "/yaml").handle(|req| async move {
            Ok(Responses::new(User {
                id: req.payload.id + 1,
                name: req.payload.name,
            }))
        }))
    }

    #[tokio::test]
    async fn round_trips_yaml() {
        let reply = send(
            &router(),
            "POST",
            "/yaml",
            &[("content-type", "application/yaml")],
            b"id: 1\nname: Ferris\n",
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(reply.header("content-type"), Some("application/yaml"));
        assert_eq!(reply.text(), "id: 2\nname: Ferris\n");
    }

    #[tokio::test]
    async fn accepts_the_older_yaml_content_types() {
        for content_type in [
            "application/x-yaml",
            "text/yaml",
            "text/x-yaml; charset=utf-8",
        ] {
            let reply = send(
                &router(),
                "POST",
                "/yaml",
                &[("content-type", content_type)],
                b"id: 1\nname: Ferris\n",
            )
            .await;
            assert_eq!(
                reply.status,
                StatusCode::OK,
                "{content_type}: {}",
                reply.text()
            );
        }
        let json = send(
            &router(),
            "POST",
            "/yaml",
            &[("content-type", "application/json")],
            br#"{"id":1,"name":"Ferris"}"#,
        )
        .await;
        assert_eq!(json.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[tokio::test]
    async fn bad_yaml_is_a_body_decode_error() {
        let reply = send(
            &router(),
            "POST",
            "/yaml",
            &[("content-type", "application/yaml")],
            b"id: [not a number\n",
        )
        .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        let error: DecodeError = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(error.location, DecodeLocation::Body);
    }

    #[tokio::test]
    async fn an_alias_bomb_is_rejected() {
        use std::fmt::Write;

        // Each level repeats the previous one nine times; fully expanded,
        // this is about 10^8 strings.
        let mut bomb = String::from(
            "a: &a [\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\"]\n",
        );
        let names = ["b", "c", "d", "e", "f", "g", "h", "i"];
        let mut previous = "a";
        for name in names {
            let refs = vec![format!("*{previous}"); 9].join(",");
            writeln!(bomb, "{name}: &{name} [{refs}]").unwrap();
            previous = name;
        }
        bomb.push_str("id: 1\nname: Ferris\n");
        let reply = send(
            &router(),
            "POST",
            "/yaml",
            &[("content-type", "application/yaml")],
            bomb.as_bytes(),
        )
        .await;
        // `User` ignores the unknown keys; the decoder's budget refuses to
        // expand the aliases at all.
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    }

    type AcceptsYamlApi =
        Endpoint<Input, (response::Ok<Accepts<User, (codec::Json, codec::Yaml)>>,)>;

    #[tokio::test]
    async fn accepts_negotiates_yaml() {
        let router = Router::new().with(AcceptsYamlApi::get("user", "/user").handle(|_| async {
            Ok(Responses::new(User {
                id: 1,
                name: "Ferris".into(),
            }))
        }));
        router.validate().unwrap();
        let reply = send(
            &router,
            "GET",
            "/user",
            &[("accept", "application/x-yaml")],
            b"",
        )
        .await;
        assert_eq!(reply.header("content-type"), Some("application/yaml"));
        assert_eq!(reply.text(), "id: 1\nname: Ferris\n");
        let reply = send(&router, "GET", "/user", &[], b"").await;
        assert_eq!(reply.header("content-type"), Some("application/json"));
    }
}

mod one_of {
    use super::*;
    use ruse::{Input, OneOf, ValidationErrorKind, one_of::Two};

    #[derive(Deserialize, Type)]
    struct Note {
        text: String,
    }

    type NoteApi = Endpoint<Input<(), (), (), OneOf<(Json<Note>, Text)>>, (response::Ok<Text>,)>;

    async fn note(req: RequestOf<NoteApi>) -> ReplyOf<NoteApi> {
        Ok(Responses::new(match req.payload {
            Two::A(note) => format!("json: {}", note.text),
            Two::B(text) => format!("text: {text}"),
        }))
    }

    #[tokio::test]
    async fn the_content_type_picks_the_alternative() {
        let router = Router::new().with(NoteApi::post("note", "/note").handle(note));
        router.validate().unwrap();
        let json = send(
            &router,
            "POST",
            "/note",
            &[("content-type", "application/json")],
            br#"{"text":"hi"}"#,
        )
        .await;
        assert_eq!(json.text(), "json: hi");
        let text = send(
            &router,
            "POST",
            "/note",
            &[("content-type", "text/plain")],
            b"hi",
        )
        .await;
        assert_eq!(text.text(), "text: hi");
        let other = send(
            &router,
            "POST",
            "/note",
            &[("content-type", "image/png")],
            b"hi",
        )
        .await;
        assert_eq!(other.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    type RawOrJsonApi =
        Endpoint<Input<(), (), (), OneOf<(Json<Note>, Bytes)>>, (response::Ok<Text>,)>;

    #[tokio::test]
    async fn bytes_are_the_fallback() {
        let router =
            Router::new().with(RawOrJsonApi::post("raw", "/raw").handle(|req| async move {
                Ok(Responses::new(match req.payload {
                    Two::A(_) => "json".to_owned(),
                    Two::B(bytes) => format!("{} bytes", bytes.len()),
                }))
            }));
        let json = send(
            &router,
            "POST",
            "/raw",
            &[("content-type", "application/json")],
            br#"{"text":"x"}"#,
        )
        .await;
        assert_eq!(json.text(), "json");
        let png = send(
            &router,
            "POST",
            "/raw",
            &[("content-type", "image/png")],
            b"1234",
        )
        .await;
        assert_eq!(png.text(), "4 bytes");
    }

    #[test]
    fn alternatives_must_not_share_a_content_type() {
        type Ambiguous = Endpoint<Input<(), (), (), OneOf<(Json<Note>, CreateUser)>>>;
        let router = Router::new()
            .with(Ambiguous::post("ambiguous", "/x").handle(|_| async { Ok(Responses::empty()) }));
        assert_eq!(
            router.validate().unwrap_err().kind(),
            ValidationErrorKind::AmbiguousPayload
        );
    }
}

//! `Response::content_type` and `Payload::content_type` overrides.
//!
//! The override replaces the `Content-Type` header only. The value is still
//! encoded and decoded with the body's codec, exactly as the Rust server and
//! client do it, so a `Json` body declared as form or as a vendor JSON type
//! is still JSON on the wire.

mod common;

use ruse_typescript::{Config, generate};

/// The generated method for the endpoint with `operation_id`.
fn method<'a>(source: &'a str, operation_id: &str) -> &'a str {
    let marker = format!("(`{operation_id}`). */");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("the generated client has no `{operation_id}`"));
    let rest = &source[start + marker.len()..];
    let end = rest.find("/**").unwrap_or(rest.len());
    &rest[..end]
}

#[test]
fn a_content_type_override_only_changes_the_header() {
    let source = generate(&common::router(), Config::default()).expect("the router is valid");

    let vendored = method(&source, "vendored");
    assert!(
        vendored.contains("const __body = JSON.stringify(args.payload);"),
        "a vendor JSON type is still JSON:\n{vendored}"
    );
    assert!(
        vendored.contains(
            "if (!__headers.has(\"content-type\")) __headers.set(\"content-type\", \"application/vnd.api+json\");"
        ),
        "the override is the Content-Type header:\n{vendored}"
    );
    assert!(
        vendored.contains("(await __response.json()) as Health"),
        "the response is still decoded as JSON:\n{vendored}"
    );

    let urlencoded = method(&source, "urlEncodedJson");
    assert!(
        urlencoded.contains("const __body = JSON.stringify(args.payload);"),
        "a JSON body declared as a form type is still JSON:\n{urlencoded}"
    );
    assert!(
        !urlencoded.contains("__ruseFormBody"),
        "the override must not change the codec:\n{urlencoded}"
    );
    assert!(
        urlencoded.contains(
            "if (!__headers.has(\"content-type\")) __headers.set(\"content-type\", \"application/x-www-form-urlencoded\");"
        ),
        "the override is the Content-Type header:\n{urlencoded}"
    );
    assert!(
        urlencoded.contains("(await __response.json()) as Health"),
        "the response is still decoded as JSON:\n{urlencoded}"
    );
    assert!(
        !urlencoded.contains("__ruseFormDecode"),
        "the override must not change the response codec:\n{urlencoded}"
    );

    // Before, the generator inferred the codec from the media type string, so
    // a `Json` body declared as XML looked like an unsupported XML body and
    // the whole endpoint was left out.
    let xml = method(&source, "xmlJson");
    assert!(
        xml.contains("const __body = JSON.stringify(args.payload);"),
        "a JSON body declared as XML is still JSON:\n{xml}"
    );
    assert!(
        xml.contains(
            "if (!__headers.has(\"content-type\")) __headers.set(\"content-type\", \"application/xml\");"
        ),
        "the override is the Content-Type header:\n{xml}"
    );
    assert!(
        xml.contains("(await __response.json()) as Health"),
        "the response is still decoded as JSON:\n{xml}"
    );
}

/// A `Form` body under an override keeps its form encoding: the codec comes
/// from the body's own media types, not from the override.
#[test]
fn a_form_body_keeps_its_codec_under_an_override() {
    use ruse::{Endpoint, Form, Payload, Response, Router, response};
    use serde::{Deserialize, Serialize};
    use specta::Type;

    #[derive(Deserialize, Type)]
    struct Signup {
        name: String,
    }

    #[derive(Serialize, Deserialize, Type)]
    struct Profile {
        name: String,
    }

    type SignupApi = Endpoint<Form<Signup>, response::Ok<Form<Profile>>>;
    const SIGNUP: SignupApi = Endpoint::post("signup", "/signup")
        .payload(Payload::new().content_type("application/vnd.signup"))
        .responses(Response::new().content_type("application/vnd.profile"));

    let router = Router::new().with(SIGNUP.handle(|req| async move {
        Ok(ruse::Responses::new(Profile {
            name: req.payload.name,
        }))
    }));
    let source = generate(&router, Config::default()).expect("the router is valid");
    let signup = method(&source, "signup");
    assert!(
        signup.contains("const __body = __ruseFormBody(args.payload);"),
        "a form body is still a form:\n{signup}"
    );
    assert!(
        signup.contains("\"application/vnd.signup\""),
        "the override is the Content-Type header:\n{signup}"
    );
    assert!(
        signup.contains("__ruseFormDecode"),
        "a form response is still decoded as a form:\n{signup}"
    );
}

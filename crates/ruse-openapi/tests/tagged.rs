//! Tagged bodies with the same Rust type stay distinct in `OpenAPI` responses.

use ruse::{Endpoint, Input, Responses, Router, WithStatus, response, status::Code};
use ruse_openapi::{Info, generate};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Clone, Debug, Deserialize, Serialize, Type)]
struct Payload {
    value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, Type)]
struct Problem {
    detail: String,
}

type Api = Endpoint<
    Input,
    (
        response::Tagged<Code<200>, Payload>,
        response::Tagged<Code<202>, Payload>,
    ),
    (
        response::Tagged<Code<400>, Problem>,
        response::Tagged<Code<404>, Problem>,
    ),
>;

#[test]
fn tagged_bodies_document_the_body_schema_at_each_status() {
    const CHECK: Api = Endpoint::get("check", "/check");
    let router = Router::new().with(CHECK.handle(|_req| async {
        Ok(Responses::new(WithStatus::<Code<202>, _>::new(Payload {
            value: "queued".into(),
        })))
    }));

    let spec = generate(&router, Info::new("Tagged", "1.0"))
        .unwrap()
        .into_value();
    let responses = &spec["paths"]["/check"]["get"]["responses"];
    for status in ["200", "202"] {
        let schema = &responses[status]["content"]["application/json"]["schema"];
        assert_eq!(schema["$ref"], "#/components/schemas/Payload");
    }
    for status in ["400", "404"] {
        let schema = &responses[status]["content"]["application/json"]["schema"];
        assert_eq!(schema["$ref"], "#/components/schemas/Problem");
    }
    assert!(spec["components"]["schemas"]["Payload"].is_object());
    assert!(spec["components"]["schemas"]["Problem"].is_object());
}

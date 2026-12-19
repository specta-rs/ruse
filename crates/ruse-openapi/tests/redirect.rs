//! Typed redirects document the Location header.

use ruse::{Endpoint, Input, Responses, Router, response};
use ruse_openapi::{Info, generate};

#[test]
fn a_redirect_documents_its_status_and_location_header() {
    const NEXT: Endpoint<Input, response::Redirect> = Endpoint::get("next", "/next");
    let router =
        Router::new().with(NEXT.handle(|_req| async { Ok(Responses::redirect("/dashboard")) }));

    let spec = generate(&router, Info::new("Redirect", "1.0"))
        .unwrap()
        .into_value();
    let response = &spec["paths"]["/next"]["get"]["responses"]["303"];
    assert!(response.is_object());
    assert!(response["headers"]["location"].is_object());
}

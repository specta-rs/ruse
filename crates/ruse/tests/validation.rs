//! One test per `Router::validate` rule (`ValidationErrorKind`).

#![allow(dead_code)] // fields exist for their `specta` shape, not to be read

use ruse::{
    Endpoint, Errors, Input, Json, Request, Response, Responses, Result, Router,
    ValidationErrorKind, WithHeaders, response,
};
use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Deserialize, Type)]
struct UserPath {
    id: u32,
}

#[derive(Deserialize, Type)]
struct OtherPath {
    name: String,
}

#[derive(Deserialize, Type)]
struct RenamedPath {
    #[serde(rename = "user-id")]
    user_id: u32,
}

#[derive(Deserialize, Type)]
struct Inner {
    value: String,
}

#[derive(Deserialize, Type)]
struct Nested {
    inner: Inner,
}

#[derive(Deserialize, Type)]
struct PlainQuery {
    page: Option<u32>,
}

#[derive(Deserialize, Type)]
#[serde(rename_all = "snake_case")]
enum DeviceMode {
    DeviceOwner,
    WorkProfile,
}

#[derive(Deserialize, Type)]
struct EnumQuery {
    mode: Option<DeviceMode>,
}

#[derive(Deserialize, Type)]
#[serde(untagged)]
enum UntaggedMode {
    Count(u32),
}

#[derive(Deserialize, Type)]
struct UntaggedQuery {
    mode: Option<UntaggedMode>,
}

#[derive(Deserialize, Type)]
#[serde(untagged)]
enum UntaggedFilter {
    Mode(DeviceMode),
    Custom(Option<String>),
}

#[derive(Deserialize, Type)]
struct UntaggedFilterQuery {
    filter: Option<UntaggedFilter>,
}

#[derive(Deserialize, Type)]
#[serde(untagged)]
enum RecursiveFilter {
    Text(String),
    Not(Box<RecursiveFilter>),
}

#[derive(Deserialize, Type)]
struct RecursiveQuery {
    filter: Option<RecursiveFilter>,
}

#[derive(Deserialize, Type)]
struct CreateUser {
    name: String,
}

#[derive(Serialize, Type)]
struct User {
    id: u32,
}

#[derive(Serialize, Type)]
struct Other;

async fn unit(_req: Request<Input>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn path_handler(_req: Request<Input<UserPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn other_path_handler(_req: Request<Input<OtherPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn renamed_path_handler(_req: Request<Input<RenamedPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn query_handler(_req: Request<Input<(), PlainQuery>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn enum_query_handler(_req: Request<Input<(), EnumQuery>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn untagged_query_handler(_req: Request<Input<(), UntaggedQuery>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn untagged_filter_handler(
    _req: Request<Input<(), UntaggedFilterQuery>>,
) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn recursive_query_handler(
    _req: Request<Input<(), RecursiveQuery>>,
) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_query_handler(_req: Request<Input<(), Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_headers_handler(_req: Request<Input<(), (), Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn nested_path_handler(_req: Request<Input<Nested>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

type CreateUserIn = Input<(), (), (), Json<CreateUser>>;

async fn payload_handler(_req: Request<CreateUserIn>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn user_handler(
    _req: Request<Input>,
) -> Result<Responses<(response::Ok<User>, response::Created<User>)>> {
    todo!("the body type is declared twice; this handler never runs")
}

async fn mixed_handler(
    _req: Request<Input>,
) -> Result<Responses<(response::Ok<User>, response::Ok<Other>)>> {
    todo!("the status is declared twice; this handler never runs")
}

#[test]
fn path_params_must_match_the_path_type_both_ways() {
    let extra_param = Router::new().with(
        Endpoint::<Input<OtherPath>>::get("badParam", "/users/:id").handle(other_path_handler),
    );
    let error = extra_param.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PathParams);

    let missing_param = Router::new()
        .with(Endpoint::<Input<UserPath>>::get("missingParam", "/users").handle(path_handler));
    let error = missing_param.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PathParams);
}

#[test]
fn path_params_use_serde_renames() {
    let router = Router::new().with(
        Endpoint::<Input<RenamedPath>>::get("renamedPath", "/users/:user-id")
            .handle(renamed_path_handler),
    );
    router.validate().unwrap();
}

#[test]
fn request_parts_must_be_flat_string_structs() {
    let query = Router::new()
        .with(Endpoint::<Input<(), Nested>>::get("nestedQuery", "/x").handle(nested_query_handler));
    assert_eq!(
        query.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let headers = Router::new().with(
        Endpoint::<Input<(), (), Nested>>::get("nestedHeaders", "/x")
            .handle(nested_headers_handler),
    );
    assert_eq!(
        headers.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );

    let path = Router::new()
        .with(Endpoint::<Input<Nested>>::get("nestedPath", "/x").handle(nested_path_handler));
    assert_eq!(
        path.validate().unwrap_err().kind(),
        ValidationErrorKind::PartShape
    );
}

#[test]
fn bodyless_methods_cannot_have_a_payload() {
    let get = Router::new()
        .with(Endpoint::<CreateUserIn>::get("getPayload", "/x").handle(payload_handler));
    assert_eq!(
        get.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );

    let head = Router::new()
        .with(Endpoint::<CreateUserIn>::head("headPayload", "/x").handle(payload_handler));
    assert_eq!(
        head.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );

    let options = Router::new()
        .with(Endpoint::<CreateUserIn>::options("optionsPayload", "/x").handle(payload_handler));
    assert_eq!(
        options.validate().unwrap_err().kind(),
        ValidationErrorKind::PayloadOnBodyless
    );
}

#[test]
fn statuses_cannot_repeat() {
    let router = Router::new().with(
        Endpoint::<Input, (response::Ok<User>, response::Ok<Other>)>::get("duplicateStatus", "/x")
            .handle(mixed_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateStatus
    );
}

async fn response_and_error_handler(
    _req: Request<Input>,
) -> Result<Responses<(response::Ok<User>,)>, Errors<(response::Ok<Other>,)>> {
    todo!("the status is declared twice; this handler never runs")
}

#[test]
fn a_status_cannot_repeat_across_responses_and_errors() {
    let router = Router::new().with(
        Endpoint::<Input, (response::Ok<User>,), (response::Ok<Other>,)>::get("sharedStatus", "/x")
            .handle(response_and_error_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateStatus
    );
}

#[test]
fn body_types_cannot_repeat() {
    let router = Router::new().with(
        Endpoint::<Input, (response::Ok<User>, response::Created<User>)>::get(
            "duplicateBody",
            "/x",
        )
        .handle(user_handler),
    );
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateBody
    );
}

#[test]
fn routes_cannot_repeat() {
    let router = Router::new()
        .with(Endpoint::<Input>::get("first", "/x").handle(unit))
        .with(Endpoint::<Input>::get("second", "/x").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateRoute
    );
}

#[test]
fn identifiers_cannot_repeat() {
    let router = Router::new()
        .with(Endpoint::<Input>::get("same", "/x").handle(unit))
        .with(Endpoint::<Input>::post("same", "/y").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateIdentifier
    );
}

#[test]
fn merged_routers_are_validated_together() {
    let first = Router::new().with(Endpoint::<Input>::get("same", "/a").handle(unit));
    let second = Router::new().with(Endpoint::<Input>::post("same", "/b").handle(unit));
    let error = first.merge(second).validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::DuplicateIdentifier);
}

#[test]
fn a_valid_router_passes() {
    let router = Router::new()
        .with(Endpoint::<Input<UserPath>>::get("getUser", "/users/:id").handle(path_handler))
        .with(Endpoint::<Input<(), PlainQuery>>::get("listUsers", "/users").handle(query_handler))
        .with(Endpoint::<CreateUserIn>::post("createUser", "/users").handle(payload_handler));
    router.validate().unwrap();
}

#[test]
fn builder_methods_invalidate_cached_validation() {
    let router = Router::new().with(Endpoint::<Input>::get("first", "/x").handle(unit));
    router.validate().unwrap();
    let router = router.with(Endpoint::<Input>::get("second", "/x").handle(unit));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateRoute
    );

    let router = Router::new();
    router.validate().unwrap();
    let router = router.nest("bad/", Router::new());
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidPrefix
    );
}

#[test]
fn a_query_with_a_renamed_enum_is_valid() {
    let router = Router::new().with(
        Endpoint::<Input<(), EnumQuery>>::get("listByMode", "/devices").handle(enum_query_handler),
    );
    router.validate().unwrap();
}

#[test]
fn a_query_with_an_untagged_non_string_enum_is_rejected() {
    let router = Router::new().with(
        Endpoint::<Input<(), UntaggedQuery>>::get("listByMode", "/devices")
            .handle(untagged_query_handler),
    );
    let error = router.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PartShape);
}

#[test]
fn a_query_with_an_untagged_string_decodable_enum_is_valid() {
    let router = Router::new().with(
        Endpoint::<Input<(), UntaggedFilterQuery>>::get("listByFilter", "/devices")
            .handle(untagged_filter_handler),
    );
    router.validate().unwrap();
}

#[test]
fn a_recursive_query_enum_does_not_overflow_the_stack() {
    let router = Router::new().with(
        Endpoint::<Input<(), RecursiveQuery>>::get("listByFilter", "/devices")
            .handle(recursive_query_handler),
    );
    let error = router.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::PartShape);
}

#[allow(dead_code)]
fn assert_error_is_std_error(error: impl std::error::Error) {
    let _ = error.to_string();
}

#[allow(dead_code)]
fn uses_errors(_: Errors<()>) {}

// Path patterns -------------------------------------------------------------

#[test]
fn malformed_path_patterns_are_rejected() {
    for path in ["a", "/a?x", "/a#x", "/a{b}", "/a}", "/a//b"] {
        let router = Router::new().with(Endpoint::<Input>::get("badPath", path).handle(unit));
        assert_eq!(
            router.validate().unwrap_err().kind(),
            ValidationErrorKind::PathPattern,
            "`{path}` was accepted"
        );
    }
}

#[test]
fn the_root_path_is_a_valid_pattern() {
    Router::new()
        .with(Endpoint::<Input>::get("root", "/").handle(unit))
        .validate()
        .unwrap();
}

#[derive(Deserialize, Type)]
struct IdPath {
    id: u32,
}

#[derive(Deserialize, Type)]
struct NamePath {
    name: u32,
}

async fn id_path(_req: Request<Input<IdPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn name_path(_req: Request<Input<NamePath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: `/users/:id` and `/users/:name` matched the same requests, but
// only an exact path comparison was checked, so both were served and the
// second was unreachable.
#[test]
fn parametrised_routes_that_match_the_same_requests_collide() {
    let router = Router::new()
        .with(Endpoint::<Input<IdPath>>::get("byId", "/users/:id").handle(id_path))
        .with(Endpoint::<Input<NamePath>>::get("byName", "/users/:name").handle(name_path));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicateRoute
    );

    // Different methods don't collide.
    Router::new()
        .with(Endpoint::<Input<IdPath>>::get("byId", "/users/:id").handle(id_path))
        .with(Endpoint::<Input<NamePath>>::post("byName", "/users/:name").handle(name_path))
        .validate()
        .unwrap();
}

#[derive(Deserialize, Type)]
struct DupPath {
    id: u32,
}

async fn dup_path(_req: Request<Input<DupPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: a repeated `:param` was accepted, but the decoder collects both
// segments into one field, so every request answered 400.
#[test]
fn a_path_parameter_may_appear_only_once() {
    let router =
        Router::new().with(Endpoint::<Input<DupPath>>::get("dup", "/a/:id/b/:id").handle(dup_path));
    assert_eq!(
        router.validate().unwrap_err().kind(),
        ValidationErrorKind::DuplicatePathParam
    );
}

#[derive(Deserialize, Type)]
struct OptionalPath {
    name: Option<String>,
}

#[derive(Deserialize, Type)]
struct ListPath {
    tag: Vec<String>,
}

async fn optional_path(_req: Request<Input<OptionalPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

async fn list_path(_req: Request<Input<ListPath>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

// Regression: a path parameter is one required segment, so an `Option` or a
// list field could never be produced by a URL.
#[test]
fn path_fields_are_required_scalars() {
    let optional = Router::new()
        .with(Endpoint::<Input<OptionalPath>>::get("optional", "/opt/:name").handle(optional_path));
    assert_eq!(
        optional.validate().unwrap_err().kind(),
        ValidationErrorKind::PathField
    );

    let list =
        Router::new().with(Endpoint::<Input<ListPath>>::get("list", "/vec/:tag").handle(list_path));
    assert_eq!(
        list.validate().unwrap_err().kind(),
        ValidationErrorKind::PathField
    );
}

// Header names --------------------------------------------------------------

#[derive(Deserialize, Type)]
struct UpperRequestHeaders {
    #[serde(rename = "X-Token")]
    token: String,
}

async fn upper_request(_req: Request<Input<(), (), UpperRequestHeaders>>) -> Result<Responses<()>> {
    Ok(Responses::empty())
}

#[derive(Serialize, Type)]
struct UpperResponseHeaders {
    #[serde(rename = "X-Token")]
    token: String,
}

async fn upper_response(
    _req: Request<Input>,
) -> Result<Responses<(response::Ok<User, UpperResponseHeaders>,)>> {
    Ok(Responses::new(WithHeaders(
        User { id: 1 },
        UpperResponseHeaders {
            token: "secret".into(),
        },
    )))
}

// Regression: `http` lower-cases header names, so a serde rename with an
// upper-case letter never matched a request or response header.
#[test]
fn typed_header_names_are_lowercase() {
    let request = Router::new().with(
        Endpoint::<Input<(), (), UpperRequestHeaders>>::get("upperRequest", "/x")
            .handle(upper_request),
    );
    assert_eq!(
        request.validate().unwrap_err().kind(),
        ValidationErrorKind::HeaderName
    );

    let response = Router::new().with(
        Endpoint::<Input, (response::Ok<User, UpperResponseHeaders>,)>::get("upperResponse", "/x")
            .handle(upper_response),
    );
    assert_eq!(
        response.validate().unwrap_err().kind(),
        ValidationErrorKind::HeaderName
    );
}

// Bodyless statuses ---------------------------------------------------------

async fn no_content_user(_req: Request<Input>) -> Result<Responses<(response::NoContent<User>,)>> {
    Ok(Responses::new(User { id: 1 }))
}

#[derive(Serialize, Type, Default)]
struct EmptyBody;

async fn no_content_marked(
    _req: Request<Input>,
) -> Result<Responses<(response::NoContent<EmptyBody>,)>> {
    Ok(Responses::new(EmptyBody))
}

const MARKED_NO_CONTENT: Endpoint<Input, (response::NoContent<EmptyBody>,)> =
    Endpoint::get("noContentMarked", "/nc")
        .responses((response::NoContent::<EmptyBody>::new().no_content(),));

// Regression: a `204`/`304` response silently dropped a declared body, so the
// handler's value vanished. It now has to be `()` or a `no_content`
// declaration, which is what exporters document.
#[test]
fn a_bodyless_status_cannot_declare_a_body() {
    let plain = Router::new().with(
        Endpoint::<Input, (response::NoContent<User>,)>::get("noContentBody", "/nc")
            .handle(no_content_user),
    );
    assert_eq!(
        plain.validate().unwrap_err().kind(),
        ValidationErrorKind::BodylessStatus
    );

    Router::new()
        .with(MARKED_NO_CONTENT.handle(no_content_marked))
        .validate()
        .unwrap();
}

// Static response headers ---------------------------------------------------

// Regression: `build_response` converts a fixed header's name and value with
// `http` and silently dropped one it rejected. Validation now reports it.
#[test]
fn static_response_headers_are_valid_http() {
    async fn ok(_req: Request<Input>) -> Result<Responses<(response::Ok,)>> {
        Ok(Responses::new(()))
    }

    async fn bad_request(
        _req: Request<Input>,
    ) -> Result<Responses<()>, Errors<(response::BadRequest,)>> {
        Ok(Responses::empty())
    }

    let invalid_name = Router::new().with(
        Endpoint::<Input, (response::Ok,)>::get("badHeaderName", "/x")
            .responses((Response::new().header("bad name", "value"),))
            .handle(ok),
    );
    assert_eq!(
        invalid_name.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidHeader
    );

    let invalid_value = Router::new().with(
        Endpoint::<Input, (), (response::BadRequest,)>::get("badHeaderValue", "/x")
            .errors((Response::new().header("x-note", "line\nbreak"),))
            .handle(bad_request),
    );
    assert_eq!(
        invalid_value.validate().unwrap_err().kind(),
        ValidationErrorKind::InvalidHeader
    );

    Router::new()
        .with(
            Endpoint::<Input, (response::Ok,)>::get("goodHeader", "/x")
                .responses((Response::new().header("cache-control", "no-store"),))
                .handle(ok),
        )
        .validate()
        .unwrap();
}

// Representations -------------------------------------------------------------

#[derive(Serialize, Type)]
struct Problem {
    detail: String,
}

/// `application/problem+json`, which `application/json` also matches.
struct ProblemJson;

impl ruse::codec::Codec for ProblemJson {
    const MEDIA_TYPE: ruse::MediaType =
        ruse::MediaType::new("application/problem+json", ruse::Format::Structured);
}

impl<T: Serialize> ruse::codec::Encoder<T> for ProblemJson {
    fn encode(value: T) -> std::result::Result<bytes::Bytes, ruse::BoxError> {
        Ok(serde_json::to_vec(&value)?.into())
    }
}

impl<T: serde::de::DeserializeOwned> ruse::codec::Decoder<T> for ProblemJson {
    fn decode(body: bytes::Bytes) -> std::result::Result<T, String> {
        serde_json::from_slice(&body).map_err(|error| error.to_string())
    }
}

#[test]
fn representations_must_be_distinguishable_by_accept() {
    use ruse::{Accepts, Encoded, Representations, Text, codec, one_of::Two};

    // Two entries with the same media type.
    type Duplicate = Endpoint<Input, response::Ok<Representations<(Json<User>, Problem)>>>;
    // `application/json` first also answers `Accept: application/problem+json`.
    type Shadowed =
        Endpoint<Input, response::Ok<Representations<(Json<User>, Encoded<ProblemJson, Problem>)>>>;
    // The specific one first is fine.
    type Specific =
        Endpoint<Input, response::Ok<Representations<(Encoded<ProblemJson, Problem>, Json<User>)>>>;
    // The same rule covers an `Accepts` response, including an error.
    type AcceptsTwice = Endpoint<
        Input,
        response::Ok,
        response::BadRequest<Accepts<User, (codec::Json, codec::Json)>>,
    >;
    // A content type override would hide which entry was sent.
    type Overridden = Endpoint<Input, response::Ok<Representations<(Json<User>, Text)>>>;

    let duplicate = Router::new().with(Duplicate::get("duplicate", "/x").handle(|_| async {
        Ok(Responses::new(Two::B(Problem {
            detail: String::new(),
        })))
    }));
    assert_eq!(
        duplicate.validate().unwrap_err().kind(),
        ValidationErrorKind::AmbiguousRepresentation
    );

    let shadowed = Router::new().with(Shadowed::get("shadowed", "/x").handle(|_| async {
        Ok(Responses::new(Two::B(Problem {
            detail: String::new(),
        })))
    }));
    assert_eq!(
        shadowed.validate().unwrap_err().kind(),
        ValidationErrorKind::AmbiguousRepresentation
    );

    Router::new()
        .with(Specific::get("specific", "/x").handle(|_| async {
            Ok(Responses::new(Two::A(Problem {
                detail: String::new(),
            })))
        }))
        .validate()
        .unwrap();

    let accepts = Router::new()
        .with(AcceptsTwice::get("accepts", "/x").handle(|_| async { Ok(Responses::new(())) }));
    assert_eq!(
        accepts.validate().unwrap_err().kind(),
        ValidationErrorKind::AmbiguousRepresentation
    );

    let overridden = Router::new().with(
        Overridden::get("overridden", "/x")
            .responses(Response::new().content_type("text/csv"))
            .handle(|_| async { Ok(Responses::new(Two::B(String::new()))) }),
    );
    assert_eq!(
        overridden.validate().unwrap_err().kind(),
        ValidationErrorKind::UnsupportedBody
    );
}

#[test]
fn an_earlier_payload_codec_must_not_shadow_a_later_one() {
    use ruse::{Accepts, Encoded, OneOf};

    #[derive(Deserialize, Type)]
    struct Body {
        detail: String,
    }

    // A `Content-Type: application/problem+json` request would always take
    // the JSON codec.
    type Shadowed = Endpoint<Input<(), (), (), Accepts<Body, (ruse::codec::Json, ProblemJson)>>>;
    type Alternatives =
        Endpoint<Input<(), (), (), OneOf<(Json<Body>, Encoded<ProblemJson, Body>)>>>;
    type Specific = Endpoint<Input<(), (), (), Accepts<Body, (ProblemJson, ruse::codec::Json)>>>;

    let shadowed = Router::new()
        .with(Shadowed::post("shadowed", "/x").handle(|_| async { Ok(Responses::empty()) }));
    assert_eq!(
        shadowed.validate().unwrap_err().kind(),
        ValidationErrorKind::AmbiguousPayload
    );

    let alternatives = Router::new().with(
        Alternatives::post("alternatives", "/x").handle(|_| async { Ok(Responses::empty()) }),
    );
    assert_eq!(
        alternatives.validate().unwrap_err().kind(),
        ValidationErrorKind::AmbiguousPayload
    );

    Router::new()
        .with(Specific::post("specific", "/x").handle(|_| async { Ok(Responses::empty()) }))
        .validate()
        .unwrap();
}

#[cfg(feature = "multipart")]
#[test]
fn file_content_types_name_form_fields() {
    use ruse::{File, Multipart, Payload};

    #[derive(Deserialize, Type)]
    struct Avatar {
        avatar: File,
    }

    #[derive(Deserialize, Type)]
    struct AvatarUrl {
        avatar: String,
    }

    type AvatarApi = Endpoint<Input<(), (), (), Multipart<Avatar>>, (response::NoContent,)>;
    type JsonApi = Endpoint<Input<(), (), (), Json<AvatarUrl>>, (response::NoContent,)>;

    fn router(endpoint: &AvatarApi) -> Router {
        Router::new().with(endpoint.handle(|_req| async { Ok(Responses::new(())) }))
    }

    let unknown_field = router(
        &AvatarApi::put("avatar", "/avatar")
            .payload(Payload::new().file_content_types(&[("photo", &["image/png"])])),
    );
    let error = unknown_field.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationErrorKind::FileContentTypes);
    assert!(error.message().contains("`photo`"), "{error}");

    let not_a_media_type = router(
        &AvatarApi::put("avatar", "/avatar")
            .payload(Payload::new().file_content_types(&[("avatar", &["png"])])),
    );
    assert_eq!(
        not_a_media_type.validate().unwrap_err().kind(),
        ValidationErrorKind::FileContentTypes
    );

    let not_multipart = Router::new().with(
        JsonApi::put("avatar", "/avatar")
            .payload(Payload::new().file_content_types(&[("avatar", &["image/png"])]))
            .handle(|_req| async { Ok(Responses::new(())) }),
    );
    assert_eq!(
        not_multipart.validate().unwrap_err().kind(),
        ValidationErrorKind::FileContentTypes
    );

    router(
        &AvatarApi::put("avatar", "/avatar")
            .payload(Payload::new().file_content_types(&[("avatar", &["image/*", "*/*"])])),
    )
    .validate()
    .unwrap();
}

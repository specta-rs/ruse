//! Router validation.
//!
//! The type system checks everything it can express: handler signatures,
//! declared response and error types, and the shapes of the endpoint's type
//! parameters. The rules here cover what it can't: the relationship between a
//! path pattern and its type, whether a type is a flat struct, the method's
//! compatibility with a payload, and duplicates across the router.

use std::{any::TypeId, collections::HashSet, fmt};

use http::{HeaderName, HeaderValue, StatusCode};
use specta::{
    Types,
    datatype::{DataType, Field, Fields, NamedReferenceType, Primitive, Reference},
};

use crate::{
    DecodeErrorResponse,
    handler::ErasedEndpoint,
    meta::{BodyKind, ResponseMeta, Schema},
    method::Method,
};

/// What kind of validation rule a router broke.
///
/// Returned by [`ValidationError::kind`]. The type system rules out what it
/// can; these are the rules it can't express, checked by
/// [`Router::validate`](crate::Router::validate), which
/// [`ruse_hyper::serve`](https://docs.rs/ruse-hyper),
/// [`ruse_openapi::generate`](https://docs.rs/ruse-openapi) and
/// [`ruse::test::client`](crate::test::client) call before using a router.
///
/// Its [`Display`](std::fmt::Display) impl is a short, fixed description of
/// the rule, such as `duplicate status code`.
///
/// # Examples
///
/// Two declarations with the same status can't be told apart by a client:
///
/// ```
/// use ruse::{Endpoint, Responses, Router, ValidationErrorKind, response, Input};
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct User { id: u32 }
/// # #[derive(serde::Serialize, specta::Type)]
/// # struct Guest { name: String }
///
/// const GET_USER: Endpoint<Input, (response::Ok<User>, response::Ok<Guest>)> =
///     Endpoint::get("getUser", "/me");
///
/// let router = Router::new().with(GET_USER.handle(|_req| async { Ok(Responses::new(User { id: 1 })) }));
/// let error = router.validate().unwrap_err();
/// assert_eq!(error.kind(), ValidationErrorKind::DuplicateStatus);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationErrorKind {
    /// A `:param` and the path type's fields disagree.
    PathParams,
    /// A path, query or headers type isn't a flat struct of string-decodable
    /// fields.
    PartShape,
    /// A bodyless method (`GET`, `HEAD` or `OPTIONS`) declares a payload.
    /// Move the input to the query (`Input<(), Q>`), or use another method.
    PayloadOnBodyless,
    /// An endpoint declares the same status code twice, across its responses
    /// and errors.
    DuplicateStatus,
    /// An endpoint declares the same handed-over value type twice, so a value
    /// can't pick its declaration. Usually this already fails to compile at
    /// [`Responses::new`](crate::Responses::new); wrap one with
    /// [`response::Tagged`](crate::response::Tagged) or give one its own value
    /// type.
    DuplicateBody,
    /// Two endpoints share a method and path.
    DuplicateRoute,
    /// Two endpoints share an identifier.
    DuplicateIdentifier,
    /// A body is declared where it can't be used: a stream as an error or on
    /// `HEAD`, or a WebSocket on anything but a `GET`'s `101` response.
    UnsupportedBody,
    /// Two alternatives of a `OneOf` payload, or two codecs of an
    /// [`Accepts`](crate::Accepts) payload, accept the same content type, so
    /// a request can't pick between them. An earlier `application/json`
    /// also takes every `application/*+json` request, so it shadows a later
    /// `application/problem+json`; list the specific one first.
    AmbiguousPayload,
    /// Two representations of a response body overlap, so an `Accept`
    /// header can't pick between them: two codecs of an
    /// [`Accepts`](crate::Accepts) response or two entries of a
    /// [`Representations`](crate::Representations) response with the same
    /// media type, or an earlier one that matches a later one, such as
    /// `application/json` before `application/problem+json`. List the
    /// specific one first, or drop the duplicate.
    AmbiguousRepresentation,
    /// An `on_decode_error` replacement has the same status as a declared
    /// response or error with a different body value type, so the status would
    /// document two shapes.
    DecodeErrorStatus,
    /// An `on_decode_error` replacement isn't declared in the endpoint's
    /// errors, so a client can't tell what its status and body mean.
    UndeclaredDecodeError,
    /// A prefix doesn't start with `/` or ends with `/`.
    InvalidPrefix,
    /// An endpoint's middleware has no layer. Typed groups and APIs rule
    /// this out at compile time; it's checked in case a router was built
    /// some other way.
    MissingMiddleware,
    /// Two fallbacks apply at the same path prefix.
    DuplicateFallback,
    /// A path pattern doesn't start with `/`, contains `?`, `#`, `{`, `}` or
    /// an empty segment (`//`).
    PathPattern,
    /// A path parameter name appears more than once in the full path.
    DuplicatePathParam,
    /// A path struct field is an `Option` or a list, but a path parameter is
    /// one required segment.
    PathField,
    /// A typed header field name has an upper-case letter, but header names are
    /// matched lowercase.
    HeaderName,
    /// A `204` or `304` response declares a body other than `()` without
    /// being a [`Response::no_content`](crate::Response::no_content)
    /// declaration.
    BodylessStatus,
    /// A response or error declares a fixed header whose name or value isn't
    /// valid HTTP, so serving it would silently drop the header.
    InvalidHeader,
    /// [`Payload::file_content_types`](crate::Payload::file_content_types)
    /// is set on a payload that isn't a multipart form, names a field the
    /// form type doesn't have, or lists something that isn't a media type
    /// such as `image/png`, `image/*` or `*/*`.
    FileContentTypes,
}

impl fmt::Display for ValidationErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PathParams => "path parameters don't match the path type",
            Self::PartShape => "request part type is not a flat struct",
            Self::PayloadOnBodyless => "bodyless method declares a payload",
            Self::DuplicateStatus => "duplicate status code",
            Self::DuplicateBody => "duplicate handed-over value type",
            Self::DuplicateRoute => "duplicate route",
            Self::DuplicateIdentifier => "duplicate identifier",
            Self::UnsupportedBody => "unsupported body",
            Self::AmbiguousPayload => "ambiguous payload",
            Self::AmbiguousRepresentation => "ambiguous response representation",
            Self::DecodeErrorStatus => "decode error response conflicts with a declared response",
            Self::UndeclaredDecodeError => "decode error response is not declared",
            Self::InvalidPrefix => "invalid prefix",
            Self::MissingMiddleware => "missing middleware layer",
            Self::DuplicateFallback => "duplicate fallback",
            Self::PathPattern => "invalid path pattern",
            Self::DuplicatePathParam => "duplicate path parameter",
            Self::PathField => "invalid path field",
            Self::HeaderName => "invalid header name",
            Self::BodylessStatus => "bodyless status declares a body",
            Self::InvalidHeader => "invalid static response header",
            Self::FileContentTypes => "invalid file content types",
        })
    }
}

/// A router definition the type system could not rule out.
///
/// Returned by [`Router::validate`](crate::Router::validate). Its
/// [`Display`](std::fmt::Display) impl is `"{kind}: {message}"`, and the
/// message names the endpoint involved as `METHOD path`. Match on
/// [`kind`](Self::kind) rather than the message, whose wording may change.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Responses, Router, ValidationErrorKind, Input};
/// # #[derive(serde::Deserialize, specta::Type)]
/// # struct UserPath { id: u32 }
///
/// // `:user_id` doesn't match `UserPath`'s `id` field.
/// const DELETE_USER: Endpoint<Input<UserPath>> = Endpoint::delete("deleteUser", "/users/:user_id");
///
/// let router = Router::new().with(DELETE_USER.handle(|_req| async { Ok(Responses::empty()) }));
/// let error = router.validate().unwrap_err();
/// assert_eq!(error.kind(), ValidationErrorKind::PathParams);
/// assert!(error.message().contains("/users/:user_id"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError {
    kind: ValidationErrorKind,
    message: String,
}

impl ValidationError {
    pub(crate) fn new(kind: ValidationErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Which rule was broken.
    pub const fn kind(&self) -> ValidationErrorKind {
        self.kind
    }

    /// A human-readable description, including the endpoint involved.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ValidationError {}

/// The `METHOD path` prefix every error message starts with.
fn route(endpoint: &ErasedEndpoint) -> String {
    format!("`{} {}`", endpoint.method().as_str(), endpoint.path())
}

/// Validates every endpoint and the relationships between them.
pub(crate) fn validate(
    endpoints: &[ErasedEndpoint],
    decode_error: Option<DecodeErrorResponse>,
    fallbacks: &[&str],
    invalid_prefixes: &[&'static str],
) -> Result<(), ValidationError> {
    if let Some(prefix) = invalid_prefixes.first() {
        return Err(invalid_prefix(prefix));
    }
    for (index, prefix) in fallbacks.iter().enumerate() {
        if fallbacks[..index].contains(prefix) {
            let at = if prefix.is_empty() {
                "the root".to_owned()
            } else {
                format!("`{prefix}`")
            };
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateFallback,
                format!("two fallbacks apply at {at}"),
            ));
        }
    }

    for (index, endpoint) in endpoints.iter().enumerate() {
        if let Some(prefix) = endpoint.invalid_prefix() {
            return Err(invalid_prefix(prefix));
        }
        validate_endpoint(endpoint, endpoint.local_decode_error().or(decode_error))?;

        if let Some(name) = endpoint.missing_middleware() {
            return Err(ValidationError::new(
                ValidationErrorKind::MissingMiddleware,
                format!(
                    "{} has no layer for the middleware `{name}`",
                    route(endpoint)
                ),
            ));
        }

        let earlier = &endpoints[..index];
        if earlier
            .iter()
            .any(|other| other.operation_id() == endpoint.operation_id())
        {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateIdentifier,
                format!(
                    "{} and another endpoint both use the identifier `{}`",
                    route(endpoint),
                    endpoint.operation_id()
                ),
            ));
        }
        if earlier.iter().any(|other| {
            other.method() == endpoint.method()
                && normalized_path(other.path()) == normalized_path(endpoint.path())
        }) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateRoute,
                format!("the route {} is declared more than once", route(endpoint)),
            ));
        }
    }
    Ok(())
}

/// The error for a malformed prefix.
fn invalid_prefix(prefix: &str) -> ValidationError {
    ValidationError::new(
        ValidationErrorKind::InvalidPrefix,
        format!(
            "`{prefix}` is not a valid prefix: it must start with `/` and must not end with `/`"
        ),
    )
}

fn validate_endpoint(
    endpoint: &ErasedEndpoint,
    decode_error: Option<DecodeErrorResponse>,
) -> Result<(), ValidationError> {
    validate_path(endpoint)?;
    let input = endpoint.input();

    if let Some(body) = input.query() {
        flat_struct_fields(body, endpoint, "query")?;
    }
    if let Some(body) = input.headers() {
        let fields = flat_struct_fields(body, endpoint, "headers")?;
        validate_header_names(&fields, endpoint, "headers")?;
    }

    if input.payload().is_some() && endpoint.method().is_bodyless() {
        return Err(ValidationError::new(
            ValidationErrorKind::PayloadOnBodyless,
            format!(
                "{} declares a payload, but {} requests cannot have one",
                route(endpoint),
                endpoint.method().as_str()
            ),
        ));
    }

    validate_bodies(endpoint)?;
    validate_alternatives(endpoint)?;
    validate_representations(endpoint)?;
    validate_file_content_types(endpoint)?;
    validate_responses(endpoint)?;
    if let Some(replacement) = decode_error {
        validate_decode_error(endpoint, replacement)?;
    }
    Ok(())
}

/// Checks the path pattern against the path type's fields.
fn validate_path(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    validate_path_pattern(endpoint)?;
    let path_fields = match endpoint.input().path() {
        Some(body) => flat_struct_fields(body, endpoint, "path")?,
        None => Vec::new(),
    };
    for (field, data_type) in &path_fields {
        if !is_path_scalar(data_type) {
            return Err(ValidationError::new(
                ValidationErrorKind::PathField,
                format!(
                    "{}'s path type field `{field}` is an `Option` or a list, but a path parameter is one required segment",
                    route(endpoint)
                ),
            ));
        }
    }
    let mut seen_params: Vec<&str> = Vec::new();
    for param in endpoint.path_params() {
        if seen_params.contains(&param) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicatePathParam,
                format!(
                    "{} names the path parameter `:{param}` more than once",
                    route(endpoint)
                ),
            ));
        }
        seen_params.push(param);
        if !path_fields.iter().any(|(field, _)| field == param) {
            return Err(ValidationError::new(
                ValidationErrorKind::PathParams,
                format!(
                    "{} has the path parameter `:{}` but the path type has no `{}` field",
                    route(endpoint),
                    param,
                    param
                ),
            ));
        }
    }
    for (field, _) in &path_fields {
        if !endpoint.path_params().any(|param| param == field) {
            return Err(ValidationError::new(
                ValidationErrorKind::PathParams,
                format!(
                    "{} has no `:{}` path parameter for the path type's `{}` field",
                    route(endpoint),
                    field,
                    field
                ),
            ));
        }
    }
    Ok(())
}

/// Checks the declared responses' statuses, bodies and typed headers.
fn validate_responses(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    let mut statuses: Vec<StatusCode> = Vec::new();
    let mut bodies: Vec<TypeId> = Vec::new();
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        if matches!(
            meta.status(),
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
        ) && meta.body().value_type() != TypeId::of::<()>()
            && !meta.bodyless
        {
            return Err(ValidationError::new(
                ValidationErrorKind::BodylessStatus,
                format!(
                    "{} declares a body for the bodyless status {}; use `Response::no_content` or a `()` body",
                    route(endpoint),
                    meta.status().as_u16()
                ),
            ));
        }
        if let Some(headers) = meta.headers() {
            let fields = flat_struct_fields(headers, endpoint, "response headers")?;
            validate_header_names(&fields, endpoint, "response headers")?;
        }
        validate_static_headers(meta, endpoint)?;

        if statuses.contains(&meta.status()) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateStatus,
                format!(
                    "{} declares the status {} more than once",
                    route(endpoint),
                    meta.status().as_u16()
                ),
            ));
        }
        statuses.push(meta.status());

        if bodies.contains(&meta.handed_over) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateBody,
                format!(
                    "{} declares the same handed-over value type more than once",
                    route(endpoint)
                ),
            ));
        }
        bodies.push(meta.handed_over);
    }
    Ok(())
}

/// Checks that a decode error replacement is declared, and doesn't collide
/// with a declaration.
///
/// The replacement is a response the server can send, so a client has to be
/// able to recognise it: the endpoint's `Err` declarations must include one
/// with the replacement's status and body value type. It is then an ordinary
/// declared error for both clients.
fn validate_decode_error(
    endpoint: &ErasedEndpoint,
    replacement: DecodeErrorResponse,
) -> Result<(), ValidationError> {
    let replacement_status = replacement.status();
    let replacement_body = replacement.body().value_type();
    let conflicting = endpoint
        .responses()
        .iter()
        .chain(endpoint.errors())
        .find(|meta| {
            meta.status() == replacement_status && meta.body().value_type() != replacement_body
        });
    if let Some(declared) = conflicting {
        return Err(ValidationError::new(
            ValidationErrorKind::DecodeErrorStatus,
            format!(
                "{} replaces the decode error with status {}, but also declares that status for a different body value type",
                route(endpoint),
                declared.status().as_u16()
            ),
        ));
    }
    if endpoint.errors().iter().any(|meta| {
        meta.status() == replacement_status && meta.body().value_type() == replacement_body
    }) {
        return Ok(());
    }
    Err(ValidationError::new(
        ValidationErrorKind::UndeclaredDecodeError,
        format!(
            "{} replaces the decode error with status {}, but its `Err` declarations have no response with that status and body value type",
            route(endpoint),
            replacement_status.as_u16()
        ),
    ))
}

/// Checks where streaming bodies and `WebSocket`s are declared.
///
/// Like Effect's `HttpApi`, streams are success responses only: an error is
/// a single value. `HEAD` responses have no body to stream, and a WebSocket
/// is a `GET` upgraded with `101`, the only use of that status.
fn validate_bodies(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    let unsupported = |message: String| {
        Err(ValidationError::new(
            ValidationErrorKind::UnsupportedBody,
            format!("{} {message}", route(endpoint)),
        ))
    };
    for meta in endpoint.errors() {
        if meta.body().kind().is_streaming() {
            return unsupported(format!(
                "declares a streaming error body for status {}; errors must be single values",
                meta.status().as_u16()
            ));
        }
    }
    for meta in endpoint.responses() {
        let kind = meta.body().kind();
        let websocket = matches!(kind, BodyKind::WebSocket { .. });
        if websocket && endpoint.method() != Method::Get {
            return unsupported("declares a WebSocket, which needs a GET endpoint".into());
        }
        if websocket != (meta.status() == StatusCode::SWITCHING_PROTOCOLS) {
            return unsupported(
                "must declare a WebSocket as `response::SwitchingProtocols`, and nothing else with status 101"
                    .into(),
            );
        }
        if kind.is_streaming() && endpoint.method() == Method::Head {
            return unsupported(
                "declares a streaming response, which a HEAD response can't carry".into(),
            );
        }
    }
    Ok(())
}

/// Checks that a payload's codecs, and a `OneOf` payload's alternatives,
/// accept different content types.
///
/// A request picks the first media type that matches its `Content-Type`, so
/// a media type is unreachable when an earlier one already matches it.
fn validate_alternatives(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    let Some(payload) = endpoint.input().payload() else {
        return Ok(());
    };
    let media: Vec<&str> = payload
        .bodies()
        .flat_map(|body| body.media().map(crate::meta::MediaType::content_type))
        .collect();
    if let Some((earlier, later)) = shadowed(&media) {
        return Err(ValidationError::new(
            ValidationErrorKind::AmbiguousPayload,
            format!(
                "{} accepts `{later}` in more than one place: `{earlier}` already matches it",
                route(endpoint)
            ),
        ));
    }
    Ok(())
}

/// Checks that each response body's media types can be told apart by an
/// `Accept` header, and that a `Representations` body keeps its own content
/// types.
fn validate_representations(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        let body = meta.body();
        let representations = body.representations().next().is_some();
        if representations && body.is_overridden() {
            return Err(ValidationError::new(
                ValidationErrorKind::UnsupportedBody,
                format!(
                    "{} sets a content type on the {} `Representations` response, which would hide which representation was sent",
                    route(endpoint),
                    meta.status().as_u16()
                ),
            ));
        }
        if body.is_overridden() {
            continue;
        }
        let media: Vec<&str> = body
            .codec_media()
            .map(crate::meta::MediaType::content_type)
            .collect();
        if let Some((earlier, later)) = shadowed(&media) {
            return Err(ValidationError::new(
                ValidationErrorKind::AmbiguousRepresentation,
                format!(
                    "{}'s {} response can't be sent as both `{earlier}` and `{later}`: `Accept: {later}` already matches `{earlier}`",
                    route(endpoint),
                    meta.status().as_u16()
                ),
            ));
        }
    }
    Ok(())
}

/// The first media type that an earlier one in `media` already matches, and
/// that earlier one.
fn shadowed<'a>(media: &[&'a str]) -> Option<(&'a str, &'a str)> {
    media.iter().enumerate().find_map(|(index, later)| {
        media[..index]
            .iter()
            .find(|earlier| crate::codec::media_matches(earlier, later))
            .map(|earlier| (*earlier, *later))
    })
}

/// Checks that the allowed file content types name fields of a multipart
/// form, and that each is a media type a part's `Content-Type` can match.
fn validate_file_content_types(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    let Some(payload) = endpoint.input().payload() else {
        return Ok(());
    };
    let file_types = payload.file_content_types();
    if file_types.is_empty() {
        return Ok(());
    }
    let error = |message: String| {
        ValidationError::new(
            ValidationErrorKind::FileContentTypes,
            format!("{} {message}", route(endpoint)),
        )
    };
    let body = payload.body();
    let (true, Some(schema)) = (
        matches!(body.kind(), BodyKind::Multipart { .. }),
        body.schema(),
    ) else {
        return Err(error(
            "restricts file content types, but its payload isn't a multipart form".to_owned(),
        ));
    };
    let mut types = Types::default();
    let data_type = schema.data_type(&mut types);
    let fields = types
        .format(&specta_serde::Format)
        .ok()
        .and_then(|types| struct_fields(&data_type, &types))
        .unwrap_or_default();
    for (field, allowed) in file_types {
        if !fields.iter().any(|(name, _)| name == field) {
            return Err(error(format!(
                "restricts the content types of `{field}`, which isn't a field of its form"
            )));
        }
        if allowed.is_empty() {
            return Err(error(format!(
                "allows no content types for `{field}`; list at least one, or `*/*`"
            )));
        }
        for media in *allowed {
            if !is_media_range(media) {
                return Err(error(format!(
                    "allows `{media}` for `{field}`, which isn't a media type like `image/png` or `image/*`"
                )));
            }
        }
    }
    Ok(())
}

/// Whether `value` is `type/subtype`, `type/*` or `*/*`, without parameters.
fn is_media_range(value: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&byte))
    };
    match value.split_once('/') {
        Some(("*", "*")) => true,
        Some((kind, "*")) => token(kind),
        Some((kind, subtype)) => token(kind) && token(subtype),
        None => false,
    }
}

/// The fields of a flat struct, checking that every field decodes from a
/// string. Each entry is the field's serde name and its resolved type.
fn flat_struct_fields(
    body: Schema,
    endpoint: &ErasedEndpoint,
    part: &str,
) -> Result<Vec<(String, DataType)>, ValidationError> {
    let mut types = Types::default();
    let data_type = body.data_type(&mut types);
    // Serde renames only reach the field names once the attributes have been
    // applied, so the path/query/header names are checked in their wire form.
    let types = types.format(&specta_serde::Format).map_err(|error| {
        ValidationError::new(
            ValidationErrorKind::PartShape,
            format!(
                "{}'s {part} type has serde attributes that cannot be applied: {error}",
                route(endpoint)
            ),
        )
    })?;
    let fields = struct_fields(&data_type, &types).ok_or_else(|| {
        ValidationError::new(
            ValidationErrorKind::PartShape,
            format!("{}'s {part} type must be a flat struct", route(endpoint)),
        )
    })?;

    let mut decoded = Vec::with_capacity(fields.len());
    for (name, field) in fields {
        let Some(field_type) = field.ty else {
            return Err(ValidationError::new(
                ValidationErrorKind::PartShape,
                format!(
                    "{}'s {part} type has a skipped `{name}` field",
                    route(endpoint)
                ),
            ));
        };
        let field_type = resolve(field_type, &types);
        if !is_string_decodable(&field_type, &types) {
            return Err(ValidationError::new(
                ValidationErrorKind::PartShape,
                format!(
                    "{}'s {part} type field `{name}` is not a string-decodable value",
                    route(endpoint)
                ),
            ));
        }
        decoded.push((name, field_type));
    }
    Ok(decoded)
}

/// The names of a flat struct's list fields, in serde's wire form.
///
/// The pairs deserializer uses this so a list field with no key decodes as an
/// empty list rather than a missing field: an empty `Vec` is sent as no key.
/// A variable-length list is the only kind filled in. A field with a
/// `#[serde(default)]` keeps its default (specta marks it optional), and an
/// `Option<Vec<T>>` isn't a list, so it stays `None`.
///
/// A type that isn't a flat struct has no list fields.
pub(crate) fn list_fields(schema: Schema) -> Vec<String> {
    let mut types = Types::default();
    let data_type = schema.data_type(&mut types);
    let Ok(types) = types.format(&specta_serde::Format) else {
        return Vec::new();
    };
    struct_fields(&data_type, &types).map_or_else(Vec::new, |fields| {
        fields
            .into_iter()
            .filter(|(_, field)| !field.optional)
            .filter(|(_, field)| {
                field.ty.as_ref().is_some_and(|field_type| {
                    matches!(
                        resolve(field_type.clone(), &types),
                        DataType::List(list) if list.length.is_none()
                    )
                })
            })
            .map(|(name, _)| name)
            .collect()
    })
}

/// Whether a field value can be decoded from the single string serde's
/// untagged-enum `Content` deserializer sees.
///
/// `specta_serde` rewrites an enum's unit variants into a single unnamed field
/// wrapping a generated string literal so the exported shape keeps serde's
/// renaming. Unwrap those when checking whether an enum or an untagged
/// variant's payload is a string value.
fn is_content_string_decodable(
    data_type: &DataType,
    types: &Types,
    visited: &mut HashSet<Reference>,
) -> bool {
    match data_type {
        DataType::Reference(reference) => {
            if !visited.insert(reference.clone()) {
                return false;
            }
            let decodable = match reference {
                Reference::Named(reference) => match &reference.inner {
                    NamedReferenceType::Inline { dt, .. } => {
                        is_content_string_decodable(dt, types, visited)
                    }
                    _ => types
                        .get(reference)
                        .and_then(|named| named.ty.as_ref())
                        .is_some_and(|data_type| {
                            is_content_string_decodable(data_type, types, visited)
                        }),
                },
                Reference::Opaque(_) => false,
            };
            visited.remove(reference);
            decodable
        }
        DataType::Primitive(Primitive::str | Primitive::char) => true,
        DataType::Nullable(inner) => is_content_string_decodable(inner, types, visited),
        DataType::Struct(data) => match &data.fields {
            Fields::Unnamed(fields) if fields.fields.len() == 1 => fields
                .fields
                .first()
                .and_then(|field| field.ty.as_ref())
                .is_some_and(|ty| is_content_string_decodable(ty, types, visited)),
            _ => false,
        },
        DataType::Enum(data) => {
            let rewritten = data
                .attributes
                .contains_key("specta_serde:enum_repr_rewritten");
            data.variants
                .iter()
                .all(|(_, variant)| match &variant.fields {
                    Fields::Unit => true,
                    Fields::Unnamed(fields)
                        if rewritten
                            && fields.fields.len() == 1
                            && !variant
                                .attributes
                                .contains_key("specta_serde:hidden_external_payload") =>
                    {
                        fields
                            .fields
                            .first()
                            .and_then(|field| field.ty.as_ref())
                            .is_some_and(|ty| is_content_string_decodable(ty, types, visited))
                    }
                    Fields::Named(_) | Fields::Unnamed(_) => false,
                })
        }
        _ => false,
    }
}

/// Follows named references to the type they describe.
///
/// `specta` wraps standard types such as `Option<T>` and `Vec<T>` in an
/// inline named reference, so the `Nullable` or `List` is one level in.
fn resolve(mut data_type: DataType, types: &Types) -> DataType {
    loop {
        let DataType::Reference(Reference::Named(reference)) = data_type else {
            return data_type;
        };
        let Some(inner) = (match &reference.inner {
            NamedReferenceType::Inline { dt, .. } => Some((**dt).clone()),
            _ => types.get(&reference).and_then(|named| named.ty.clone()),
        }) else {
            return DataType::Reference(Reference::Named(reference));
        };
        data_type = inner;
    }
}

/// Whether a path field is one required segment.
///
/// A path parameter is neither optional nor a list, so validation rejects an
/// `Option` and a list field before a request could fail to decode it.
fn is_path_scalar(data_type: &DataType) -> bool {
    !matches!(data_type, DataType::Nullable(_) | DataType::List(_))
}

/// Checks that a response's fixed headers are valid HTTP.
///
/// `build_response` converts the name and value with `http`, which rejects an
/// invalid one and drops the header. The same conversion here turns that
/// silent loss into a validation error.
fn validate_static_headers(
    meta: &ResponseMeta,
    endpoint: &ErasedEndpoint,
) -> Result<(), ValidationError> {
    for (name, value) in meta.static_headers() {
        if HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(ValidationError::new(
                ValidationErrorKind::InvalidHeader,
                format!(
                    "{} declares the fixed response header name `{name}`, which is not a valid header name",
                    route(endpoint)
                ),
            ));
        }
        if HeaderValue::from_str(value).is_err() {
            return Err(ValidationError::new(
                ValidationErrorKind::InvalidHeader,
                format!(
                    "{} declares the fixed response header `{name}` with a value that is not valid HTTP",
                    route(endpoint)
                ),
            ));
        }
    }
    Ok(())
}

/// Checks that typed header names are lowercase, as `http` matches them.
fn validate_header_names(
    fields: &[(String, DataType)],
    endpoint: &ErasedEndpoint,
    part: &str,
) -> Result<(), ValidationError> {
    for (name, _) in fields {
        if name.chars().any(|character| character.is_ascii_uppercase()) {
            return Err(ValidationError::new(
                ValidationErrorKind::HeaderName,
                format!(
                    "{}'s {part} type field `{name}` has an upper-case letter; header names are matched lowercase",
                    route(endpoint)
                ),
            ));
        }
    }
    Ok(())
}

/// Checks the shape of an endpoint's full path pattern.
///
/// A pattern starts with `/`, and it can't contain a query, a fragment, an
/// OpenAPI-style `{param}` or an empty segment: a parameter is one non-empty
/// `:name` segment.
fn validate_path_pattern(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    let path = endpoint.path();
    let invalid = |reason: &str| {
        Err(ValidationError::new(
            ValidationErrorKind::PathPattern,
            format!("{} {reason}", route(endpoint)),
        ))
    };
    if !path.starts_with('/') {
        return invalid("must start with `/`");
    }
    if let Some(character) = path
        .chars()
        .find(|character| matches!(character, '?' | '#' | '{' | '}'))
    {
        return invalid(&format!("must not contain `{character}`"));
    }
    if path != "/" && path[1..].split('/').any(str::is_empty) {
        return invalid("must not contain an empty segment (`//`)");
    }
    Ok(())
}

/// A path with every `:name` segment replaced by a wildcard.
///
/// Two routes with the same method and the same normalised path match exactly
/// the same requests, so the second is unreachable.
fn normalized_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with(':') {
                ":"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn struct_fields(data_type: &DataType, types: &Types) -> Option<Vec<(String, Field)>> {
    match data_type {
        DataType::Struct(data) => match &data.fields {
            Fields::Named(named) => Some(
                named
                    .fields
                    .iter()
                    .map(|(name, field)| (name.to_string(), field.clone()))
                    .collect(),
            ),
            Fields::Unit | Fields::Unnamed(_) => None,
        },
        DataType::Reference(Reference::Named(reference)) => match &reference.inner {
            NamedReferenceType::Inline { dt, .. } => struct_fields(dt, types),
            _ => types
                .get(reference)
                .and_then(|named| named.ty.as_ref())
                .and_then(|data_type| struct_fields(data_type, types)),
        },
        _ => None,
    }
}

fn is_string_decodable(data_type: &DataType, types: &Types) -> bool {
    is_string_decodable_inner(data_type, types, &mut HashSet::new())
}

fn is_string_decodable_inner(
    data_type: &DataType,
    types: &Types,
    visited: &mut HashSet<Reference>,
) -> bool {
    match data_type {
        DataType::Primitive(_) => true,
        DataType::Nullable(inner) => is_string_decodable_inner(inner, types, visited),
        DataType::List(list) => is_string_decodable_inner(&list.ty, types, visited),
        DataType::Enum(_) => is_content_string_decodable(data_type, types, visited),
        DataType::Reference(reference) => {
            if !visited.insert(reference.clone()) {
                return false;
            }
            let decodable = match reference {
                Reference::Named(reference) => match &reference.inner {
                    NamedReferenceType::Inline { dt, .. } => {
                        is_string_decodable_inner(dt, types, visited)
                    }
                    _ => types
                        .get(reference)
                        .and_then(|named| named.ty.as_ref())
                        .is_some_and(|data_type| {
                            is_string_decodable_inner(data_type, types, visited)
                        }),
                },
                Reference::Opaque(_) => false,
            };
            visited.remove(reference);
            decodable
        }
        _ => false,
    }
}

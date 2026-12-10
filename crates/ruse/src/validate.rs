//! Router validation.
//!
//! The type system checks everything it can express: handler signatures,
//! declared response and error types, and the shapes of the endpoint's type
//! parameters. The rules here cover what it can't: the relationship between a
//! path pattern and its type, whether a type is a flat struct, the method's
//! compatibility with a payload, and duplicates across the router.

use std::{any::TypeId, fmt};

use http::StatusCode;
use specta::{
    Types,
    datatype::{DataType, Field, Fields, NamedReferenceType, Reference},
};

use crate::{body::BodyMeta, handler::ErasedEndpoint};

/// What kind of validation rule a router broke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationErrorKind {
    /// A `:param` and the path type's fields disagree.
    PathParams,
    /// A path, query or headers type isn't a flat struct of string-decodable
    /// fields.
    PartShape,
    /// A bodyless method declares a payload.
    PayloadOnBodyless,
    /// An endpoint declares the same status code twice.
    DuplicateStatus,
    /// An endpoint declares the same body type twice.
    DuplicateBody,
    /// Two endpoints share a method and path.
    DuplicateRoute,
    /// Two endpoints share an identifier.
    DuplicateIdentifier,
}

impl fmt::Display for ValidationErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PathParams => "path parameters don't match the path type",
            Self::PartShape => "request part type is not a flat struct",
            Self::PayloadOnBodyless => "bodyless method declares a payload",
            Self::DuplicateStatus => "duplicate status code",
            Self::DuplicateBody => "duplicate body type",
            Self::DuplicateRoute => "duplicate route",
            Self::DuplicateIdentifier => "duplicate identifier",
        })
    }
}

/// A router definition the type system could not rule out.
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

/// Validates every endpoint and the relationships between them.
pub(crate) fn validate(endpoints: &[ErasedEndpoint]) -> Result<(), ValidationError> {
    for (index, endpoint) in endpoints.iter().enumerate() {
        validate_endpoint(endpoint)?;

        let earlier = &endpoints[..index];
        if earlier.iter().any(|other| other.id() == endpoint.id()) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateIdentifier,
                format!(
                    "`{} {}` and another endpoint both use the identifier `{}`",
                    endpoint.method().as_str(),
                    endpoint.path(),
                    endpoint.id()
                ),
            ));
        }
        if earlier
            .iter()
            .any(|other| other.method() == endpoint.method() && other.path() == endpoint.path())
        {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateRoute,
                format!(
                    "the route `{} {}` is declared more than once",
                    endpoint.method().as_str(),
                    endpoint.path()
                ),
            ));
        }
    }
    Ok(())
}

fn validate_endpoint(endpoint: &ErasedEndpoint) -> Result<(), ValidationError> {
    let input = endpoint.input();

    let path_fields = match input.path().body() {
        Some(body) => flat_struct_fields(body, endpoint, "path")?,
        None => Vec::new(),
    };
    let path_params = path_params(endpoint.path());
    for param in &path_params {
        if !path_fields.contains(param) {
            return Err(ValidationError::new(
                ValidationErrorKind::PathParams,
                format!(
                    "`{} {}` has the path parameter `:{}` but the path type has no `{}` field",
                    endpoint.method().as_str(),
                    endpoint.path(),
                    param,
                    param
                ),
            ));
        }
    }
    for field in &path_fields {
        if !path_params.contains(field) {
            return Err(ValidationError::new(
                ValidationErrorKind::PathParams,
                format!(
                    "`{} {}` has no `:{}` path parameter for the path type's `{}` field",
                    endpoint.method().as_str(),
                    endpoint.path(),
                    field,
                    field
                ),
            ));
        }
    }

    if let Some(body) = input.query().body() {
        flat_struct_fields(body, endpoint, "query")?;
    }
    if let Some(body) = input.headers().body() {
        flat_struct_fields(body, endpoint, "headers")?;
    }

    if input.payload().body().is_some() && endpoint.method().is_bodyless() {
        return Err(ValidationError::new(
            ValidationErrorKind::PayloadOnBodyless,
            format!(
                "`{} {}` declares a payload, but {} requests cannot have one",
                endpoint.method().as_str(),
                endpoint.path(),
                endpoint.method().as_str()
            ),
        ));
    }

    let mut statuses: Vec<StatusCode> = Vec::new();
    let mut bodies: Vec<TypeId> = Vec::new();
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        if statuses.contains(&meta.status()) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateStatus,
                format!(
                    "`{} {}` declares the status {} more than once",
                    endpoint.method().as_str(),
                    endpoint.path(),
                    meta.status().as_u16()
                ),
            ));
        }
        statuses.push(meta.status());

        if bodies.contains(&meta.body().type_id()) {
            return Err(ValidationError::new(
                ValidationErrorKind::DuplicateBody,
                format!(
                    "`{} {}` declares the same body type more than once",
                    endpoint.method().as_str(),
                    endpoint.path()
                ),
            ));
        }
        bodies.push(meta.body().type_id());
    }

    Ok(())
}

/// The `:name` parameters of a route pattern.
fn path_params(path: &str) -> Vec<String> {
    path.trim_start_matches('/')
        .split('/')
        .filter_map(|segment| segment.strip_prefix(':'))
        .map(str::to_owned)
        .collect()
}

/// The field names of a flat struct, checking that every field decodes from a
/// string.
fn flat_struct_fields(
    body: BodyMeta,
    endpoint: &ErasedEndpoint,
    part: &str,
) -> Result<Vec<String>, ValidationError> {
    let mut types = Types::default();
    let data_type = body.data_type(&mut types);
    // Serde renames only reach the field names once the attributes have been
    // applied, so the path/query/header names are checked in their wire form.
    let types = types.format(&specta_serde::Format).map_err(|error| {
        ValidationError::new(
            ValidationErrorKind::PartShape,
            format!(
                "`{} {}`'s {part} type has serde attributes that cannot be applied: {error}",
                endpoint.method().as_str(),
                endpoint.path()
            ),
        )
    })?;
    let fields = struct_fields(&data_type, &types).ok_or_else(|| {
        ValidationError::new(
            ValidationErrorKind::PartShape,
            format!(
                "`{} {}`'s {part} type must be a flat struct",
                endpoint.method().as_str(),
                endpoint.path()
            ),
        )
    })?;

    let mut names = Vec::with_capacity(fields.len());
    for (name, field) in fields {
        let Some(field_type) = field.ty else {
            return Err(ValidationError::new(
                ValidationErrorKind::PartShape,
                format!(
                    "`{} {}`'s {part} type has a skipped `{name}` field",
                    endpoint.method().as_str(),
                    endpoint.path()
                ),
            ));
        };
        if !is_string_decodable(&field_type, &types) {
            return Err(ValidationError::new(
                ValidationErrorKind::PartShape,
                format!(
                    "`{} {}`'s {part} type field `{name}` is not a string-decodable value",
                    endpoint.method().as_str(),
                    endpoint.path()
                ),
            ));
        }
        names.push(name);
    }
    Ok(names)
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
    match data_type {
        DataType::Primitive(_) => true,
        DataType::Nullable(inner) => is_string_decodable(inner, types),
        DataType::List(list) => is_string_decodable(&list.ty, types),
        DataType::Enum(data) => data
            .variants
            .iter()
            .all(|(_, variant)| matches!(variant.fields, Fields::Unit)),
        DataType::Reference(Reference::Named(reference)) => match &reference.inner {
            NamedReferenceType::Inline { dt, .. } => is_string_decodable(dt, types),
            _ => types
                .get(reference)
                .and_then(|named| named.ty.as_ref())
                .is_some_and(|data_type| is_string_decodable(data_type, types)),
        },
        _ => false,
    }
}

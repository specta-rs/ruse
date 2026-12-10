//! Turning a router into an `OpenAPI` document.

use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
};

use ruse::{
    Annotation, Annotations, ErasedEndpoint, Method, PartMeta, ResponseMeta, Router, StatusCode,
};
use serde_json::{Map, Value, json};
use specta::Types;
use specta_jsonschema::{JsonSchema, SchemaVersion};

use crate::{
    Error, Spec,
    annotations::keys,
    schema::{self, REF_PREFIX},
};

/// The component every `400` response points at.
const DECODE_ERROR_COMPONENT: &str = "DecodeError";

/// The document-level metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    title: String,
    version: String,
}

impl Info {
    /// Creates the `info` object of the document.
    pub fn new(title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            version: version.into(),
        }
    }

    /// The API's title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The API's version.
    pub fn version(&self) -> &str {
        &self.version
    }
}

/// Validates `router` and documents it as `OpenAPI` 3.1.
///
/// Every status, header, content type and schema comes from the endpoint
/// definitions, so the document cannot drift from what the router serves.
///
/// Endpoints annotated [`OpenAPI::Exclude(true)`](crate::OpenAPI) are left out, but
/// are still validated and routed.
///
/// # Errors
///
/// Fails if the router is invalid, if two types want the same component name,
/// or if a type cannot be represented as JSON Schema.
pub fn generate(router: &Router, info: Info) -> Result<Spec, Error> {
    let Info { title, version } = info;
    router.validate()?;

    let mut types = Types::default();
    for endpoint in router.endpoints() {
        register_types(endpoint, &mut types);
    }

    // Serde renames (`#[serde(rename)]`, `rename_all`, `skip`, ...) only reach
    // the schema once they have been applied to the type graph.
    let types = types.format(&specta_serde::Format).map_err(Error::Format)?;
    check_duplicate_names(&types)?;

    let definitions = definitions(&types)?;
    let components = components(definitions)?;

    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for endpoint in router.endpoints() {
        if is_excluded(endpoint) {
            continue;
        }
        let operation = operation(endpoint, &types)?;
        paths
            .entry(openapi_path(endpoint.path()))
            .or_default()
            .insert(method_key(endpoint.method()), operation);
    }

    let schemas = prune_components(components, &paths);

    Ok(Spec::new(json!({
        "openapi": "3.1.0",
        "info": {
            "title": title,
            "version": version,
        },
        "paths": paths,
        "components": {"schemas": schemas},
    })))
}

/// Registers every type the endpoint mentions in `types`.
fn register_types(endpoint: &ErasedEndpoint, types: &mut Types) {
    let input = endpoint.input();
    for part in [
        input.path(),
        input.query(),
        input.headers(),
        input.payload(),
    ] {
        if let Some(body) = part.body() {
            body.register(types);
        }
    }
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        meta.body().register(types);
        if let Some(headers) = meta.headers().body() {
            headers.register(types);
        }
    }
}

/// Rejects two different types with the same name.
fn check_duplicate_names(types: &Types) -> Result<(), Error> {
    let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
    for declaration in types.iter_sorted() {
        // Inlined declarations never become components.
        if declaration.ty.is_none() {
            continue;
        }
        if let Some(first) =
            seen.insert(declaration.name.as_ref(), declaration.module_path.as_ref())
            && first != declaration.module_path.as_ref()
        {
            return Err(Error::DuplicateSchemaName {
                name: declaration.name.to_string(),
                first: first.to_owned(),
                second: declaration.module_path.to_string(),
            });
        }
    }
    Ok(())
}

/// The `$defs` of the exported JSON Schema graph.
fn definitions(types: &Types) -> Result<Map<String, Value>, Error> {
    let document = JsonSchema::default()
        .schema_version(SchemaVersion::Draft202012)
        .number_formats(true)
        .export_value(types, schema::AsIs)
        .map_err(Error::Schema)?;

    Ok(document
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

/// Builds `components.schemas` from the exported definitions.
fn components(definitions: Map<String, Value>) -> Result<Map<String, Value>, Error> {
    let mut renames = BTreeMap::new();
    let mut claimed: BTreeMap<String, String> = BTreeMap::new();
    for key in definitions.keys() {
        let name = schema::component_name(key);
        if let Some(first) = claimed.insert(name.clone(), key.clone()) {
            return Err(Error::DuplicateSchemaName {
                name,
                first,
                second: key.clone(),
            });
        }
        renames.insert(key.clone(), name);
    }

    let mut components = Map::new();
    for (key, definition) in definitions {
        let name = renames
            .get(&key)
            .cloned()
            .unwrap_or_else(|| schema::component_name(&key));
        components.insert(name, rewrite_refs(definition, &renames));
    }

    if components.contains_key(DECODE_ERROR_COMPONENT) {
        return Err(Error::DuplicateSchemaName {
            name: DECODE_ERROR_COMPONENT.into(),
            first: "ruse::DecodeError".into(),
            second: "a type in the router".into(),
        });
    }
    components.insert(DECODE_ERROR_COMPONENT.into(), decode_error_schema());
    Ok(components)
}

/// Points the graph's `#/$defs/..` refs at `components.schemas`.
fn rewrite_refs(value: Value, renames: &BTreeMap<String, String>) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let rewritten = rewrite_ref(&key, &value, renames);
                    (key, rewritten)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|value| rewrite_refs(value, renames))
                .collect(),
        ),
        other => other,
    }
}

fn rewrite_ref(key: &str, value: &Value, renames: &BTreeMap<String, String>) -> Value {
    if key == "$ref"
        && let Value::String(reference) = value
        && let Some(token) = reference.strip_prefix("#/$defs/")
        && let Some(name) = renames.get(&schema::decode_ref_token(token))
    {
        return Value::String(format!("{REF_PREFIX}{name}"));
    }
    rewrite_refs(value.clone(), renames)
}

fn decode_error_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "message": {"type": "string"},
            "location": {
                "type": "string",
                "enum": ["path", "query", "headers", "body"],
            },
        },
        "required": ["message", "location"],
        "additionalProperties": false,
    })
}

fn is_excluded(endpoint: &ErasedEndpoint) -> bool {
    endpoint
        .annotations()
        .get::<keys::Exclude>()
        .and_then(Annotation::as_bool)
        .unwrap_or(false)
}

fn description(annotations: &Annotations) -> Option<&'static str> {
    annotations
        .get::<keys::Description>()
        .and_then(Annotation::as_str)
}

fn operation(endpoint: &ErasedEndpoint, types: &Types) -> Result<Value, Error> {
    let annotations = endpoint.annotations();
    let mut operation = Map::new();
    operation.insert(
        "operationId".into(),
        Value::String(endpoint.id().to_owned()),
    );

    if let Some(summary) = annotations
        .get::<keys::Summary>()
        .and_then(Annotation::as_str)
    {
        operation.insert("summary".into(), Value::String(summary.into()));
    }
    if let Some(description) = description(&annotations) {
        operation.insert("description".into(), Value::String(description.into()));
    }
    if let Some(deprecated) = annotations
        .get::<keys::Deprecated>()
        .and_then(Annotation::as_bool)
    {
        operation.insert("deprecated".into(), Value::Bool(deprecated));
    }
    if let Some(tags) = annotations
        .get::<keys::Tags>()
        .and_then(Annotation::as_strs)
    {
        operation.insert(
            "tags".into(),
            Value::Array(
                tags.iter()
                    .map(|tag| Value::String((*tag).into()))
                    .collect(),
            ),
        );
    }

    let parameters = parameters(endpoint, types)?;
    if !parameters.is_empty() {
        operation.insert("parameters".into(), Value::Array(parameters));
    }

    let payload = endpoint.input().payload();
    if payload.body().is_some() {
        operation.insert("requestBody".into(), request_body(&payload, types)?);
    }

    operation.insert("responses".into(), responses(endpoint, types)?);
    Ok(Value::Object(operation))
}

fn parameters(endpoint: &ErasedEndpoint, types: &Types) -> Result<Vec<Value>, Error> {
    let input = endpoint.input();
    let mut parameters = Vec::new();

    if let Some(body) = input.path().body() {
        let fields = schema::struct_fields(&schema::data_type_of(body), types)?;
        for name in path_params(endpoint.path()) {
            let Some(field) = fields
                .iter()
                .find(|(field, _)| *field == name)
                .map(|(_, field)| field)
            else {
                continue;
            };
            parameters.push(parameter(&name, "path", field, true, types)?);
        }
    }

    if let Some(body) = input.query().body() {
        for (name, field) in schema::struct_fields(&schema::data_type_of(body), types)? {
            let required = !schema::is_optional(&field);
            let mut parameter = parameter(&name, "query", &field, required, types)?;
            if field
                .ty
                .as_ref()
                .is_some_and(|dt| schema::is_list(schema::strip_nullable(dt), types))
            {
                // A repeated key, the way serde and the runtime decode it.
                parameter["style"] = Value::String("form".into());
                parameter["explode"] = Value::Bool(true);
            }
            parameters.push(parameter);
        }
    }

    if let Some(body) = input.headers().body() {
        for (name, field) in schema::struct_fields(&schema::data_type_of(body), types)? {
            let required = !schema::is_optional(&field);
            parameters.push(parameter(
                &name.to_ascii_lowercase(),
                "header",
                &field,
                required,
                types,
            )?);
        }
    }

    Ok(parameters)
}

fn parameter(
    name: &str,
    location: &str,
    field: &specta::datatype::Field,
    required: bool,
    types: &Types,
) -> Result<Value, Error> {
    let Some(dt) = field.ty.as_ref() else {
        return Err(Error::UnsupportedType {
            message: format!("the {location} parameter `{name}` is skipped"),
        });
    };

    let mut parameter = Map::new();
    parameter.insert("name".into(), Value::String(name.into()));
    parameter.insert("in".into(), Value::String(location.into()));
    parameter.insert("required".into(), Value::Bool(required));
    if !field.docs.is_empty() {
        parameter.insert("description".into(), Value::String(field.docs.to_string()));
    }
    parameter.insert(
        "schema".into(),
        schema::schema_for(schema::strip_nullable(dt), types)?,
    );
    Ok(Value::Object(parameter))
}

fn request_body(part: &PartMeta, types: &Types) -> Result<Value, Error> {
    let Some(body) = part.body() else {
        return Err(Error::UnsupportedType {
            message: "a payload is missing its type".into(),
        });
    };

    let mut request_body = Map::new();
    request_body.insert("required".into(), Value::Bool(true));
    if let Some(description) = description(&part.annotations()) {
        request_body.insert("description".into(), Value::String(description.into()));
    }
    request_body.insert(
        "content".into(),
        json!({"application/json": {"schema": schema::schema_for(&schema::data_type_of(body), types)?}}),
    );
    Ok(Value::Object(request_body))
}

fn responses(endpoint: &ErasedEndpoint, types: &Types) -> Result<Value, Error> {
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        let reserved = match meta.status() {
            StatusCode::BAD_REQUEST => {
                Some("400 is always the DecodeError response, so it cannot also be declared")
            }
            StatusCode::UNSUPPORTED_MEDIA_TYPE if endpoint.input().payload().body().is_some() => {
                Some(
                    "415 is always the unsupported media type response for an endpoint with a payload",
                )
            }
            _ => None,
        };
        if let Some(reason) = reserved {
            return Err(Error::UnsupportedType {
                message: format!(
                    "`{} {}` declares status {}: {reason}",
                    endpoint.method().as_str(),
                    endpoint.path(),
                    meta.status().as_u16()
                ),
            });
        }
    }

    let mut responses: BTreeMap<String, Value> = BTreeMap::new();
    for meta in endpoint.responses() {
        responses.insert(status_key(meta.status()), response(meta, types)?);
    }
    for meta in endpoint.errors() {
        responses.insert(status_key(meta.status()), response(meta, types)?);
    }

    // No declared responses means the runtime answers `204 No Content`.
    if endpoint.responses().is_empty() {
        responses
            .entry("204".into())
            .or_insert_with(|| json!({"description": "Success"}));
    }

    // Every operation can fail to decode its request.
    responses.entry("400".into()).or_insert_with(|| {
        json!({
            "description": "The request could not be decoded.",
            "content": {
                "application/json": {
                    "schema": {"$ref": format!("{REF_PREFIX}{DECODE_ERROR_COMPONENT}")},
                },
            },
        })
    });

    if endpoint.input().payload().body().is_some() {
        responses.entry("415".into()).or_insert_with(
            || json!({"description": "The request body is not `application/json`."}),
        );
    }

    Ok(Value::Object(responses.into_iter().collect()))
}

fn response(meta: &ResponseMeta, types: &Types) -> Result<Value, Error> {
    let mut response = Map::new();
    response.insert(
        "description".into(),
        Value::String(description(&meta.annotations()).unwrap_or("Success").into()),
    );

    if let Some(headers) = meta.headers().body() {
        let mut map = Map::new();
        for (name, field) in schema::struct_fields(&schema::data_type_of(headers), types)? {
            let mut header = Map::new();
            header.insert("required".into(), Value::Bool(!schema::is_optional(&field)));
            if !field.docs.is_empty() {
                header.insert("description".into(), Value::String(field.docs.to_string()));
            }
            if let Some(dt) = field.ty.as_ref() {
                header.insert(
                    "schema".into(),
                    schema::schema_for(schema::strip_nullable(dt), types)?,
                );
            }
            map.insert(name.to_ascii_lowercase(), Value::Object(header));
        }
        if !map.is_empty() {
            response.insert("headers".into(), Value::Object(map));
        }
    }

    let body_is_empty =
        meta.status() == StatusCode::NO_CONTENT || meta.body().type_id() == TypeId::of::<()>();
    if !body_is_empty {
        let body = meta.body();
        response.insert(
            "content".into(),
            json!({"application/json": {"schema": schema::schema_for(&schema::data_type_of(body), types)?}}),
        );
    }

    Ok(Value::Object(response))
}

fn status_key(status: StatusCode) -> String {
    status.as_u16().to_string()
}

/// `/users/:id` becomes `/users/{id}`.
fn openapi_path(path: &str) -> String {
    path.split('/')
        .map(|segment| match segment.strip_prefix(':') {
            Some(name) => format!("{{{name}}}"),
            None => segment.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn path_params(path: &str) -> Vec<String> {
    path.trim_start_matches('/')
        .split('/')
        .filter_map(|segment| segment.strip_prefix(':'))
        .map(str::to_owned)
        .collect()
}

fn method_key(method: Method) -> String {
    method.as_str().to_ascii_lowercase()
}

/// Drops components nothing in `paths` refers to.
fn prune_components(
    mut components: Map<String, Value>,
    paths: &BTreeMap<String, Map<String, Value>>,
) -> Map<String, Value> {
    let mut used = BTreeSet::new();
    for operation in paths.values() {
        collect_refs(&Value::Object(operation.clone()), &mut used);
    }

    loop {
        let reached = used
            .iter()
            .filter(|name| components.contains_key(name.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let mut grew = false;
        for name in reached {
            if let Some(definition) = components.get(&name) {
                let before = used.len();
                collect_refs(definition, &mut used);
                grew |= used.len() != before;
            }
        }
        if !grew {
            break;
        }
    }

    components.retain(|name, _| used.contains(name));
    components
}

fn collect_refs(value: &Value, used: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get("$ref")
                && let Some(name) = reference.strip_prefix(REF_PREFIX)
            {
                used.insert(name.to_owned());
            }
            for value in map.values() {
                collect_refs(value, used);
            }
        }
        Value::Array(items) => {
            for value in items {
                collect_refs(value, used);
            }
        }
        _ => {}
    }
}

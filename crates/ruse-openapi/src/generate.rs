//! Turning a router into an `OpenAPI` document.

use std::collections::{BTreeMap, BTreeSet};

use ruse::{
    Annotation, Annotations, BodyKind, BodyMeta, DecodeErrorResponse, ErasedEndpoint, Format,
    GroupInfo, Method, PayloadMeta, ResponseMeta, Router, Schema, StatusCode, sse::FAILURE_EVENT,
};
use serde_json::{Map, Value, json};
use specta::Types;
use specta_jsonschema::{JsonSchema, SchemaVersion};

use crate::{
    Error, Spec,
    annotations::{self, ExternalDocs, License, Server, keys},
    schema::{self, REF_PREFIX},
};

/// The component every `400` response points at.
const DECODE_ERROR_COMPONENT: &str = "DecodeError";

/// The component `ruse::multipart::File` registers.
const FILE_COMPONENT: &str = "File";

/// The document's `info.title` and `info.version`.
///
/// These are the only fields taken from [`Info`]. A router's
/// [`OpenAPI::Description`](crate::OpenAPI::Description),
/// [`OpenAPI::Summary`](crate::OpenAPI::Summary) and
/// [`OpenAPI::License`](crate::OpenAPI::License) annotations fill the rest of
/// `info`, so there is only one way to set each field.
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
/// The router's own annotations fill `info`, `servers` and `externalDocs`,
/// add extra components and can override or transform the result. Annotations
/// on an endpoint, and the endpoint defaults of a group, merged router or
/// nested router, document that operation.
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

    let router_annotations = router.annotations();
    let additional = router_annotations
        .get::<keys::AdditionalSchemas>()
        .and_then(Annotation::as_schemas)
        .unwrap_or(&[]);

    let mut types = Types::default();
    for endpoint in router.endpoints() {
        register_types(endpoint, &mut types, router.on_decode_error_for(endpoint));
    }
    for schema in additional {
        schema.register(&mut types);
    }

    // Serde renames (`#[serde(rename)]`, `rename_all`, `skip`, ...) only reach
    // the schema once they have been applied to the type graph.
    let types = types.format(&specta_serde::Format).map_err(Error::Format)?;
    check_duplicate_names(&types)?;

    let definitions = definitions(&types)?;
    let mut components = components(definitions)?;
    if types.iter_sorted().any(|declaration| {
        declaration.name == FILE_COMPONENT && declaration.module_path.starts_with("ruse::multipart")
    }) {
        components.insert(FILE_COMPONENT.into(), binary_schema());
    }

    // Extra components are roots of their own: neither `paths` nor another
    // root has to reference them for them to stay in the document.
    let mut additional_roots = BTreeSet::new();
    for schema in additional {
        let name =
            schema::component_for(*schema, &types).ok_or_else(|| Error::UnsupportedType {
                message: String::from(
                    "an AdditionalSchemas entry is not a named type, so it has no component",
                ),
            })?;
        additional_roots.insert(name);
    }

    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for endpoint in router.endpoints() {
        if is_excluded(endpoint) {
            continue;
        }
        let operation = operation(endpoint, router.on_decode_error_for(endpoint), &types)?;
        paths
            .entry(openapi_path(endpoint.path()))
            .or_default()
            .insert(method_key(endpoint.method()), operation);
    }

    let tags = document_tags(router)?;
    let schemas = prune_components(components, &paths, &additional_roots);

    let mut info_value = Map::new();
    info_value.insert("title".into(), Value::String(title));
    info_value.insert("version".into(), Value::String(version));
    if let Some(description) = router_annotations
        .get::<keys::Description>()
        .and_then(Annotation::as_str)
    {
        info_value.insert("description".into(), Value::String(description.into()));
    }
    if let Some(summary) = router_annotations
        .get::<keys::Summary>()
        .and_then(Annotation::as_str)
    {
        info_value.insert("summary".into(), Value::String(summary.into()));
    }
    if let Some(license) = router_annotations
        .get::<keys::License>()
        .and_then(Annotation::as_value::<License>)
    {
        info_value.insert("license".into(), license_value(license));
    }

    let mut document = json!({
        "openapi": "3.1.0",
        "info": info_value,
        "paths": paths,
        "components": {"schemas": schemas},
    });
    if let Some(servers) = router_annotations
        .get::<keys::Servers>()
        .and_then(Annotation::as_value::<annotations::ServerList>)
        && !servers.0.is_empty()
    {
        document["servers"] = Value::Array(servers.0.iter().map(server_value).collect());
    }
    if let Some(external_docs) = router_annotations
        .get::<keys::ExternalDocs>()
        .and_then(Annotation::as_value::<ExternalDocs>)
    {
        document["externalDocs"] = external_docs_value(external_docs);
    }
    if !tags.is_empty() {
        document["tags"] = Value::Array(tags);
    }

    // The router's overrides and transforms describe the document as a whole,
    // so they run after every generated field and after the additional
    // schemas have been added.
    for annotation in router_annotations.get_all::<keys::Override>() {
        apply_override(&mut document, annotation, "the document")?;
    }
    apply_transforms(&mut document, &router_annotations);

    Ok(Spec::new(document))
}

/// Every group that documents an included operation, in first appearance
/// order, with the group's own description, external docs and overrides.
fn document_tags(router: &Router) -> Result<Vec<Value>, Error> {
    let mut tags: Vec<Value> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for endpoint in router.endpoints() {
        if is_excluded(endpoint) {
            continue;
        }
        let Some(group) = endpoint.group() else {
            continue;
        };
        if names.contains(&group.id()) {
            continue;
        }
        names.push(group.id());
        tags.push(tag_value(group)?);
    }
    Ok(tags)
}

/// One tag object: the group's identifier, description, external docs and
/// its overrides and transforms.
fn tag_value(group: &GroupInfo) -> Result<Value, Error> {
    let annotations = group.annotations();
    let mut tag = Map::new();
    tag.insert("name".into(), Value::String(group.id().into()));
    if let Some(description) = annotations
        .get::<keys::Description>()
        .and_then(Annotation::as_str)
    {
        tag.insert("description".into(), Value::String(description.into()));
    }
    if let Some(external_docs) = annotations
        .get::<keys::ExternalDocs>()
        .and_then(Annotation::as_value::<ExternalDocs>)
    {
        tag.insert("externalDocs".into(), external_docs_value(external_docs));
    }

    let mut tag = Value::Object(tag);
    let scope = format!("the tag `{}`", group.id());
    for annotation in annotations.get_all::<keys::Override>() {
        apply_override(&mut tag, annotation, &scope)?;
    }
    apply_transforms(&mut tag, &annotations);
    Ok(tag)
}

fn license_value(license: &License) -> Value {
    let mut value = Map::new();
    value.insert("name".into(), Value::String(license.name.into()));
    if let Some(identifier) = license.identifier {
        value.insert("identifier".into(), Value::String(identifier.into()));
    }
    if let Some(url) = license.url {
        value.insert("url".into(), Value::String(url.into()));
    }
    Value::Object(value)
}

fn server_value(server: &Server) -> Value {
    let mut value = Map::new();
    value.insert("url".into(), Value::String(server.url.into()));
    if let Some(description) = server.description {
        value.insert("description".into(), Value::String(description.into()));
    }
    Value::Object(value)
}

fn external_docs_value(external_docs: &ExternalDocs) -> Value {
    let mut value = Map::new();
    value.insert("url".into(), Value::String(external_docs.url.into()));
    if let Some(description) = external_docs.description {
        value.insert("description".into(), Value::String(description.into()));
    }
    Value::Object(value)
}

/// Merges an `Override` annotation's JSON object into `target`.
fn apply_override(target: &mut Value, annotation: Annotation, scope: &str) -> Result<(), Error> {
    let Some(text) = annotation.as_str() else {
        return Ok(());
    };
    let patch: Value = serde_json::from_str(text).map_err(|error| Error::Override {
        message: format!("{scope}: {error}"),
    })?;
    if !patch.is_object() {
        return Err(Error::Override {
            message: format!("{scope}: the override must be a JSON object"),
        });
    }
    merge_into(target, patch);
    Ok(())
}

/// Runs every `Transform` annotation in `annotations`, in order.
fn apply_transforms(target: &mut Value, annotations: &Annotations) {
    for annotation in annotations.get_all::<keys::Transform>() {
        if let Some(transform) = annotation.as_json_transform() {
            transform(target);
        }
    }
}

/// Deep-merges `patch` into `target`: objects merge recursively, and arrays
/// and scalars replace what was there.
fn merge_into(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                match target.get_mut(&key) {
                    Some(existing) => merge_into(existing, value),
                    None => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, patch) => *target = patch,
    }
}

/// Registers every type the endpoint mentions in `types`.
fn register_types(
    endpoint: &ErasedEndpoint,
    types: &mut Types,
    decode_error: Option<DecodeErrorResponse>,
) {
    if let Some(replacement) = decode_error {
        for schema in body_schemas(replacement.body()) {
            schema.register(types);
        }
    }

    let input = endpoint.input();
    let payload = input.payload().into_iter().flat_map(PayloadMeta::bodies);
    let bodies = endpoint
        .responses()
        .iter()
        .chain(endpoint.errors())
        .map(|meta| meta.body());
    let parts = [input.path(), input.query(), input.headers()]
        .into_iter()
        .chain(
            endpoint
                .responses()
                .iter()
                .chain(endpoint.errors())
                .map(|meta| meta.headers()),
        );
    for schema in parts.flatten() {
        schema.register(types);
    }
    for body in payload.chain(bodies) {
        for schema in body_schemas(body) {
            schema.register(types);
        }
    }
}

/// Every schema a body mentions.
fn body_schemas(body: BodyMeta) -> impl Iterator<Item = Schema> {
    let extra = match body.kind() {
        BodyKind::EventStream { failure } => failure,
        BodyKind::WebSocket { outgoing } => Some(outgoing),
        _ => None,
    };
    body.schema().into_iter().chain(extra)
}

/// The schema of an opaque byte body.
fn binary_schema() -> Value {
    json!({"type": "string", "format": "binary"})
}

/// The schema of one media type of a body.
fn media_schema(body: BodyMeta, format: Format, types: &Types) -> Result<Value, Error> {
    match (format, body.schema()) {
        (Format::Binary, _) | (_, None) => Ok(binary_schema()),
        (Format::Text, _) => Ok(json!({"type": "string"})),
        (Format::Structured, Some(schema)) => {
            schema::schema_for(&schema::data_type_of(schema), types)
        }
    }
}

/// The `content` map of a body: one entry per media type.
fn content(body: BodyMeta, types: &Types) -> Result<Value, Error> {
    let mut content = Map::new();
    for media in body.media() {
        let mut entry = Map::new();
        if let BodyKind::EventStream { failure } = body.kind() {
            entry.insert("schema".into(), json!({"type": "string"}));
            let mut stream = Map::new();
            stream.insert("encoding".into(), Value::String("sse".into()));
            if let Some(schema) = body.schema() {
                stream.insert(
                    "data".into(),
                    schema::schema_for(&schema::data_type_of(schema), types)?,
                );
            }
            if let Some(failure) = failure {
                stream.insert("failureEvent".into(), Value::String(FAILURE_EVENT.into()));
                stream.insert(
                    "failure".into(),
                    schema::schema_for(&schema::data_type_of(failure), types)?,
                );
            }
            entry.insert("x-ruse-stream".into(), Value::Object(stream));
        } else {
            entry.insert("schema".into(), media_schema(body, media.format(), types)?);
        }
        if matches!(body.kind(), BodyKind::Stream) {
            entry.insert("x-ruse-stream".into(), json!({"encoding": "bytes"}));
        }
        content.insert(media.content_type().to_owned(), Value::Object(entry));
    }
    Ok(Value::Object(content))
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
        components.insert(renames[&key].clone(), rewrite_refs(definition, &renames));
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
                    if key == "$ref"
                        && let Value::String(reference) = &value
                        && let Some(token) = reference.strip_prefix("#/$defs/")
                        && let Some(name) = renames.get(&schema::decode_ref_token(token))
                    {
                        (key, Value::String(format!("{REF_PREFIX}{name}")))
                    } else {
                        (key, rewrite_refs(value, renames))
                    }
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
        .annotation::<keys::Exclude>()
        .and_then(Annotation::as_bool)
        .unwrap_or(false)
}

/// The operation's tags: its group first, then every `OpenAPI::Tags`
/// annotation from least to most specific, deduplicated.
fn operation_tags(endpoint: &ErasedEndpoint) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(group) = endpoint.group() {
        push_tag(&mut tags, group.id());
    }
    for scope in endpoint.annotation_scopes() {
        if let Some(values) = scope.get::<keys::Tags>().and_then(Annotation::as_strs) {
            for tag in values {
                push_tag(&mut tags, tag);
            }
        }
    }
    tags
}

fn push_tag(tags: &mut Vec<String>, tag: &str) {
    if !tags.iter().any(|existing| existing == tag) {
        tags.push(tag.to_owned());
    }
}

fn description(annotations: &Annotations) -> Option<&'static str> {
    annotations
        .get::<keys::Description>()
        .and_then(Annotation::as_str)
}

fn operation(
    endpoint: &ErasedEndpoint,
    decode_error: Option<DecodeErrorResponse>,
    types: &Types,
) -> Result<Value, Error> {
    let mut operation = Map::new();
    operation.insert(
        "operationId".into(),
        Value::String(endpoint.operation_id().into_owned()),
    );

    if let Some(summary) = endpoint
        .annotation::<keys::Summary>()
        .and_then(Annotation::as_str)
    {
        operation.insert("summary".into(), Value::String(summary.into()));
    }
    if let Some(description) = endpoint
        .annotation::<keys::Description>()
        .and_then(Annotation::as_str)
    {
        operation.insert("description".into(), Value::String(description.into()));
    }
    if let Some(deprecated) = endpoint
        .annotation::<keys::Deprecated>()
        .and_then(Annotation::as_bool)
    {
        operation.insert("deprecated".into(), Value::Bool(deprecated));
    }
    let tags = operation_tags(endpoint);
    if !tags.is_empty() {
        operation.insert(
            "tags".into(),
            Value::Array(tags.into_iter().map(Value::String).collect()),
        );
    }

    let parameters = parameters(endpoint, types)?;
    if !parameters.is_empty() {
        operation.insert("parameters".into(), Value::Array(parameters));
    }

    if let Some(payload) = endpoint.input().payload() {
        operation.insert("requestBody".into(), request_body(&payload, types)?);
    }

    if let Some(external_docs) = endpoint
        .annotation::<keys::ExternalDocs>()
        .and_then(Annotation::as_value::<ExternalDocs>)
    {
        operation.insert("externalDocs".into(), external_docs_value(external_docs));
    }

    operation.insert(
        "responses".into(),
        responses(endpoint, decode_error, types)?,
    );

    // Overrides from every scope, least to most specific, then every
    // transform, so a transform always sees the final overridden operation.
    let mut operation = Value::Object(operation);
    let scope = format!("the operation `{}`", endpoint.operation_id());
    for annotations in endpoint.annotation_scopes() {
        for annotation in annotations.get_all::<keys::Override>() {
            apply_override(&mut operation, annotation, &scope)?;
        }
    }
    for annotations in endpoint.annotation_scopes() {
        apply_transforms(&mut operation, &annotations);
    }
    Ok(operation)
}

fn parameters(endpoint: &ErasedEndpoint, types: &Types) -> Result<Vec<Value>, Error> {
    let input = endpoint.input();
    let mut parameters = Vec::new();

    if let Some(body) = input.path() {
        let fields = schema::struct_fields(&schema::data_type_of(body), types)?;
        for name in endpoint.path_params() {
            let Some(field) = fields
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, field)| field)
            else {
                continue;
            };
            parameters.push(parameter(name, "path", field, true, types)?);
        }
    }

    if let Some(body) = input.query() {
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

    if let Some(body) = input.headers() {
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

fn request_body(part: &PayloadMeta, types: &Types) -> Result<Value, Error> {
    let mut request_body = Map::new();
    request_body.insert("required".into(), Value::Bool(true));
    if let Some(description) = description(&part.annotations()) {
        request_body.insert("description".into(), Value::String(description.into()));
    }
    let mut merged = Map::new();
    for body in part.bodies() {
        if let Value::Object(content) = content(body, types)? {
            merged.extend(content);
        }
    }
    request_body.insert("content".into(), Value::Object(merged));
    Ok(Value::Object(request_body))
}

fn responses(
    endpoint: &ErasedEndpoint,
    decode_error: Option<DecodeErrorResponse>,
    types: &Types,
) -> Result<Value, Error> {
    let payload = endpoint.input().payload();
    let has_payload = payload.is_some();
    let websocket = endpoint
        .responses()
        .iter()
        .any(|meta| matches!(meta.body().kind(), BodyKind::WebSocket { .. }));
    let mut responses: BTreeMap<String, Value> = BTreeMap::new();
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        let reserved = match meta.status() {
            StatusCode::BAD_REQUEST if decode_error.is_none() => {
                Some("400 is always the DecodeError response, so it cannot also be declared")
            }
            StatusCode::UNSUPPORTED_MEDIA_TYPE if has_payload => Some(
                "415 is always the unsupported media type response for an endpoint with a payload",
            ),
            StatusCode::PAYLOAD_TOO_LARGE if has_payload => {
                Some("413 is always the payload too large response for an endpoint with a payload")
            }
            StatusCode::UPGRADE_REQUIRED if websocket => {
                Some("426 is always the upgrade required response for a WebSocket endpoint")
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
        responses.insert(status_key(meta.status()), response(meta, types)?);
    }

    // No declared responses means the runtime answers `204 No Content`.
    if endpoint.responses().is_empty() {
        responses
            .entry("204".into())
            .or_insert_with(|| json!({"description": "Success"}));
    }

    // Every operation can fail to decode its request, unless a replacement
    // says otherwise. A declared response with the replacement's status is
    // kept; validation has already checked that its body type agrees.
    match decode_error {
        Some(replacement) => {
            let key = status_key(replacement.status());
            if let std::collections::btree_map::Entry::Vacant(entry) = responses.entry(key) {
                entry.insert(decode_error_response(replacement, types)?);
            }
        }
        None => {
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
        }
    }

    if let Some(payload) = payload {
        let accepted = payload
            .bodies()
            .flat_map(BodyMeta::media)
            .map(|media| format!("`{}`", media.content_type()))
            .collect::<Vec<_>>()
            .join(" or ");
        responses.entry("415".into()).or_insert_with(
            || json!({"description": format!("The request body is not {accepted}.")}),
        );
        responses.entry("413".into()).or_insert_with(
            || json!({"description": "The request body is larger than its limit."}),
        );
    }

    if websocket {
        responses
            .entry("426".into())
            .or_insert_with(|| json!({"description": "The request is not a WebSocket handshake."}));
    }

    Ok(Value::Object(responses.into_iter().collect()))
}

/// The operation's replacement for the default `400 DecodeError`.
fn decode_error_response(replacement: DecodeErrorResponse, types: &Types) -> Result<Value, Error> {
    let mut response = Map::new();
    response.insert(
        "description".into(),
        Value::String("The request could not be decoded.".into()),
    );
    if replacement.has_body() {
        response.insert("content".into(), content(replacement.body(), types)?);
    }
    Ok(Value::Object(response))
}

fn response(meta: &ResponseMeta, types: &Types) -> Result<Value, Error> {
    let mut response = Map::new();
    response.insert(
        "description".into(),
        Value::String(description(&meta.annotations()).unwrap_or("Success").into()),
    );

    let mut header_map = Map::new();
    if let Some(headers) = meta.headers() {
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
            header_map.insert(name.to_ascii_lowercase(), Value::Object(header));
        }
    }
    for (name, value) in meta.static_headers() {
        let name = name.to_ascii_lowercase();
        if !header_map.contains_key(&name) {
            header_map.insert(
                name,
                json!({
                    "schema": {"type": "string"},
                    "example": value,
                }),
            );
        }
    }
    if !header_map.is_empty() {
        response.insert("headers".into(), Value::Object(header_map));
    }

    let body = meta.body();
    if let BodyKind::WebSocket { outgoing } = body.kind() {
        let mut socket = Map::new();
        if let Some(media) = body.media().next() {
            socket.insert(
                "contentType".into(),
                Value::String(media.content_type().into()),
            );
        }
        if let Some(incoming) = body.schema() {
            socket.insert(
                "incoming".into(),
                schema::schema_for(&schema::data_type_of(incoming), types)?,
            );
        }
        socket.insert(
            "outgoing".into(),
            schema::schema_for(&schema::data_type_of(outgoing), types)?,
        );
        response.insert("x-ruse-websocket".into(), Value::Object(socket));
    } else if meta.has_body() {
        response.insert("content".into(), content(body, types)?);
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

fn method_key(method: Method) -> String {
    method.as_str().to_ascii_lowercase()
}

/// Drops components neither `paths` nor `roots` refer to, keeping `roots`
/// and everything they reach.
fn prune_components(
    mut components: Map<String, Value>,
    paths: &BTreeMap<String, Map<String, Value>>,
    roots: &BTreeSet<String>,
) -> Map<String, Value> {
    let mut used = roots.clone();
    for operation in paths.values() {
        for value in operation.values() {
            collect_refs(value, &mut used);
        }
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

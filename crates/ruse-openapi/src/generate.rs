//! Turning a router into an `OpenAPI` document.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use ruse::security::{OAuthFlow, OAuthFlows, SchemeKind, SchemeMeta};
use ruse::{
    Annotation, Annotations, BodyKind, BodyMeta, DecodeErrorResponse, ErasedEndpoint, Format,
    GroupInfo, Method, PayloadMeta, ResponseMeta, Router, Schema, StatusCode, sse::FAILURE_EVENT,
};
use serde_json::{Map, Value, json};
use specta::Types;
use specta_jsonschema::{JsonSchema, SchemaVersion};
use specta_serde::Phase;

use crate::{
    Error, Spec,
    annotations::{ExternalDocs, License, Server, keys},
    schema::{self, REF_PREFIX},
};

/// The component every `400` response points at.
const DECODE_ERROR_COMPONENT: &str = "DecodeError";

/// The component `ruse::multipart::File` registers.
const FILE_COMPONENT: &str = "File";

/// The document's `info.title` and `info.version`, passed to [`generate`].
///
/// These are the only fields taken from [`Info`]. A router's
/// [`OpenAPI::Description`](crate::OpenAPI::Description),
/// [`OpenAPI::Summary`](crate::OpenAPI::Summary) and
/// [`OpenAPI::License`](crate::OpenAPI::License) annotations fill the rest of
/// `info`, so there is only one way to set each field. Other `info` fields,
/// such as `contact` or `termsOfService`, are added with
/// [`OpenAPI::Override`](crate::OpenAPI::Override) or
/// [`OpenAPI::Transform`](crate::OpenAPI::Transform) on the router.
///
/// `version` is the version of *your* API, not of `OpenAPI`; the document
/// is always `OpenAPI` 3.1.0.
///
/// ```
/// use ruse_openapi::Info;
///
/// let info = Info::new("Users API", env!("CARGO_PKG_VERSION"));
/// assert_eq!(info.title(), "Users API");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    title: String,
    version: String,
}

impl Info {
    /// Creates the `info` object of the document from a title and the API's
    /// version.
    pub fn new(title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            version: version.into(),
        }
    }

    /// Returns the API's title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Returns the API's version.
    pub fn version(&self) -> &str {
        &self.version
    }
}

/// Validates `router` and documents it as `OpenAPI` 3.1.
///
/// Call it once at startup, or in a test or build step that writes the
/// document to a file, then serve the result with
/// [`json_endpoint`](crate::json_endpoint). See the
/// [crate documentation](crate) for a walkthrough.
///
/// Every status, header, content type and schema comes from the endpoint
/// definitions, so the document cannot drift from what the router serves.
///
/// The top router's annotations fill `info`, `servers` and
/// `externalDocs`, and can override or transform the result. Annotations on an
/// endpoint, and the endpoint defaults of a group, merged router or nested
/// router, document that operation. The one exception is
/// [`OpenAPI::AdditionalSchemas`](crate::OpenAPI::AdditionalSchemas), which is
/// additive: every merged or nested router's list is collected too. The other
/// document metadata annotations on a merged or nested router stay scoped to
/// that router's endpoints, or are ignored when they have no endpoint meaning,
/// and never replace the top router's document fields.
///
/// Endpoints annotated [`OpenAPI::Exclude(true)`](crate::OpenAPI) are left out, but
/// are still validated and routed. Their types are not collected either, so an
/// excluded endpoint cannot affect the document.
///
/// Request parts and payloads are documented with the shape serde
/// *deserializes*, and response bodies and headers with the shape it
/// *serializes*. When a type's two shapes differ it appears as
/// `<name>_Serialize` / `<name>_Deserialize` components; if only one
/// direction is used, that component keeps the type's name. This is the naming
/// `specta-serde` produces for a split type.
///
/// Every security scheme used by a documented endpoint's middleware becomes
/// a `components.securitySchemes` entry, and the endpoint's operation lists
/// the requirement.
///
/// # Errors
///
/// Returns an [`Error`] if the router is invalid, if two types want the same
/// component name, if two endpoints document the same operation, if two
/// security schemes share a name, if the license or an `Override` is invalid,
/// or if a type cannot be represented as JSON Schema.
///
/// # Examples
///
/// ```
/// use ruse::{Endpoint, Json, Responses, Router, response, Input};
/// use ruse_openapi::Info;
///
/// #[derive(serde::Deserialize, specta::Type)]
/// struct CreateUser {
///     /// The user's display name.
///     name: String,
/// }
///
/// #[derive(serde::Serialize, specta::Type)]
/// struct User {
///     id: u32,
///     name: String,
/// }
///
/// const CREATE_USER: Endpoint<Input<(), (), (), Json<CreateUser>>, response::Created<User>> =
///     Endpoint::post("createUser", "/users");
///
/// let router = Router::new().with(CREATE_USER.handle(|req| async move {
///     Ok(Responses::new(User { id: 1, name: req.payload.name }))
/// }));
///
/// let spec = ruse_openapi::generate(&router, Info::new("Users", "1.0.0"))?;
/// let operation = &spec.as_value()["paths"]["/users"]["post"];
/// assert_eq!(
///     operation["requestBody"]["content"]["application/json"]["schema"]["$ref"],
///     "#/components/schemas/CreateUser",
/// );
/// assert!(operation["responses"]["201"].is_object());
/// // A request that does not decode gets a documented `400`.
/// assert!(operation["responses"]["400"].is_object());
/// # Ok::<(), ruse_openapi::Error>(())
/// ```
pub fn generate(router: &Router, info: Info) -> Result<Spec, Error> {
    let Info { title, version } = info;
    router.validate()?;

    let router_annotations = router.annotations();
    let additional = additional_schemas(router);

    let mut types = Types::default();
    for endpoint in included_endpoints(router) {
        register_types(endpoint, &mut types);
    }
    for schema in &additional {
        schema.register(&mut types);
    }

    // Serde renames (`#[serde(rename)]`, `rename_all`, `skip`, ...) only reach
    // the schema once they have been applied to the type graph. `PhasesFormat`
    // keeps the two wire directions apart, so a field that is only omitted
    // when serializing stays required when it is deserialized.
    let types = schema::normalize_types(types)
        .format(&specta_serde::PhasesFormat)
        .map_err(Error::Format)?;
    check_duplicate_names(&types)?;

    let definitions = definitions(&types)?;
    let twins = phase_twins(&definitions);
    let mut components = components(definitions)?;
    if types.iter_sorted().any(|declaration| {
        declaration.name == FILE_COMPONENT && declaration.module_path.starts_with("ruse::multipart")
    }) {
        components.insert(FILE_COMPONENT.into(), binary_schema());
    }

    // Extra components are roots of their own: neither `paths` nor another
    // root has to reference them for them to stay in the document.
    let mut additional_roots = BTreeSet::new();
    for schema in &additional {
        let name = schema::component_for(*schema, &types, Phase::Serialize).ok_or_else(|| {
            Error::UnsupportedType {
                message: String::from(
                    "an AdditionalSchemas entry is not a named type, so it has no component",
                ),
            }
        })?;
        additional_roots.insert(name);
    }

    let mut paths = document_paths(router, &types)?;

    let tags = document_tags(router)?;
    let security_schemes = security_schemes(router)?;
    let mut schemas = prune_components(components, &paths, &additional_roots);
    let aliases = collapse_phase_twins(&mut schemas, &twins);
    if !aliases.is_empty() {
        for operation in paths.values_mut() {
            for value in operation.values_mut() {
                rename_component_refs(value, &aliases);
            }
        }
    }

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
        info_value.insert("license".into(), license_value(license)?);
    }

    let mut document = json!({
        "openapi": "3.1.0",
        "info": info_value,
        "paths": paths,
        "components": {"schemas": schemas},
    });
    if let Some(servers) = router_annotations
        .get::<keys::Servers>()
        .and_then(Annotation::as_list::<Server>)
    {
        let servers: Vec<Value> = servers.map(server_value).collect();
        if !servers.is_empty() {
            document["servers"] = Value::Array(servers);
        }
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
    if !security_schemes.is_empty() {
        document["components"]["securitySchemes"] = Value::Object(security_schemes);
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

/// Every documented operation, keyed by `OpenAPI` path and method.
///
/// Two endpoints that document the same path and method would collide in the
/// path item, so the second is an error rather than replacing the first.
fn document_paths(
    router: &Router,
    types: &Types,
) -> Result<BTreeMap<String, Map<String, Value>>, Error> {
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for endpoint in included_endpoints(router) {
        let path = openapi_path(endpoint.path());
        let method = method_key(endpoint.method());
        let operation = operation(endpoint, router.on_decode_error_for(endpoint), types)?;
        let path_item = paths.entry(path.clone()).or_default();
        if path_item.insert(method.clone(), operation).is_some() {
            return Err(Error::DuplicateOperation { path, method });
        }
    }
    Ok(paths)
}

/// Every group that documents an included operation, in first appearance
/// order, with the group's own description, external docs and overrides.
fn document_tags(router: &Router) -> Result<Vec<Value>, Error> {
    let mut tags: Vec<Value> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for endpoint in included_endpoints(router) {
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

fn license_value(license: &License) -> Result<Value, Error> {
    if license.identifier.is_some() && license.url.is_some() {
        return Err(Error::License {
            message: String::from(
                "`License::identifier` and `License::url` are mutually exclusive in OpenAPI 3.1",
            ),
        });
    }
    let mut value = Map::new();
    value.insert("name".into(), Value::String(license.name.into()));
    if let Some(identifier) = license.identifier {
        value.insert("identifier".into(), Value::String(identifier.into()));
    }
    if let Some(url) = license.url {
        value.insert("url".into(), Value::String(url.into()));
    }
    Ok(Value::Object(value))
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
///
/// A decode error replacement needs nothing extra: validation requires it to
/// be declared in the endpoint's errors, which are registered here.
fn register_types(endpoint: &ErasedEndpoint, types: &mut Types) {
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
    let representations = body
        .representations()
        .filter_map(BodyMeta::schema)
        .collect::<Vec<_>>();
    body.schema()
        .into_iter()
        .chain(extra)
        .chain(representations)
}

/// The schema of an opaque byte body.
fn binary_schema() -> Value {
    json!({"type": "string", "format": "binary"})
}

/// The schema of one media type of a body.
fn media_schema(
    body: BodyMeta,
    format: Format,
    types: &Types,
    phase: Phase,
) -> Result<Value, Error> {
    match (format, body.schema()) {
        (Format::Binary, _) | (_, None) => Ok(binary_schema()),
        (Format::Text, _) => Ok(json!({"type": "string"})),
        (Format::Structured, Some(schema)) => {
            let dt = schema::select_phase(&schema::data_type_of(schema), types, phase);
            schema::schema_for(&dt, types)
        }
    }
}

/// The `content` map of a body: one entry per media type.
///
/// A `Representations` body documents each entry's media type with that
/// entry's own schema.
fn content(body: BodyMeta, types: &Types, phase: Phase) -> Result<Value, Error> {
    let mut content = Map::new();
    if body.representations().next().is_some() {
        for representation in body.representations() {
            for media in representation.media() {
                let schema = media_schema(representation, media.format(), types, phase)?;
                content.insert(media.content_type().to_owned(), json!({ "schema": schema }));
            }
        }
        return Ok(Value::Object(content));
    }
    for media in body.media() {
        let mut entry = Map::new();
        if let BodyKind::EventStream { failure } = body.kind() {
            entry.insert("schema".into(), json!({"type": "string"}));
            let mut stream = Map::new();
            stream.insert("encoding".into(), Value::String("sse".into()));
            if let Some(schema) = body.schema() {
                let dt = schema::select_phase(&schema::data_type_of(schema), types, phase);
                stream.insert("data".into(), schema::schema_for(&dt, types)?);
            }
            if let Some(failure) = failure {
                stream.insert("failureEvent".into(), Value::String(FAILURE_EVENT.into()));
                let dt = schema::select_phase(&schema::data_type_of(failure), types, phase);
                stream.insert("failure".into(), schema::schema_for(&dt, types)?);
            }
            entry.insert("x-ruse-stream".into(), Value::Object(stream));
        } else {
            entry.insert(
                "schema".into(),
                media_schema(body, media.format(), types, phase)?,
            );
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

/// The endpoints the document describes, in router order.
///
/// An excluded endpoint never reaches type collection or the operations, so it
/// cannot change the document at all.
fn included_endpoints(router: &Router) -> impl Iterator<Item = &ErasedEndpoint> {
    router
        .endpoints()
        .iter()
        .filter(|endpoint| !is_excluded(endpoint))
}

/// Every additional schema the document needs, deduplicated by type.
///
/// `AdditionalSchemas` is additive, unlike the document metadata annotations:
/// the top router's list and every merged or nested router scope contribute
/// theirs. A schema reached through several routers is registered once, by
/// its [`TypeId`](std::any::TypeId). Only included endpoints are visited, so
/// an excluded endpoint still cannot affect the document.
fn additional_schemas(router: &Router) -> Vec<Schema> {
    let mut seen = HashSet::new();
    let mut schemas = Vec::new();
    let mut collect = |annotations: Annotations| {
        for annotation in annotations.get_all::<keys::AdditionalSchemas>() {
            for schema in annotation.as_schemas().unwrap_or(&[]) {
                if seen.insert(schema.type_id()) {
                    schemas.push(*schema);
                }
            }
        }
    };

    collect(router.annotations());
    for endpoint in included_endpoints(router) {
        for scope in endpoint.annotation_scopes() {
            collect(scope);
        }
    }

    schemas
}

/// The definition keys `specta-serde` produced for a type split by wire
/// direction, mapped to the key it split from.
///
/// A split declaration is named `<base>_Serialize` / `<base>_Deserialize`,
/// and a generic instantiation appends `<arguments>` after the name.
fn phase_twins(definitions: &Map<String, Value>) -> BTreeMap<String, (String, String)> {
    let keys = definitions
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut twins = BTreeMap::new();
    for key in &keys {
        let Some((base, deserialize)) = phase_key_pair(key) else {
            continue;
        };
        if keys.contains(deserialize.as_str()) {
            twins.insert(base, (key.to_string(), deserialize));
        }
    }
    twins
}

/// Splits a `_Serialize` definition key into its base and `_Deserialize`
/// sibling.
fn phase_key_pair(key: &str) -> Option<(String, String)> {
    let (head, arguments) = match key.split_once('<') {
        Some((head, _)) => (head, &key[head.len()..]),
        None => (key, ""),
    };
    let base = head.strip_suffix("_Serialize")?;
    Some((
        format!("{base}{arguments}"),
        format!("{base}_Deserialize{arguments}"),
    ))
}

/// Gives a split type its plain name back when only one of its two shapes is
/// documented, and returns the component renames that did it.
///
/// `specta-serde` always splits a type whose serialized and deserialized
/// shapes differ, but an input-only type only ever documents the deserialize
/// shape (and an output-only one the serialize shape). Naming that component
/// `Foo` rather than `Foo_Deserialize` keeps component names stable for the
/// common case. When both shapes are documented they keep the distinct
/// `Foo_Serialize` / `Foo_Deserialize` names.
fn collapse_phase_twins(
    components: &mut Map<String, Value>,
    twins: &BTreeMap<String, (String, String)>,
) -> BTreeMap<String, String> {
    let mut aliases = BTreeMap::new();
    for (base, (serialize, deserialize)) in twins {
        let base = schema::component_name(base);
        let serialize = schema::component_name(serialize);
        let deserialize = schema::component_name(deserialize);
        let kept = match (
            components.contains_key(&serialize),
            components.contains_key(&deserialize),
        ) {
            (true, false) => Some(serialize),
            (false, true) => Some(deserialize),
            (true, true) | (false, false) => None,
        };
        let Some(kept) = kept else {
            continue;
        };
        // A shared type already owns the plain name, so its split sibling
        // keeps the generated name instead of overwriting it.
        if components.contains_key(&base) {
            continue;
        }
        if let Some(mut component) = components.remove(&kept) {
            // The schema's title repeats the declaration name, so it gets the
            // plain name too.
            if let Some(Value::String(title)) = component.get_mut("title")
                && *title == kept
            {
                title.clone_from(&base);
            }
            components.insert(base.clone(), component);
            aliases.insert(kept, base);
        }
    }
    if !aliases.is_empty() {
        for component in components.values_mut() {
            rename_component_refs(component, &aliases);
        }
    }
    aliases
}

/// Rewrites `components.schemas` references through `aliases`.
fn rename_component_refs(value: &mut Value, aliases: &BTreeMap<String, String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get_mut("$ref")
                && let Some(name) = reference.strip_prefix(REF_PREFIX)
                && let Some(alias) = aliases.get(name)
            {
                *reference = format!("{REF_PREFIX}{alias}");
            }
            for value in map.values_mut() {
                rename_component_refs(value, aliases);
            }
        }
        Value::Array(items) => {
            for value in items {
                rename_component_refs(value, aliases);
            }
        }
        _ => {}
    }
}

/// The operation's tags: its group first, then every `OpenAPI::Tags`
/// annotation from least to most specific, deduplicated.
fn operation_tags(endpoint: &ErasedEndpoint) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(group) = endpoint.group() {
        push_tag(&mut tags, group.id());
    }
    for scope in endpoint.annotation_scopes() {
        // Repeated annotations at one scope all apply, in annotation order.
        for annotation in scope.get_all::<keys::Tags>() {
            if let Some(values) = annotation.as_strs() {
                for tag in values {
                    push_tag(&mut tags, tag);
                }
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

    let security = security_requirements(endpoint);
    if !security.is_empty() {
        operation.insert("security".into(), Value::Array(security));
    }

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

/// `components.securitySchemes`: every scheme a documented endpoint uses,
/// keyed by name.
fn security_schemes(router: &Router) -> Result<Map<String, Value>, Error> {
    let mut seen: BTreeMap<&'static str, SchemeMeta> = BTreeMap::new();
    for endpoint in included_endpoints(router) {
        for scheme in endpoint.security().flatten() {
            match seen.get(scheme.name) {
                Some(existing) if existing != scheme => {
                    return Err(Error::ConflictingSecurityScheme {
                        name: scheme.name.into(),
                    });
                }
                Some(_) => {}
                None => {
                    seen.insert(scheme.name, *scheme);
                }
            }
        }
    }
    Ok(seen
        .into_iter()
        .map(|(name, scheme)| (name.to_owned(), security_scheme_value(&scheme)))
        .collect())
}

fn security_scheme_value(scheme: &SchemeMeta) -> Value {
    let mut value = Map::new();
    match scheme.kind {
        SchemeKind::Bearer { format } => {
            value.insert("type".into(), Value::String("http".into()));
            value.insert("scheme".into(), Value::String("bearer".into()));
            if let Some(format) = format {
                value.insert("bearerFormat".into(), Value::String(format.into()));
            }
        }
        SchemeKind::Basic => {
            value.insert("type".into(), Value::String("http".into()));
            value.insert("scheme".into(), Value::String("basic".into()));
        }
        SchemeKind::Http { scheme } => {
            value.insert("type".into(), Value::String("http".into()));
            value.insert("scheme".into(), Value::String(scheme.into()));
        }
        SchemeKind::ApiKey { key, location } => {
            value.insert("type".into(), Value::String("apiKey".into()));
            value.insert("name".into(), Value::String(key.into()));
            value.insert("in".into(), Value::String(location.as_str().into()));
        }
        SchemeKind::OAuth2 { flows } => {
            value.insert("type".into(), Value::String("oauth2".into()));
            value.insert("flows".into(), oauth_flows_value(&flows));
        }
        SchemeKind::OpenIdConnect { url } => {
            value.insert("type".into(), Value::String("openIdConnect".into()));
            value.insert("openIdConnectUrl".into(), Value::String(url.into()));
        }
    }
    if let Some(description) = scheme.description {
        value.insert("description".into(), Value::String(description.into()));
    }
    Value::Object(value)
}

fn oauth_flow_value(flow: &OAuthFlow) -> Value {
    let mut value = Map::new();
    if let Some(url) = flow.authorization_url {
        value.insert("authorizationUrl".into(), Value::String(url.into()));
    }
    if let Some(url) = flow.token_url {
        value.insert("tokenUrl".into(), Value::String(url.into()));
    }
    if let Some(url) = flow.refresh_url {
        value.insert("refreshUrl".into(), Value::String(url.into()));
    }
    value.insert(
        "scopes".into(),
        Value::Object(
            flow.scopes
                .iter()
                .map(|(name, description)| {
                    ((*name).to_owned(), Value::String((*description).into()))
                })
                .collect(),
        ),
    );
    Value::Object(value)
}

fn oauth_flows_value(flows: &OAuthFlows) -> Value {
    let mut value = Map::new();
    if let Some(flow) = &flows.implicit {
        value.insert("implicit".into(), oauth_flow_value(flow));
    }
    if let Some(flow) = &flows.password {
        value.insert("password".into(), oauth_flow_value(flow));
    }
    if let Some(flow) = &flows.client_credentials {
        value.insert("clientCredentials".into(), oauth_flow_value(flow));
    }
    if let Some(flow) = &flows.authorization_code {
        value.insert("authorizationCode".into(), oauth_flow_value(flow));
    }
    Value::Object(value)
}

/// The operation's `security` list.
///
/// Every security middleware in the endpoint's stack must be satisfied, and
/// each one is satisfied by any of its schemes. `OpenAPI` expresses "any of"
/// as the list and "all of" as the keys of one requirement object, so the
/// list is every combination of one scheme per middleware.
fn security_requirements(endpoint: &ErasedEndpoint) -> Vec<Value> {
    let mut combinations: Vec<Vec<(&'static str, &'static [&'static str])>> = vec![Vec::new()];
    let mut any = false;
    for (schemes, scopes) in endpoint.security_with_scopes() {
        any = true;
        combinations = combinations
            .into_iter()
            .flat_map(|combination| {
                schemes.iter().map(move |scheme| {
                    let mut next = combination.clone();
                    if let Some((_, existing)) =
                        next.iter_mut().find(|(name, _)| *name == scheme.name)
                    {
                        if !scopes.is_empty() {
                            *existing = scopes;
                        }
                    } else {
                        next.push((scheme.name, scopes));
                    }
                    next
                })
            })
            .collect();
    }
    if !any {
        return Vec::new();
    }
    combinations
        .into_iter()
        .map(|entries| {
            Value::Object(
                entries
                    .into_iter()
                    .map(|(name, scopes)| {
                        (
                            name.to_owned(),
                            Value::Array(
                                scopes
                                    .iter()
                                    .map(|scope| Value::String((*scope).into()))
                                    .collect(),
                            ),
                        )
                    })
                    .collect(),
            )
        })
        .collect()
}

fn parameters(endpoint: &ErasedEndpoint, types: &Types) -> Result<Vec<Value>, Error> {
    let input = endpoint.input();
    let mut parameters = Vec::new();

    if let Some(body) = input.path() {
        let dt = schema::select_phase(&schema::data_type_of(body), types, Phase::Deserialize);
        let fields = schema::struct_fields(&dt, types)?;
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
        let dt = schema::select_phase(&schema::data_type_of(body), types, Phase::Deserialize);
        for (name, field) in schema::struct_fields(&dt, types)? {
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
        let dt = schema::select_phase(&schema::data_type_of(body), types, Phase::Deserialize);
        for (name, field) in schema::struct_fields(&dt, types)? {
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
    if let Some(description) = schema::doc_description(&field.docs) {
        parameter.insert("description".into(), Value::String(description));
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
        if let Value::Object(mut content) = content(body, types, Phase::Deserialize)? {
            if matches!(body.kind(), BodyKind::Multipart { .. }) {
                file_encoding(part, &mut content);
            }
            merged.extend(content);
        }
    }
    request_body.insert("content".into(), Value::Object(merged));
    Ok(Value::Object(request_body))
}

/// Documents `Payload::file_content_types` as each multipart entry's
/// `encoding`: `{ field: { contentType: "image/png, image/jpeg" } }`.
fn file_encoding(part: &PayloadMeta, content: &mut Map<String, Value>) {
    if part.file_content_types().is_empty() {
        return;
    }
    let mut encoding = Map::new();
    for (field, allowed) in part.file_content_types() {
        encoding.insert(
            (*field).to_owned(),
            json!({ "contentType": allowed.join(", ") }),
        );
    }
    for entry in content.values_mut() {
        if let Value::Object(entry) = entry {
            entry.insert("encoding".into(), Value::Object(encoding.clone()));
        }
    }
}

/// Whether a body accepts a request with any `Content-Type`.
///
/// Mirrors `ruse::input::match_media`'s `accepts_anything` rule: a streamed
/// body, or a body whose media type is binary, is the fallback when no
/// declared content type matches, so `415` can never be sent. `BodyMeta` does
/// not expose whether `Payload::content_type` replaced the declared media
/// type, so an overridden binary body is treated as accepting anything: the
/// document then omits a `415` the router could send, but never promises one
/// it can't.
fn accepts_anything(body: BodyMeta) -> bool {
    matches!(body.kind(), BodyKind::Stream)
        || body
            .media()
            .next()
            .is_some_and(|media| media.format() == Format::Binary)
}

/// Whether the runtime can answer `413 Payload Too Large` for this payload.
///
/// A buffered body always has a limit ([`ruse::DEFAULT_MAX_SIZE`] unless
/// declared). A streamed body only has one when `max_size` is set, and a
/// streamed multipart is also cut off by its part and field limits.
fn can_exceed_limit(payload: &PayloadMeta) -> bool {
    let limits = payload.limits();
    payload.bodies().any(|body| match body.kind() {
        BodyKind::Stream => limits.max_size().is_some(),
        BodyKind::Multipart { streamed: true } => {
            limits.max_size().is_some()
                || limits.max_parts().is_some()
                || limits.max_field_size().is_some()
                || limits.max_file_size().is_some()
        }
        BodyKind::Encoded | BodyKind::Multipart { streamed: false } => true,
        _ => false,
    })
}

fn responses(
    endpoint: &ErasedEndpoint,
    decode_error: Option<DecodeErrorResponse>,
    types: &Types,
) -> Result<Value, Error> {
    let input = endpoint.input();
    let payload = input.payload();
    // Mirror the runtime: `match_media` picks a body for every request when
    // one of them accepts any content type, and a buffered body always has a
    // limit. A raw handler reads the body itself, so the runtime checks
    // neither and the document must not promise either response.
    let raw = endpoint.is_raw();
    // The runtime decodes only the parts the endpoint declares, and a raw
    // payload is handed to the handler undecoded, so an input with nothing
    // decodable can never answer `400`.
    let decodable = input.path().is_some()
        || input.query().is_some()
        || input.headers().is_some()
        || (payload.is_some() && !raw);
    let unsupported =
        !raw && payload.is_some_and(|payload| !payload.bodies().any(accepts_anything));
    let too_large = !raw && payload.is_some_and(|payload| can_exceed_limit(&payload));
    let websocket = endpoint
        .responses()
        .iter()
        .any(|meta| matches!(meta.body().kind(), BodyKind::WebSocket { .. }));
    let mut responses: BTreeMap<String, Value> = BTreeMap::new();
    for meta in endpoint.responses().iter().chain(endpoint.errors()) {
        let reserved = match meta.status() {
            StatusCode::BAD_REQUEST if decode_error.is_none() && decodable => {
                Some("400 is always the DecodeError response, so it cannot also be declared")
            }
            StatusCode::UNSUPPORTED_MEDIA_TYPE if unsupported => {
                Some("415 is always the unsupported media type response for this payload")
            }
            StatusCode::PAYLOAD_TOO_LARGE if too_large => {
                Some("413 is always the payload too large response for this payload")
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

    // An operation that decodes at least one part can fail to decode its
    // request. A replacement is already documented: validation requires it to
    // be one of the endpoint's declared errors.
    if decode_error.is_none() && decodable {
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

    if let Some(payload) = payload {
        if unsupported {
            let accepted = payload
                .bodies()
                .flat_map(BodyMeta::media)
                .map(|media| format!("`{}`", media.content_type()))
                .collect::<Vec<_>>()
                .join(" or ");
            responses.entry("415".into()).or_insert_with(
                || json!({"description": format!("The request body is not {accepted}.")}),
            );
        }
        if too_large {
            responses.entry("413".into()).or_insert_with(
                || json!({"description": "The request body is larger than its limit."}),
            );
        }
    }

    if websocket {
        responses
            .entry("426".into())
            .or_insert_with(|| json!({"description": "The request is not a WebSocket handshake."}));
    }

    Ok(Value::Object(responses.into_iter().collect()))
}

fn response(meta: &ResponseMeta, types: &Types) -> Result<Value, Error> {
    let mut response = Map::new();
    response.insert(
        "description".into(),
        Value::String(description(&meta.annotations()).unwrap_or("Success").into()),
    );

    let mut header_map = Map::new();
    if let Some(headers) = meta.headers() {
        let dt = schema::select_phase(&schema::data_type_of(headers), types, Phase::Serialize);
        for (name, field) in schema::struct_fields(&dt, types)? {
            let mut header = Map::new();
            header.insert("required".into(), Value::Bool(!schema::is_optional(&field)));
            if let Some(description) = schema::doc_description(&field.docs) {
                header.insert("description".into(), Value::String(description));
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
            // A fixed header is sent on every such response, including when
            // the typed headers are absent, so it is required and its only
            // possible value is part of the schema.
            header_map.insert(
                name,
                json!({
                    "required": true,
                    "schema": {"type": "string", "const": value},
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
            let dt =
                schema::select_phase(&schema::data_type_of(incoming), types, Phase::Deserialize);
            socket.insert("incoming".into(), schema::schema_for(&dt, types)?);
        }
        let dt = schema::select_phase(&schema::data_type_of(outgoing), types, Phase::Serialize);
        socket.insert("outgoing".into(), schema::schema_for(&dt, types)?);
        response.insert("x-ruse-websocket".into(), Value::Object(socket));
    } else if meta.has_body() {
        response.insert("content".into(), content(body, types, Phase::Serialize)?);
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

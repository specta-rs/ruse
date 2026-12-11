//! Turning `specta` datatypes into `OpenAPI` 3.1 JSON Schema.
//!
//! Named types become `$ref`s to `components.schemas`; everything else is
//! rendered inline. The component definitions themselves are produced by
//! `specta-jsonschema`, so this module only has to agree with it on names and
//! on the shape of the values that appear directly in an operation.

use std::borrow::Cow;

use ruse::Schema;
use serde_json::{Map, Value, json};
use specta::{
    Format, FormatError, Types,
    datatype::{
        DataType, Field, Fields, NamedReference, NamedReferenceType, Primitive, Reference, Struct,
    },
};

use crate::Error;

/// The component-name prefix refs use.
pub(crate) const REF_PREFIX: &str = "#/components/schemas/";

/// A no-op [`Format`], for graphs `specta-serde` has already formatted.
///
/// Running `specta-serde` twice is not guaranteed to be a no-op, so the
/// already-formatted graph is exported unchanged.
pub(crate) struct AsIs;

impl Format for AsIs {
    fn map_types<'a>(&'a self, types: &'a Types) -> Result<Cow<'a, Types>, FormatError> {
        Ok(Cow::Borrowed(types))
    }

    fn map_type<'a>(
        &'a self,
        _types: &'a Types,
        dt: &'a DataType,
    ) -> Result<Cow<'a, DataType>, FormatError> {
        Ok(Cow::Borrowed(dt))
    }
}

/// The datatype of a body or request part.
///
/// A [`Schema`] stores the `specta` definition function, so producing the
/// datatype needs a [`Types`] to register named declarations in. The returned
/// references resolve against the graph built by `generate`, because a
/// `NamedReference` identifies its declaration independently of the collection
/// it was collected in.
pub(crate) fn data_type_of(schema: Schema) -> DataType {
    schema.data_type(&mut Types::default())
}

/// The field list of a flat struct, following named references.
pub(crate) fn struct_fields(dt: &DataType, types: &Types) -> Result<Vec<(String, Field)>, Error> {
    match resolve(dt, types) {
        Some(DataType::Struct(strct)) => match &strct.fields {
            Fields::Named(named) => Ok(named
                .fields
                .iter()
                .map(|(name, field)| (name.to_string(), field.clone()))
                .collect()),
            Fields::Unnamed(_) | Fields::Unit => Err(unsupported(
                "a path, query or header type must be a struct with named fields",
            )),
        },
        Some(_) => Err(unsupported(
            "a path, query or header type must be a struct with named fields",
        )),
        None => Err(unsupported("a recursive inline type cannot be documented")),
    }
}

/// Follows named references to the datatype they stand for.
fn resolve<'a>(dt: &'a DataType, types: &'a Types) -> Option<&'a DataType> {
    match dt {
        DataType::Reference(Reference::Named(reference)) => match &reference.inner {
            NamedReferenceType::Reference { .. } => {
                resolve(types.get(reference)?.ty.as_ref()?, types)
            }
            NamedReferenceType::Inline { dt, .. } => resolve(dt, types),
            NamedReferenceType::Recursive(_) => None,
        },
        other => Some(other),
    }
}

/// Whether a field may be absent.
pub(crate) fn is_optional(field: &Field) -> bool {
    field.optional || field.ty.as_ref().is_some_and(is_nullable)
}

/// Whether the datatype, after following references, is a list.
pub(crate) fn is_list(dt: &DataType, types: &Types) -> bool {
    matches!(resolve(dt, types), Some(DataType::List(_)))
}

/// Whether the datatype is `Option<T>`.
pub(crate) fn is_nullable(dt: &DataType) -> bool {
    matches!(dt, DataType::Nullable(_))
}

/// Removes `Option`'s `null` branch.
///
/// A parameter's `required` flag already says whether it may be absent, so
/// its schema describes the value that is present.
pub(crate) fn strip_nullable(dt: &DataType) -> &DataType {
    match dt {
        DataType::Nullable(inner) => strip_nullable(inner),
        other => other,
    }
}

/// Renders a datatype as JSON Schema.
pub(crate) fn schema_for(dt: &DataType, types: &Types) -> Result<Value, Error> {
    match dt {
        DataType::Primitive(primitive) => Ok(primitive_schema(primitive)),
        DataType::Nullable(inner) => Ok(json!({
            "anyOf": [schema_for(inner, types)?, {"type": "null"}],
        })),
        DataType::List(list) => {
            let mut schema = json!({"type": "array", "items": schema_for(&list.ty, types)?});
            if let Some(length) = list.length {
                schema["minItems"] = json!(length);
                schema["maxItems"] = json!(length);
            }
            Ok(schema)
        }
        DataType::Map(map) => Ok(json!({
            "type": "object",
            "additionalProperties": schema_for(map.value_ty(), types)?,
        })),
        DataType::Tuple(tuple) => {
            let items = tuple
                .elements
                .iter()
                .map(|element| schema_for(element, types))
                .collect::<Result<Vec<_>, _>>()?;
            let length = items.len();
            Ok(json!({
                "type": "array",
                "prefixItems": items,
                "minItems": length,
                "maxItems": length,
            }))
        }
        DataType::Struct(strct) => inline_object(strct, types),
        DataType::Reference(Reference::Named(reference)) => match &reference.inner {
            NamedReferenceType::Reference { .. } => {
                let key = reference_key(types, reference)
                    .ok_or_else(|| unsupported("a named type is missing from the type graph"))?;
                Ok(json!({"$ref": format!("{REF_PREFIX}{}", component_name(&key))}))
            }
            NamedReferenceType::Inline { dt, .. } => schema_for(dt, types),
            NamedReferenceType::Recursive(_) => {
                Err(unsupported("a recursive inline type cannot be documented"))
            }
        },
        DataType::Reference(Reference::Opaque(_)) => {
            Err(unsupported("an opaque exporter type cannot be documented"))
        }
        DataType::Enum(enm) => inline_enum(enm),
        DataType::Intersection(_) => Err(unsupported(
            "an inline intersection cannot be documented; give the type a name",
        )),
        DataType::Generic(generic) => Err(unsupported(&format!(
            "the generic parameter `{}` is unbound",
            generic.name()
        ))),
    }
}

/// Renders an inline enum: one unit variant is a `const`, several are an
/// `enum`.
///
/// A named enum would become a component. The predefined error tags are the
/// common inline case: `{"_tag": "NotFound"}`.
fn inline_enum(enm: &specta::datatype::Enum) -> Result<Value, Error> {
    let mut values = Vec::new();
    for (name, variant) in &enm.variants {
        if variant.skip {
            continue;
        }
        if !matches!(variant.fields, Fields::Unit) {
            return Err(unsupported("an inline enum must only have unit variants"));
        }
        values.push(name.to_string());
    }
    match values.as_slice() {
        [] => Ok(Value::Bool(false)),
        [value] => Ok(json!({"const": value})),
        _ => Ok(json!({"enum": values})),
    }
}

fn inline_object(strct: &Struct, types: &Types) -> Result<Value, Error> {
    let Fields::Named(named) = &strct.fields else {
        return Err(unsupported("an anonymous struct must have named fields"));
    };

    let mut properties = Map::new();
    let mut required = Vec::new();
    for (name, field) in &named.fields {
        let Some(dt) = &field.ty else {
            continue;
        };
        properties.insert(name.to_string(), schema_for(dt, types)?);
        if !is_optional(field) {
            required.push(Value::String(name.to_string()));
        }
    }

    let mut schema = Map::new();
    schema.insert("type".into(), Value::String("object".into()));
    schema.insert("properties".into(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".into(), Value::Array(required));
    }
    schema.insert("additionalProperties".into(), Value::Bool(false));
    Ok(Value::Object(schema))
}

fn primitive_schema(primitive: &Primitive) -> Value {
    let (kind, format) = match primitive {
        Primitive::bool => ("boolean", None),
        Primitive::str => ("string", None),
        Primitive::char => return json!({"type": "string", "minLength": 1, "maxLength": 1}),
        Primitive::i8 | Primitive::i16 | Primitive::i32 | Primitive::u8 | Primitive::u16 => {
            ("integer", Some("int32"))
        }
        Primitive::i64
        | Primitive::isize
        | Primitive::u32
        | Primitive::u64
        | Primitive::usize
        | Primitive::i128
        | Primitive::u128 => ("integer", Some("int64")),
        Primitive::f32 => ("number", Some("float")),
        Primitive::f64 => ("number", Some("double")),
        Primitive::f16 | Primitive::f128 => ("number", None),
    };

    let mut schema = Map::new();
    schema.insert("type".into(), Value::String(kind.into()));
    if let Some(format) = format {
        schema.insert("format".into(), Value::String(format.into()));
    }
    Value::Object(schema)
}

/// The component name `schema` gets, if it is a named type.
///
/// An inline type has no component, which is why `AdditionalSchemas` only
/// accepts named types.
pub(crate) fn component_for(schema: Schema, types: &Types) -> Option<String> {
    match data_type_of(schema) {
        DataType::Reference(Reference::Named(reference)) => {
            reference_key(types, &reference).map(|key| component_name(&key))
        }
        _ => None,
    }
}

/// The name a named reference gets in `components.schemas`.
fn reference_key(types: &Types, reference: &NamedReference) -> Option<String> {
    let declaration = types.get(reference)?;
    match &reference.inner {
        NamedReferenceType::Reference { generics, .. } if !generics.is_empty() => {
            let arguments = declaration
                .generics
                .iter()
                .filter_map(|parameter| {
                    generics
                        .iter()
                        .find(|(generic, _)| generic.name().as_ref() == parameter.name.as_ref())
                })
                .map(|(_, dt)| datatype_key(types, dt))
                .collect::<Vec<_>>();
            Some(format!("{}<{}>", declaration.name, arguments.join(", ")))
        }
        _ => Some(declaration.name.to_string()),
    }
}

/// Mirrors `specta-jsonschema`'s key for a generic instantiation.
fn datatype_key(types: &Types, dt: &DataType) -> String {
    match dt {
        DataType::Primitive(primitive) => format!("{primitive:?}"),
        DataType::Generic(generic) => generic.name().to_string(),
        DataType::List(list) => format!("Array_{}", datatype_key(types, &list.ty)),
        DataType::Map(map) => format!(
            "Map_{}_{}",
            datatype_key(types, map.key_ty()),
            datatype_key(types, map.value_ty())
        ),
        DataType::Nullable(inner) => format!("Nullable_{}", datatype_key(types, inner)),
        DataType::Tuple(tuple) => format!(
            "Tuple_{}",
            tuple
                .elements
                .iter()
                .map(|element| datatype_key(types, element))
                .collect::<Vec<_>>()
                .join("_")
        ),
        DataType::Reference(Reference::Named(reference)) => {
            reference_key(types, reference).unwrap_or_else(|| "Reference".into())
        }
        DataType::Reference(Reference::Opaque(reference)) => reference.type_name().to_string(),
        other => format!("{other:?}"),
    }
}

/// Turns a type name into a valid `OpenAPI` component name.
///
/// `OpenAPI` allows `a-z`, `A-Z`, `0-9`, `.`, `-` and `_`, so anything else (for
/// example the angle brackets of a generic instantiation) is replaced.
pub(crate) fn component_name(key: &str) -> String {
    let mut name = key
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.is_empty() {
        name.push('_');
    }
    name
}

/// Decodes the `$ref` token `specta-jsonschema` wrote.
///
/// It percent-encodes everything outside a safe set and then applies JSON
/// Pointer escaping, so a token here decodes back to the component key.
pub(crate) fn decode_ref_token(token: &str) -> String {
    let bytes = token.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&token[index + 1..index + 3], 16)
        {
            decoded.push(byte);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded)
        .replace("~1", "/")
        .replace("~0", "~")
}

fn unsupported(message: &str) -> Error {
    Error::UnsupportedType {
        message: message.into(),
    }
}

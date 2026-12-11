//! Collecting the `specta` types the client needs.

use std::{any::TypeId, collections::BTreeMap};

use ruse::Schema;
use specta::Types;

use crate::{
    Error,
    plan::{BodyValue, DecodeErrorPlan, EndpointPlan},
    render,
};

/// The formatted type graph and what the client has to emit itself.
pub(crate) struct Collected {
    /// The serde-formatted types every endpoint references.
    pub(crate) types: Types,
    /// Whether the default `400 DecodeError` is reachable.
    pub(crate) decode_error: bool,
    /// The `_tag` error bodies the client emits as named types.
    pub(crate) tagged: Vec<String>,
}

/// Registers every schema an endpoint uses, applies serde renames and checks
/// for duplicate names.
pub(crate) fn collect(plans: &[EndpointPlan]) -> Result<Collected, Error> {
    let mut types = Types::default();
    for plan in plans {
        for schema in [plan.path_schema, plan.query_schema, plan.headers_schema]
            .into_iter()
            .flatten()
        {
            schema.register(&mut types);
        }
        if let Some(payload) = &plan.payload
            && let BodyValue::Structured(schema) = payload.value
        {
            schema.register(&mut types);
        }
        for response in plan.responses.iter().chain(&plan.errors) {
            if let Some(schema) = response.headers {
                schema.register(&mut types);
            }
            if let Some(BodyValue::Structured(schema)) = response.value {
                schema.register(&mut types);
            }
        }
        if let DecodeErrorPlan::Replacement {
            value: Some(BodyValue::Structured(schema)),
            ..
        } = &plan.decode_error
        {
            schema.register(&mut types);
        }
    }

    let types = types.format(&specta_serde::Format).map_err(Error::Format)?;
    render::check_duplicate_names(&types)?;

    let tagged = tagged_names(plans, &types)?;

    let decode_error = plans.iter().any(|plan| {
        matches!(plan.decode_error, DecodeErrorPlan::Default)
            && !plan
                .responses
                .iter()
                .chain(&plan.errors)
                .any(|response| response.status == 400)
    });
    if decode_error {
        render::check_decode_error_name(&types)?;
        if tagged.iter().any(|name| name == "DecodeError") {
            return Err(Error::DuplicateTypeName {
                name: "DecodeError".into(),
                first: "a `_tag` body".into(),
                second: "ruse::codec::DecodeError".into(),
            });
        }
    }

    Ok(Collected {
        types,
        decode_error,
        tagged,
    })
}

/// Finds the inline `_tag` bodies and gives each one a named type.
fn tagged_names(plans: &[EndpointPlan], types: &Types) -> Result<Vec<String>, Error> {
    let mut seen: BTreeMap<String, TypeId> = BTreeMap::new();
    for plan in plans {
        for schema in structured_schemas(plan) {
            let dt = schema.data_type(&mut Types::default());
            let Some(name) = render::tagged_name(&dt) else {
                continue;
            };
            if let Some(first) = seen.insert(name.clone(), schema.type_id())
                && first != schema.type_id()
            {
                return Err(Error::DuplicateTypeName {
                    name,
                    first: "one `_tag` body".into(),
                    second: "another `_tag` body".into(),
                });
            }
        }
    }

    for name in seen.keys() {
        if let Some(declaration) = types
            .iter_sorted()
            .find(|declaration| declaration.ty.is_some() && declaration.name == name.as_str())
        {
            return Err(Error::DuplicateTypeName {
                name: name.clone(),
                first: declaration.module_path.to_string(),
                second: format!("the `_tag` body `{name}`"),
            });
        }
    }

    Ok(seen.into_keys().collect())
}

/// Every structured body an endpoint uses.
fn structured_schemas(plan: &EndpointPlan) -> impl Iterator<Item = Schema> + '_ {
    let payload = plan
        .payload
        .iter()
        .filter_map(|payload| match payload.value {
            BodyValue::Structured(schema) => Some(schema),
            BodyValue::Text | BodyValue::Binary => None,
        });
    let responses = plan
        .responses
        .iter()
        .chain(&plan.errors)
        .filter_map(|response| match response.value {
            Some(BodyValue::Structured(schema)) => Some(schema),
            _ => None,
        });
    let replacement = match &plan.decode_error {
        DecodeErrorPlan::Replacement {
            value: Some(BodyValue::Structured(schema)),
            ..
        } => Some(*schema),
        _ => None,
    };
    payload.chain(responses).chain(replacement)
}

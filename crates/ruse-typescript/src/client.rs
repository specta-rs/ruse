//! Rendering the client's TypeScript code.

use std::{collections::BTreeMap, fmt::Write as _};

use specta::Types;
use specta_typescript::Typescript;

use crate::{
    Config, Error,
    plan::{BodyValue, DecodeErrorPlan, Encoding, EndpointPlan, ResponsePlan},
    render::{self, body_type, type_of},
};

/// The runtime helpers every generated client uses.
const PRELUDE: &str = r#"const __rusePath = (value: unknown): string => {
  const text = String(value ?? "");
  // A `.` or `..` segment is path navigation, so a client, proxy or server
  // would resolve it and change the URL. Encode the dots to keep the value a
  // literal segment.
  if (text === "." || text === "..") return text.replace(/\./g, "%2E");
  return encodeURIComponent(text).replace(/[!'()*]/g, (character) =>
    "%" + character.charCodeAt(0).toString(16).toUpperCase(),
  );
};

const __ruseForm = (value: string): string =>
  encodeURIComponent(value)
    .replace(/%20/g, "+")
    .replace(/[!'()~]/g, (character) => "%" + character.charCodeAt(0).toString(16).toUpperCase());

const __ruseQuery = (query: any): string => {
  if (query == null) return "";
  const entries = Object.entries(query)
    .filter(([, value]) => value !== undefined && value !== null)
    .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0));
  const parts: string[] = [];
  for (const [key, value] of entries) {
    for (const item of Array.isArray(value) ? value : [value]) {
      parts.push(`${__ruseForm(key)}=${__ruseForm(item == null ? "" : String(item))}`);
    }
  }
  return parts.length === 0 ? "" : "?" + parts.join("&");
};

const __ruseUrl = (pattern: string, path?: any, query?: any): string => {
  let url = pattern
    .split("/")
    .map((segment) => (segment.startsWith(":") ? __rusePath(path?.[segment.slice(1)]) : segment))
    .join("/");
  if (!url.startsWith("/")) url = "/" + url;
  return url + __ruseQuery(query);
};

const __ruseHeaders = (...sources: (globalThis.HeadersInit | undefined)[]): globalThis.Headers => {
  const headers = new globalThis.Headers();
  for (const source of sources) {
    if (source === undefined) continue;
    new globalThis.Headers(source).forEach((value, key) => headers.set(key, value));
  }
  return headers;
};

const __ruseTypedHeaders = (value: any): [string, string][] => {
  if (value == null) return [];
  const out: [string, string][] = [];
  for (const [key, field] of Object.entries(value)) {
    if (field === null || field === undefined) continue;
    if (Array.isArray(field)) {
      // An empty list sends no header, like the Rust client.
      if (field.length > 0) out.push([key, field.map((item) => String(item)).join(", ")]);
    }
    else if (typeof field === "object") continue;
    else out.push([key, String(field)]);
  }
  return out;
};

const __ruseFormBody = (value: any): globalThis.URLSearchParams => {
  const body = new globalThis.URLSearchParams();
  for (const [key, field] of Object.entries(value)) {
    if (field === null || field === undefined) continue;
    for (const item of Array.isArray(field) ? field : [field]) {
      if (item === null || item === undefined) continue;
      body.append(key, String(item));
    }
  }
  return body;
};

const __ruseFormDecode = (text: string): Record<string, string | string[]> => {
  const out: Record<string, string | string[]> = {};
  new globalThis.URLSearchParams(text).forEach((value, key) => {
    const existing = out[key];
    if (existing === undefined) out[key] = value;
    else if (Array.isArray(existing)) existing.push(value);
    else out[key] = [existing, value];
  });
  return out;
};

const __ruseHeader = (headers: globalThis.Headers, name: string): string => {
  const value = headers.get(name);
  if (value === null) throw new globalThis.Error(`the response is missing the header \`${name}\``);
  return value;
};

const __ruseOptional = <T>(
  headers: globalThis.Headers,
  name: string,
  parse: (value: string) => T,
): T | null => {
  const value = headers.get(name);
  return value === null ? null : parse(value);
};

const __ruseScalar = (value: string | string[] | undefined, name: string): string => {
  if (value === undefined) throw new globalThis.Error(`the response is missing the \`${name}\` form field`);
  if (Array.isArray(value)) throw new globalThis.Error(`the response has more than one \`${name}\` form field`);
  return value;
};

const __ruseList = (value: string | string[] | undefined, name: string): string[] => {
  if (value === undefined) throw new globalThis.Error(`the response is missing the \`${name}\` form field`);
  return Array.isArray(value) ? value : [value];
};

const __ruseEssence = (value: string | null): string =>
  (value ?? "").split(";")[0].trim().toLowerCase();

const __ruseDecode = async (response: globalThis.Response, kind: string): Promise<any> => {
  switch (kind) {
    case "json":
      return await response.json();
    case "form":
      return __ruseFormDecode(await response.text());
    case "text":
      return await response.text();
    case "binary":
      return new globalThis.Uint8Array(await response.arrayBuffer());
    default:
      throw new globalThis.Error(`unsupported response body \`${kind}\``);
  }
};

const __ruseBody = async (
  response: globalThis.Response,
  media: [string, string][],
): Promise<any> => {
  const essence = __ruseEssence(response.headers.get("content-type"));
  for (const [contentType, kind] of media) {
    if (__ruseEssence(contentType) === essence) return __ruseDecode(response, kind);
  }
  return __ruseDecode(response, media[0]?.[1] ?? "json");
};
"#;

/// One key in the generated object tree.
#[derive(Default)]
struct Node<'a> {
    endpoints: BTreeMap<&'a str, &'a EndpointPlan>,
    groups: BTreeMap<&'a str, Node<'a>>,
}

/// Renders the client and the `urls` helper.
pub(crate) fn render(
    plans: &[EndpointPlan],
    types: &Types,
    exporter: &Typescript,
    config: &Config,
    decode_error: bool,
    tagged: &[String],
) -> Result<String, Error> {
    let tree = build(plans)?;

    let mut out = String::new();
    for name in tagged {
        write!(
            out,
            "/** The `_tag` error body. */\nexport type {name} = {{ _tag: {} }};\n\n",
            ts_string(name)
        )
        .expect("writing to a String cannot fail");
    }
    if decode_error {
        out.push_str(
            "/** The `400` body sent when a request cannot be decoded. */\nexport type DecodeError = {\n  message: string;\n  location: \"path\" | \"query\" | \"headers\" | \"body\";\n};\n\n",
        );
    }
    out.push_str(PRELUDE);
    out.push('\n');

    out.push_str(
        "/** The relative URL of every endpoint, without a base URL. */\nexport const urls = ",
    );
    render_urls(&tree, 0, types, exporter, config, true, ";", &mut out)?;
    out.push('\n');

    out.push_str(
        "/**\n * Creates a typed client for the router.\n *\n * Each method resolves to a discriminated union over the endpoint's declared\n * responses and errors. Transport failures reject.\n */\nexport function createClient(options: {\n  baseUrl: string;\n  fetch?: typeof globalThis.fetch;\n  headers?: globalThis.HeadersInit | (() => globalThis.HeadersInit);\n}) {\n  const __base = options.baseUrl.replace(/\\/+$/, \"\");\n  const __fetch = options.fetch ?? globalThis.fetch;\n  const __globalHeaders = (): globalThis.HeadersInit | undefined =>\n    typeof options.headers === \"function\" ? options.headers() : options.headers;\n  return ",
    );
    let mut object = String::new();
    render_client(&tree, 2, types, exporter, config, true, ";", &mut object)?;
    out.push_str(object.trim_start_matches(' '));
    out.push_str("}\n");

    Ok(out)
}

/// Builds the endpoint tree, rejecting a root endpoint and group that share a
/// key.
fn build(plans: &[EndpointPlan]) -> Result<Node<'_>, Error> {
    let mut root = Node::default();
    for plan in plans {
        match &plan.namespace {
            None => {
                if root.groups.contains_key(plan.id.as_str()) {
                    return Err(collision(&plan.id, "an endpoint", "a group"));
                }
                if root.endpoints.insert(plan.id.as_str(), plan).is_some() {
                    return Err(collision(&plan.id, "an endpoint", "another endpoint"));
                }
            }
            Some(namespace) => {
                if root.endpoints.contains_key(namespace.as_str()) {
                    return Err(collision(namespace, "an endpoint", "a group"));
                }
                root.groups
                    .entry(namespace.as_str())
                    .or_default()
                    .endpoints
                    .insert(plan.id.as_str(), plan);
            }
        }
    }
    for id in root.endpoints.keys() {
        if root.groups.contains_key(id) {
            return Err(collision(id, "an endpoint", "a group"));
        }
    }
    Ok(root)
}

fn collision(name: &str, first: &str, second: &str) -> Error {
    Error::NameCollision {
        name: name.to_owned(),
        first: first.to_owned(),
        second: second.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_urls(
    node: &Node<'_>,
    indent: usize,
    types: &Types,
    exporter: &Typescript,
    config: &Config,
    open: bool,
    suffix: &str,
    out: &mut String,
) -> Result<(), Error> {
    if open {
        push_line(out, indent, "{");
    }
    for (id, plan) in &node.endpoints {
        let mut call = format!("__ruseUrl({}", ts_string(&plan.path));
        let mut params = Vec::new();
        if let Some(schema) = plan.path_schema {
            params.push(format!(
                "path: {}",
                type_of(exporter, types, schema, config)?
            ));
            call.push_str(", args.path");
            if plan.query_schema.is_some() {
                call.push_str(", args.query");
            }
        } else if plan.query_schema.is_some() {
            call.push_str(", undefined, args.query");
        }
        if let Some(schema) = plan.query_schema {
            params.push(format!(
                "query?: {}",
                type_of(exporter, types, schema, config)?
            ));
        }
        call.push(')');

        let args = if params.is_empty() {
            "()".to_owned()
        } else {
            format!("(args: {{ {} }})", params.join("; "))
        };
        push_line(
            out,
            indent + 2,
            &format!("[{}]: {args} => {call},", ts_string(id)),
        );
    }
    for (id, group) in &node.groups {
        push_indent(out, indent + 2);
        writeln!(out, "[{}]: {{", ts_string(id)).expect("writing to a String cannot fail");
        render_urls(group, indent + 2, types, exporter, config, false, ",", out)?;
    }
    push_line(out, indent, &format!("}}{suffix}"));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_client(
    node: &Node<'_>,
    indent: usize,
    types: &Types,
    exporter: &Typescript,
    config: &Config,
    open: bool,
    suffix: &str,
    out: &mut String,
) -> Result<(), Error> {
    if open {
        push_line(out, indent, "{");
    }
    for plan in node.endpoints.values() {
        render_method(plan, indent + 2, types, exporter, config, out)?;
    }
    for (id, group) in &node.groups {
        push_indent(out, indent + 2);
        writeln!(out, "[{}]: {{", ts_string(id)).expect("writing to a String cannot fail");
        render_client(group, indent + 2, types, exporter, config, false, ",", out)?;
    }
    push_line(out, indent, &format!("}}{suffix}"));
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn render_method(
    plan: &EndpointPlan,
    indent: usize,
    types: &Types,
    exporter: &Typescript,
    config: &Config,
    out: &mut String,
) -> Result<(), Error> {
    let has_args = plan.path_schema.is_some()
        || plan.query_schema.is_some()
        || plan.headers_schema.is_some()
        || plan.payload.is_some();

    let mut fields = Vec::new();
    if let Some(schema) = plan.path_schema {
        fields.push(format!(
            "path: {}",
            type_of(exporter, types, schema, config)?
        ));
    }
    if let Some(schema) = plan.query_schema {
        fields.push(format!(
            "query?: {}",
            type_of(exporter, types, schema, config)?
        ));
    }
    if let Some(schema) = plan.headers_schema {
        fields.push(format!(
            "headers?: {}",
            type_of(exporter, types, schema, config)?
        ));
    }
    if let Some(payload) = &plan.payload {
        let ty = match payload.value {
            BodyValue::Structured(_) => body_type(exporter, types, payload.value, config)?,
            BodyValue::Text => "string".into(),
            BodyValue::Binary => "globalThis.Blob | globalThis.Uint8Array".into(),
        };
        fields.push(format!("payload: {ty}"));
    }
    if has_args {
        fields.push("init?: globalThis.RequestInit".into());
    }

    push_line(
        out,
        indent,
        &format!(
            "/** `{} {}` (`{}`). */",
            plan.method.as_str(),
            sanitize(&plan.path),
            sanitize(&plan.operation_id)
        ),
    );
    let params = if has_args {
        format!("args: {{ {} }}", fields.join("; "))
    } else {
        "init?: globalThis.RequestInit".into()
    };
    push_line(
        out,
        indent,
        &format!("[{}]: async ({params}) => {{", ts_string(&plan.id)),
    );
    let inner = indent + 2;
    push_line(
        out,
        inner,
        if has_args {
            "const __init = args.init;"
        } else {
            "const __init = init;"
        },
    );
    push_line(
        out,
        inner,
        "const __headers = __ruseHeaders(__globalHeaders(), __init?.headers);",
    );
    if plan.headers_schema.is_some() {
        push_line(
            out,
            inner,
            "for (const [__key, __value] of __ruseTypedHeaders(args.headers)) __headers.set(__key, __value);",
        );
    }
    if let Some(payload) = &plan.payload {
        let body = match payload.encoding {
            Encoding::Json => "JSON.stringify(args.payload)",
            Encoding::Form => "__ruseFormBody(args.payload)",
            Encoding::Text | Encoding::Binary => "args.payload",
        };
        push_line(out, inner, &format!("const __body = {body};"));
        push_line(
            out,
            inner,
            &format!(
                "if (!__headers.has(\"content-type\")) __headers.set(\"content-type\", {});",
                ts_string(payload.content_type)
            ),
        );
    }
    let mut url = format!("__ruseUrl({}", ts_string(&plan.path));
    if plan.path_schema.is_some() {
        url.push_str(", args.path");
        if plan.query_schema.is_some() {
            url.push_str(", args.query");
        }
    } else if plan.query_schema.is_some() {
        url.push_str(", undefined, args.query");
    }
    url.push(')');
    push_line(out, inner, &format!("const __url = {url};"));

    push_line(
        out,
        inner,
        "const __response = await __fetch(__base + __url, {",
    );
    push_line(out, inner + 2, "...__init,");
    push_line(
        out,
        inner + 2,
        &format!("method: {},", ts_string(plan.method.as_str())),
    );
    push_line(out, inner + 2, "headers: __headers,");
    if plan.payload.is_some() {
        push_line(out, inner + 2, "body: __body,");
    }
    push_line(out, inner, "});");
    push_line(out, inner, "switch (__response.status) {");
    for response in &plan.responses {
        render_response_case(response, true, inner + 2, types, exporter, config, out)?;
    }
    for response in &plan.errors {
        render_response_case(response, false, inner + 2, types, exporter, config, out)?;
    }
    render_decode_error_case(plan, inner + 2, types, exporter, config, out)?;
    push_line(out, inner + 2, "default: {");
    push_line(out, inner + 4, "return {");
    push_line(out, inner + 6, "ok: false as const,");
    push_line(out, inner + 6, "status: __response.status,");
    push_line(
        out,
        inner + 6,
        "error: (await __response.text()) as unknown,",
    );
    push_line(out, inner + 6, "response: __response,");
    push_line(out, inner + 4, "};");
    push_line(out, inner + 2, "}");
    push_line(out, inner, "}");
    push_line(out, inner, "throw new globalThis.Error(\"unreachable\");");
    push_line(out, indent, "},");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_response_case(
    response: &ResponsePlan,
    success: bool,
    indent: usize,
    types: &Types,
    exporter: &Typescript,
    config: &Config,
    out: &mut String,
) -> Result<(), Error> {
    push_line(out, indent, &format!("case {}: {{", response.status));
    let (statement, value) = decode_value(response, indent + 4, types, exporter, config)?;
    if let Some(statement) = statement {
        push_line(out, indent + 2, &statement);
    }
    push_line(out, indent + 2, "return {");
    push_line(
        out,
        indent + 4,
        if success {
            "ok: true as const,"
        } else {
            "ok: false as const,"
        },
    );
    push_line(
        out,
        indent + 4,
        &format!("status: {} as const,", response.status),
    );
    push_line(
        out,
        indent + 4,
        &format!("{}: {value},", if success { "value" } else { "error" }),
    );
    if let Some(schema) = response.headers {
        let fields = render::fields(types, schema, config)?;
        if !fields.is_empty() {
            let ty = type_of(exporter, types, schema, config)?;
            let object = render::header_object(&fields, indent + 4);
            push_line(out, indent + 4, &format!("headers: {object} as {ty},"));
        }
    }
    push_line(out, indent + 4, "response: __response,");
    push_line(out, indent + 2, "};");
    push_line(out, indent, "}");
    Ok(())
}

/// Decodes a response body, returning a statement to run first and the value
/// expression.
fn decode_value(
    response: &ResponsePlan,
    indent: usize,
    types: &Types,
    exporter: &Typescript,
    config: &Config,
) -> Result<(Option<String>, String), Error> {
    let Some(value) = response.value else {
        return Ok((None, "undefined".into()));
    };
    match value {
        BodyValue::Text => Ok((None, "await __response.text()".into())),
        BodyValue::Binary => Ok((
            None,
            "new globalThis.Uint8Array(await __response.arrayBuffer())".into(),
        )),
        BodyValue::Structured(schema) => {
            let ty = type_of(exporter, types, schema, config)?;
            if response.media.len() == 1 {
                match response.media[0].1 {
                    Encoding::Json => Ok((None, format!("(await __response.json()) as {ty}"))),
                    Encoding::Form => {
                        let fields = render::fields(types, schema, config)?;
                        if fields.is_empty() {
                            Ok((
                                None,
                                format!(
                                    "(await __ruseFormDecode(await __response.text())) as {ty}"
                                ),
                            ))
                        } else {
                            let object = render::form_object(&fields, indent);
                            Ok((
                                Some(
                                    "const __form = __ruseFormDecode(await __response.text());"
                                        .into(),
                                ),
                                format!("{object} as {ty}"),
                            ))
                        }
                    }
                    Encoding::Text => Ok((None, "await __response.text()".into())),
                    Encoding::Binary => Ok((
                        None,
                        "new globalThis.Uint8Array(await __response.arrayBuffer())".into(),
                    )),
                }
            } else {
                let media = response
                    .media
                    .iter()
                    .map(|(content_type, encoding)| {
                        format!(
                            "[{}, {}]",
                            ts_string(content_type),
                            ts_string(encoding.kind())
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok((
                    None,
                    format!(
                        "(await __ruseBody(__response, [{media}] as [string, string][])) as {ty}"
                    ),
                ))
            }
        }
    }
}

fn render_decode_error_case(
    plan: &EndpointPlan,
    indent: usize,
    types: &Types,
    exporter: &Typescript,
    config: &Config,
    out: &mut String,
) -> Result<(), Error> {
    let (status, value) = match &plan.decode_error {
        DecodeErrorPlan::Default => (400, None),
        DecodeErrorPlan::Replacement { status, value } => (*status, *value),
    };
    if declared_status(plan, status) {
        return Ok(());
    }
    push_line(out, indent, &format!("case {status}: {{"));
    let value = match value {
        None if matches!(&plan.decode_error, DecodeErrorPlan::Default) => {
            "(await __response.json()) as DecodeError".to_owned()
        }
        None => "undefined".to_owned(),
        Some(BodyValue::Structured(schema)) => {
            format!(
                "(await __response.json()) as {}",
                type_of(exporter, types, schema, config)?
            )
        }
        Some(BodyValue::Text) => "await __response.text()".to_owned(),
        Some(BodyValue::Binary) => {
            "new globalThis.Uint8Array(await __response.arrayBuffer())".to_owned()
        }
    };
    push_line(out, indent + 2, "return {");
    push_line(out, indent + 4, "ok: false as const,");
    push_line(out, indent + 4, &format!("status: {status} as const,"));
    push_line(out, indent + 4, &format!("error: {value},"));
    push_line(out, indent + 4, "response: __response,");
    push_line(out, indent + 2, "};");
    push_line(out, indent, "}");
    Ok(())
}

fn declared_status(plan: &EndpointPlan, status: u16) -> bool {
    plan.responses
        .iter()
        .chain(&plan.errors)
        .any(|response| response.status == status)
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn push_line(out: &mut String, indent: usize, text: &str) {
    push_indent(out, indent);
    out.push_str(text);
    out.push('\n');
}

/// Escapes a comment so it can't close the generated `JSDoc`.
fn sanitize(value: &str) -> String {
    value.replace("*/", "* /").replace('\n', " ")
}

/// A TypeScript string literal.
fn ts_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

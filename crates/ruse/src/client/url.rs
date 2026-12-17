//! Building URLs and serializing request parts.

use serde::Serialize;

use crate::{Endpoint, input::InputType, middleware::Stack};

impl<In, Out, Err, G> Endpoint<In, Out, Err, G>
where
    G: Stack,
    In: InputType,
    In::Path: Serialize,
    In::Query: Serialize,
{
    /// The endpoint's relative URL with `path` and `query` filled in.
    ///
    /// This is the URL the client requests, without a base URL. Use it for
    /// links, redirects and `Location` headers, so they stay in step with
    /// the route:
    ///
    /// ```
    /// use ruse::{Endpoint, Path, Query, response};
    /// use serde::{Deserialize, Serialize};
    /// use specta::Type;
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct UserPath {
    ///     id: String,
    /// }
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct Fields {
    ///     field: Vec<String>,
    ///     limit: Option<u32>,
    /// }
    ///
    /// const GET_USER: Endpoint<(Path<UserPath>, Query<Fields>), response::Ok<String>> =
    ///     Endpoint::get("getUser", "/users/:id");
    ///
    /// let url = GET_USER.url(
    ///     &UserPath { id: "a b".to_owned() },
    ///     &Fields { field: vec!["name".to_owned(), "email".to_owned()], limit: None },
    /// );
    /// assert_eq!(url, "/users/a%20b?field=name&field=email");
    /// ```
    ///
    /// Path parameters are percent-encoded, and a `Vec` in the query becomes a
    /// repeated key. `.` and `..` are encoded as `%2E` and `%2E%2E`, so a
    /// parameter always stays one literal path segment. For an endpoint
    /// without a path or query type, pass `&()`.
    ///
    /// The path is the endpoint's own, including
    /// [`Endpoint::prefix`](crate::Endpoint::prefix), not a group or `nest`
    /// prefix; the client resolves those with
    /// [`Routes`](crate::client::Routes).
    ///
    /// A value that can't be encoded, such as a list in a path type or a
    /// nested value in the query, makes this return an empty string, because
    /// the signature has no way to report the error. Use
    /// [`try_url`](Self::try_url) to get the error instead.
    pub fn url(&self, path: &In::Path, query: &In::Query) -> String {
        self.try_url(path, query).unwrap_or_default()
    }

    /// The endpoint's relative URL with `path` and `query` filled in.
    ///
    /// This is [`url`](Self::url) with the encoding error reported instead of
    /// producing an empty URL. A path parameter is one segment, so a list or a
    /// nested value in a path type is an error here (and a router that
    /// declares one fails validation).
    ///
    /// # Errors
    ///
    /// Fails when a path or query value isn't a scalar the URL can encode.
    ///
    /// # Examples
    ///
    /// ```
    /// use ruse::{Endpoint, Path, response};
    /// use serde::{Deserialize, Serialize};
    /// use specta::Type;
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct FilePath {
    ///     name: String,
    /// }
    ///
    /// #[derive(Deserialize, Serialize, Type)]
    /// struct ListPath {
    ///     names: Vec<String>,
    /// }
    ///
    /// const GET_FILE: Endpoint<Path<FilePath>, response::Ok<String>> =
    ///     Endpoint::get("getFile", "/files/:name");
    /// const BAD: Endpoint<Path<ListPath>, response::Ok<String>> =
    ///     Endpoint::get("bad", "/lists/:names");
    ///
    /// // `..` stays one literal segment.
    /// let url = GET_FILE.try_url(&FilePath { name: "..".to_owned() }, &());
    /// assert_eq!(url.unwrap(), "/files/%2E%2E");
    ///
    /// // A list can't be one path segment.
    /// assert!(BAD.try_url(&ListPath { names: vec!["a".to_owned()] }, &()).is_err());
    /// ```
    pub fn try_url(&self, path: &In::Path, query: &In::Query) -> Result<String, String> {
        let (pattern, _) = self.resolved_path();
        let path_pairs = path_pairs(path)?;
        let query_pairs = query_pairs(query)?;
        Ok(join(&pattern, &path_pairs, &query_pairs))
    }
}

/// The path with each `:name` replaced by the matching value, plus its
/// query string.
pub(crate) fn join(pattern: &str, path: &[(String, String)], query: &[(String, String)]) -> String {
    let mut url = String::with_capacity(pattern.len() + 16);
    for (index, segment) in pattern.split('/').enumerate() {
        if index > 0 {
            url.push('/');
        }
        match segment.strip_prefix(':') {
            Some(name) => {
                let value = path
                    .iter()
                    .find(|(field, _)| field == name)
                    .map_or("", |(_, value)| value);
                encode_path(value, &mut url);
            }
            None => url.push_str(segment),
        }
    }
    if !url.starts_with('/') {
        url.insert(0, '/');
    }
    push_query(&mut url, query);
    url
}

/// Appends `?key=value&..` when `pairs` isn't empty.
fn push_query(url: &mut String, pairs: &[(String, String)]) {
    for (index, (key, value)) in pairs.iter().enumerate() {
        url.push(if index == 0 { '?' } else { '&' });
        crate::codec::form_encode(key, url);
        url.push('=');
        crate::codec::form_encode(value, url);
    }
}

/// Percent-encodes one path segment, keeping only unreserved characters.
fn encode_path(value: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    // `.` and `..` are path navigation rather than literal segments, so a
    // client, proxy or server that resolves them would change the URL. Encode
    // the dots to keep the value one literal segment.
    if value == "." || value == ".." {
        for _ in 0..value.len() {
            out.push_str("%2E");
        }
        return;
    }
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => {
                out.push('%');
                out.push(char::from(HEX[usize::from(byte >> 4)]));
                out.push(char::from(HEX[usize::from(byte & 0xf)]));
            }
        }
    }
}

/// The path parameters' string values, one per field.
///
/// A `None` becomes an empty segment: a path parameter isn't optional, and
/// validation rejects a path type that doesn't cover one.
pub(crate) fn path_pairs<T: Serialize>(value: &T) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for (name, value) in fields(value)? {
        let value = match value {
            serde_json::Value::Null => String::new(),
            serde_json::Value::String(value) => value,
            serde_json::Value::Number(value) => value.to_string(),
            serde_json::Value::Bool(value) => value.to_string(),
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                return Err(format!("the path parameter `{name}` is not a scalar"));
            }
        };
        pairs.push((name, value));
    }
    Ok(pairs)
}

/// The query parameters' string values, with a `Vec` expanded to repeated
/// keys and a `None` skipped.
pub(crate) fn query_pairs<T: Serialize>(value: &T) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for (name, value) in fields(value)? {
        match value {
            serde_json::Value::Null => {}
            serde_json::Value::Array(values) => {
                for value in values {
                    pairs.push((name.clone(), scalar(&name, value)?));
                }
            }
            value => pairs.push((name.clone(), scalar(&name, value)?)),
        }
    }
    Ok(pairs)
}

fn scalar(name: &str, value: serde_json::Value) -> Result<String, String> {
    match value {
        serde_json::Value::String(value) => Ok(value),
        serde_json::Value::Number(value) => Ok(value.to_string()),
        serde_json::Value::Bool(value) => Ok(value.to_string()),
        serde_json::Value::Null => Ok(String::new()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            Err(format!("the query parameter `{name}` is not a scalar"))
        }
    }
}

/// The fields of a flat struct, or none for `()`.
fn fields<T: Serialize>(value: &T) -> Result<Vec<(String, serde_json::Value)>, String> {
    match serde_json::to_value(value).map_err(|error| error.to_string())? {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Object(fields) => {
            // A stable order keeps URLs reproducible regardless of the map
            // implementation `serde_json` was built with.
            let mut fields = fields.into_iter().collect::<Vec<_>>();
            fields.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(fields)
        }
        _ => Err("a request part must serialize to a struct or map".to_owned()),
    }
}

/// The typed headers as name/value pairs.
///
/// A header value that can't be serialized is an error rather than a
/// silently missing header.
pub(crate) fn header_pairs<T: Serialize>(value: &T) -> Result<Vec<(String, String)>, String> {
    crate::codec::try_header_pairs(value)
}

/// Appends a relative URL to `base_url`.
pub(crate) fn absolute_url(base_url: &str, relative: &str) -> String {
    let mut url = String::with_capacity(base_url.len() + relative.len() + 1);
    url.push_str(base_url);
    if !relative.starts_with('/') {
        url.push('/');
    }
    url.push_str(relative);
    url
}

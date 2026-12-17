//! Decoding request parts from name/value pairs.
//!
//! Path, query, header and form values arrive as strings and are decoded with
//! serde through the deserializers here.

use std::borrow::Cow;

use http::HeaderMap;
use serde::{
    Deserializer, Serialize,
    de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor, value::CowStrDeserializer},
};
use specta::{
    Type, Types,
    datatype::{DataType, Field, Fields, NamedReferenceType, Reference},
};

use crate::meta::Schema;

/// Decodes a request part from name/value pairs.
///
/// `schema` is `T`'s definition when the caller has it, and `None` when it
/// doesn't. It's what names the fields that are lists, so a list field that
/// is absent from the pairs decodes as an empty list: an empty `Vec` is sent
/// as no key at all, so a missing key isn't an error.
pub(crate) fn from_pairs<T: DeserializeOwned>(
    pairs: Vec<(String, String)>,
    schema: Option<Schema>,
) -> Result<T, String> {
    let lists = schema.map(crate::validate::list_fields).unwrap_or_default();
    from_pairs_with(pairs, &lists)
}

/// Decodes a request part from name/value pairs using precomputed list fields.
pub(crate) fn from_pairs_with<T: DeserializeOwned>(
    pairs: Vec<(String, String)>,
    lists: &[String],
) -> Result<T, String> {
    let mut entries = Entries::Empty;
    for (name, value) in pairs {
        push_pair(&mut entries, Cow::Owned(name), Cow::Owned(value));
    }
    T::deserialize(Pairs::new(entries, false, lists)).map_err(|error| error.to_string())
}

/// Decodes a request part from borrowed name/value pairs.
pub(crate) fn from_pairs_iter<'a, T: DeserializeOwned>(
    pairs: impl IntoIterator<Item = (Cow<'a, str>, Cow<'a, str>)>,
    lists: &'a [String],
) -> Result<T, String> {
    let mut entries = Entries::Empty;
    for (name, value) in pairs {
        push_pair(&mut entries, name, value);
    }
    T::deserialize(Pairs::new(entries, false, lists)).map_err(|error| error.to_string())
}

/// Decodes a query string into `T`, borrowing names and values that need no
/// percent decoding.
pub(crate) fn from_query_with<T: DeserializeOwned>(
    query: &str,
    lists: &[String],
) -> Result<T, String> {
    let entries = query_entries(query);
    T::deserialize(Pairs::new(entries, false, lists)).map_err(|error| error.to_string())
}

/// Decodes the request's typed headers from `T`'s own definition.
///
/// The server has the endpoint's metadata already and calls
/// [`from_headers_with`] instead.
pub(crate) fn from_headers<T: DeserializeOwned + Type + 'static>(
    headers: &HeaderMap,
) -> Result<T, String> {
    from_headers_with(headers, Some(Schema::of::<T>()))
}

/// Decodes the request's typed headers.
///
/// Only the headers the type declares are read: every other header, such as
/// `content-type` or `content-length`, is left out of the value, so a
/// `#[serde(deny_unknown_fields)]` struct decodes a request or response that
/// carries them.
///
/// Field names are matched against the lower-case header names `http`
/// stores. A repeated header is combined into one comma-separated value, as
/// RFC 9110 recommends, so a list field reads every element and a scalar
/// field sees the combination. A list field also splits one line on commas,
/// trimming the whitespace after each one.
///
/// A list field with no header decodes as an empty list, because a client
/// sends an empty list as no header.
///
/// A declared header whose value isn't valid UTF-8 can't be decoded, so it
/// fails the whole header part. The message names the header. A header the
/// type doesn't declare is never read, so its encoding doesn't matter.
pub(crate) fn from_headers_with<T: DeserializeOwned>(
    headers: &HeaderMap,
    schema: Option<Schema>,
) -> Result<T, String> {
    // Only the headers `T` declares are decoded. A struct with
    // `#[serde(deny_unknown_fields)]` then ignores the request's or
    // response's other headers, such as `content-type` and `content-length`,
    // exactly as a body's decoder ignores the parts of the request it doesn't
    // model.
    let fields = schema.and_then(header_fields);
    let lists = schema.map(crate::validate::list_fields).unwrap_or_default();
    from_headers_with_fields::<T>(headers, fields.as_deref(), &lists)
}

/// Decodes typed headers using precomputed field and list metadata.
pub(crate) fn from_headers_with_fields<T: DeserializeOwned>(
    headers: &HeaderMap,
    fields: Option<&[String]>,
    lists: &[String],
) -> Result<T, String> {
    let entries = header_entries(headers, fields)?;
    T::deserialize(Pairs::new(entries, true, lists)).map_err(|error| error.to_string())
}

/// The header names a typed headers struct declares, in serde's wire form.
///
/// A type that isn't a flat struct has no names, and every header is decoded
/// for it. The names are matched against the lower-case names `http` stores,
/// so a declaration's field names have to be lowercase (validation checks
/// that).
pub(crate) fn header_fields(schema: Schema) -> Option<Vec<String>> {
    let mut types = Types::default();
    let data_type = schema.data_type(&mut types);
    let types = types.format(&specta_serde::Format).ok()?;
    struct_fields(&data_type, &types)
        .map(|fields| fields.into_iter().map(|(name, _)| name).collect())
}

/// The request's or response's headers as one combined value per name, in a
/// stable order.
///
/// `fields`, when present, is the set of header names the typed headers
/// struct declares; every other header is skipped before its value is read,
/// so a header that isn't valid UTF-8 only fails when the declaration reads
/// it.
fn header_entries<'a>(
    headers: &'a HeaderMap,
    fields: Option<&[String]>,
) -> Result<Entries<'a>, String> {
    let mut entries = Entries::Empty;
    for (name, value) in headers {
        if fields.is_some_and(|fields| !fields.iter().any(|field| field == name.as_str())) {
            continue;
        }
        let value = value
            .to_str()
            .map_err(|_| format!("the `{}` header value is not valid UTF-8", name.as_str()))?;
        push_header(
            &mut entries,
            Cow::Borrowed(name.as_str()),
            Cow::Borrowed(value),
        );
    }
    Ok(entries)
}

/// The fields of a flat struct, or `None` when `data_type` isn't one.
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

/// Parses a query string into decoded name/value pairs.
///
/// Repeated keys stay separate pairs, `+` becomes a space and percent escapes
/// are decoded.
pub(crate) fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (form_decode(name), form_decode(value))
        })
        .collect()
}

fn query_entries(query: &str) -> Entries<'_> {
    let mut entries = Entries::Empty;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        push_pair(&mut entries, form_decode_cow(name), form_decode_cow(value));
    }
    entries
}

/// Decodes percent escapes in a path segment, borrowing when there are none.
pub(crate) fn path_decode_cow(segment: &str) -> Cow<'_, str> {
    if !segment.as_bytes().contains(&b'%') {
        return Cow::Borrowed(segment);
    }
    Cow::Owned(percent_decode(segment, false))
}

/// Decodes percent escapes in a cookie value.
pub(crate) fn cookie_decode(value: &str) -> String {
    percent_decode(value, false)
}

fn form_decode(value: &str) -> String {
    percent_decode(value, true)
}

fn form_decode_cow(value: &str) -> Cow<'_, str> {
    if !value
        .as_bytes()
        .iter()
        .any(|&byte| byte == b'%' || byte == b'+')
    {
        return Cow::Borrowed(value);
    }
    Cow::Owned(percent_decode(value, true))
}

fn percent_decode(value: &str, plus_is_space: bool) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                // Decode on bytes, not chars: a `%` may be followed by a
                // multi-byte character, and an invalid escape stays literal.
                let escape = hex(bytes[index + 1]).zip(hex(bytes[index + 2]));
                let Some((high, low)) = escape else {
                    out.push(b'%');
                    index += 1;
                    continue;
                };
                out.push(high << 4 | low);
                index += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// Turns serialized typed response headers into header name/value pairs.
///
/// Non-string scalar values are stringified, a list is joined with `", "`
/// (which is what the TypeScript client splits on), and nulls and nested
/// objects are skipped because they have no single header representation.
/// An empty list omits its header, and a client decodes that as an empty
/// list.
pub(crate) fn header_pairs<T: Serialize + ?Sized>(headers: &T) -> Vec<(String, String)> {
    try_header_pairs(headers).unwrap_or_default()
}

/// Turns serialized typed headers into header name/value pairs, reporting a
/// value that can't be serialized.
///
/// The client uses this so a header value that fails to serialize is a
/// request encoding error rather than a silently missing header. The server
/// uses the infallible [`header_pairs`]: a response header that can't be
/// serialized is skipped, because the response is already being sent.
pub(crate) fn try_header_pairs<T: Serialize + ?Sized>(
    headers: &T,
) -> Result<Vec<(String, String)>, String> {
    let value = serde_json::to_value(headers).map_err(|error| error.to_string())?;
    let fields = match value {
        serde_json::Value::Null => return Ok(Vec::new()),
        serde_json::Value::Object(fields) => fields,
        _ => return Err("a typed headers value must serialize to a struct or map".to_owned()),
    };
    Ok(fields
        .into_iter()
        .filter_map(|(name, value)| header_value(&value).map(|value| (name, value)))
        .collect())
}

fn header_value(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Array(values) => {
            let values = values.iter().filter_map(header_value).collect::<Vec<_>>();
            (!values.is_empty()).then(|| values.join(", "))
        }
        serde_json::Value::Null | serde_json::Value::Object(_) => None,
    }
}

/// One hex digit, or `None` when `byte` isn't one.
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// One field's values: a single value is kept inline, and only a repeated key
/// allocates a list.
enum Values<'a> {
    One(Cow<'a, str>),
    Many(Vec<Cow<'a, str>>),
}

impl<'a> Values<'a> {
    fn push(&mut self, value: Cow<'a, str>) {
        match self {
            Self::One(first) => {
                let first = std::mem::replace(first, Cow::Borrowed(""));
                *self = Self::Many(vec![first, value]);
            }
            Self::Many(values) => values.push(value),
        }
    }

    fn combine(&mut self, value: &str) {
        let existing = match self {
            Self::One(value) => value,
            Self::Many(_) => unreachable!("combined headers have one value"),
        };
        let mut combined = String::with_capacity(existing.len() + 2 + value.len());
        combined.push_str(existing);
        combined.push_str(", ");
        combined.push_str(value);
        *existing = Cow::Owned(combined);
    }

    fn into_strings(self, split_commas: bool) -> Strings<'a> {
        Strings {
            values: ValueStrings::from_values(self),
            split_commas,
        }
    }
}

/// Name/value entries, keeping the common empty and single-entry cases inline.
enum Entries<'a> {
    Empty,
    One(Cow<'a, str>, Cow<'a, str>),
    Many(Vec<(Cow<'a, str>, Values<'a>)>),
}

impl Entries<'_> {
    fn contains(&self, name: &str) -> bool {
        match self {
            Self::Empty => false,
            Self::One(existing, _) => existing == name,
            Self::Many(entries) => entries.iter().any(|(existing, _)| existing == name),
        }
    }
}

fn push_pair<'a>(entries: &mut Entries<'a>, name: Cow<'a, str>, value: Cow<'a, str>) {
    match entries {
        Entries::Empty => *entries = Entries::One(name, value),
        Entries::One(first_name, first_value) => {
            if *first_name == name {
                let first_value = std::mem::replace(first_value, Cow::Borrowed(""));
                *entries = Entries::Many(vec![(
                    std::mem::replace(first_name, Cow::Borrowed("")),
                    Values::Many(vec![first_value, value]),
                )]);
            } else {
                let first_name = std::mem::replace(first_name, Cow::Borrowed(""));
                let first_value = std::mem::replace(first_value, Cow::Borrowed(""));
                *entries = Entries::Many(vec![
                    (first_name, Values::One(first_value)),
                    (name, Values::One(value)),
                ]);
            }
        }
        Entries::Many(list) => match list.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, values)) => values.push(value),
            None => list.push((name, Values::One(value))),
        },
    }
}

fn push_header<'a>(entries: &mut Entries<'a>, name: Cow<'a, str>, value: Cow<'a, str>) {
    match entries {
        Entries::Empty => *entries = Entries::One(name, value),
        Entries::One(first_name, first_value) => {
            if *first_name == name {
                let mut combined = String::with_capacity(first_value.len() + 2 + value.len());
                combined.push_str(first_value);
                combined.push_str(", ");
                combined.push_str(&value);
                *first_value = Cow::Owned(combined);
            } else {
                let first_name = std::mem::replace(first_name, Cow::Borrowed(""));
                let first_value = std::mem::replace(first_value, Cow::Borrowed(""));
                *entries = Entries::Many(vec![
                    (first_name, Values::One(first_value)),
                    (name, Values::One(value)),
                ]);
            }
        }
        Entries::Many(list) => match list.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, values)) => values.combine(&value),
            None => list.push((name, Values::One(value))),
        },
    }
}

/// A map of string values with repeated keys grouped in order.
struct Pairs<'a> {
    entries: Entries<'a>,
    /// Whether a list value is split on commas, as typed headers are.
    split_commas: bool,
    /// The fields that decode as an empty list when absent.
    lists: &'a [String],
}

impl<'a> Pairs<'a> {
    fn new(entries: Entries<'a>, split_commas: bool, lists: &'a [String]) -> Self {
        Self {
            entries,
            split_commas,
            lists,
        }
    }
}

impl<'de> Deserializer<'de> for Pairs<'_> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(PairsMap::new(self.entries, Vec::new(), self.split_commas))
    }

    /// Decodes a struct, filling its absent list fields with empty lists.
    ///
    /// A field with a serde default is never filled in, so its default
    /// applies, and an `Option` is left absent, so it stays `None`.
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        let absent = absent_lists(self.lists, &self.entries, fields);
        visitor.visit_map(PairsMap::new(self.entries, absent, self.split_commas))
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf seq tuple tuple_struct enum identifier ignored_any
    }
}

/// The list fields `fields` declares that `entries` leaves out.
///
/// Only a variable-length list is filled in: an `Option` stays `None` and a
/// field with a serde default keeps it.
fn absent_lists(
    lists: &[String],
    entries: &Entries<'_>,
    fields: &'static [&'static str],
) -> Vec<&'static str> {
    if lists.is_empty() {
        return Vec::new();
    }
    let missing = |name: &str| !entries.contains(name);
    if fields.iter().all(|name| !missing(name)) {
        return Vec::new();
    }
    fields
        .iter()
        .filter(|name| missing(name) && lists.iter().any(|list| list == *name))
        .copied()
        .collect()
}

enum EntryIter<'a> {
    Empty,
    One(Option<(Cow<'a, str>, Cow<'a, str>)>),
    Many(std::vec::IntoIter<(Cow<'a, str>, Values<'a>)>),
}

impl<'a> EntryIter<'a> {
    fn next(&mut self) -> Option<(Cow<'a, str>, Values<'a>)> {
        match self {
            Self::Empty => None,
            Self::One(entry) => entry.take().map(|(name, value)| (name, Values::One(value))),
            Self::Many(entries) => entries.next(),
        }
    }
}

struct PairsMap<'a> {
    entries: EntryIter<'a>,
    /// The absent list fields, after every entry.
    absent: std::vec::IntoIter<&'static str>,
    current: Option<Values<'a>>,
    /// Whether the key just yielded is one of `absent`.
    current_absent: bool,
    split_commas: bool,
}

impl<'a> PairsMap<'a> {
    fn new(entries: Entries<'a>, absent: Vec<&'static str>, split_commas: bool) -> Self {
        let entries = match entries {
            Entries::Empty => EntryIter::Empty,
            Entries::One(name, value) => EntryIter::One(Some((name, value))),
            Entries::Many(entries) => EntryIter::Many(entries.into_iter()),
        };
        Self {
            entries,
            absent: absent.into_iter(),
            current: None,
            current_absent: false,
            split_commas,
        }
    }
}

impl<'de> MapAccess<'de> for PairsMap<'_> {
    type Error = de::value::Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: de::DeserializeSeed<'de>,
    {
        if let Some((name, values)) = self.entries.next() {
            self.current = Some(values);
            self.current_absent = false;
            return seed.deserialize(CowStrDeserializer::new(name)).map(Some);
        }
        let Some(name) = self.absent.next() else {
            return Ok(None);
        };
        self.current_absent = true;
        seed.deserialize(CowStrDeserializer::new(Cow::Borrowed(name)))
            .map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: de::DeserializeSeed<'de>,
    {
        if self.current_absent {
            self.current_absent = false;
            return seed.deserialize(Absent);
        }
        let values = self
            .current
            .take()
            .ok_or_else(|| de::Error::custom("value without a key"))?;
        seed.deserialize(values.into_strings(self.split_commas))
    }
}

/// The value of a list field whose key is absent: the empty list.
///
/// [`absent_lists`] only fills in list fields, so anything else reaching here
/// is a caller bug.
struct Absent;

impl<'de> Deserializer<'de> for Absent {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom(
            "the field is absent, and its type is not a list",
        ))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_none()
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(AbsentSeq)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _length: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(AbsentSeq)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _length: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(AbsentSeq)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf map struct enum identifier ignored_any unit unit_struct
        newtype_struct
    }
}

/// No elements.
struct AbsentSeq;

impl<'de> SeqAccess<'de> for AbsentSeq {
    type Error = de::value::Error;

    fn next_element_seed<T>(&mut self, _seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: de::DeserializeSeed<'de>,
    {
        Ok(None)
    }
}

/// One field's values, keeping the single-value case inline.
enum ValueStrings<'a> {
    One(Cow<'a, str>),
    Many(Vec<Cow<'a, str>>),
}

impl<'a> ValueStrings<'a> {
    fn from_values(values: Values<'a>) -> Self {
        match values {
            Values::One(value) => Self::One(value),
            Values::Many(values) => Self::Many(values),
        }
    }

    #[cfg(feature = "multipart")]
    fn from_vec(mut values: Vec<String>) -> ValueStrings<'static> {
        if values.len() == 1 {
            ValueStrings::One(Cow::Owned(values.pop().expect("checked length")))
        } else {
            ValueStrings::Many(values.into_iter().map(Cow::Owned).collect())
        }
    }
}

/// A field value: one string, or several for a repeated key.
pub(crate) struct Strings<'a> {
    values: ValueStrings<'a>,
    /// Whether the values are header lines to split on commas.
    split_commas: bool,
}

impl<'a> Strings<'a> {
    /// The values of one field.
    #[cfg(feature = "multipart")]
    pub(crate) fn new(values: Vec<String>) -> Strings<'static> {
        Strings {
            values: ValueStrings::from_vec(values),
            split_commas: false,
        }
    }

    fn single(self, expected: &str) -> Result<Cow<'a, str>, de::value::Error> {
        match self.values {
            ValueStrings::One(value) => Ok(value),
            ValueStrings::Many(values) => {
                let found = values.len();
                if found == 1 {
                    Ok(values
                        .into_iter()
                        .next()
                        .expect("checked there is one value"))
                } else {
                    Err(de::Error::custom(format!(
                        "expected a single {expected} value, found {found}"
                    )))
                }
            }
        }
    }

    fn parse<T>(self, expected: &str) -> Result<T, de::value::Error>
    where
        T: std::str::FromStr,
    {
        let value = self.single(expected)?;
        value
            .as_ref()
            .parse()
            .map_err(|_| de::Error::custom(format!("invalid {expected}: `{value}`")))
    }
}

impl<'a, 'de> Deserializer<'de> for Strings<'a> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.values {
            ValueStrings::One(value) => match value {
                Cow::Borrowed(value) => visitor.visit_str(value),
                Cow::Owned(value) => visitor.visit_string(value),
            },
            ValueStrings::Many(values) => visitor.visit_seq(StringsSeq {
                values: ValuesIter::Many(values.into_iter()),
            }),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_bool(self.parse("boolean")?)
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i8(self.parse("integer")?)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i16(self.parse("integer")?)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i32(self.parse("integer")?)
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i64(self.parse("integer")?)
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_i128(self.parse("integer")?)
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u8(self.parse("integer")?)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u16(self.parse("integer")?)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u32(self.parse("integer")?)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u64(self.parse("integer")?)
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u128(self.parse("integer")?)
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_f32(self.parse("number")?)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_f64(self.parse("number")?)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let value = self.single("character")?;
        let mut chars = value.chars();
        match (chars.next(), chars.next()) {
            (Some(value), None) => visitor.visit_char(value),
            _ => Err(de::Error::custom(format!(
                "expected a single character, found `{value}`"
            ))),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.single("string")? {
            Cow::Borrowed(value) => visitor.visit_str(value),
            Cow::Owned(value) => visitor.visit_string(value),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let values = if self.split_commas {
            let split = |values: &[Cow<'a, str>]| -> Vec<Cow<'a, str>> {
                values
                    .iter()
                    .flat_map(|value| value.split(','))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| Cow::Owned(value.to_owned()))
                    .collect()
            };
            let values = match &self.values {
                ValueStrings::One(value) => split(std::slice::from_ref(value)),
                ValueStrings::Many(values) => split(values),
            };
            ValuesIter::Many(values.into_iter())
        } else {
            match self.values {
                ValueStrings::One(value) => ValuesIter::One(Some(value)),
                ValueStrings::Many(values) => ValuesIter::Many(values.into_iter()),
            }
        };
        visitor.visit_seq(StringsSeq { values })
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        CowStrDeserializer::new(self.single("enum variant")?)
            .deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        bytes byte_buf unit unit_struct tuple tuple_struct identifier ignored_any struct map
    }
}

enum ValuesIter<'a> {
    One(Option<Cow<'a, str>>),
    Many(std::vec::IntoIter<Cow<'a, str>>),
}

impl<'a> ValuesIter<'a> {
    fn next(&mut self) -> Option<Cow<'a, str>> {
        match self {
            Self::One(value) => value.take(),
            Self::Many(values) => values.next(),
        }
    }
}

struct StringsSeq<'a> {
    values: ValuesIter<'a>,
}

impl<'de> SeqAccess<'de> for StringsSeq<'_> {
    type Error = de::value::Error;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: de::DeserializeSeed<'de>,
    {
        let Some(value) = self.values.next() else {
            return Ok(None);
        };
        seed.deserialize(Strings {
            values: ValueStrings::One(value),
            split_commas: false,
        })
        .map(Some)
    }
}

//! Request decoding and response encoding.
//!
//! Path, query and header values arrive as strings and are decoded with
//! serde; payloads are JSON. Everything here is runtime plumbing behind
//! [`Router::handle`](crate::Router::handle), which is why the types are
//! mostly crate-private.

use std::fmt;

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor},
};

/// Where a request part failed to decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecodeLocation {
    /// The path parameters.
    Path,
    /// The query string.
    Query,
    /// The typed request headers.
    Headers,
    /// The JSON request body.
    Body,
}

impl fmt::Display for DecodeLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Headers => "headers",
            Self::Body => "body",
        })
    }
}

/// A request that could not be decoded.
///
/// It is sent as a `400 Bad Request` JSON body, with `location` naming the
/// part that failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodeError {
    /// What went wrong.
    pub message: String,
    /// The part of the request that failed.
    pub location: DecodeLocation,
}

impl DecodeError {
    pub(crate) fn new(location: DecodeLocation, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            location,
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to decode {}: {}", self.location, self.message)
    }
}

impl std::error::Error for DecodeError {}

/// Decodes a request part from name/value pairs.
pub(crate) fn from_pairs<T: DeserializeOwned>(pairs: Vec<(String, String)>) -> Result<T, String> {
    T::deserialize(Pairs::new(pairs)).map_err(|error| error.to_string())
}

/// Decodes a JSON request body.
pub(crate) fn from_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, String> {
    serde_json::from_slice(body).map_err(|error| error.to_string())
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

/// Decodes percent escapes in a path segment.
pub(crate) fn path_decode(segment: &str) -> String {
    percent_decode(segment, false)
}

fn form_decode(value: &str) -> String {
    percent_decode(value, true)
}

fn percent_decode(value: &str, plus_is_space: bool) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) else {
                    out.push(b'%');
                    index += 1;
                    continue;
                };
                out.push(byte);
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
/// Non-string scalar values are stringified; nulls and nested objects are
/// skipped because they have no single header representation.
pub(crate) fn header_pairs<T: Serialize + ?Sized>(headers: &T) -> Vec<(String, String)> {
    let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(headers) else {
        return Vec::new();
    };
    fields
        .into_iter()
        .filter_map(|(name, value)| header_value(&value).map(|value| (name, value)))
        .collect()
}

fn header_value(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Array(values) => Some(
            values
                .iter()
                .filter_map(header_value)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        serde_json::Value::Null | serde_json::Value::Object(_) => None,
    }
}

/// A map of string values with repeated keys grouped in order.
struct Pairs {
    entries: Vec<(String, Vec<String>)>,
}

impl Pairs {
    fn new(pairs: Vec<(String, String)>) -> Self {
        let mut entries: Vec<(String, Vec<String>)> = Vec::new();
        for (name, value) in pairs {
            match entries.iter_mut().find(|(existing, _)| *existing == name) {
                Some((_, values)) => values.push(value),
                None => entries.push((name, vec![value])),
            }
        }
        Self { entries }
    }
}

impl<'de> Deserializer<'de> for Pairs {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.deserialize_map(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(PairsMap {
            entries: self.entries.into_iter(),
            current: None,
        })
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
        bytes byte_buf seq tuple tuple_struct enum identifier ignored_any struct
    }
}

struct PairsMap {
    entries: std::vec::IntoIter<(String, Vec<String>)>,
    current: Option<Vec<String>>,
}

impl<'de> MapAccess<'de> for PairsMap {
    type Error = de::value::Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: de::DeserializeSeed<'de>,
    {
        let Some((name, values)) = self.entries.next() else {
            return Ok(None);
        };
        self.current = Some(values);
        seed.deserialize(de::value::StringDeserializer::new(name))
            .map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: de::DeserializeSeed<'de>,
    {
        let values = self
            .current
            .take()
            .ok_or_else(|| de::Error::custom("value without a key"))?;
        seed.deserialize(Strings { values })
    }
}

/// A field value: one string, or several for a repeated key.
struct Strings {
    values: Vec<String>,
}

impl Strings {
    fn single(self, expected: &str) -> Result<String, de::value::Error> {
        let found = self.values.len();
        let mut values = self.values.into_iter();
        match values.next() {
            Some(value) if values.next().is_none() => Ok(value),
            _ => Err(de::Error::custom(format!(
                "expected a single {expected} value, found {found}"
            ))),
        }
    }

    fn parse<T>(self, expected: &str) -> Result<T, de::value::Error>
    where
        T: std::str::FromStr,
    {
        let value = self.single(expected)?;
        value
            .parse()
            .map_err(|_| de::Error::custom(format!("invalid {expected}: `{value}`")))
    }
}

impl<'de> Deserializer<'de> for Strings {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.values.len() == 1 {
            visitor.visit_string(self.values.into_iter().next().expect("checked length"))
        } else {
            self.deserialize_seq(visitor)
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
        visitor.visit_string(self.single("string")?)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_string(self.single("string")?)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_seq(StringsSeq {
            values: self.values.into_iter(),
        })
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
        de::value::StringDeserializer::new(self.single("enum variant")?)
            .deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        bytes byte_buf unit unit_struct tuple tuple_struct identifier ignored_any struct map
    }
}

struct StringsSeq {
    values: std::vec::IntoIter<String>,
}

impl<'de> SeqAccess<'de> for StringsSeq {
    type Error = de::value::Error;

    fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
    where
        T: de::DeserializeSeed<'de>,
    {
        let Some(value) = self.values.next() else {
            return Ok(None);
        };
        seed.deserialize(Strings {
            values: vec![value],
        })
        .map(Some)
    }
}

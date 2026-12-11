//! Decoding request parts from name/value pairs.
//!
//! Path, query, header and form values arrive as strings and are decoded with
//! serde through the deserializers here.

use http::HeaderMap;
use serde::{
    Deserializer, Serialize,
    de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor},
};

/// Decodes a request part from name/value pairs.
pub(crate) fn from_pairs<T: DeserializeOwned>(pairs: Vec<(String, String)>) -> Result<T, String> {
    T::deserialize(Pairs::new(pairs, false)).map_err(|error| error.to_string())
}

/// Decodes the request's typed headers.
///
/// Field names are matched against the lower-case header names `http`
/// stores. A repeated header is combined into one comma-separated value, as
/// RFC 9110 recommends, so a list field reads every element and a scalar
/// field sees the combination. A list field also splits one line on commas,
/// trimming the whitespace after each one.
///
/// A value that isn't valid UTF-8 can't be decoded into a typed headers
/// struct, so it fails the whole header part. The message names the header.
pub(crate) fn from_headers<T: DeserializeOwned>(headers: &HeaderMap) -> Result<T, String> {
    T::deserialize(Pairs::new(combined_headers(headers)?, true)).map_err(|error| error.to_string())
}

/// The request's headers as one combined value per name, in a stable order.
fn combined_headers(headers: &HeaderMap) -> Result<Vec<(String, String)>, String> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        let value = value
            .to_str()
            .map_err(|_| format!("the `{}` header value is not valid UTF-8", name.as_str()))?;
        match pairs
            .iter_mut()
            .find(|(existing, _)| existing == name.as_str())
        {
            Some((_, combined)) => {
                combined.push_str(", ");
                combined.push_str(value);
            }
            None => pairs.push((name.as_str().to_owned(), value.to_owned())),
        }
    }
    Ok(pairs)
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

/// Decodes percent escapes in a cookie value.
pub(crate) fn cookie_decode(value: &str) -> String {
    percent_decode(value, false)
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
/// An empty list omits its header, so a client decodes it as an empty list
/// when the field has `#[serde(default)]`.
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

/// A map of string values with repeated keys grouped in order.
struct Pairs {
    entries: Vec<(String, Vec<String>)>,
    /// Whether a list value is split on commas, as typed headers are.
    split_commas: bool,
}

impl Pairs {
    fn new(pairs: Vec<(String, String)>, split_commas: bool) -> Self {
        let mut entries: Vec<(String, Vec<String>)> = Vec::new();
        for (name, value) in pairs {
            match entries.iter_mut().find(|(existing, _)| *existing == name) {
                Some((_, values)) => values.push(value),
                None => entries.push((name, vec![value])),
            }
        }
        Self {
            entries,
            split_commas,
        }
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
            split_commas: self.split_commas,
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
    split_commas: bool,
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
        seed.deserialize(Strings {
            values,
            split_commas: self.split_commas,
        })
    }
}

/// A field value: one string, or several for a repeated key.
pub(crate) struct Strings {
    values: Vec<String>,
    /// Whether the values are header lines to split on commas.
    split_commas: bool,
}

impl Strings {
    /// The values of one field.
    #[cfg(feature = "multipart")]
    pub(crate) fn new(values: Vec<String>) -> Self {
        Self {
            values,
            split_commas: false,
        }
    }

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
        let values = if self.split_commas {
            self.values
                .iter()
                .flat_map(|value| value.split(','))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            self.values
        };
        visitor.visit_seq(StringsSeq {
            values: values.into_iter(),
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
            split_commas: false,
        })
        .map(Some)
    }
}

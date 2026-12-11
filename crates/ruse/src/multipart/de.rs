//! Decoding a buffered form with serde.
//!
//! Text fields reuse the query string's rules, so `Vec<T>` takes a repeated
//! field and scalars are parsed from their text. A file reaches
//! [`File`]'s `Deserialize` impl through a thread-local slot, which keeps
//! its bytes from being copied through serde.

use std::cell::RefCell;

use serde::{
    Deserializer,
    de::{self, DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};

use super::{FILE_TOKEN, File};
use crate::codec::Strings;

type Error = de::value::Error;

/// One field's value.
#[derive(Debug)]
pub(super) enum Value {
    Text(String),
    File(File),
}

thread_local! {
    static FILE: RefCell<Option<File>> = const { RefCell::new(None) };
}

/// Decodes a form's fields, in the order they arrived.
pub(super) fn from_fields<T: DeserializeOwned>(fields: Vec<(String, Value)>) -> Result<T, String> {
    let mut entries: Vec<(String, Vec<Value>)> = Vec::new();
    for (name, value) in fields {
        match entries.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, values)) => values.push(value),
            None => entries.push((name, vec![value])),
        }
    }
    T::deserialize(Fields { entries }).map_err(|error| error.to_string())
}

/// Takes the file the deserializer stashed.
pub(super) struct FileVisitor;

impl Visitor<'_> for FileVisitor {
    type Value = File;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an uploaded file")
    }

    fn visit_unit<E: de::Error>(self) -> Result<File, E> {
        FILE.with(|slot| slot.borrow_mut().take())
            .ok_or_else(|| E::custom("a `File` can only be decoded from a multipart payload"))
    }
}

struct Fields {
    entries: Vec<(String, Vec<Value>)>,
}

impl<'de> Deserializer<'de> for Fields {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_map(FieldsMap {
            entries: self.entries.into_iter(),
            current: None,
        })
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_some(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf seq tuple tuple_struct enum identifier ignored_any struct map
    }
}

struct FieldsMap {
    entries: std::vec::IntoIter<(String, Vec<Value>)>,
    current: Option<Vec<Value>>,
}

impl<'de> MapAccess<'de> for FieldsMap {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some((name, values)) = self.entries.next() else {
            return Ok(None);
        };
        self.current = Some(values);
        seed.deserialize(de::value::StringDeserializer::new(name))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let values = self
            .current
            .take()
            .ok_or_else(|| de::Error::custom("value without a key"))?;
        seed.deserialize(Values(values))
    }
}

/// A field's values: one, or several for a repeated field.
struct Values(Vec<Value>);

impl Values {
    fn text(self) -> Result<Strings, Error> {
        self.0
            .into_iter()
            .map(|value| match value {
                Value::Text(text) => Ok(text),
                Value::File(_) => Err(de::Error::custom(
                    "expected a text field, found a file; declare the field as `File`",
                )),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Strings::new)
    }

    fn has_file(&self) -> bool {
        self.0.iter().any(|value| matches!(value, Value::File(_)))
    }
}

macro_rules! forward_to_text {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            self.text()?.$method(visitor)
        }
    )*};
}

impl<'de> Deserializer<'de> for Values {
    type Error = Error;

    forward_to_text! {
        deserialize_any deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32
        deserialize_i64 deserialize_i128 deserialize_u8 deserialize_u16 deserialize_u32
        deserialize_u64 deserialize_u128 deserialize_f32 deserialize_f64 deserialize_char
        deserialize_str deserialize_string deserialize_bytes deserialize_byte_buf
        deserialize_unit deserialize_map deserialize_identifier
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_some(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.has_file() {
            visitor.visit_seq(ValuesSeq(self.0.into_iter()))
        } else {
            self.text()?.deserialize_seq(visitor)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        if name != FILE_TOKEN {
            return self.text()?.deserialize_newtype_struct(name, visitor);
        }
        let mut values = self.0.into_iter();
        match (values.next(), values.next()) {
            (Some(Value::File(file)), None) => {
                FILE.with(|slot| *slot.borrow_mut() = Some(file));
                visitor.visit_unit()
            }
            (Some(Value::Text(_)), None) => {
                Err(de::Error::custom("expected a file, found a text field"))
            }
            _ => Err(de::Error::custom(
                "expected a single file; declare the field as `Vec<File>` to accept several",
            )),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.text()?.deserialize_unit_struct(name, visitor)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        self.text()?.deserialize_tuple(len, visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.text()?.deserialize_tuple_struct(name, len, visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.text()?.deserialize_struct(name, fields, visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.text()?.deserialize_enum(name, variants, visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }
}

struct ValuesSeq(std::vec::IntoIter<Value>);

impl<'de> SeqAccess<'de> for ValuesSeq {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        let Some(value) = self.0.next() else {
            return Ok(None);
        };
        seed.deserialize(Values(vec![value])).map(Some)
    }
}

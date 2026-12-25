//! Encoding a form for the client with serde.
//!
//! The inverse of [`de`](super::de): each field of `T` becomes one part per
//! value, so a `Vec` repeats the field, an `Option` that is `None` sends
//! nothing, and scalars are sent as their text. A [`File`] hands itself
//! over through a thread-local slot, the same way it is decoded, so its bytes
//! are never copied through serde.

use std::{
    cell::{Cell, RefCell},
    collections::hash_map::RandomState,
    fmt,
    hash::{BuildHasher, Hasher},
};

use bytes::{BufMut, Bytes, BytesMut};
use serde::{
    Serialize, Serializer,
    ser::{self, Impossible},
};

use super::{FILE_TOKEN, File};

/// One field's value, ready to be written as a part.
#[derive(Debug)]
enum Value {
    Text(String),
    File(File),
}

thread_local! {
    /// Whether the multipart serializer is running on this thread.
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// The file [`File::serialize`] handed over.
    static FILE: RefCell<Option<File>> = const { RefCell::new(None) };
}

/// Hands `file` to the multipart serializer, if it is running.
///
/// Returns `false` when another serializer asked for the file.
pub(super) fn stash(file: &File) -> bool {
    if !ACTIVE.with(Cell::get) {
        return false;
    }
    FILE.with(|slot| *slot.borrow_mut() = Some(file.clone()));
    true
}

/// Marks the multipart serializer as running until dropped.
struct Active;

impl Active {
    fn enter() -> Self {
        ACTIVE.with(|active| active.set(true));
        Self
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.with(|active| active.set(false));
        FILE.with(|slot| slot.borrow_mut().take());
    }
}

/// Encodes `value` as a `multipart/form-data` body.
///
/// Returns the body and the boundary that separates its parts.
pub(crate) fn to_form<T: Serialize>(value: &T) -> Result<(Bytes, String), String> {
    let mut fields = Vec::new();
    {
        let _active = Active::enter();
        value
            .serialize(FormSerializer {
                fields: &mut fields,
            })
            .map_err(|error| error.0)?;
    }
    let boundary = boundary(&fields);
    Ok((write(&fields, &boundary)?, boundary))
}

/// A boundary that appears in none of the parts.
///
/// It is drawn from the standard library's randomly seeded hasher, and
/// checked against every part anyway, so a file can never contain it.
fn boundary(fields: &[(String, Value)]) -> String {
    let state = RandomState::new();
    let mut attempt: u64 = 0;
    loop {
        let mut hasher = state.build_hasher();
        hasher.write_u64(attempt);
        let high = hasher.finish();
        hasher.write_u64(high);
        let low = hasher.finish();
        let boundary = format!("ruse-{high:016x}{low:016x}");
        let found = fields.iter().any(|(name, value)| {
            let bytes: &[u8] = match value {
                Value::Text(text) => text.as_bytes(),
                Value::File(file) => file.bytes(),
            };
            contains(name.as_bytes(), boundary.as_bytes()) || contains(bytes, boundary.as_bytes())
        });
        if !found {
            return boundary;
        }
        attempt = attempt.wrapping_add(1);
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Writes the parts, separated by `boundary`.
fn write(fields: &[(String, Value)], boundary: &str) -> Result<Bytes, String> {
    let size = fields
        .iter()
        .map(|(name, value)| {
            let body = match value {
                Value::Text(text) => text.len(),
                Value::File(file) => file.len(),
            };
            name.len() + body + boundary.len() + 128
        })
        .sum::<usize>()
        + boundary.len()
        + 8;
    let mut out = BytesMut::with_capacity(size);
    for (name, value) in fields {
        out.put_slice(b"--");
        out.put_slice(boundary.as_bytes());
        out.put_slice(b"\r\nContent-Disposition: form-data; name=\"");
        quote(name, &mut out);
        out.put_u8(b'"');
        match value {
            Value::Text(text) => {
                out.put_slice(b"\r\n\r\n");
                out.put_slice(text.as_bytes());
            }
            Value::File(file) => {
                out.put_slice(b"; filename=\"");
                quote(file.file_name().unwrap_or("blob"), &mut out);
                out.put_slice(b"\"\r\nContent-Type: ");
                let content_type = file.content_type().unwrap_or("application/octet-stream");
                if content_type.bytes().any(|byte| byte.is_ascii_control()) {
                    return Err(format!(
                        "the file in `{name}` has an invalid content type `{}`",
                        content_type.escape_debug()
                    ));
                }
                out.put_slice(content_type.as_bytes());
                out.put_slice(b"\r\n\r\n");
                out.put_slice(file.bytes());
            }
        }
        out.put_slice(b"\r\n");
    }
    out.put_slice(b"--");
    out.put_slice(boundary.as_bytes());
    out.put_slice(b"--\r\n");
    Ok(out.freeze())
}

/// Writes a quoted `Content-Disposition` value, escaping `"`, CR and LF the
/// way browsers do, so a name can't end the header early.
fn quote(value: &str, out: &mut BytesMut) {
    for byte in value.bytes() {
        match byte {
            b'"' => out.put_slice(b"%22"),
            b'\r' => out.put_slice(b"%0D"),
            b'\n' => out.put_slice(b"%0A"),
            byte => out.put_u8(byte),
        }
    }
}

/// Why a value can't be sent as a form.
#[derive(Debug)]
pub(crate) struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

fn unsupported<T>(what: &str) -> Result<T, Error> {
    Err(Error(format!(
        "a multipart payload must be a struct or map of fields, not {what}"
    )))
}

/// Serializes the form itself: a struct or a map of fields.
struct FormSerializer<'a> {
    fields: &'a mut Vec<(String, Value)>,
}

/// Rejects the top-level shapes a form can't have.
macro_rules! reject {
    ($what:literal: $($method:ident($($arg:ty),*))*) => {$(
        fn $method(self, $(_: $arg),*) -> Result<Self::Ok, Self::Error> {
            unsupported($what)
        }
    )*};
}

impl<'a> Serializer for FormSerializer<'a> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Impossible<(), Error>;
    type SerializeTuple = Impossible<(), Error>;
    type SerializeTupleStruct = Impossible<(), Error>;
    type SerializeTupleVariant = Impossible<(), Error>;
    type SerializeMap = FieldsSerializer<'a>;
    type SerializeStruct = FieldsSerializer<'a>;
    type SerializeStructVariant = Impossible<(), Error>;

    reject! { "a scalar":
        serialize_bool(bool) serialize_i8(i8) serialize_i16(i16) serialize_i32(i32)
        serialize_i64(i64) serialize_i128(i128) serialize_u8(u8) serialize_u16(u16)
        serialize_u32(u32) serialize_u64(u64) serialize_u128(u128) serialize_f32(f32)
        serialize_f64(f64) serialize_char(char) serialize_str(&str) serialize_bytes(&[u8])
        serialize_unit_variant(&'static str, u32, &'static str)
    }

    fn serialize_none(self) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), Error> {
        unsupported("an enum")
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Error> {
        unsupported("a list")
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Error> {
        unsupported("a tuple")
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        unsupported("a tuple")
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        unsupported("an enum")
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Error> {
        Ok(FieldsSerializer {
            fields: self.fields,
            key: None,
        })
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, Error> {
        Ok(FieldsSerializer {
            fields: self.fields,
            key: None,
        })
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        unsupported("an enum")
    }
}

/// Collects a struct's or map's fields.
struct FieldsSerializer<'a> {
    fields: &'a mut Vec<(String, Value)>,
    key: Option<String>,
}

impl FieldsSerializer<'_> {
    fn field<T: ?Sized + Serialize>(&mut self, name: &str, value: &T) -> Result<(), Error> {
        value.serialize(FieldSerializer {
            name,
            fields: self.fields,
        })
    }
}

impl ser::SerializeStruct for FieldsSerializer<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.field(name, value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl ser::SerializeMap for FieldsSerializer<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Error> {
        let mut parts = Vec::new();
        key.serialize(FieldSerializer {
            name: "",
            fields: &mut parts,
        })?;
        match parts.pop() {
            Some((_, Value::Text(key))) if parts.is_empty() => {
                self.key = Some(key);
                Ok(())
            }
            _ => Err(Error("a multipart field name must be a string".to_owned())),
        }
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        let key = self
            .key
            .take()
            .ok_or_else(|| Error("a map value without a key".to_owned()))?;
        self.field(&key, value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

/// Serializes one field's value into zero or more parts.
struct FieldSerializer<'a, 'n> {
    name: &'n str,
    fields: &'a mut Vec<(String, Value)>,
}

impl FieldSerializer<'_, '_> {
    fn text(self, text: String) {
        self.fields.push((self.name.to_owned(), Value::Text(text)));
    }

    fn nested<T>(&self, what: &str) -> Result<T, Error> {
        Err(Error(format!(
            "the multipart field `{}` is {what}; a field must be text, a `File` or a list of them",
            self.name
        )))
    }
}

macro_rules! text {
    ($($method:ident($ty:ty))*) => {$(
        fn $method(self, value: $ty) -> Result<(), Error> {
            self.text(value.to_string());
            Ok(())
        }
    )*};
}

impl<'a, 'n> Serializer for FieldSerializer<'a, 'n> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = ListSerializer<'a, 'n>;
    type SerializeTuple = ListSerializer<'a, 'n>;
    type SerializeTupleStruct = ListSerializer<'a, 'n>;
    type SerializeTupleVariant = Impossible<(), Error>;
    type SerializeMap = Impossible<(), Error>;
    type SerializeStruct = Impossible<(), Error>;
    type SerializeStructVariant = Impossible<(), Error>;

    text! {
        serialize_bool(bool) serialize_i8(i8) serialize_i16(i16) serialize_i32(i32)
        serialize_i64(i64) serialize_i128(i128) serialize_u8(u8) serialize_u16(u16)
        serialize_u32(u32) serialize_u64(u64) serialize_u128(u128) serialize_f32(f32)
        serialize_f64(f64) serialize_char(char) serialize_str(&str)
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<(), Error> {
        match std::str::from_utf8(value) {
            Ok(text) => {
                self.text(text.to_owned());
                Ok(())
            }
            Err(_) => self.nested("binary data; send it as a `File`"),
        }
    }

    fn serialize_none(self) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Error> {
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<(), Error> {
        self.text(variant.to_owned());
        Ok(())
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        if name != FILE_TOKEN {
            return value.serialize(self);
        }
        let file = FILE
            .with(|slot| slot.borrow_mut().take())
            .ok_or_else(|| Error("a file token without a file".to_owned()))?;
        self.fields.push((self.name.to_owned(), Value::File(file)));
        Ok(())
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), Error> {
        self.nested("an enum with data")
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Error> {
        Ok(ListSerializer {
            name: self.name,
            fields: self.fields,
        })
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Error> {
        Ok(ListSerializer {
            name: self.name,
            fields: self.fields,
        })
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Error> {
        Ok(ListSerializer {
            name: self.name,
            fields: self.fields,
        })
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        self.nested("an enum with data")
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Error> {
        self.nested("a map")
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, Error> {
        self.nested("a struct")
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        self.nested("an enum with data")
    }
}

/// Repeats a field once per element.
struct ListSerializer<'a, 'n> {
    name: &'n str,
    fields: &'a mut Vec<(String, Value)>,
}

impl ListSerializer<'_, '_> {
    fn element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        value.serialize(FieldSerializer {
            name: self.name,
            fields: self.fields,
        })
    }
}

impl ser::SerializeSeq for ListSerializer<'_, '_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl ser::SerializeTuple for ListSerializer<'_, '_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl ser::SerializeTupleStruct for ListSerializer<'_, '_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.element(value)
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

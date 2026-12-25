//! Decodes TOML values into config types.
//!
//! The compiler generates code for every pair of config type and deserializer. One deserializer
//! that also records error locations and unknown keys keeps that to one copy per type, so decode
//! config with [`decode_toml`] rather than `toml::Value::try_into`.

use serde::de::DeserializeOwned;
use serde::de::DeserializeSeed;
use serde::de::Deserializer;
use serde::de::EnumAccess;
use serde::de::Error as _;
use serde::de::Expected;
use serde::de::MapAccess;
use serde::de::SeqAccess;
use serde::de::Unexpected;
use serde::de::VariantAccess;
use serde::de::Visitor;
use serde::forward_to_deserialize_any;
use serde_json::Error;
use std::cell::RefCell;
use std::fmt;
use toml::Value as TomlValue;

/// Decodes one config value. Use this instead of `toml::Value::try_into`.
pub fn decode_toml<T: DeserializeOwned>(value: TomlValue) -> Result<T, toml::de::Error> {
    decode(value, &Tracker::default()).map_err(toml::de::Error::from)
}

/// Decodes one config table and rejects top-level keys that the type does not know.
pub fn decode_known_toml<T: DeserializeOwned>(value: TomlValue) -> Result<T, toml::de::Error> {
    let (decoded, ignored) = decode_toml_with_ignored(value)?;
    match ignored.iter().find(|path| path.len() == 1) {
        Some(path) => Err(toml::de::Error::custom(format!(
            "unknown field `{}`",
            path.concat()
        ))),
        None => Ok(decoded),
    }
}

/// Decodes a value and also returns the paths of all keys that the type does not know.
pub(crate) fn decode_toml_with_ignored<T: DeserializeOwned>(
    value: TomlValue,
) -> Result<(T, Vec<Vec<String>>), DecodeError> {
    let tracker = Tracker::default();
    let decoded = decode(value, &tracker)?;
    Ok((decoded, tracker.ignored.take()))
}

fn decode<T: DeserializeOwned>(value: TomlValue, tracker: &Tracker) -> Result<T, DecodeError> {
    T::deserialize(ValueDecoder { value, tracker }).map_err(|error| tracker.error(error))
}

/// A decoding error and the value that caused it.
#[derive(Debug)]
pub(crate) struct DecodeError {
    pub(crate) message: String,
    pub(crate) path: Vec<Segment>,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        let keys: Vec<_> = self
            .path
            .iter()
            .filter_map(|segment| match segment {
                Segment::Key(key) => Some(key.as_str()),
                Segment::Index(_) | Segment::Variant(_) => None,
            })
            .collect();
        if !keys.is_empty() {
            write!(f, "\nin `{}`", keys.join("."))?;
        }
        Ok(())
    }
}

impl From<DecodeError> for toml::de::Error {
    fn from(error: DecodeError) -> Self {
        Self::custom(error)
    }
}

/// One step from a value to a value inside it.
#[derive(Clone, Debug)]
pub(crate) enum Segment {
    Key(String),
    Index(usize),
    /// An enum variant, written as a table key or as a bare string.
    Variant(String),
}

#[derive(Default)]
struct Tracker {
    path: RefCell<Vec<Segment>>,
    /// Where the first error happened. Outer values fail too, but point less precisely.
    failed: RefCell<Option<Vec<Segment>>>,
    ignored: RefCell<Vec<Vec<String>>>,
}

impl Tracker {
    fn enter<T>(
        &self,
        segment: Segment,
        decode: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.path.borrow_mut().push(segment);
        let result = decode();
        self.leave(result.is_err());
        result
    }

    fn leave(&self, failed: bool) {
        let mut path = self.path.borrow_mut();
        if failed {
            self.failed.borrow_mut().get_or_insert_with(|| path.clone());
        }
        path.pop();
    }

    fn ignore(&self) {
        let path = self.path.borrow();
        let keys = path.iter().filter_map(|segment| match segment {
            Segment::Key(key) => Some(key.clone()),
            Segment::Index(index) => Some(index.to_string()),
            Segment::Variant(_) => None,
        });
        self.ignored.borrow_mut().push(keys.collect());
    }

    fn error(&self, error: Error) -> DecodeError {
        DecodeError {
            message: error.to_string(),
            path: self.failed.take().unwrap_or_default(),
        }
    }
}

struct ValueDecoder<'a> {
    value: TomlValue,
    tracker: &'a Tracker,
}

#[cold]
fn invalid_type(value: &TomlValue, expected: &dyn Expected) -> Error {
    let datetime;
    let unexpected = match value {
        TomlValue::Boolean(value) => Unexpected::Bool(*value),
        TomlValue::Integer(value) => Unexpected::Signed(*value),
        TomlValue::Float(value) => Unexpected::Float(*value),
        TomlValue::String(value) => Unexpected::Str(value),
        TomlValue::Datetime(value) => {
            datetime = value.to_string();
            Unexpected::Str(&datetime)
        }
        TomlValue::Array(_) => Unexpected::Seq,
        TomlValue::Table(_) => Unexpected::Map,
    };
    Error::invalid_type(unexpected, expected)
}

impl ValueDecoder<'_> {
    fn scalar<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            TomlValue::Boolean(value) => visitor.visit_bool(value),
            TomlValue::Integer(value) => visitor.visit_i64(value),
            TomlValue::Float(value) => visitor.visit_f64(value),
            TomlValue::String(value) => visitor.visit_string(value),
            TomlValue::Datetime(value) => visitor.visit_string(value.to_string()),
            value @ (TomlValue::Array(_) | TomlValue::Table(_)) => {
                Err(invalid_type(&value, &visitor))
            }
        }
    }
}

macro_rules! decode_scalars {
    ($($method:ident)*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
                self.scalar(visitor)
            }
        )*
    };
}

impl<'de> Deserializer<'de> for ValueDecoder<'_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            TomlValue::Array(_) => self.deserialize_seq(visitor),
            TomlValue::Table(_) => self.deserialize_map(visitor),
            _ => self.scalar(visitor),
        }
    }

    decode_scalars! {
        deserialize_bool deserialize_char deserialize_f32 deserialize_f64
        deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
        deserialize_str deserialize_string deserialize_identifier
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let TomlValue::Array(values) = self.value else {
            return Err(invalid_type(&self.value, &visitor));
        };
        let len = values.len();
        let mut access = ArrayAccess {
            values: values.into_iter().enumerate(),
            tracker: self.tracker,
        };
        let decoded = visitor.visit_seq(&mut access)?;
        if access.values.len() != 0 {
            return Err(Error::invalid_length(len, &"fewer elements in array"));
        }
        Ok(decoded)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let TomlValue::Table(table) = self.value else {
            return Err(invalid_type(&self.value, &visitor));
        };
        visitor.visit_map(TableAccess {
            entries: table.into_iter(),
            next: None,
            tracker: self.tracker,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        // An array sets the fields in order.
        if self.value.is_array() {
            return self.deserialize_seq(visitor);
        }
        self.deserialize_map(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_enum(VariantDecoder::new(self)?)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.tracker.ignore();
        visitor.visit_unit()
    }

    forward_to_deserialize_any! { bytes byte_buf unit unit_struct tuple_struct }
}

struct ArrayAccess<'a> {
    values: std::iter::Enumerate<std::vec::IntoIter<TomlValue>>,
    tracker: &'a Tracker,
}

impl<'de> SeqAccess<'de> for ArrayAccess<'_> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        let Some((index, value)) = self.values.next() else {
            return Ok(None);
        };
        let tracker = self.tracker;
        tracker
            .enter(Segment::Index(index), || {
                seed.deserialize(ValueDecoder { value, tracker })
            })
            .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.values.len())
    }
}

struct TableAccess<'a> {
    entries: <toml::Table as IntoIterator>::IntoIter,
    next: Option<(String, TomlValue)>,
    tracker: &'a Tracker,
}

impl<'de> MapAccess<'de> for TableAccess<'_> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.next = Some((key.clone(), value));
        let tracker = self.tracker;
        // A type can reject the key itself.
        tracker
            .enter(Segment::Key(key.clone()), || {
                seed.deserialize(ValueDecoder {
                    value: TomlValue::String(key),
                    tracker,
                })
            })
            .map(Some)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Error> {
        let Some((key, value)) = self.next.take() else {
            return Err(Error::custom("value is missing"));
        };
        let tracker = self.tracker;
        tracker.enter(Segment::Key(key), || {
            seed.deserialize(ValueDecoder { value, tracker })
        })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

struct VariantDecoder<'a> {
    variant: String,
    /// The value under the variant key, or none for a bare string.
    value: Option<TomlValue>,
    tracker: &'a Tracker,
}

impl<'a> VariantDecoder<'a> {
    fn new(decoder: ValueDecoder<'a>) -> Result<Self, Error> {
        let ValueDecoder { value, tracker } = decoder;
        let (variant, value) = match value {
            TomlValue::String(variant) => (variant, None),
            TomlValue::Table(table) => {
                let mut entries = table.into_iter();
                match (entries.next(), entries.next()) {
                    (Some((variant, value)), None) => (variant, Some(value)),
                    (None, _) => {
                        return Err(Error::custom("wanted exactly 1 element, found 0 elements"));
                    }
                    (Some(_), Some(_)) => {
                        return Err(Error::custom(
                            "wanted exactly 1 element, more than 1 element",
                        ));
                    }
                }
            }
            _ => return Err(Error::custom("wanted string or table")),
        };
        Ok(Self {
            variant,
            value,
            tracker,
        })
    }

    fn data<T>(
        self,
        expected: &'static str,
        decode: impl FnOnce(ValueDecoder<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let tracker = self.tracker;
        tracker.enter(Segment::Variant(self.variant), || match self.value {
            Some(value) => decode(ValueDecoder { value, tracker }),
            None => Err(Error::invalid_type(Unexpected::UnitVariant, &expected)),
        })
    }
}

impl<'de> EnumAccess<'de> for VariantDecoder<'_> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self), Error> {
        let variant = seed.deserialize(ValueDecoder {
            value: TomlValue::String(self.variant.clone()),
            tracker: self.tracker,
        })?;
        Ok((variant, self))
    }
}

impl<'de> VariantAccess<'de> for VariantDecoder<'_> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        if self.value.is_none() {
            return Ok(());
        }
        self.data("unit variant", |decoder| match decoder.value {
            TomlValue::Array(values) if values.is_empty() => Ok(()),
            TomlValue::Table(values) if values.is_empty() => Ok(()),
            TomlValue::Array(_) => Err(Error::custom("expected empty array")),
            TomlValue::Table(_) => Err(Error::custom("expected empty table")),
            value => Err(Error::custom(format!(
                "expected table, found {}",
                value.type_str()
            ))),
        })
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        self.data("newtype variant", |decoder| seed.deserialize(decoder))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, Error> {
        self.data("tuple variant", |decoder| decoder.deserialize_seq(visitor))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.data("struct variant", |decoder| {
            decoder.deserialize_struct("", fields, visitor)
        })
    }
}

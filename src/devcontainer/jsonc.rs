//! Deserialize a JSONC document from its syntax tree in one parse. The
//! tree keeps every number literal as written, so a value that asks for its
//! literal (see [`NUMBER_LITERAL`]) is classified before any conversion to a
//! machine number, which would round `80.000000000000001` to 80 and reject
//! `1e309` before the property could report its own diagnostic.

use std::fmt;

use jsonc_parser::{CollectOptions, ParseOptions, ast, common::Ranged, parse_to_ast};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};

/// A newtype name under which a number is delivered as its literal text: a
/// unit enum variant whose identifier is the literal. JSON objects cannot
/// impersonate this internal signal. Any other value, and any
/// other deserializer, behaves as usual.
pub(super) const NUMBER_LITERAL: &str = "$sshpod::NumberLiteral";

/// Parse `text` once and deserialize it. Empty input is `null`, as for
/// `jsonc_parser::parse_to_serde_value`.
pub(super) fn from_str<T: DeserializeOwned>(
    text: &str,
    options: &ParseOptions,
) -> Result<T, Error> {
    let parsed =
        parse_to_ast(text, &CollectOptions::default(), options).map_err(|error| Error {
            message: error.kind().to_string(),
            position: Some((error.line_display(), error.column_display())),
        })?;
    match &parsed.value {
        Some(value) => T::deserialize(Node { value, text }),
        None => T::deserialize(().into_deserializer()),
    }
}

/// A deserialization failure, located at the value that caused it.
#[derive(Debug)]
pub(super) struct Error {
    message: String,
    position: Option<(usize, usize)>,
}

impl Error {
    pub(super) fn position(&self) -> (usize, usize) {
        self.position.unwrap_or((1, 1))
    }
}

impl de::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self {
            message: message.to_string(),
            position: None,
        }
    }

    // serde repeats an unexpected value in its message. A string in the
    // wrong place can be a whole `runArgs` or `mounts` value written without
    // its brackets, so these two name its kind and never its contents.
    fn invalid_type(unexpected: de::Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self::custom(format_args!(
            "invalid type: {}, expected {expected}",
            Kind(unexpected)
        ))
    }

    // The same holds for a string that is not one of a property's keywords.
    // The location says where it is; the message lists what is accepted.
    fn unknown_variant(_: &str, expected: &'static [&'static str]) -> Self {
        let accepted = match expected {
            [] => "no value".to_owned(),
            [only] => format!("`{only}`"),
            many => format!("one of `{}`", many.join("`, `")),
        };
        Self::custom(format_args!("unknown value, expected {accepted}"))
    }

    fn invalid_value(unexpected: de::Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self::custom(format_args!(
            "invalid value: {}, expected {expected}",
            Kind(unexpected)
        ))
    }
}

/// An unexpected value as serde describes it, without the text of a string.
struct Kind<'a>(de::Unexpected<'a>);

impl fmt::Display for Kind<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            de::Unexpected::Str(_) => formatter.write_str("string"),
            de::Unexpected::Char(_) => formatter.write_str("character"),
            de::Unexpected::Bytes(_) => formatter.write_str("byte array"),
            other => other.fmt(formatter),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.position {
            Some((line, column)) => write!(f, "{} on line {line} column {column}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy)]
struct Node<'a, 'v> {
    value: &'v ast::Value<'a>,
    text: &'a str,
}

impl Node<'_, '_> {
    /// Locate an error at this value unless a nested value already did.
    fn locate(self, mut error: Error) -> Error {
        if error.position.is_none() {
            let before = self.text.get(..self.value.start()).unwrap_or(self.text);
            let line = before.matches('\n').count() + 1;
            let column = before
                .rsplit('\n')
                .next()
                .map_or(0, |line| line.chars().count())
                + 1;
            error.position = Some((line, column));
        }
        error
    }
}

/// The conversion `jsonc_parser` applies to a number it deserializes.
fn visit_number<'de, V: Visitor<'de>>(literal: &str, visitor: V) -> Result<V::Value, Error> {
    if let Ok(value) = literal.parse::<i64>() {
        return visitor.visit_i64(value);
    }
    if let Ok(value) = literal.parse::<u64>() {
        return visitor.visit_u64(value);
    }
    match literal.parse::<f64>() {
        Ok(value) if value.is_finite() => visitor.visit_f64(value),
        _ => Err(de::Error::custom("Number is out of range")),
    }
}

fn property_name<'v>(name: &'v ast::ObjectPropName<'_>) -> &'v str {
    match name {
        ast::ObjectPropName::String(name) => &name.value,
        ast::ObjectPropName::Word(name) => name.value,
    }
}

impl<'de> de::Deserializer<'de> for Node<'_, '_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let text = self.text;
        match self.value {
            ast::Value::NullKeyword(_) => visitor.visit_unit(),
            ast::Value::BooleanLit(value) => visitor.visit_bool(value.value),
            ast::Value::NumberLit(number) => visit_number(number.value, visitor),
            ast::Value::StringLit(value) => visitor.visit_str(&value.value),
            ast::Value::Array(array) => visitor.visit_seq(Elements {
                elements: array.elements.iter(),
                text,
            }),
            ast::Value::Object(object) => visitor.visit_map(Properties {
                entries: object.properties.iter(),
                value: None,
                text,
            }),
        }
        .map_err(|error| self.locate(error))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            ast::Value::NullKeyword(_) => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
        .map_err(|error| self.locate(error))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.value {
            ast::Value::NumberLit(number) if name == NUMBER_LITERAL => {
                visitor.visit_enum(IntoDeserializer::<Error>::into_deserializer(number.value))
            }
            _ if name == NUMBER_LITERAL => return self.deserialize_any(visitor),
            _ => visitor.visit_newtype_struct(self),
        }
        .map_err(|error| self.locate(error))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let text = self.text;
        match self.value {
            ast::Value::StringLit(value) => {
                visitor.visit_enum(IntoDeserializer::<Error>::into_deserializer(&*value.value))
            }
            ast::Value::Object(object) => match object.properties.as_slice() {
                [property] => visitor.visit_enum(Variant { property, text }),
                _ => return self.deserialize_any(visitor),
            },
            _ => return self.deserialize_any(visitor),
        }
        .map_err(|error| self.locate(error))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
        identifier ignored_any
    }
}

struct Elements<'a, 'v> {
    elements: std::slice::Iter<'v, ast::Value<'a>>,
    text: &'a str,
}

impl<'de> SeqAccess<'de> for Elements<'_, '_> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        let text = self.text;
        self.elements
            .next()
            .map(|value| seed.deserialize(Node { value, text }))
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.elements.len())
    }
}

struct Properties<'a, 'v> {
    entries: std::slice::Iter<'v, ast::ObjectProp<'a>>,
    value: Option<&'v ast::Value<'a>>,
    text: &'a str,
}

impl<'de> MapAccess<'de> for Properties<'_, '_> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some(property) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(&property.value);
        seed.deserialize(IntoDeserializer::<Error>::into_deserializer(property_name(
            &property.name,
        )))
        .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let value = self
            .value
            .take()
            .ok_or_else(|| <Error as de::Error>::custom("object value requested before its key"))?;
        seed.deserialize(Node {
            value,
            text: self.text,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

/// An externally tagged enum value: an object with one property.
struct Variant<'a, 'v> {
    property: &'v ast::ObjectProp<'a>,
    text: &'a str,
}

impl<'a, 'v, 'de> EnumAccess<'de> for Variant<'a, 'v> {
    type Error = Error;
    type Variant = Node<'a, 'v>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Error> {
        let name = property_name(&self.property.name);
        let variant = seed.deserialize(IntoDeserializer::<Error>::into_deserializer(name))?;
        Ok((
            variant,
            Node {
                value: &self.property.value,
                text: self.text,
            },
        ))
    }
}

impl<'de> VariantAccess<'de> for Node<'_, '_> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        de::Deserialize::deserialize(self)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, Error> {
        de::Deserializer::deserialize_seq(self, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        de::Deserializer::deserialize_map(self, visitor)
    }
}

#[cfg(test)]
mod tests;

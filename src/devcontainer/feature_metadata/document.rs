//! Read Feature metadata documents with repeated object keys rejected at any
//! depth. Readers that keep different occurrences of a repeated key could
//! disagree about a security-relevant property, so such a document is never
//! attributed. Keys are compared decoded, so `"in\u0069t"` repeats `"init"`.
//!
//! Each top-level entry also keeps a canonical rendering: whitespace and
//! comments removed, strings re-escaped and numbers kept exactly as written.
//! Equal renderings mean equal entries, without the rounding a parsed number
//! would introduce.

use jsonc_parser::{CollectOptions, ParseOptions, ast, parse_to_ast};
use serde_json::{Map, Number, Value};

use super::{Document, FeatureMetadataError};
use crate::devcontainer::parser::JSONC_OPTIONS;

pub(super) const DEPTH_LIMIT: usize = 128;

/// Image labels are written by a JSON serializer and stay strict JSON.
const LABEL_OPTIONS: ParseOptions = ParseOptions {
    allow_comments: false,
    ..JSONC_OPTIONS
};

/// One top-level entry, for typed reads and for exact comparison.
pub(super) struct Entry {
    pub(super) value: Value,
    pub(super) canonical: String,
}

pub(super) fn entries(
    bytes: &[u8],
    document: Document,
) -> Result<Vec<Entry>, FeatureMetadataError> {
    let text = text(bytes, document)?;
    match root(text, document)? {
        ast::Value::Array(array) => array
            .elements
            .iter()
            .map(|element| entry(element, text, document, 1))
            .collect(),
        value => Ok(vec![entry(&value, text, document, 0)?]),
    }
}

pub(super) fn value(bytes: &[u8], document: Document) -> Result<Value, FeatureMetadataError> {
    let text = text(bytes, document)?;
    Ok(entry(&root(text, document)?, text, document, 0)?.value)
}

fn text(bytes: &[u8], document: Document) -> Result<&str, FeatureMetadataError> {
    std::str::from_utf8(bytes).map_err(|error| {
        let valid = bytes.get(..error.valid_up_to()).unwrap_or_default();
        // The prefix is valid UTF-8 by construction.
        let (line, column) = position(std::str::from_utf8(valid).unwrap_or_default(), valid.len());
        FeatureMetadataError::Malformed {
            document,
            line,
            column,
        }
    })
}

fn root(text: &str, document: Document) -> Result<ast::Value<'_>, FeatureMetadataError> {
    let options = match document {
        Document::Manifest => &JSONC_OPTIONS,
        Document::Label | Document::BaseLabel => &LABEL_OPTIONS,
    };
    let malformed = |(line, column)| FeatureMetadataError::Malformed {
        document,
        line,
        column,
    };
    // The JSONC tokenizer also accepts literal control characters in strings
    // and Unicode whitespace between tokens. A strict JSON pass keeps a
    // label that JSON readers reject from being attributed; the tree below
    // still supplies duplicate detection and exact number text.
    if document != Document::Manifest {
        serde_json::from_str::<serde::de::IgnoredAny>(text)
            .map_err(|error| malformed((error.line(), error.column())))?;
    }
    // IgnoredAny scans iteratively without serde_json's recursion limit.
    // Bound nesting before the recursive AST parser (and its destructor).
    check_depth(text, document)?;
    let parsed = parse_to_ast(text, &CollectOptions::default(), options)
        .map_err(|error| malformed((error.line_display(), error.column_display())))?;
    parsed
        .value
        .ok_or_else(|| malformed(position(text, text.len())))
}

/// Count containers outside strings and JSONC comments without recursion.
/// Syntax validation belongs to the parsers; this only bounds their stack.
fn check_depth(text: &str, document: Document) -> Result<(), FeatureMetadataError> {
    let mut bytes = text.bytes().peekable();
    let mut depth: usize = 0;
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => {
                while let Some(byte) = bytes.next() {
                    match byte {
                        b'\\' => {
                            bytes.next();
                        }
                        b'"' => break,
                        _ => {}
                    }
                }
            }
            b'/' if bytes.peek() == Some(&b'/') => {
                for byte in bytes.by_ref() {
                    if matches!(byte, b'\r' | b'\n') {
                        break;
                    }
                }
            }
            b'/' if bytes.peek() == Some(&b'*') => {
                bytes.next();
                while let Some(byte) = bytes.next() {
                    if byte == b'*' && bytes.peek() == Some(&b'/') {
                        bytes.next();
                        break;
                    }
                }
            }
            b'[' | b'{' => {
                depth += 1;
                if depth > DEPTH_LIMIT {
                    return Err(FeatureMetadataError::TooDeep(document));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn entry(
    node: &ast::Value<'_>,
    text: &str,
    document: Document,
    depth: usize,
) -> Result<Entry, FeatureMetadataError> {
    let mut canonical = String::new();
    let value = convert(node, text, document, &mut canonical, depth)?;
    Ok(Entry { value, canonical })
}

fn convert(
    node: &ast::Value<'_>,
    text: &str,
    document: Document,
    canonical: &mut String,
    depth: usize,
) -> Result<Value, FeatureMetadataError> {
    let depth = depth + usize::from(matches!(node, ast::Value::Array(_) | ast::Value::Object(_)));
    if depth > DEPTH_LIMIT {
        return Err(FeatureMetadataError::TooDeep(document));
    }
    Ok(match node {
        ast::Value::StringLit(string) => {
            let value = Value::String(string.value.clone().into_owned());
            canonical.push_str(&value.to_string());
            value
        }
        ast::Value::NumberLit(number) => {
            canonical.push_str(number.value);
            // Typed reads never accept numbers, so an out-of-range literal
            // can stand in as null; the canonical text keeps it exactly.
            number
                .value
                .parse::<Number>()
                .map_or(Value::Null, Value::Number)
        }
        ast::Value::BooleanLit(boolean) => {
            canonical.push_str(if boolean.value { "true" } else { "false" });
            Value::Bool(boolean.value)
        }
        ast::Value::NullKeyword(_) => {
            canonical.push_str("null");
            Value::Null
        }
        ast::Value::Array(array) => {
            let mut values = Vec::with_capacity(array.elements.len());
            canonical.push('[');
            for (index, element) in array.elements.iter().enumerate() {
                if index > 0 {
                    canonical.push(',');
                }
                values.push(convert(element, text, document, canonical, depth)?);
            }
            canonical.push(']');
            Value::Array(values)
        }
        ast::Value::Object(object) => {
            let mut map = Map::new();
            canonical.push('{');
            for (index, property) in object.properties.iter().enumerate() {
                let (key, start) = match &property.name {
                    ast::ObjectPropName::String(name) => (name.value.as_ref(), name.range.start),
                    ast::ObjectPropName::Word(name) => (name.value, name.range.start),
                };
                // The JavaScript builder uses plain objects. These decoded
                // keys can change their prototypes, even in otherwise inert
                // nested properties, so reject them before it sees a manifest.
                if document == Document::Manifest
                    && matches!(key, "__proto__" | "constructor" | "prototype")
                {
                    let (line, column) = position(text, start);
                    return Err(FeatureMetadataError::PrototypeKey {
                        key: key.to_owned(),
                        line,
                        column,
                    });
                }
                if map.contains_key(key) {
                    let (line, column) = position(text, start);
                    return Err(FeatureMetadataError::DuplicateKey {
                        document,
                        line,
                        column,
                    });
                }
                if index > 0 {
                    canonical.push(',');
                }
                canonical.push_str(&Value::String(key.to_owned()).to_string());
                canonical.push(':');
                let value = convert(&property.value, text, document, canonical, depth)?;
                map.insert(key.to_owned(), value);
            }
            canonical.push('}');
            Value::Object(map)
        }
    })
}

fn position(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    let column = before.get(line_start..).unwrap_or_default().chars().count() + 1;
    (before.matches('\n').count() + 1, column)
}

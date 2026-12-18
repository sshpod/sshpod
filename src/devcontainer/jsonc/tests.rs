use std::fmt;

use anyhow::Context;

use jsonc_parser::ParseOptions;
use serde::{
    Deserialize, Deserializer,
    de::{EnumAccess, VariantAccess, Visitor},
};
use serde_json::{Value, json};

use super::{NUMBER_LITERAL, from_str};

fn options() -> ParseOptions {
    ParseOptions {
        allow_comments: true,
        allow_loose_object_property_names: false,
        allow_trailing_commas: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_extended_string_escapes: false,
        allow_non_finite_numbers: false,
    }
}

#[test]
fn values_deserialize_as_jsonc_parser_converts_them() -> anyhow::Result<()> {
    let value: Value = from_str(
        r#"{"a": [1, -2, 18446744073709551615, 2.5, 1e3, true, null, "x"], /* c */ "b": {}}"#,
        &options(),
    )?;
    assert_eq!(
        value,
        json!({"a": [1, -2, 18_446_744_073_709_551_615_u64, 2.5, 1000.0, true, null, "x"], "b": {}})
    );
    assert_eq!(from_str::<Value>("  ", &options())?, Value::Null);
    let error = from_str::<Value>("{\n  \"a\": 1e309\n}", &options())
        .err()
        .context("1e309 must not convert")?;
    assert_eq!(
        error.to_string(),
        "Number is out of range on line 2 column 8"
    );
    Ok(())
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Typed {
    name: Option<String>,
    mode: Option<Mode>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Plain,
    Sized(u8),
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Keyword {
    First,
    SecondOne,
}

#[test]
fn a_string_of_the_wrong_type_is_named_without_its_contents() {
    let text = |error: Option<super::Error>| error.map(|error| error.to_string());
    for error in [
        text(from_str::<Vec<String>>(r#""--env=TOKEN=fixture-value""#, &options()).err()),
        text(from_str::<Option<u8>>(r#""fixture-value""#, &options()).err()),
        text(from_str::<Typed>(r#"{"name": ["fixture-value"]}"#, &options()).err()),
    ] {
        let error = error.unwrap_or_default();
        assert!(error.starts_with("invalid type: "), "{error}");
        assert!(!error.contains("fixture-value"), "{error}");
    }
    assert_eq!(
        text(from_str::<Vec<String>>(r#""fixture-value""#, &options()).err()).as_deref(),
        Some("invalid type: string, expected a sequence on line 1 column 1")
    );
    // A keyword that is not one of the property's own is not repeated either.
    assert_eq!(
        text(from_str::<Keyword>(r#""fixture-value""#, &options()).err()).as_deref(),
        Some("unknown value, expected one of `first`, `secondOne` on line 1 column 1")
    );
}

#[test]
fn errors_name_the_line_and_column_of_the_offending_value() {
    let error = from_str::<Typed>("{\n  \"name\": 5\n}", &options()).err();
    assert_eq!(error.as_ref().map(super::Error::position), Some((2, 11)));
    assert_eq!(
        error.as_ref().map(ToString::to_string).as_deref(),
        Some("invalid type: integer `5`, expected a string on line 2 column 11")
    );
    let error = from_str::<Typed>(r#"{"name": "a", "name": "b"}"#, &options()).err();
    assert!(
        error
            .as_ref()
            .map(ToString::to_string)
            .as_deref()
            .is_some_and(|error| error.starts_with("duplicate field `name`")),
        "{error:?}"
    );
}

#[test]
fn enums_read_unit_and_externally_tagged_variants() -> anyhow::Result<()> {
    assert_eq!(
        from_str::<Typed>(r#"{"mode": "plain"}"#, &options())?.mode,
        Some(Mode::Plain)
    );
    assert_eq!(
        from_str::<Typed>(r#"{"mode": {"sized": 3}}"#, &options())?.mode,
        Some(Mode::Sized(3))
    );
    assert!(from_str::<Typed>(r#"{"mode": {"sized": 3, "plain": null}}"#, &options()).is_err());
    Ok(())
}

/// The literal of a number, or the text of a string.
#[derive(Debug, PartialEq)]
enum Written {
    Literal(String),
    Text(String),
}

impl<'de> Deserialize<'de> for Written {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Written_;

        impl<'de> Visitor<'de> for Written_ {
            type Value = Written;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a number literal or a string")
            }

            fn visit_enum<A: EnumAccess<'de>>(self, value: A) -> Result<Written, A::Error> {
                let (literal, variant) = value.variant::<String>()?;
                variant.unit_variant()?;
                Ok(Written::Literal(literal))
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Written, E> {
                Ok(Written::Text(value.to_owned()))
            }
        }

        deserializer.deserialize_newtype_struct(NUMBER_LITERAL, Written_)
    }
}

#[test]
fn a_number_literal_is_delivered_as_written_only_on_request() -> anyhow::Result<()> {
    let written: Vec<Written> = from_str(
        r#"[80.000000000000001, 1e309, /* c */ 8080, "1e3", 310]"#,
        &options(),
    )?;
    assert_eq!(
        written,
        [
            Written::Literal("80.000000000000001".to_owned()),
            Written::Literal("1e309".to_owned()),
            Written::Literal("8080".to_owned()),
            Written::Text("1e3".to_owned()),
            Written::Literal("310".to_owned()),
        ]
    );
    Ok(())
}

#[test]
fn syntax_errors_preserve_structured_positions_for_recovery() -> anyhow::Result<()> {
    let error = from_str::<Typed>("{\n  \"name\" \"private\"\n}", &options())
        .err()
        .context("missing colon must fail")?;
    assert_eq!(error.position(), (2, 10));
    assert_eq!(
        error.to_string(),
        "Expected colon after the string or word in object property on line 2 column 10"
    );
    Ok(())
}

//! The `hostRequirements` property: schema-shaped input, size parsing, and
//! normalized minimums. sshpod treats these values as advisory: it compares
//! them with provider facts and never applies them to the container.

use std::{fmt, num::NonZeroU32};

use indexmap::IndexMap;
use serde::{
    Deserializer,
    de::{self, DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

use super::error::json_pointer_escape;

const ROOT: &str = "/hostRequirements";
const COUNT_RANGE: &str = "must be a whole number from 1 to 4294967295";

/// Provider capacity requested by the project, as written in the document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawHostRequirements {
    /// Requested minimum number of host CPUs.
    pub cpus: Option<u64>,
    /// Requested minimum memory as a schema size string.
    pub memory: Option<String>,
    /// Requested minimum storage as a schema size string.
    pub storage: Option<String>,
    /// Requested GPU availability or capacity.
    pub gpu: Option<RawGpuRequirement>,
    /// Unrecognized properties retained for validation or diagnostics.
    pub extra: IndexMap<String, Value>,
}

/// GPU requirements in one of the forms accepted by the schema.
#[derive(Clone, Debug, PartialEq)]
pub enum RawGpuRequirement {
    /// An explicit GPU requirement flag.
    Boolean(bool),
    /// A GPU requirement keyword; the schema defines only `optional`.
    Name(String),
    /// Minimum GPU capacity with separate fields.
    Detailed(RawGpuDetails),
}

/// Minimum GPU capacity requested in the expanded form.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawGpuDetails {
    /// Requested minimum number of GPU cores.
    pub cores: Option<u64>,
    /// Requested minimum memory as a schema size string.
    pub memory: Option<String>,
    /// Unrecognized properties retained for validation or diagnostics.
    pub extra: IndexMap<String, Value>,
}

/// Reject an explicit `null` instead of treating it as an omitted property,
/// and report type errors and repeated keys with the property path.
pub(super) fn deserialize_present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RawHostRequirements>, D::Error> {
    let value = Unique(ROOT).deserialize(deserializer)?;
    RawHostRequirements::from_value(value)
        .map(Some)
        .map_err(D::Error::custom)
}

impl RawHostRequirements {
    fn from_value(value: Value) -> Result<Self, String> {
        let mut requirements = Self::default();
        for (key, value) in object(value, ROOT)? {
            let path = format!("{ROOT}/{}", json_pointer_escape(&key));
            match key.as_str() {
                "cpus" => requirements.cpus = Some(integer(value, &path)?),
                "memory" => requirements.memory = Some(string(value, &path)?),
                "storage" => requirements.storage = Some(string(value, &path)?),
                "gpu" => requirements.gpu = Some(RawGpuRequirement::from_value(value, &path)?),
                _ => {
                    requirements.extra.insert(key, value);
                }
            }
        }
        Ok(requirements)
    }
}

/// A JSON value whose objects reject repeated keys at any depth. A plain
/// `Value` keeps the last duplicate, so a later key would silently override
/// an earlier one. The field holds the JSON pointer used in errors.
#[derive(Clone, Copy)]
struct Unique<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for Unique<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Unique<'_> {
    type Value = Value;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom(format!("{}: must be a finite number", self.0)))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        self.deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        loop {
            let path = format!("{}/{}", self.0, values.len());
            let Some(value) = items.next_element_seed(Unique(&path))? else {
                return Ok(Value::Array(values));
            };
            values.push(value);
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = entries.next_key::<String>()? {
            let path = format!("{}/{}", self.0, json_pointer_escape(&key));
            if fields.contains_key(&key) {
                return Err(A::Error::custom(format!("{path}: must appear only once")));
            }
            let value = entries.next_value_seed(Unique(&path))?;
            fields.insert(key, value);
        }
        Ok(Value::Object(fields))
    }
}

impl RawGpuRequirement {
    fn from_value(value: Value, path: &str) -> Result<Self, String> {
        match value {
            Value::Bool(value) => Ok(Self::Boolean(value)),
            Value::String(value) => Ok(Self::Name(value)),
            Value::Object(fields) => {
                let mut details = RawGpuDetails::default();
                for (key, value) in fields {
                    let field = format!("{path}/{}", json_pointer_escape(&key));
                    match key.as_str() {
                        "cores" => details.cores = Some(integer(value, &field)?),
                        "memory" => details.memory = Some(string(value, &field)?),
                        _ => {
                            details.extra.insert(key, value);
                        }
                    }
                }
                Ok(Self::Detailed(details))
            }
            Value::Null => Err(format!("{path}: must not be null")),
            Value::Number(_) | Value::Array(_) => Err(format!(
                "{path}: must be a boolean, \"optional\", or an object"
            )),
        }
    }
}

fn object(value: Value, path: &str) -> Result<Map<String, Value>, String> {
    match value {
        Value::Object(fields) => Ok(fields),
        Value::Null => Err(format!("{path}: must be an object, not null")),
        _ => Err(format!("{path}: must be an object")),
    }
}

fn integer(value: Value, path: &str) -> Result<u64, String> {
    match value {
        Value::Null => Err(format!("{path}: must not be null")),
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| format!("{path}: {COUNT_RANGE}")),
        _ => Err(format!("{path}: {COUNT_RANGE}")),
    }
}

fn string(value: Value, path: &str) -> Result<String, String> {
    match value {
        Value::String(value) => Ok(value),
        Value::Null => Err(format!("{path}: must not be null")),
        _ => Err(format!("{path}: must be a string")),
    }
}

/// A byte count. Schema size suffixes are powers of 1024.
///
/// The schema defines only the spelling `^[0-9]+(tb|gb|mb|kb)?$`, not the
/// base. sshpod deliberately uses 1024 because the facts it compares with
/// are measured that way: `MemTotal` in KiB and `df -k` in 1024-byte blocks.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ByteSize(u64);

/// Why a schema size string was rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SizeError {
    /// The value does not match `^[0-9]+(tb|gb|mb|kb)?$`.
    Syntax,
    /// The value does not fit in 64 bits of bytes.
    Overflow,
}

impl fmt::Display for SizeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Syntax => "must be decimal bytes or use a lowercase tb, gb, mb, or kb suffix",
            Self::Overflow => "exceeds the largest supported size of 18446744073709551615 bytes",
        })
    }
}

impl std::error::Error for SizeError {}

const SUFFIXES: [(&str, u32); 4] = [("tb", 4), ("gb", 3), ("mb", 2), ("kb", 1)];

impl ByteSize {
    /// Wrap an exact byte count.
    #[must_use]
    pub const fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    /// The exact byte count.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self.0
    }

    /// Parse a schema size string such as `512mb`, `4gb`, or `1024`.
    ///
    /// # Errors
    ///
    /// Returns [`SizeError::Syntax`] for anything outside the schema pattern,
    /// including uppercase suffixes and decimals, and [`SizeError::Overflow`]
    /// when the byte count does not fit in a `u64`.
    pub fn parse(value: &str) -> Result<Self, SizeError> {
        let (digits, exponent) = SUFFIXES
            .iter()
            .find_map(|(suffix, exponent)| {
                value.strip_suffix(suffix).map(|digits| (digits, *exponent))
            })
            .unwrap_or((value, 0));
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(SizeError::Syntax);
        }
        let count = digits.parse::<u64>().map_err(|_| SizeError::Overflow)?;
        1024_u64
            .checked_pow(exponent)
            .and_then(|multiplier| count.checked_mul(multiplier))
            .map(Self)
            .ok_or(SizeError::Overflow)
    }

    /// Render with one decimal in the largest fitting binary unit, such as
    /// `4.0 GiB`. Tenths are truncated, never rounded up past the value.
    #[must_use]
    pub fn binary(self) -> impl fmt::Display {
        BinarySize(self.0)
    }
}

/// The canonical schema spelling: the largest suffix that divides exactly.
impl fmt::Display for ByteSize {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (suffix, exponent) in SUFFIXES {
            let unit = 1024_u64.pow(exponent);
            if self.0 != 0 && self.0.is_multiple_of(unit) {
                return write!(out, "{}{suffix}", self.0 / unit);
            }
        }
        write!(out, "{}", self.0)
    }
}

struct BinarySize(u64);

impl fmt::Display for BinarySize {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNITS: [(&str, u32); 6] = [
            ("EiB", 6),
            ("PiB", 5),
            ("TiB", 4),
            ("GiB", 3),
            ("MiB", 2),
            ("KiB", 1),
        ];
        let bytes = u128::from(self.0);
        for (name, exponent) in UNITS {
            let unit = 1024_u128.pow(exponent);
            if bytes >= unit {
                let tenths = bytes * 10 / unit;
                return write!(out, "{}.{} {name}", tenths / 10, tenths % 10);
            }
        }
        write!(out, "{bytes} bytes")
    }
}

/// Validated minimum host capacity. Values are advisory and never enter
/// container arguments, approvals, or fingerprints.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HostRequirements {
    /// Minimum logical CPUs.
    pub cpus: Option<NonZeroU32>,
    /// Minimum total memory.
    pub memory: Option<ByteSize>,
    /// Minimum available storage where the checkout lives.
    pub storage: Option<ByteSize>,
    /// Requested GPU access; `None` when omitted.
    pub gpu: Option<GpuRequirement>,
}

impl HostRequirements {
    /// Whether a capacity comparison with provider facts is needed.
    #[must_use]
    pub const fn needs_facts(&self) -> bool {
        self.cpus.is_some() || self.memory.is_some() || self.storage.is_some()
    }
}

/// The normalized GPU request forms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GpuRequirement {
    /// `false`: no GPU is needed.
    Disabled,
    /// `true`: a GPU is required.
    Required,
    /// `"optional"`: a GPU is used when present.
    Optional,
    /// Minimum GPU capacity; an empty object requests any GPU.
    Detailed(GpuDetails),
}

impl GpuRequirement {
    /// Whether the project asks for GPU access in any form.
    #[must_use]
    pub const fn requested(self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

/// Minimum GPU capacity in the expanded form.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GpuDetails {
    /// Minimum GPU cores.
    pub cores: Option<NonZeroU32>,
    /// Minimum GPU memory.
    pub memory: Option<ByteSize>,
}

/// Check a count that the schema requires to be at least 1.
pub(super) fn count(value: u64) -> Result<NonZeroU32, &'static str> {
    let value = u32::try_from(value).map_err(|_| "must be at most 4294967295")?;
    NonZeroU32::new(value).ok_or("must be at least 1")
}

/// Convert validated input. Validation has already rejected every value this
/// drops, so a dropped value cannot change behavior.
pub(super) fn normalize(raw: RawHostRequirements) -> HostRequirements {
    let size = |value: Option<String>| value.and_then(|value| ByteSize::parse(&value).ok());
    HostRequirements {
        cpus: raw.cpus.and_then(|value| count(value).ok()),
        memory: size(raw.memory),
        storage: size(raw.storage),
        gpu: raw.gpu.and_then(|gpu| match gpu {
            RawGpuRequirement::Boolean(true) => Some(GpuRequirement::Required),
            RawGpuRequirement::Boolean(false) => Some(GpuRequirement::Disabled),
            RawGpuRequirement::Name(name) => {
                (name == "optional").then_some(GpuRequirement::Optional)
            }
            RawGpuRequirement::Detailed(details) => Some(GpuRequirement::Detailed(GpuDetails {
                cores: details.cores.and_then(|value| count(value).ok()),
                memory: size(details.memory),
            })),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{ByteSize, SizeError, count};

    #[test]
    fn sizes_use_powers_of_1024_locked_to_integers() {
        for (text, bytes) in [
            ("0", 0),
            ("0gb", 0),
            ("1", 1),
            ("1024", 1024),
            ("1kb", 1024),
            ("512mb", 536_870_912),
            ("4gb", 4_294_967_296),
            ("32gb", 34_359_738_368),
            ("2tb", 2_199_023_255_552),
            ("007kb", 7168),
            ("16777215tb", 18_446_742_974_197_923_840),
        ] {
            assert_eq!(ByteSize::parse(text), Ok(ByteSize::new(bytes)), "{text}");
        }
    }

    #[test]
    fn sizes_reject_other_spellings_and_overflow() {
        for text in [
            "", "gb", "4GB", "4Gb", "4g", "4k", "4kib", "4 gb", " 4gb", "4gb ", "1.5gb", "1.0",
            "-1", "+1", "4pb", "0x10", "4gbgb", "٣gb",
        ] {
            assert_eq!(ByteSize::parse(text), Err(SizeError::Syntax), "{text:?}");
        }
        for text in [
            "16777216tb",
            "18446744073709551616",
            "99999999999999999999999kb",
        ] {
            assert_eq!(ByteSize::parse(text), Err(SizeError::Overflow), "{text}");
        }
        assert_eq!(
            ByteSize::parse("18446744073709551615"),
            Ok(ByteSize::new(u64::MAX))
        );
    }

    #[test]
    fn sizes_render_canonical_spelling_and_binary_units() {
        for (bytes, canonical, binary) in [
            (0, "0", "0 bytes"),
            (1000, "1000", "1000 bytes"),
            (1536, "1536", "1.5 KiB"),
            (536_870_912, "512mb", "512.0 MiB"),
            (4_294_967_296, "4gb", "4.0 GiB"),
            (2_147_483_647, "2147483647", "1.9 GiB"),
            (34_359_738_368, "32gb", "32.0 GiB"),
            ((1 << 50) - 1, "1125899906842623", "1023.9 TiB"),
            (1 << 50, "1024tb", "1.0 PiB"),
            (1 << 60, "1048576tb", "1.0 EiB"),
            (u64::MAX, "18446744073709551615", "15.9 EiB"),
        ] {
            let size = ByteSize::new(bytes);
            assert_eq!(size.to_string(), canonical);
            assert_eq!(size.binary().to_string(), binary);
        }
    }

    #[test]
    fn counts_fit_u32_and_start_at_one() {
        assert_eq!(count(0), Err("must be at least 1"));
        assert_eq!(count(1).map(u32::from), Ok(1));
        assert_eq!(count(u64::from(u32::MAX)).map(u32::from), Ok(u32::MAX));
        assert_eq!(
            count(u64::from(u32::MAX) + 1),
            Err("must be at most 4294967295")
        );
    }
}

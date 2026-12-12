use std::fmt;

use indexmap::IndexMap;
use serde::{
    Deserialize, Deserializer,
    de::{self, EnumAccess, VariantAccess, Visitor},
};
use serde_json::Value;

/// Forwarding declarations before port syntax and ranges are validated.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
pub enum RawForwardPort {
    /// A port number in the container.
    Number(u64),
    /// A host and port expressed as text.
    Host(String),
}

/// A forwarding declaration accepted by schema validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForwardPort {
    /// A port on container loopback.
    Number(u16),
    /// An explicit container-side destination.
    Host {
        /// Host matching the schema’s hostname syntax.
        host: String,
        /// Parsed port digits. The forwarding planner enforces the TCP range.
        port: u32,
    },
}

/// A request for the container engine to publish a port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppPort {
    /// A numeric container port as written in the source JSON.
    Number(PortNumber),
    /// A publish declaration written in the schema’s string form.
    String(String),
}

/// A numeric `appPort` entry as its JSON literal. The schema types these as
/// integers, which only the literal decides: a machine number has already
/// rounded `80.000000000000001` to 80, and cannot hold `1e309` at all.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortNumber {
    literal: String,
    integral: bool,
}

impl PortNumber {
    fn from_literal(literal: String) -> Self {
        Self {
            integral: super::app_port::integral_literal(&literal),
            literal,
        }
    }

    /// The number as written.
    #[must_use]
    pub fn literal(&self) -> &str {
        &self.literal
    }

    /// Whether the literal denotes an integer once any exponent is applied,
    /// as the schema requires; `8080.0` does, `8080.5` does not.
    #[must_use]
    pub const fn is_integral(&self) -> bool {
        self.integral
    }

    /// The value of a literal written as plain decimal digits that fit a
    /// `u64`, without sign, fraction, or exponent.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        self.literal
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| self.literal.parse().ok())
            .flatten()
    }
}

impl fmt::Display for PortNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.literal)
    }
}

/// Reads an `appPort` entry, asking the Dev Container parser for a number's
/// literal; other deserializers supply machine numbers, written back in
/// their shortest form.
pub(super) struct AppPortVisitor;

impl<'de> Visitor<'de> for AppPortVisitor {
    type Value = AppPort;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a port number or a string")
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<AppPort, E> {
        Ok(AppPort::Number(PortNumber::from_literal(value.to_string())))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<AppPort, E> {
        Ok(AppPort::Number(PortNumber::from_literal(value.to_string())))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<AppPort, E> {
        serde_json::Number::from_f64(value)
            .map(|number| AppPort::Number(PortNumber::from_literal(number.to_string())))
            .ok_or_else(|| E::custom("port numbers must be finite"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<AppPort, E> {
        Ok(AppPort::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<AppPort, E> {
        Ok(AppPort::String(value))
    }

    fn visit_enum<A: EnumAccess<'de>>(self, value: A) -> Result<AppPort, A::Error> {
        literal_number(value).map(AppPort::Number)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<AppPort, D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// The number the JSONC parser delivers through its private enum signal.
pub(super) fn literal_number<'de, A: EnumAccess<'de>>(value: A) -> Result<PortNumber, A::Error> {
    let (literal, variant) = value.variant::<String>()?;
    variant.unit_variant()?;
    Ok(PortNumber::from_literal(literal))
}

impl<'de> Deserialize<'de> for AppPort {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_newtype_struct(super::jsonc::NUMBER_LITERAL, AppPortVisitor)
    }
}

/// The URL protocol suggested to clients of a forwarded port.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum PortProtocol {
    /// Advertise an HTTP endpoint.
    #[serde(rename = "http")]
    Http,
    /// Advertise an HTTPS endpoint.
    #[serde(rename = "https")]
    Https,
}

/// The project’s requested client behavior when a port is forwarded.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum AutoForwardAction {
    /// Notify the client that forwarding is active.
    #[serde(rename = "notify")]
    Notify,
    /// Request that the client open a browser.
    #[serde(rename = "openBrowser")]
    OpenBrowser,
    /// Request that the client open a browser only the first time.
    #[serde(rename = "openBrowserOnce")]
    OpenBrowserOnce,
    /// Request that the client open its preview view.
    #[serde(rename = "openPreview")]
    OpenPreview,
    /// Forward without an announcement.
    #[serde(rename = "silent")]
    Silent,
    /// Omit this port from automatic forwarding.
    #[serde(rename = "ignore")]
    Ignore,
}

/// Client-facing settings attached to a forwarding selector or a fallback.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PortAttributes {
    /// Presentation label for the forwarded service.
    pub label: Option<String>,
    /// Protocol scheme to use when displaying the service address.
    pub protocol: Option<PortProtocol>,
    /// Behavior requested when forwarding becomes active.
    pub on_auto_forward: Option<AutoForwardAction>,
    /// Whether the chosen local port must match the requested service port.
    pub require_local_port: Option<bool>,
    /// Whether a client may elevate privileges to bind the port.
    pub elevate_if_needed: Option<bool>,
    /// Additional properties retained for schema validation.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// Parse the shared forward-port syntax for both validation and normalization.
pub(super) fn normalize_forward_port(port: &RawForwardPort) -> Result<ForwardPort, &'static str> {
    match port {
        RawForwardPort::Number(value) => u16::try_from(*value)
            .map(ForwardPort::Number)
            .map_err(|_| "numeric port must be between 0 and 65535"),
        RawForwardPort::Host(value) => {
            let Some((host, port)) = value.rsplit_once(':') else {
                return Err("string port must have the form `host:port`");
            };
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            {
                return Err("port host must contain lowercase letters, digits, or hyphens");
            }
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err("string port must contain one to five decimal digits");
            }
            let port = port
                .parse::<u32>()
                .map_err(|_| "string port must contain a decimal port")?;
            Ok(ForwardPort::Host {
                host: host.to_owned(),
                port,
            })
        }
    }
}

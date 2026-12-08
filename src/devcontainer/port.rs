use indexmap::IndexMap;
use serde::Deserialize;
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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
pub enum AppPort {
    /// A numeric container port as represented in the source JSON.
    Number(serde_json::Number),
    /// A publish declaration written in the schema’s string form.
    String(String),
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

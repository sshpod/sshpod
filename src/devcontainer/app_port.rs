//! Parse `appPort` into loopback TCP publish requests (the v1 grammar).
//!
//! The schema accepts any integer or string. sshpod v1 publishes only on the
//! provider's IPv4 loopback, so it accepts a number `N` (`N:N`), `"H:C"`, and
//! equal-length ascending ranges `"A-B:C-D"`, each with an optional
//! `127.0.0.1:` prefix and `/tcp` suffix. Anything else the schema allows is
//! reported as unsupported at runtime normalization, never as invalid JSON.

use std::fmt;

use super::{
    OneOrMany,
    error::{RuntimeErrorKind, RuntimeOptionError},
    port::{AppPort, PortNumber},
};

/// The only bind address sshpod publishes on.
pub(crate) const LOOPBACK: &str = "127.0.0.1";
/// Bound on declared entries; ranges count once.
const MAX_ENTRIES: usize = 128;
/// Bound on published host ports, counting every port of every range, so a
/// wide range cannot ask the engine for thousands of forwarders.
const MAX_PORTS: usize = 256;

/// An inclusive, ascending span of TCP ports from 1 through 65535.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct PortSpan {
    start: u16,
    end: u16,
}

impl PortSpan {
    pub(crate) const fn start(self) -> u16 {
        self.start
    }

    pub(crate) const fn end(self) -> u16 {
        self.end
    }

    const fn width(self) -> u16 {
        self.end - self.start
    }

    fn len(self) -> usize {
        usize::from(self.width()) + 1
    }

    const fn overlaps(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }
}

impl fmt::Display for PortSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end)
        }
    }
}

/// A request to publish container TCP ports on the provider's IPv4 loopback.
/// Spans have equal widths, so each host port maps to one container port.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct AppPortMapping {
    host: PortSpan,
    container: PortSpan,
}

impl AppPortMapping {
    pub(crate) const fn host(self) -> PortSpan {
        self.host
    }

    pub(crate) const fn container(self) -> PortSpan {
        self.container
    }
}

/// The canonical spelling, also used by the creation fingerprint, so `8080`
/// and `"8080:8080"` are the same request.
impl fmt::Display for AppPortMapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{LOOPBACK}:{}:{}/tcp", self.host, self.container)
    }
}

/// Why an `appPort` entry cannot be published by sshpod v1.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AppPortError {
    Variable,
    NotInteger,
    OutOfRange,
    LeadingZero,
    BareString,
    BindAddress,
    Protocol,
    Syntax,
    Descending,
    RangeWidth,
    TooMany,
    TooManyPorts,
    Conflict { first: usize },
}

impl fmt::Display for AppPortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Variable => f.write_str(
                "variables are not supported for port publishing yet; write literal ports",
            ),
            Self::NotInteger => {
                f.write_str("write a port number as a plain integer without a fraction or exponent")
            }
            Self::OutOfRange => f.write_str("ports must be from 1 through 65535"),
            Self::LeadingZero => f.write_str("ports must not have leading zeros"),
            Self::BareString => {
                f.write_str("write host:container, for example \"8080:8080\", or use a number")
            }
            Self::BindAddress => {
                f.write_str("the bind address is fixed to 127.0.0.1; omit it or write 127.0.0.1")
            }
            Self::Protocol => f.write_str("only TCP is supported; omit the protocol or write /tcp"),
            Self::Syntax => f.write_str(
                "expected [127.0.0.1:]host:container[/tcp] with decimal ports or A-B port ranges",
            ),
            Self::Descending => f.write_str("port ranges must be ascending"),
            Self::RangeWidth => {
                f.write_str("host and container ranges must contain the same number of ports")
            }
            Self::TooMany => write!(f, "at most {MAX_ENTRIES} entries are supported"),
            Self::TooManyPorts => write!(
                f,
                "at most {MAX_PORTS} ports can be published in total, counting every port of each range; narrow the ranges"
            ),
            Self::Conflict { first } => write!(
                f,
                "host ports overlap a different mapping at /appPort/{first}"
            ),
        }
    }
}

pub(super) fn entry_path(ports: &OneOrMany<AppPort>, index: usize) -> String {
    match ports {
        OneOrMany::One(_) => "/appPort".to_owned(),
        OneOrMany::Many(_) => format!("/appPort/{index}"),
    }
}

/// Parse every entry, dropping identical duplicates and rejecting
/// overlapping host ports. The result is sorted, so declaration order never
/// changes the creation arguments or fingerprint.
pub(super) fn normalize(
    ports: &OneOrMany<AppPort>,
) -> Result<Vec<AppPortMapping>, Vec<RuntimeOptionError>> {
    let entries = ports.as_slice();
    if entries.len() > MAX_ENTRIES {
        return Err(vec![RuntimeOptionError::whole_property(
            "/appPort".to_owned(),
            RuntimeErrorKind::AppPort(AppPortError::TooMany),
        )]);
    }
    let mut accepted: Vec<(usize, AppPortMapping)> = Vec::with_capacity(entries.len());
    let mut errors = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let parsed = parse(entry).and_then(|mapping| {
            match accepted
                .iter()
                .find(|(_, other)| other.host.overlaps(mapping.host))
            {
                Some((_, other)) if *other == mapping => Ok(None),
                Some((first, _)) => Err(AppPortError::Conflict { first: *first }),
                None => Ok(Some(mapping)),
            }
        });
        match parsed {
            Ok(Some(mapping)) => accepted.push((index, mapping)),
            Ok(None) => {}
            Err(kind) => errors.push(RuntimeOptionError::property(
                entry_path(ports, index),
                &spelling(entry),
                RuntimeErrorKind::AppPort(kind),
            )),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let total: usize = accepted.iter().map(|(_, mapping)| mapping.host.len()).sum();
    if total > MAX_PORTS {
        return Err(vec![RuntimeOptionError::whole_property(
            "/appPort".to_owned(),
            RuntimeErrorKind::AppPort(AppPortError::TooManyPorts),
        )]);
    }
    let mut mappings: Vec<_> = accepted.into_iter().map(|(_, mapping)| mapping).collect();
    mappings.sort_unstable();
    Ok(mappings)
}

/// Whether a JSON number literal denotes an integer, decided on its digits:
/// a parsed float would already have rounded `80.000000000000001` to 80.
pub(super) fn integral_literal(literal: &str) -> bool {
    let unsigned = literal.strip_prefix('-').unwrap_or(literal);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let shift = exponent
        .parse::<i64>()
        .unwrap_or(if exponent.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        });
    // Digits from this position on lie after the decimal point.
    let point = i64::try_from(whole.len())
        .unwrap_or(i64::MAX)
        .saturating_add(shift);
    whole
        .bytes()
        .chain(fraction.bytes())
        .zip(0_i64..)
        .all(|(digit, position)| position < point || digit == b'0')
}

fn spelling(entry: &AppPort) -> String {
    match entry {
        AppPort::Number(number) => number.literal().to_owned(),
        AppPort::String(text) => text.clone(),
    }
}

/// A port written as a number, classified by its literal. Written as an
/// integer, only its digits matter, however many there are.
fn number_port(number: &PortNumber) -> Result<u16, AppPortError> {
    let literal = number.literal();
    let digits = literal.strip_prefix('-').unwrap_or(literal);
    if digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return number
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
            .filter(|port| *port != 0)
            .ok_or(AppPortError::OutOfRange);
    }
    // 8080.0 and 1e3 satisfy the schema's integer type but are not written
    // as integers; a port is never spelled that way. Beyond the port range
    // they are out of range however they are written, including 1e309,
    // which no machine number holds.
    let in_range = literal
        .parse::<f64>()
        .is_ok_and(|value| (1.0..=65535.0).contains(&value));
    Err(if in_range {
        AppPortError::NotInteger
    } else {
        AppPortError::OutOfRange
    })
}

fn parse(entry: &AppPort) -> Result<AppPortMapping, AppPortError> {
    match entry {
        AppPort::Number(number) => {
            let port = number_port(number)?;
            let span = PortSpan {
                start: port,
                end: port,
            };
            Ok(AppPortMapping {
                host: span,
                container: span,
            })
        }
        AppPort::String(text) => parse_text(text),
    }
}

fn parse_text(text: &str) -> Result<AppPortMapping, AppPortError> {
    if text.contains("${") {
        return Err(AppPortError::Variable);
    }
    let body = match text.split_once('/') {
        None => text,
        Some((body, "tcp")) => body,
        Some(_) => return Err(AppPortError::Protocol),
    };
    let mut fields = body.rsplitn(3, ':');
    let container = fields.next().unwrap_or_default();
    let Some(host) = fields.next() else {
        return span(container).and(Err(AppPortError::BareString));
    };
    let (host, container) = (span(host)?, span(container)?);
    if fields.next().is_some_and(|address| address != LOOPBACK) {
        return Err(AppPortError::BindAddress);
    }
    if host.width() != container.width() {
        return Err(AppPortError::RangeWidth);
    }
    Ok(AppPortMapping { host, container })
}

fn span(text: &str) -> Result<PortSpan, AppPortError> {
    let (start, end) = text.split_once('-').unwrap_or((text, text));
    let (start, end) = (port(start)?, port(end)?);
    if start > end {
        return Err(AppPortError::Descending);
    }
    Ok(PortSpan { start, end })
}

/// Strict decimal ASCII: no sign, whitespace, or leading zero.
fn port(text: &str) -> Result<u16, AppPortError> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AppPortError::Syntax);
    }
    if text.len() > 1 && text.starts_with('0') {
        return Err(AppPortError::LeadingZero);
    }
    if text.len() > 5 {
        return Err(AppPortError::OutOfRange);
    }
    text.parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or(AppPortError::OutOfRange)
}

#[cfg(test)]
mod tests;

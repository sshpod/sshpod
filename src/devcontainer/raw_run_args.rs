//! Vetted runtime arguments. Only resolved values may reach execution.

use super::error::{RuntimeErrorKind, RuntimeOptionError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RawRunArgName {
    ShmSize,
    Memory,
    MemoryReservation,
    Cpus,
    PidsLimit,
    Ulimit,
    Hostname,
}

impl RawRunArgName {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "--shm-size" => Some(Self::ShmSize),
            "--memory" => Some(Self::Memory),
            "--memory-reservation" => Some(Self::MemoryReservation),
            "--cpus" => Some(Self::Cpus),
            "--pids-limit" => Some(Self::PidsLimit),
            "--ulimit" => Some(Self::Ulimit),
            "--hostname" => Some(Self::Hostname),
            _ => None,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ShmSize => "--shm-size",
            Self::Memory => "--memory",
            Self::MemoryReservation => "--memory-reservation",
            Self::Cpus => "--cpus",
            Self::PidsLimit => "--pids-limit",
            Self::Ulimit => "--ulimit",
            Self::Hostname => "--hostname",
        }
    }

    const fn grammar(self) -> &'static str {
        match self {
            Self::ShmSize => "a positive integer size with optional b/k/m/g suffix, at most 64g",
            Self::Memory | Self::MemoryReservation => {
                "an integer size with optional b/k/m/g suffix, from 6m through 1024g"
            }
            Self::Cpus => {
                "a decimal greater than 0 and at most 1024, with at most 3 fractional digits"
            }
            Self::PidsLimit => "an integer from 1 through 4194304",
            Self::Ulimit => {
                "nofile=soft:hard or nproc=soft:hard, with 1 <= soft <= hard <= 1048576"
            }
            Self::Hostname => "an RFC 1123 hostname of at most 253 ASCII characters",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UlimitKind {
    Nofile,
    Nproc,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct RawRunArg {
    name: RawRunArgName,
    argument: String,
    index: usize,
    ulimit: Option<UlimitKind>,
    from_variable: bool,
}

impl std::fmt::Display for RawRunArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.from_variable {
            write!(f, "{}=<resolved from variable>", self.name.as_str())
        } else {
            f.write_str(self.argument())
        }
    }
}

impl std::fmt::Debug for RawRunArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl RawRunArg {
    fn parse(name: RawRunArgName, value: &str, index: usize) -> Result<Self, RuntimeErrorKind> {
        let mut ulimit = None;
        let valid = match name {
            RawRunArgName::ShmSize => size(value).is_some_and(|n| (1..=64 * GIB).contains(&n)),
            RawRunArgName::Memory | RawRunArgName::MemoryReservation => {
                size(value).is_some_and(|n| (6 * MIB..=1024 * GIB).contains(&n))
            }
            RawRunArgName::Cpus => cpus(value),
            RawRunArgName::PidsLimit => {
                integer(value).is_some_and(|n| (1..=4_194_304).contains(&n))
            }
            RawRunArgName::Ulimit => {
                ulimit = parse_ulimit(value);
                ulimit.is_some()
            }
            RawRunArgName::Hostname => hostname(value),
        };
        if !valid {
            return Err(name.invalid_value());
        }
        Ok(Self {
            name,
            argument: format!("{}={value}", name.as_str()),
            index,
            ulimit,
            from_variable: false,
        })
    }

    pub(crate) const fn name(&self) -> RawRunArgName {
        self.name
    }

    pub(crate) fn argument(&self) -> &str {
        &self.argument
    }

    /// Only literal numeric and resource-limit arguments are safe in a
    /// creation diagnostic. A resolved variable can contain a secret.
    pub(crate) fn drift_value(&self) -> Option<&str> {
        (!self.from_variable && self.name != RawRunArgName::Hostname).then(|| self.argument())
    }

    pub(crate) const fn index(&self) -> usize {
        self.index
    }
}

impl RawRunArgName {
    const fn invalid_value(self) -> RuntimeErrorKind {
        RuntimeErrorKind::InvalidRawValue {
            option: self.as_str(),
            grammar: self.grammar(),
        }
    }
}

#[derive(Clone)]
pub(crate) enum RawRunArgTemplate {
    Literal(RawRunArg),
    Pending {
        name: RawRunArgName,
        value: String,
        index: usize,
    },
}

impl RawRunArgTemplate {
    pub(super) fn parse(
        element: &str,
        index: usize,
        previous: &[Self],
    ) -> Result<Self, RuntimeOptionError> {
        let error = |kind| RuntimeOptionError::new(index, element, kind);
        let (name, value) = element
            .split_once('=')
            .map_or((element, None), |(n, v)| (n, Some(v)));
        let name =
            RawRunArgName::parse(name).ok_or_else(|| error(RuntimeErrorKind::UnknownOption))?;
        let value = value.ok_or_else(|| error(name.invalid_value()))?;
        let slot = if value.contains("${") {
            match super::Variables::project_expressions_supported(value) {
                Ok(true) => Self::Pending {
                    name,
                    value: value.to_owned(),
                    index,
                },
                supported => {
                    let mut invalid = error(name.invalid_value());
                    invalid.resolution_source = supported.err().map(std::sync::Arc::new);
                    return Err(invalid);
                }
            }
        } else {
            Self::Literal(RawRunArg::parse(name, value, index).map_err(error)?)
        };
        if let Some(key) = slot.key()
            && let Some(first) = previous.iter().find(|other| other.key() == Some(key))
        {
            return Err(error(RuntimeErrorKind::Repeated {
                option: name.as_str(),
                first: first.index(),
            }));
        }
        Ok(slot)
    }

    // An expression can select the ulimit type, but never an option name.
    const fn key(&self) -> Option<(RawRunArgName, Option<UlimitKind>)> {
        match self {
            Self::Literal(arg) => Some((arg.name, arg.ulimit)),
            Self::Pending {
                name: RawRunArgName::Ulimit,
                ..
            } => None,
            Self::Pending { name, .. } => Some((*name, None)),
        }
    }

    const fn index(&self) -> usize {
        match self {
            Self::Literal(arg) => arg.index,
            Self::Pending { index, .. } => *index,
        }
    }

    pub(super) fn pending_value(&self) -> Option<(usize, &str)> {
        match self {
            Self::Literal(_) => None,
            Self::Pending { value, index, .. } => Some((*index, value)),
        }
    }

    pub(crate) fn report_entry(&self) -> (usize, String) {
        match self {
            Self::Literal(arg) => (arg.index, arg.argument.clone()),
            Self::Pending { name, value, index } => (
                *index,
                format!("{}={}", name.as_str(), super::redact_runtime_element(value)),
            ),
        }
    }

    pub(super) fn resolve(
        &self,
        resolve: &mut impl FnMut(&str) -> anyhow::Result<String>,
        previous: &[RawRunArg],
    ) -> Result<RawRunArg, RuntimeOptionError> {
        let error = |kind| RuntimeOptionError::new(self.index(), "<redacted value>", kind);
        let arg = match self {
            Self::Literal(arg) => arg.clone(),
            Self::Pending { name, value, index } => {
                let resolved = resolve(value).map_err(|source| {
                    let mut failure = error(RuntimeErrorKind::ResolutionFailed);
                    failure.resolution_source = Some(std::sync::Arc::new(source));
                    failure
                })?;
                if resolved.len()
                    > super::runtime_options::MAX_ELEMENT_BYTES - name.as_str().len() - 1
                {
                    return Err(error(RuntimeErrorKind::TooLong));
                }
                RawRunArg {
                    from_variable: true,
                    ..RawRunArg::parse(*name, &resolved, *index).map_err(error)?
                }
            }
        };
        if let Some(first) = previous
            .iter()
            .find(|other| other.name == arg.name && other.ulimit == arg.ulimit)
        {
            return Err(error(RuntimeErrorKind::Repeated {
                option: arg.name.as_str(),
                first: first.index,
            }));
        }
        Ok(arg)
    }
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

fn integer(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn size(value: &str) -> Option<u64> {
    let (digits, multiplier) = match value.as_bytes().last()?.to_ascii_lowercase() {
        b'b' => (value.strip_suffix(['b', 'B'])?, 1),
        b'k' => (value.strip_suffix(['k', 'K'])?, 1024),
        b'm' => (value.strip_suffix(['m', 'M'])?, MIB),
        b'g' => (value.strip_suffix(['g', 'G'])?, GIB),
        _ => (value, 1),
    };
    integer(digits)?.checked_mul(multiplier)
}

fn cpus(value: &str) -> bool {
    let (whole, fraction) = value
        .split_once('.')
        .map_or((value, None), |(w, f)| (w, Some(f)));
    let Some(whole) = integer(whole) else {
        return false;
    };
    let fraction = match fraction {
        None => 0,
        Some(value) => {
            if value.len() > 3 {
                return false;
            }
            let Some(digits) = integer(value) else {
                return false;
            };
            digits
        }
    };
    (whole > 0 || fraction > 0) && (whole < 1024 || (whole == 1024 && fraction == 0))
}

fn parse_ulimit(value: &str) -> Option<UlimitKind> {
    let (name, limits) = value.split_once('=')?;
    let kind = match name {
        "nofile" => UlimitKind::Nofile,
        "nproc" => UlimitKind::Nproc,
        _ => return None,
    };
    let (soft, hard) = limits.split_once(':')?;
    let (soft, hard) = (integer(soft)?, integer(hard)?);
    (soft >= 1 && soft <= hard && hard <= 1_048_576).then_some(kind)
}

fn hostname(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

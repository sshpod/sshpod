//! Port publishing on the provider: the validated creation input, the
//! engine locality check, and the observation of effective bindings.

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::strict_json::{Object, UniqueMap};
use crate::provider::{Bounded, Executor, ProviderUnavailable};

const LOCATION_OUTPUT_LIMIT: usize = 4 * 1024;
const PORTS_OUTPUT_LIMIT: usize = 64 * 1024;
const PORTS_FORMAT: &str =
    r#"{"Running":{{json .State.Running}},"Ports":{{json .NetworkSettings.Ports}}}"#;
/// The bindings a container was created with, which it keeps while stopped.
const CREATION_BINDINGS_FORMAT: &str = "{{json .HostConfig.PortBindings}}";

/// The file whose presence tells Podman that it runs inside a Podman machine
/// guest: `markerFile` in containers/common `pkg/machine/machine.go`, read by
/// `IsPodmanMachine()` and `IsGvProxyBased()` (Podman 5.x). In such a guest,
/// libpod's `convertPortMappings()` (`libpod/networking_common.go`) drops
/// the `HostIP` of every mapping so the gvproxy forwarder can reach it, so a
/// requested `127.0.0.1` binding listens on every guest interface. WSL
/// machines keep the address but forward through WSL instead; the provider's
/// loopback cannot be promised for any machine type. A guest is any
/// provider where the path exists, stricter than Podman's readable-file test.
const MACHINE_MARKER: &str = "/etc/containers/podman-machine";

/// Print the machine marker's presence, then Podman's own answer, in one
/// invocation. `$1` is the Podman executable and `$2` the marker path; both
/// are arguments, never interpolated. `test -e` is also false when a parent
/// cannot be searched or a lookup is denied. A successful parent listing
/// must prove that an entry is absent; search permission alone cannot.
const LOCATION_SCRIPT: &str = r#"marker_location() {
    path=$1
    while [ -n "$path" ]; do
        test -e "$path"; exists=$?
        test -L "$path"; link=$?
        case "$exists:$link" in
            0:0|0:1|1:0)
                if [ "$path" = "$1" ]; then echo machine; else echo unknown; fi
                return ;;
            1:1) ;;
            *) echo unknown; return ;;
        esac
        name=${path##*/}
        parent=${path%/*}
        parent=${parent:-/}
        test -d "$parent"; directory=$?
        test -x "$parent"; searchable=$?
        case "$directory:$searchable" in
            0:0)
                entries=$(LC_ALL=C QUOTING_STYLE=literal ls -a1 -- "$parent" 2>/dev/null) || { echo unknown; return; }
                case "
$entries
" in
                    *"
$name
"*) echo unknown ;;
                    *) echo host ;;
                esac
                return ;;
            1:1) path=$parent ;;
            *) echo unknown; return ;;
        esac
    done
    echo unknown
}
marker_location "$2"
exec "$1" info --format '{{json .Host.ServiceIsRemote}}'"#;

/// Container TCP ports published on the provider's IPv4 loopback. Spans are
/// ascending, nonzero, and of equal width; `commands` renders the argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PublishedPort {
    pub(super) host: (u16, u16),
    pub(super) container: (u16, u16),
}

impl PublishedPort {
    pub(crate) fn new(host: (u16, u16), container: (u16, u16)) -> Option<Self> {
        let valid = |(start, end): (u16, u16)| start != 0 && start <= end;
        (valid(host) && valid(container) && host.1 - host.0 == container.1 - container.0)
            .then_some(Self { host, container })
    }

    pub(super) const BIND_ADDRESS: Ipv4Addr = Ipv4Addr::LOCALHOST;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EngineLocation {
    Local,
    Remote,
    /// Local to a Podman machine guest, where Podman binds published ports
    /// on every guest interface.
    MachineGuest,
    Unknown,
}

impl EngineLocation {
    fn parse(output: &str) -> Self {
        let Some((marker, answer)) = output.split_once('\n') else {
            return Self::Unknown;
        };
        match (marker, answer.trim()) {
            ("machine" | "host" | "unknown", "true") => Self::Remote,
            ("machine", "false") => Self::MachineGuest,
            ("host", "false") => Self::Local,
            _ => Self::Unknown,
        }
    }
}

fn location_arguments(podman: &str, marker: &str) -> Vec<String> {
    vec![
        "-c".to_owned(),
        LOCATION_SCRIPT.to_owned(),
        "sshpod-engine".to_owned(),
        podman.to_owned(),
        marker.to_owned(),
    ]
}

/// Ask the engine whether it is a remote service, and the provider whether
/// it is a Podman machine guest. Publishing binds the engine host's
/// loopback, which is the provider's only when the engine is local to it.
/// Anything but a clear answer is unknown; only a dropped SSH connection is
/// an error.
pub(crate) fn engine_location(executor: &Executor) -> Result<EngineLocation> {
    let output = executor.bounded_probe(
        "/bin/sh",
        &location_arguments(&executor.provider().podman(), MACHINE_MARKER),
        "podman info",
        LOCATION_OUTPUT_LIMIT,
        super::time_limit(super::inspect::QUERY_DEADLINE),
    );
    Ok(match output {
        Ok(Bounded::Completed(output)) if output.status.success() => {
            EngineLocation::parse(&output.stdout)
        }
        Err(error) if error.is::<ProviderUnavailable>() => return Err(error),
        Ok(_) | Err(_) => EngineLocation::Unknown,
    })
}

/// Whether a container verified by ID was created to publish any port.
/// Only an object is a confirmed answer; an unknown observation must never
/// authorize restarting a container, even when its engine is local.
pub(crate) fn publishes_ports(executor: &Executor, id: &str) -> Result<bool> {
    let output = executor.bounded_probe(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            CREATION_BINDINGS_FORMAT.into(),
            id.into(),
        ],
        "podman container inspect",
        PORTS_OUTPUT_LIMIT,
        super::time_limit(super::inspect::QUERY_DEADLINE),
    );
    Ok(match output {
        Ok(Bounded::Completed(output)) if output.status.success() => {
            creation_bindings_requested(&output.stdout)
                .context("could not verify the original container's creation port bindings")?
        }
        Err(error) if error.is::<ProviderUnavailable>() => return Err(error),
        Ok(_) | Err(_) => bail!("could not verify the original container's creation port bindings"),
    })
}

fn creation_bindings_requested(output: &str) -> Option<bool> {
    serde_json::from_str::<UniqueMap<Value>>(output)
        .ok()
        .map(|bindings| !bindings.0.is_empty())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BindScope {
    Loopback,
    Wildcard,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct PortBinding {
    /// `None` when Podman reports no address, which binds every address.
    pub(crate) host_ip: Option<IpAddr>,
    pub(crate) host_port: u16,
    pub(crate) container_port: u16,
    pub(crate) protocol: &'static str,
    pub(crate) scope: BindScope,
}

impl fmt::Display for PortBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.host_ip {
            None => f.write_str("*")?,
            Some(IpAddr::V4(address)) => write!(f, "{address}")?,
            Some(IpAddr::V6(address)) => write!(f, "[{address}]")?,
        }
        write!(
            f,
            ":{}->{}/{}",
            self.host_port, self.container_port, self.protocol
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    #[serde(rename = "Running")]
    running: bool,
    #[serde(rename = "Ports")]
    ports: Option<UniqueMap<Option<Vec<UniqueMap<Value>>>>>,
}

/// Best-effort observation by a verified container ID, separate from every
/// other inspection so its failure leaves them intact. `None` means the
/// bindings are unknown: a stopped container, or a failed, slow, oversized,
/// or malformed answer. The running state comes from the same query, so a
/// container that stopped after an earlier check is never reported.
pub(crate) fn published_ports(executor: &Executor, id: &str) -> Option<Vec<PortBinding>> {
    let output = executor
        .bounded_probe(
            &executor.provider().podman(),
            &[
                "container".into(),
                "inspect".into(),
                "--format".into(),
                PORTS_FORMAT.into(),
                id.into(),
            ],
            "podman container inspect",
            PORTS_OUTPUT_LIMIT,
            super::time_limit(super::inspect::QUERY_DEADLINE),
        )
        .ok()?;
    match output {
        Bounded::Completed(output) if output.status.success() => parse_bindings(&output.stdout),
        Bounded::Completed(_) | Bounded::TimedOut => None,
    }
}

/// Engine output is untrusted: any malformed or duplicate key, address, or
/// port makes the whole observation unknown rather than partially reported.
fn parse_bindings(output: &str) -> Option<Vec<PortBinding>> {
    let Object(observation) = serde_json::from_str::<Object<Observation>>(output).ok()?;
    if !observation.running {
        return None;
    }
    let mut bindings = Vec::new();
    for (key, raw) in observation.ports?.0 {
        let (port, protocol) = key.split_once('/')?;
        let protocol = match protocol {
            "tcp" => "tcp",
            "udp" => "udp",
            "sctp" => "sctp",
            _ => return None,
        };
        let container_port = decimal_port(port)?;
        for binding in raw.unwrap_or_default() {
            let field = |name| {
                binding
                    .0
                    .iter()
                    .find(|(key, _)| key == name)
                    .and_then(|(_, value)| value.as_str())
            };
            let (host_ip, host_port) = (field("HostIp")?, field("HostPort")?);
            let host_ip = match host_ip {
                "" => None,
                text => Some(text.parse::<IpAddr>().ok()?),
            };
            bindings.push(PortBinding {
                scope: match host_ip {
                    Some(address) if address.is_loopback() => BindScope::Loopback,
                    Some(address) if !address.is_unspecified() => BindScope::Other,
                    _ => BindScope::Wildcard,
                },
                host_ip,
                host_port: decimal_port(host_port)?,
                container_port,
                protocol,
            });
        }
    }
    bindings.sort_unstable_by_key(|binding| (binding.host_port, binding.host_ip));
    Some(bindings)
}

fn decimal_port(text: &str) -> Option<u16> {
    let plain = !text.is_empty()
        && text.len() <= 5
        && !(text.len() > 1 && text.starts_with('0'))
        && text.bytes().all(|byte| byte.is_ascii_digit());
    plain
        .then(|| text.parse::<u16>().ok())
        .flatten()
        .filter(|port| *port != 0)
}

#[cfg(test)]
mod tests;

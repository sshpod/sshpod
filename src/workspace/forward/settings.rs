use anyhow::{Context, Result, bail, ensure};

use crate::devcontainer::{
    AutoForwardAction, ForwardPort, PortAttributes, PortProtocol, PortsConfig,
};

pub(super) struct Binding {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) local: u16,
    pub(super) exact: bool,
    pub(super) label: Option<String>,
    pub(super) scheme: &'static str,
    pub(super) silent: bool,
    pub(super) elevate: bool,
}

pub(super) fn bindings(ports: &PortsConfig, mapping: Option<&str>) -> Result<Vec<Binding>> {
    let mut desired = Vec::new();
    if let Some(mapping) = mapping {
        let (local, remote) = mapping.split_once(':').unwrap_or((mapping, mapping));
        desired.push(("127.0.0.1", numeric(remote)?, numeric(local)?));
    } else {
        ensure!(
            ports.forward.len() <= 64,
            "a foreground session supports up to 64 ports"
        );
        for port in &ports.forward {
            let (host, port) = match port {
                ForwardPort::Number(n) => ("127.0.0.1", *n),
                ForwardPort::Host { host, port } => (
                    host.as_str(),
                    u16::try_from(*port).context("destination port exceeds 65535")?,
                ),
            };
            if !desired.contains(&(host, port, port)) {
                desired.push((host, port, port));
            }
        }
    }
    ensure!(
        !desired.is_empty(),
        "specify [LOCAL:]REMOTE or configure forwardPorts"
    );
    let mut result: Vec<Binding> = Vec::new();
    for (host, port, local) in desired {
        ensure!(
            port != 0,
            "the destination port must be between 1 and 65535"
        );
        ensure!(valid_host(host), "invalid destination hostname");
        let attrs = attributes(ports, host, port)?;
        if let Some(unknown) = attrs.and_then(|a| a.extra.keys().next()) {
            bail!("unsupported port attribute {unknown:?} for {host}:{port}");
        }
        let action = attrs.and_then(|a| a.on_auto_forward);
        if mapping.is_none() {
            match action {
                Some(AutoForwardAction::Ignore) => continue,
                Some(
                    AutoForwardAction::OpenBrowser
                    | AutoForwardAction::OpenBrowserOnce
                    | AutoForwardAction::OpenPreview,
                ) => bail!(
                    "browser and preview actions require a GUI client; use an explicit [LOCAL:]REMOTE mapping to forward in the terminal"
                ),
                _ => {}
            }
        }
        let scheme = match attrs.and_then(|a| a.protocol) {
            Some(PortProtocol::Http) => "http",
            Some(PortProtocol::Https) => "https",
            None => "tcp",
        };
        let exact = mapping.is_some() || attrs.is_some_and(|a| a.require_local_port == Some(true));
        if exact && let Some(previous) = result.iter().find(|b| b.exact && b.local == local) {
            bail!(
                "{}:{} and {host}:{port} both require local port {local}; choose one destination or allow a fallback port",
                previous.host,
                previous.port
            );
        }
        result.push(Binding {
            host: host.into(),
            port,
            local,
            scheme,
            label: attrs.and_then(|a| a.label.clone()),
            exact,
            elevate: attrs.is_some_and(|a| a.elevate_if_needed == Some(true)),
            silent: mapping.is_none() && action == Some(AutoForwardAction::Silent),
        });
    }
    ensure!(
        !result.is_empty(),
        "all configured ports have onAutoForward set to ignore"
    );
    // A flexible mapping must not occupy a later mapping's required port.
    result.sort_by_key(|binding| !binding.exact);
    Ok(result)
}

fn numeric(value: &str) -> Result<u16> {
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        "expected a numeric port in [LOCAL:]REMOTE"
    );
    value.parse().context("port exceeds 65535")
}

fn valid_host(host: &str) -> bool {
    host.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn selector_port(value: &str) -> Option<u16> {
    if !value
        .as_bytes()
        .first()
        .is_some_and(|byte| matches!(*byte, b'1'..=b'9'))
    {
        return None;
    }
    value.parse().ok()
}

fn attributes<'a>(
    ports: &'a PortsConfig,
    host: &str,
    port: u16,
) -> Result<Option<&'a PortAttributes>> {
    let mut matched_range = None;
    for (key, attr) in &ports.attributes {
        if selector_port(key).is_some()
            || key
                .rsplit_once(':')
                .is_some_and(|(h, p)| valid_host(h) && selector_port(p).is_some())
        {
            continue;
        }
        let range = key
            .split_once('-')
            .and_then(|(l, r)| Some((selector_port(l)?, selector_port(r)?)));
        let (low, high) = range.with_context(|| format!("unsupported port attribute selector {key:?}; use a port number, host:port or numeric range with canonical decimal ports 1 through 65535"))?;
        ensure!(low <= high, "invalid port attribute range {key:?}");
        if (low..=high).contains(&port) {
            matched_range.get_or_insert(attr);
        }
    }
    Ok(ports
        .attributes
        .get(&format!("{host}:{port}"))
        .or_else(|| ports.attributes.get(&port.to_string()))
        .or(matched_range)
        .or(ports.other_attributes.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devcontainer::{ConfigOrigin, parse_bytes};
    use std::path::PathBuf;

    fn parse(json: &[u8]) -> Result<PortsConfig> {
        Ok(parse_bytes(
            ConfigOrigin::from_path(PathBuf::from(".devcontainer.json"), None),
            json,
        )?
        .validate()?
        .ports)
    }

    #[test]
    fn applies_selectors_and_respects_terminal_actions() -> Result<()> {
        let ports = parse(br#"{"image":"alpine","forwardPorts":[8000,"web:8001",8002,9000,9001,8000],"portsAttributes":{"8000-8010":{"protocol":"https"},"8000":{"requireLocalPort":true},"web:8001":{"onAutoForward":"silent"},"9001":{"onAutoForward":"ignore"}},"otherPortsAttributes":{"label":"fallback"}}"#)?;
        let selected = bindings(&ports, None)?;
        let [number, host, range, default] = selected.as_slice() else {
            bail!("unexpected selection")
        };
        assert!(number.exact);
        assert!(host.silent);
        assert_eq!(host.host, "web");
        assert_eq!(range.scheme, "https");
        assert_eq!(default.label.as_deref(), Some("fallback"));
        let explicit = bindings(&ports, Some("0:9001"))?;
        let [entry] = explicit.as_slice() else {
            bail!("unexpected explicit selection")
        };
        assert!(entry.exact);
        assert_eq!(entry.local, 0);
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_selectors_and_conflicting_required_ports() -> Result<()> {
        for selector in [
            "080", "+80", "web:080", "web:+80", "080-90", "80-090", "0-80",
        ] {
            let json = serde_json::json!({
                "image":"alpine", "forwardPorts":[80], "portsAttributes":{selector: {}, "80":{}}
            });
            assert!(
                bindings(&parse(&serde_json::to_vec(&json)?)?, None).is_err(),
                "{selector}"
            );
        }
        let ports = parse(br#"{"image":"alpine","forwardPorts":[8000,"db:8000"],"portsAttributes":{"8000":{"requireLocalPort":true}}}"#)?;
        assert!(
            bindings(&ports, None)
                .err()
                .context("expected collision")?
                .to_string()
                .contains("both require local port")
        );
        let ports = parse(br#"{"image":"alpine","forwardPorts":[8000,"db:8000"],"portsAttributes":{"db:8000":{"requireLocalPort":true}}}"#)?;
        let selected = bindings(&ports, None)?;
        let [required, flexible] = selected.as_slice() else {
            bail!("unexpected bindings")
        };
        assert!(required.exact && !flexible.exact);
        assert_eq!(required.host, "db");
        Ok(())
    }

    #[test]
    fn rejects_unexecutable_mappings_and_configuration() -> Result<()> {
        let ports = parse(br#"{"image":"alpine"}"#)?;
        for value in ["", "-1:80", "80:0", "65536", "80;echo", "1:2:3", "１２"] {
            assert!(bindings(&ports, Some(value)).is_err(), "{value}");
        }
        for bytes in [
            br#"{"image":"alpine","forwardPorts":["web:99999"]}"#.as_slice(),
            br#"{"image":"alpine","forwardPorts":[0]}"#,
            br#"{"image":"alpine","forwardPorts":[80],"portsAttributes":{"800-1":{}}}"#,
            br#"{"image":"alpine","forwardPorts":[80],"portsAttributes":{".*node.*":{}}}"#,
            br#"{"image":"alpine","forwardPorts":[80],"portsAttributes":{"80":{"arbitrary":true}}}"#,
        ] {
            assert!(bindings(&parse(bytes)?, None).is_err());
        }
        let ports = parse(br#"{"image":"alpine","forwardPorts":[80],"portsAttributes":{"80":{"onAutoForward":"openBrowser"}}}"#)?;
        assert!(bindings(&ports, None).is_err());
        assert!(bindings(&ports, Some("80")).is_ok());
        Ok(())
    }
}

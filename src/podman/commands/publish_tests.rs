use std::collections::BTreeMap;

use anyhow::{Context, Result};

use super::{ContainerCommand, ContainerSpec, NetworkMode, create_args};
use crate::podman::PublishedPort;

static NO_ENVIRONMENT: BTreeMap<String, String> = BTreeMap::new();

fn spec(published_ports: &[PublishedPort], network_mode: Option<NetworkMode>) -> ContainerSpec<'_> {
    ContainerSpec {
        restart: crate::config::RestartPolicy::No,
        secrets: None,
        agent: None,
        name: "sshpod-demo-local",
        workspace: "demo",
        provider: "local",
        image: "base",
        command: ContainerCommand::Override,
        image_user: None,
        image_defaults: None,
        mapping: &crate::identity::Mapping::Disabled,
        fingerprint: "v1:test",
        creation_details: None,
        rebuild_token: None,
        subdir_identity: None,
        features: None,
        folder: "/workspace",
        user_namespace: None,
        init: false,
        security_options: &[],
        cap_add: &[],
        network_mode,
        published_ports,
        raw_run_args: &[],
        mounts: &[],
        environment: &NO_ENVIRONMENT,
        user: None,
    }
}

fn port(host: (u16, u16), container: (u16, u16)) -> Result<PublishedPort> {
    PublishedPort::new(host, container).context("valid test mapping")
}

#[test]
fn renders_each_mapping_as_one_loopback_tcp_publish_argument() -> Result<()> {
    let ports = [
        port((8080, 8080), (80, 80))?,
        port((9000, 9002), (7000, 7002))?,
    ];
    let args = create_args(&spec(&ports, None))?.args;
    let publish: Vec<_> = args
        .windows(2)
        .filter(|pair| pair.first().is_some_and(|arg| arg == "--publish"))
        .filter_map(|pair| pair.get(1).map(String::as_str))
        .collect();
    assert_eq!(
        publish,
        ["127.0.0.1:8080:80/tcp", "127.0.0.1:9000-9002:7000-7002/tcp"]
    );
    let expected = [
        "--publish",
        "127.0.0.1:8080:80/tcp",
        "--publish",
        "127.0.0.1:9000-9002:7000-7002/tcp",
        "--entrypoint",
    ];
    assert!(
        args.windows(expected.len())
            .any(|window| window == expected)
    );
    assert!(
        !args
            .iter()
            .any(|arg| matches!(arg.as_str(), "-p" | "-P" | "--publish-all" | "--network"))
    );
    Ok(())
}

#[test]
fn no_mappings_add_no_publish_argument() -> Result<()> {
    let args = create_args(&spec(&[], None))?.args;
    assert!(!args.iter().any(|arg| arg == "--publish"));
    Ok(())
}

#[test]
fn host_networking_with_mappings_is_refused_at_the_execution_boundary() -> Result<()> {
    let ports = [port((8080, 8080), (80, 80))?];
    assert!(create_args(&spec(&ports, Some(NetworkMode::Host))).is_err());
    assert!(create_args(&spec(&[], Some(NetworkMode::Host))).is_ok());
    Ok(())
}

#[test]
fn published_port_rejects_invalid_spans() {
    for (host, container) in [
        ((0, 0), (80, 80)),
        ((80, 80), (0, 0)),
        ((81, 80), (81, 80)),
        ((80, 81), (80, 82)),
    ] {
        assert!(
            PublishedPort::new(host, container).is_none(),
            "{host:?} {container:?}"
        );
    }
}

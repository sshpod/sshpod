use super::*;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    time::Duration,
};

fn prepare() -> Result<Cleanup> {
    let info = Command::new("podman")
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .output()?;
    ensure!(
        info.status.success() && info.stdout == b"true\n",
        "requires rootless Podman"
    );
    let fixture = fixture()?;
    run(
        env!("CARGO_BIN_EXE_sshpod"),
        &fixture.directory.join("xdg"),
        &fixture.directory.join("project"),
        &["provider", "add", "local", "--type", "local"],
    )?;
    Ok(fixture)
}

fn workspace(fixture: &Cleanup) -> &str {
    &fixture.workspace
}

fn invoke(fixture: &Cleanup, args: &[&str]) -> Result<String> {
    run(
        env!("CARGO_BIN_EXE_sshpod"),
        &fixture.directory.join("xdg"),
        &fixture.directory.join("project"),
        args,
    )
}

fn configure(fixture: &Cleanup, generation: u32, hook: Option<&str>) -> Result<()> {
    fs::write(
        fixture
            .directory
            .join("project/.devcontainer/devcontainer.json"),
        serde_json::to_vec(&json!({
            "image":"docker.io/library/alpine:latest",
            "runArgs":["--network=host"], "containerEnv":{"GENERATION":generation.to_string()},
            "postStartCommand":hook
        }))?,
    )?;
    Ok(())
}

fn identity(fixture: &Cleanup) -> Result<String> {
    fixture.id()
}

#[test]
#[ignore = "requires rootless Podman and Alpine or network access"]
fn host_network_observation_and_host_loopback_reachability() -> Result<()> {
    let fixture = prepare()?;
    let name = workspace(&fixture);
    configure(&fixture, 1, None)?;
    invoke(
        &fixture,
        &["up", name, "--provider", "local", "--allow", "host-network"],
    )?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port().to_string();
    invoke(
        &fixture,
        &[
            "exec",
            name,
            "--",
            "sh",
            "-c",
            "printf host-network-probe | busybox nc -w 1 127.0.0.1 \"$1\"",
            "probe",
            &port,
        ],
    )?;
    let (mut connection, _) = listener.accept()?;
    connection.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut payload = String::new();
    connection.read_to_string(&mut payload)?;
    assert_eq!(payload, "host-network-probe");
    for stopped in [false, true] {
        if stopped {
            invoke(&fixture, &["down", name])?;
        }
        let status: serde_json::Value =
            serde_json::from_str(&invoke(&fixture, &["status", name, "--output", "json"])?)?;
        assert_eq!(status.get("network_mode"), Some(&json!("host")));
    }
    Ok(())
}

fn probe_http(port: u16) -> Result<()> {
    let mut stream = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(5),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    ensure!(
        response.contains("network-workspace"),
        "host service response: {response}"
    );
    Ok(())
}

#[test]
#[ignore = "requires rootless Podman, a free host port, and Alpine or network access"]
fn host_network_rebuild_stops_old_service_before_start_and_rolls_back_failed_replacement()
-> Result<()> {
    let fixture = prepare()?;
    let name = workspace(&fixture);
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let hook = format!("busybox httpd -p 127.0.0.1:{port} -h .");
    fs::write(
        fixture.directory.join("project/index.html"),
        "network-workspace",
    )?;
    configure(&fixture, 1, Some(&hook))?;
    invoke(
        &fixture,
        &["up", name, "--provider", "local", "--allow", "host-network"],
    )?;
    let original = identity(&fixture)?;
    probe_http(port)?;
    configure(&fixture, 2, Some(&hook))?;
    invoke(
        &fixture,
        &[
            "rebuild",
            name,
            "--provider",
            "local",
            "--allow",
            "host-network",
        ],
    )?;
    let replacement = identity(&fixture)?;
    assert_ne!(original, replacement);
    probe_http(port)?;
    configure(&fixture, 3, Some(&format!("{hook} && exit 42")))?;
    let failure = invoke(
        &fixture,
        &[
            "rebuild",
            name,
            "--provider",
            "local",
            "--allow",
            "host-network",
        ],
    )
    .err()
    .context("replacement hook must fail")?;
    assert!(failure.to_string().contains("postStartCommand"));
    assert_eq!(identity(&fixture)?, replacement);
    // Rollback restores the prior container; up resumes its start hook.
    configure(&fixture, 2, Some(&hook))?;
    invoke(&fixture, &["up", name, "--provider", "local"])?;
    probe_http(port)?;
    assert_eq!(identity(&fixture)?, replacement);
    Ok(())
}

use super::*;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    time::Duration,
};

fn invoke(fixture: &Cleanup, args: &[&str]) -> Result<String> {
    run(
        env!("CARGO_BIN_EXE_sshpod"),
        &fixture.directory.join("xdg"),
        &fixture.directory.join("project"),
        args,
    )
}

fn configure(fixture: &Cleanup, port: u16, generation: u32) -> Result<()> {
    let serve = format!(
        "mkdir -p /tmp/www && echo app-port-{generation} > /tmp/www/index.html && busybox httpd -p 8080 -h /tmp/www"
    );
    fs::write(
        fixture
            .directory
            .join("project/.devcontainer/devcontainer.json"),
        serde_json::to_vec(&json!({
            "image":"docker.io/library/alpine:latest",
            "appPort":[format!("{port}:8080")],
            "containerEnv":{"GENERATION":generation.to_string()},
            "postStartCommand":serve
        }))?,
    )?;
    Ok(())
}

fn served(port: u16) -> Result<String> {
    let mut stream = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(5),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

fn published(fixture: &Cleanup, name: &str) -> Result<Value> {
    let status: Value =
        serde_json::from_str(&invoke(fixture, &["status", name, "--output", "json"])?)?;
    status
        .get("published_ports")
        .cloned()
        .context("published_ports field")
}

/// Podman is expected to bind published ports at start, after rebuild stops
/// the original; a create-time reservation would make this rebuild fail.
#[test]
#[ignore = "requires a local Podman engine, a free loopback port, and Alpine or network access"]
fn app_port_publishes_on_provider_loopback_and_survives_rebuild() -> Result<()> {
    let fixture = fixture()?;
    invoke(&fixture, &["provider", "add", "local", "--type", "local"])?;
    let name = fixture.workspace.clone();
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    configure(&fixture, port, 1)?;
    invoke(&fixture, &["up", &name, "--provider", "local"])?;
    ensure!(served(port)?.contains("app-port-1"));
    let bindings = published(&fixture, &name)?;
    ensure!(
        bindings
            == json!([{
                "host_ip":"127.0.0.1","host_port":port,"container_port":8080,
                "protocol":"tcp","scope":"loopback"
            }]),
        "{bindings}"
    );
    let original = fixture.id()?;
    configure(&fixture, port, 2)?;
    invoke(&fixture, &["rebuild", &name, "--provider", "local"])?;
    ensure!(
        fixture.id()? != original,
        "rebuild must replace the container"
    );
    ensure!(served(port)?.contains("app-port-2"));
    invoke(&fixture, &["down", &name])?;
    ensure!(published(&fixture, &name)?.is_null());
    Ok(())
}

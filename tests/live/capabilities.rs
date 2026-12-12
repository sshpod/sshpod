use super::*;

fn run_with_defaults(fixture: &Cleanup, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .env("XDG_CONFIG_HOME", fixture.directory.join("xdg"))
        .env(
            "CONTAINERS_CONF_OVERRIDE",
            fixture.directory.join("containers.conf"),
        )
        .current_dir(fixture.directory.join("project"))
        .args(args)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
#[ignore = "requires rootless Podman and Alpine or network access"]
fn capabilities_use_controlled_defaults_and_observe_only_nondefault_additions() -> anyhow::Result<()>
{
    let info = Command::new("podman")
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .output()?;
    anyhow::ensure!(
        info.status.success() && info.stdout == b"true\n",
        "requires rootless Podman"
    );
    let fixture = fixture()?;
    let workspace = fixture.workspace.as_str();
    let project = fixture.directory.join("project");
    let defaults = fixture.directory.join("containers.conf");
    fs::write(
        &defaults,
        "[containers]\ndefault_capabilities = [\"CHOWN\"]\n",
    )?;
    let invoke = |args: &[&str]| run_with_defaults(&fixture, args);
    invoke(&["provider", "add", "local", "--type", "local"])?;
    for (action, capabilities) in [
        ("up", vec![]),
        ("rebuild", vec!["NET_RAW"]),
        ("rebuild", vec!["CHOWN"]),
        ("rebuild", vec!["CHOWN", "NET_RAW"]),
    ] {
        fs::write(
            project.join(".devcontainer/devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image":"docker.io/library/alpine:latest", "capAdd":capabilities,
            }))?,
        )?;
        invoke(&[
            action,
            workspace,
            "--provider",
            "local",
            "--allow",
            "cap-add:NET_RAW",
            "--allow",
            "cap-add:CHOWN",
        ])?;
        let status = invoke(&["exec", workspace, "--", "cat", "/proc/self/status"])?;
        let effective = status
            .lines()
            .find_map(|line| line.strip_prefix("CapEff:\t"))
            .ok_or_else(|| anyhow::anyhow!("missing effective capabilities"))?;
        let effective = u64::from_str_radix(effective.trim(), 16)?;
        assert_ne!(
            effective & 1,
            0,
            "controlled CHOWN default must be effective"
        );
        assert_eq!(
            effective & (1 << 13) != 0,
            capabilities.contains(&"NET_RAW")
        );
        let id = fixture.id()?;
        let raw = Command::new("podman")
            .env("CONTAINERS_CONF_OVERRIDE", &defaults)
            .args([
                "container",
                "inspect",
                "--format",
                "{{json .HostConfig.CapAdd}}",
                &id,
            ])
            .output()?;
        anyhow::ensure!(raw.status.success(), "capability inspection failed");
        let observed: Vec<String> = serde_json::from_slice(&raw.stdout)?;
        assert_eq!(
            observed,
            if capabilities.contains(&"NET_RAW") {
                vec!["CAP_NET_RAW"]
            } else {
                vec![]
            }
        );
        for stopped in [false, true] {
            if stopped {
                invoke(&["down", workspace])?;
            }
            let report: serde_json::Value =
                serde_json::from_str(&invoke(&["status", workspace, "--output", "json"])?)?;
            assert_eq!(
                report.get("observed_capability_additions"),
                Some(&if capabilities.contains(&"NET_RAW") {
                    serde_json::json!(["NET_RAW"])
                } else {
                    serde_json::json!([])
                })
            );
        }
    }
    Ok(())
}

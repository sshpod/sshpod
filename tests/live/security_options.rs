use super::*;

#[test]
#[ignore = "requires rootless Podman with security-option support and Alpine or network access"]
fn security_options_round_trip_through_workspace_creation_and_status() -> anyhow::Result<()> {
    let info = Command::new("podman")
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .output()?;
    anyhow::ensure!(
        info.status.success() && info.stdout == b"true\n",
        "requires rootless Podman"
    );
    for (token, grant) in [
        (None, None),
        (Some("label=disable"), Some("selinux-label-disable")),
        (Some("seccomp=unconfined"), Some("seccomp-unconfined")),
        (Some("apparmor=unconfined"), Some("apparmor-unconfined")),
        (Some("no-new-privileges"), None),
    ] {
        let fixture = fixture()?;
        let workspace = fixture.workspace.as_str();
        let project = fixture.directory.join("project");
        let xdg = fixture.directory.join("xdg");
        fs::write(
            project.join(".devcontainer/devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image":"docker.io/library/alpine:latest", "securityOpt":token.as_slice(),
            }))?,
        )?;
        let binary = env!("CARGO_BIN_EXE_sshpod");
        run(
            binary,
            &xdg,
            &project,
            &["provider", "add", "local", "--type", "local"],
        )?;
        let mut args = vec!["up", workspace, "--provider", "local"];
        if let Some(grant) = grant {
            args.extend(["--allow", grant]);
        }
        run(binary, &xdg, &project, &args)?;
        for stopped in [false, true] {
            if stopped {
                run(binary, &xdg, &project, &["down", workspace])?;
            }
            let result = run(
                binary,
                &xdg,
                &project,
                &["status", workspace, "--output", "json"],
            )?;
            let observed: serde_json::Value = serde_json::from_str(&result)?;
            let options = observed
                .get("security_options")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| anyhow::anyhow!("security inspection unavailable"))?;
            if let Some(token) = token {
                assert!(
                    options.iter().any(|option| option.as_str() == Some(token)),
                    "{result}"
                );
            } else {
                assert!(options.is_empty(), "{result}");
            }
        }
    }
    Ok(())
}

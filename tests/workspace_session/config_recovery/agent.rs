//! A recovery session forwards the client agent only on request, as an
//! ordinary session does, locating the generation from the container.
use super::{Labels, UNPARSABLE, clean_stderr, command, fixture, script};
use crate::Patch as _;
use anyhow::{Context, Result};
use std::fs;

const GENERATION: &str = "0123456789abcdef";

#[test]
fn recovery_sessions_forward_the_agent_only_when_requested() -> Result<()> {
    for explicit in [false, true] {
        let f = fixture(UNPARSABLE)?;
        let directory = f.0.join("runtime/sshpod-agent").join(GENERATION);
        let podman = f.0.join("custom podman");
        let observed = fs::read_to_string(&podman)?.patch(
            "'container inspect')\n",
            &format!(
                "'container inspect')\n    case \"$4\" in *AgentSources*) printf '{{\"AgentSources\":[\"%s\",null]}}' '{}'; exit 0;; esac\n",
                directory.display()
            ),
        );
        script(&podman, &observed)?;
        let worker = explicit
            .then(|| crate::agent::fake_agent(&f, 1))
            .transpose()?;
        let mut session = command(&f, "local", &Labels::default(), "exec", &["--recover"])?;
        if explicit {
            session.arg("--forward-agent");
        }
        let output = session
            .env(
                "LABELS",
                format!(
                    "{},\"sshpod.agent-generation\":\"{GENERATION}\"",
                    Labels::default().json()?
                ),
            )
            .env("SSH_AUTH_SOCK", f.0.join("client.sock"))
            .env("AGENT_DIR", &directory)
            .args([
                "--",
                "/bin/sh",
                "-c",
                r#"socket=${SSH_AUTH_SOCK-unset}; [ ! -S "$AGENT_DIR/${socket##*/}" ] || socket="$socket live"; printf '%s' "$socket" > "$HOME/agent-socket""#,
            ])
            .output()?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{stderr}");
        let socket = fs::read_to_string(f.0.join("agent-socket"))?;
        if explicit {
            let name = socket
                .strip_prefix("/run/sshpod-agent/")
                .and_then(|rest| rest.strip_suffix(".sock live"))
                .context("forwarded socket")?;
            assert_eq!(name.len(), 16, "{socket}");
        } else {
            assert_eq!(socket, "unset");
        }
        if let Some(worker) = worker {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
        }
    }
    Ok(())
}

#[test]
fn recovery_accepts_an_explicit_agent_socket_only_without_forwarding() -> Result<()> {
    for forwarding in [true, false] {
        let f = fixture(UNPARSABLE)?;
        let flag = if forwarding {
            "--forward-agent"
        } else {
            "--no-forward-agent"
        };
        let output = command(&f, "local", &Labels::default(), "exec", &["--recover"])?
            .args([flag, "--env", "SSH_AUTH_SOCK=/user", "--", "/bin/sh", "-c"])
            .arg(r#"printf '%s' "${SSH_AUTH_SOCK-unset}" > "$HOME/agent-socket""#)
            .output()?;
        let stderr = clean_stderr(&output)?;
        let socket = f.0.join("agent-socket");
        if forwarding {
            assert!(!output.status.success());
            assert!(
                stderr.contains("conflicts with agent forwarding"),
                "{stderr}"
            );
            assert!(!socket.exists());
        } else {
            assert!(output.status.success(), "{stderr}");
            assert_eq!(fs::read_to_string(socket)?, "/user");
        }
    }
    Ok(())
}

mod listeners;
mod settings;

use std::io::Write;

use anyhow::{Context, Result, ensure};

use super::{container, load_target_project, resolve_configured_target};
use crate::{
    config::Store,
    podman,
    provider::{Executor, validate_name},
};

/// Both transports execute the relay inside the existing container's network
/// namespace. This reaches services bound only to container loopback as well as
/// host:port services resolved using the container's own DNS.
pub(crate) fn forward(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    mapping: Option<&str>,
    close_wait: Option<u8>,
    diagnostics: &mut impl Write,
) -> Result<()> {
    validate_name(workspace, "workspace")?;
    ensure!(
        close_wait.is_none_or(|n| (1..=30).contains(&n)),
        "close wait must be 1 through 30 seconds"
    );
    let settings = store.load()?;
    let target = resolve_configured_target(&settings, workspace, provider)?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let container::TargetContainer { name, current, .. } =
        container::resolve(&executor, workspace, target.name_record())?;
    let container = current
        .with_context(|| format!("workspace container {name} is missing; run sshpod up first"))?;
    ensure!(
        container.status == "running",
        "container {name} is {}; run sshpod up first",
        container.status
    );
    podman::require_relay_network(&executor, &container)?;
    let project = load_target_project(&executor, workspace, &target)?;
    let config = project.config();
    let bindings = settings::bindings(&config.ports, mapping)?;
    let mut exec = vec!["exec".to_owned(), "-i".to_owned()];
    if let Some(user) = super::mapping::session_user(
        &project,
        &container,
        target.is_compose,
        workspace,
        &target.provider_name,
    )? {
        exec.extend(["--user".into(), user]);
    }
    exec.push(container.id);
    let mut probe = exec.clone();
    probe.extend(["/bin/sh".into(), "-c".into(), r"
if command -v socat >/dev/null; then echo socat
elif command -v busybox >/dev/null && busybox --list | grep -qx nc; then echo busybox
else echo 'install socat or BusyBox with nc in the workspace image to use sshpod forward' >&2; exit 1
fi".into()]);
    let relay = executor.run(&executor.provider().podman(), &probe)?;
    let backend = match relay.as_str() {
        "socat" => Relay::Socat {
            close_wait: close_wait.unwrap_or(2),
        },
        "busybox" if close_wait.is_none() => Relay::BusyBox,
        "busybox" => {
            anyhow::bail!("install socat in the workspace image to customize --close-wait")
        }
        _ => anyhow::bail!("unexpected port relay probe output"),
    };
    listeners::serve(&executor, &exec, backend, &bindings, diagnostics)
}

#[derive(Clone, Copy)]
enum Relay {
    Socat { close_wait: u8 },
    BusyBox,
}

impl Relay {
    fn command(self, exec: &[String], binding: &settings::Binding) -> Vec<String> {
        let mut args = exec.to_vec();
        let host = &binding.host;
        let port = binding.port;
        match self {
            Self::Socat { close_wait } => args.extend([
                "socat".into(),
                format!("-t{close_wait}"),
                "STDIO".into(),
                format!("TCP-CONNECT:{host}:{port},connect-timeout=5"),
            ]),
            Self::BusyBox => args.extend([
                "busybox".into(),
                "nc".into(),
                "-w".into(),
                "5".into(),
                host.clone(),
                port.to_string(),
            ]),
        }
        args
    }
}

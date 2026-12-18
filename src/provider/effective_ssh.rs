//! Select display-safe fields from the system SSH client's configuration.

use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::{Executor, probe};

#[derive(Default, Serialize)]
pub(crate) struct EffectiveSsh {
    pub(crate) hostname: Option<String>,
    pub(crate) port: Option<u16>,
    pub(crate) user: Option<String>,
    pub(crate) proxy_jump: Option<String>,
}

impl Executor {
    pub(crate) fn effective_ssh(&self) -> Result<Option<EffectiveSsh>> {
        let Some(args) = self.ssh_connection() else {
            return Ok(None);
        };
        let mut command = Command::new("ssh");
        command.arg("-G").args(args);
        let result = probe::client_read(command, 64 * 1024, "read SSH client configuration")?;
        let probe::ProbeOutput::Completed(status, bytes, _) = result else {
            bail!("SSH client configuration probe timed out or exceeded its output limit");
        };
        if !status.success() {
            bail!("ssh -G failed ({status})");
        }
        let text =
            str::from_utf8(&bytes).context("SSH client configuration output is not UTF-8")?;
        let mut fields = EffectiveSsh::default();
        for (name, value) in text.lines().filter_map(|line| line.split_once(' ')) {
            let printable = !value.is_empty()
                && value.len() <= 1024
                && !value.chars().any(|c| c.is_control() || c.is_whitespace());
            if !printable {
                continue;
            }
            match name {
                "hostname" => fields.hostname = Some(value.into()),
                "port" => fields.port = value.parse().ok().filter(|port| *port != 0),
                "user" => fields.user = Some(value.into()),
                "proxyjump" if value != "none" => fields.proxy_jump = Some(value.into()),
                _ => (),
            }
        }
        Ok(Some(fields))
    }
}

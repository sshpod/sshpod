use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

/// Provider and workspace identity stay stable across stop/start and rebuild.
pub(crate) struct Variables<'a> {
    pub(crate) source: &'a str,
    pub(crate) folder: &'a str,
    pub(crate) workspace: &'a str,
    pub(crate) provider: &'a str,
}

impl Variables<'_> {
    /// Return the stable ID of this provider, workspace, and checkout.
    pub(crate) fn devcontainer_id(&self) -> Result<String> {
        use std::fmt::Write;

        let bytes = serde_json::to_vec(&(self.provider, self.workspace, self.source))?;
        let mut id = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            write!(&mut id, "{byte:02x}")?;
        }
        Ok(id)
    }

    pub(crate) fn substitute(
        &self,
        value: &str,
        host_env: impl Fn(&str) -> Result<Option<String>>,
        container_env: Option<&[String]>,
    ) -> Result<String> {
        Self::replace(value, |expr| self.lookup(expr, &host_env, container_env))
    }

    /// Shell-form lifecycle hooks are executable source. Only embed simple words.
    /// The argv form passes arbitrary substituted data directly to the process.
    pub(crate) fn shell(
        &self,
        text: &str,
        host_env: impl Fn(&str) -> Result<Option<String>>,
    ) -> Result<String> {
        Self::replace(text, |expr| {
            let value = self.lookup(expr, &host_env, None)?;
            if let Some(data) = &value {
                ensure!(
                    data.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-./:".contains(&c)),
                    "substitution contains shell-sensitive characters; pass the value as a separate lifecycle command array argument"
                );
            }
            Ok(value)
        })
    }

    fn replace(text: &str, lookup: impl Fn(&str) -> Result<Option<String>>) -> Result<String> {
        let mut output = String::with_capacity(text.len());
        let mut rest = text;
        while let Some((prefix, suffix)) = rest.split_once("${") {
            let Some((expr, tail)) = suffix.split_once('}') else {
                break;
            };
            output.push_str(prefix);
            if let Some(value) = lookup(expr)? {
                output.push_str(&value);
            } else {
                // Leave tool-specific or native shell expressions for their owner.
                output.push_str("${");
                output.push_str(expr);
                output.push('}');
            }
            rest = tail;
        }
        output.push_str(rest);
        Ok(output)
    }

    fn lookup(
        &self,
        expr: &str,
        host_env: &impl Fn(&str) -> Result<Option<String>>,
        container_env: Option<&[String]>,
    ) -> Result<Option<String>> {
        let value = match expr {
            "localWorkspaceFolder" => self.source.to_owned(),
            "containerWorkspaceFolder" => self.folder.to_owned(),
            "localWorkspaceFolderBasename" | "containerWorkspaceFolderBasename" => {
                let path = if expr == "localWorkspaceFolderBasename" {
                    self.source
                } else {
                    self.folder
                };
                std::path::Path::new(path)
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .unwrap_or(self.workspace)
                    .to_owned()
            }
            "devcontainerId" => self.devcontainer_id()?,
            _ => {
                let (scope, args) = expr.split_once(':').unwrap_or((expr, ""));
                if !matches!(scope, "localEnv" | "env" | "containerEnv") {
                    return Ok(None);
                }
                let (name, fallback) = args.split_once(':').unwrap_or((args, ""));
                ensure!(
                    !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid environment variable name"
                );
                let value = if scope == "containerEnv" {
                    container_env
                        .context("containerEnv variables are supported only in remoteEnv")?
                        .iter()
                        .filter_map(|entry| entry.split_once('='))
                        .find(|(k, _)| *k == name)
                        .map(|(_, v)| v.to_owned())
                } else {
                    host_env(name)?
                };
                value.unwrap_or_else(|| fallback.to_owned())
            }
        };
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_all_scopes_without_recursively_expanding_values() -> Result<()> {
        let vars = Variables {
            source: "/sources/local",
            folder: "/work/remote",
            workspace: "demo",
            provider: "a",
        };
        let resolve = |s: &str| {
            vars.substitute(
                s,
                |k| Ok((k == "VALUE").then(|| "${containerWorkspaceFolder}".into())),
                Some(&["FOO=a=b".into()]),
            )
        };
        assert_eq!(
            resolve(
                "${localWorkspaceFolder}:${containerWorkspaceFolder}:${localWorkspaceFolderBasename}:${containerWorkspaceFolderBasename}"
            )?,
            "/sources/local:/work/remote:local:remote"
        );
        assert_eq!(
            resolve("${localEnv:VALUE}:${env:UNSET}:${localEnv:UNSET:a:b}:${containerEnv:FOO}")?,
            "${containerWorkspaceFolder}::a:b:a=b"
        );
        let id = resolve("${devcontainerId}")?;
        assert_eq!(resolve("${devcontainerId}")?, id);
        assert_ne!(
            Variables {
                provider: "b",
                ..vars
            }
            .substitute("${devcontainerId}", |_| Ok(None), None)?,
            id
        );
        assert!(
            vars.shell("echo ${localEnv:DATA}", |_| Ok(Some("a b".into())))
                .is_err()
        );
        assert_eq!(
            vars.shell("echo ${HOME:-/tmp}", |_| Ok(None))?,
            "echo ${HOME:-/tmp}"
        );
        Ok(())
    }
}

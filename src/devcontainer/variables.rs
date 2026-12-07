use anyhow::{Context, Result, bail, ensure};

/// Resolve the small variable subset consumed by sshpod's current runtime.
///
/// Parsing never calls this function: the normalized configuration retains the
/// original expressions so a future runtime planner can resolve the complete
/// Dev Container variable vocabulary with the correct phase-specific context.
pub(crate) fn substitute(
    value: &str,
    local_workspace: &str,
    workspace_folder: &str,
    workspace_basename: &str,
    host_env: impl Fn(&str) -> Result<Option<String>>,
    container_env: Option<&[String]>,
) -> Result<String> {
    let mut output = String::new();
    let mut remaining = value;
    while let Some((before, variable)) = remaining.split_once("${") {
        output.push_str(before);
        let (variable, after) = variable
            .split_once('}')
            .context("unterminated devcontainer variable")?;
        let replacement = match variable {
            "localWorkspaceFolder" => local_workspace.to_owned(),
            "localWorkspaceFolderBasename" => std::path::Path::new(local_workspace)
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or(workspace_basename)
                .to_owned(),
            "containerWorkspaceFolder" => workspace_folder.to_owned(),
            "containerWorkspaceFolderBasename" => workspace_folder
                .rsplit('/')
                .find(|part| !part.is_empty())
                .unwrap_or(workspace_basename)
                .to_owned(),
            _ => {
                let (scope, expression) = variable
                    .split_once(':')
                    .context("unsupported devcontainer variable")?;
                let (name, fallback) = expression
                    .split_once(':')
                    .map_or((expression, None), |(k, v)| (k, Some(v)));
                ensure!(
                    !name.is_empty()
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid environment variable name"
                );
                let value = match scope {
                    "localEnv" | "env" => host_env(name)?,
                    "containerEnv" => container_env
                        .context("containerEnv variables are supported only in remoteEnv")?
                        .iter()
                        .filter_map(|entry| entry.split_once('='))
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| value.to_owned()),
                    _ => bail!("unsupported Dev Container variable scope {scope:?}"),
                };
                value
                    .or_else(|| fallback.map(str::to_owned))
                    .with_context(|| {
                        format!("{scope} variable {name:?} is unavailable during this operation")
                    })?
            }
        };
        output.push_str(&replacement);
        remaining = after;
    }
    output.push_str(remaining);
    Ok(output)
}

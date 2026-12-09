use super::sanitize;
use crate::{
    devcontainer::{self, Mount, NormalizedDevContainer},
    podman,
    provider::Executor,
};
use anyhow::{Result, bail, ensure};
use std::{collections::BTreeMap, path::Path};

pub(super) fn add_workspace_markers(
    environment: &mut BTreeMap<String, String>,
    workspace: &str,
    uid: &str,
) {
    environment.extend([
        ("SSHPOD".into(), "true".into()),
        ("SSHPOD_WORKSPACE_ID".into(), workspace.into()),
        ("SSHPOD_WORKSPACE_UID".into(), uid.into()),
        ("REMOTE_CONTAINERS".into(), "true".into()),
    ]);
}

pub(super) fn workspace_folder_problem(folder: &str, compose: bool) -> Option<&'static str> {
    if !Path::new(folder).is_absolute() || (!compose && folder.contains(',')) {
        return Some(if compose {
            "workspaceFolder must resolve to an absolute path"
        } else {
            "workspaceFolder must resolve to an absolute path without commas"
        });
    }
    if folder.chars().any(char::is_control) {
        return Some("workspaceFolder must not contain control characters");
    }
    None
}

pub(super) fn substituted_workspace_folder(
    executor: &Executor,
    config: &NormalizedDevContainer,
    source: &str,
    workspace: &str,
) -> Result<String> {
    let default = format!("/workspaces/{}", sanitize(workspace));
    let value = config.workspace.folder.as_deref().unwrap_or(&default);
    devcontainer::Variables {
        source,
        folder: &default,
        workspace,
        provider: executor.provider_name(),
    }
    .substitute(value, |key| executor.environment(key), None)
}

pub(super) fn resolved_mounts(
    executor: &Executor,
    config: &NormalizedDevContainer,
    source: &str,
    workspace_folder: &str,
    workspace: &str,
) -> Result<Vec<String>> {
    ensure!(
        !source.contains(','),
        "workspace source paths containing commas are not supported yet"
    );
    let resolve = |value: &str| {
        devcontainer::Variables {
            source,
            folder: workspace_folder,
            workspace,
            provider: executor.provider_name(),
        }
        .substitute(value, |key| executor.environment(key), None)
    };
    let workspace_mount = if let Some(mount) = &config.workspace.mount {
        resolve(mount)?
    } else {
        format!("type=bind,source={source},target={workspace_folder}")
    };
    let mut mounts = vec![workspace_mount];
    for mount in &config.workspace.mounts {
        mounts.push(match mount {
            Mount::String(value) => resolve(value)?,
            Mount::Object {
                kind,
                source,
                target,
            } => {
                // Object fields are literal data. Never let a field add Podman mount options.
                let field = |s: &str| -> Result<String> {
                    let resolved = resolve(s)?;
                    ensure!(
                        !resolved.contains([',', '"', '\n', '\r', '\0']) && !resolved.is_empty(),
                        "invalid object mount field: empty value or unsupported CSV character"
                    );
                    Ok(resolved)
                };
                let target = field(target)?;
                ensure!(
                    Path::new(&target).is_absolute(),
                    "object mount target must be absolute"
                );
                let source = source.as_deref().map(field).transpose()?;
                match (kind, source) {
                    (devcontainer::MountType::Bind, Some(path)) => {
                        ensure!(
                            Path::new(&path).is_absolute(),
                            "object bind mount source must be absolute"
                        );
                        format!("type=bind,source={path},target={target}")
                    }
                    (devcontainer::MountType::Bind, None) => {
                        bail!("object bind mount requires source")
                    }
                    (devcontainer::MountType::Volume, Some(name)) => {
                        format!("type=volume,source={name},target={target}")
                    }
                    (devcontainer::MountType::Volume, None) => {
                        format!("type=volume,target={target}")
                    }
                }
            }
        });
    }
    Ok(mounts)
}

pub(super) fn resolved_container_environment(
    executor: &Executor,
    environment: &BTreeMap<String, String>,
    source: &str,
    workspace_folder: &str,
    workspace: &str,
) -> Result<BTreeMap<String, String>> {
    environment
        .iter()
        .map(|(key, value)| {
            Ok((
                key.clone(),
                devcontainer::Variables {
                    source,
                    folder: workspace_folder,
                    workspace,
                    provider: executor.provider_name(),
                }
                .substitute(value, |key| executor.environment(key), None)?,
            ))
        })
        .collect()
}

pub(super) fn resolved_remote_environment(
    executor: &Executor,
    id: &str,
    environment: &BTreeMap<String, Option<String>>,
    source: &str,
    workspace_folder: &str,
    workspace: &str,
) -> Result<BTreeMap<String, Option<String>>> {
    ensure!(
        environment
            .keys()
            .all(|k| !k.is_empty() && !k.contains(['=', '\0'])),
        "invalid remoteEnv name"
    );
    let container_env = if environment
        .values()
        .flatten()
        .any(|v| v.contains("${containerEnv:"))
    {
        podman::environment(executor, id)?
    } else {
        Vec::new()
    };
    environment
        .iter()
        .map(|(key, value)| {
            Ok((
                key.clone(),
                value
                    .as_deref()
                    .map(|value| {
                        devcontainer::Variables {
                            source,
                            folder: workspace_folder,
                            workspace,
                            provider: executor.provider_name(),
                        }
                        .substitute(
                            value,
                            |key| executor.environment(key),
                            Some(&container_env),
                        )
                    })
                    .transpose()?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        devcontainer::{ConfigOrigin, parse_bytes},
        provider::Provider,
    };

    #[test]
    fn renders_named_and_anonymous_volumes_and_rejects_extra_mount_options() -> Result<()> {
        let e = Executor::new(
            "local",
            &Provider::Local {
                podman: "podman".into(),
            },
        );
        let mounts = |target: &str| -> Result<Vec<String>> {
            let document = serde_json::json!({"image":"base","mounts":[
                {"type":"volume","source":"cache","target":target},
                {"type":"volume","target":"/anonymous"}
            ]});
            let config = parse_bytes(
                ConfigOrigin::from_path("devcontainer.json".into(), None),
                &serde_json::to_vec(&document)?,
            )?
            .validate()?;
            resolved_mounts(&e, &config, "/src", "/workspace", "project")
        };
        assert_eq!(
            mounts("/cache")?,
            [
                "type=bind,source=/src,target=/workspace",
                "type=volume,source=cache,target=/cache",
                "type=volume,target=/anonymous"
            ]
        );
        for path in [
            "/cache,other=value",
            "/quote\"",
            "/line\nnext",
            "/nul\0",
            "",
        ] {
            assert!(mounts(path).is_err(), "{path:?}");
        }
        assert!(mounts("relative").is_err());
        Ok(())
    }
}

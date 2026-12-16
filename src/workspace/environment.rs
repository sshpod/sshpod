use super::default_mount::DefaultMountSource;
use crate::{
    devcontainer::{self, Mount, NormalizedDevContainer},
    naming::sanitize,
    podman,
    provider::Executor,
};
use anyhow::{Context, Result, bail, ensure};
use std::{borrow::Cow, collections::BTreeMap, path::Path};

/// Variables sshpod sets in every workspace container.
pub(super) const WORKSPACE_MARKERS: [&str; 4] = [
    "SSHPOD",
    "SSHPOD_WORKSPACE_ID",
    "SSHPOD_WORKSPACE_UID",
    "REMOTE_CONTAINERS",
];

pub(super) fn image_reserved(name: &str) -> bool {
    name.starts_with("SSHPOD") || matches!(name, "REMOTE_CONTAINERS" | "SSH_AUTH_SOCK")
}

pub(super) fn image_variable(
    vars: &devcontainer::Variables<'_>,
    value: &str,
    container_env: Option<&[String]>,
) -> Result<String> {
    vars.substitute(
        value,
        |_| bail!("image metadata cannot reference provider environment variables"),
        container_env,
    )
}

pub(super) fn add_workspace_markers(
    environment: &mut BTreeMap<String, String>,
    workspace: &str,
    uid: &str,
) {
    let [sshpod, id, workspace_uid, remote_containers] = WORKSPACE_MARKERS;
    environment.extend([
        (sshpod.into(), "true".into()),
        (id.into(), workspace.into()),
        (workspace_uid.into(), uid.into()),
        (remote_containers.into(), "true".into()),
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

pub(super) fn session_folder<'a>(
    executor: &Executor,
    container: &'a podman::ManagedContainer,
    config: &NormalizedDevContainer,
    source: &str,
    workspace: &str,
) -> Result<Cow<'a, str>> {
    match container.folder.as_deref() {
        Some(folder) => Ok(Cow::Borrowed(folder)),
        None => substituted_workspace_folder(executor, config, source, workspace).map(Cow::Owned),
    }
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
    default_source: Option<&DefaultMountSource>,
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
        default_source
            .context("default workspace source missing from plan")?
            .mount(workspace_folder)?
    };
    let mut mounts = vec![workspace_mount];
    for mount in &config.workspace.mounts {
        mounts.push(match mount {
            Mount::String(value) => resolve(value)?,
            Mount::Object {
                kind,
                source,
                target,
                read_only,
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
                        let access = if *read_only { ",readonly" } else { "" };
                        format!("type=bind,source={path},target={target}{access}")
                    }
                    (devcontainer::MountType::Bind, None) => {
                        bail!("object bind mount requires source")
                    }
                    (devcontainer::MountType::Volume, Some(name)) => {
                        ensure!(!read_only, "internal error: read-only object volume mount");
                        format!("type=volume,source={name},target={target}")
                    }
                    (devcontainer::MountType::Volume, None) => {
                        ensure!(!read_only, "internal error: read-only object volume mount");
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
    image: &BTreeMap<String, Option<String>>,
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
    let inherited = image
        .iter()
        .filter(|(name, _)| !environment.contains_key(*name) && !image_reserved(name));
    let container_env = if environment
        .values()
        .chain(inherited.clone().map(|(_, value)| value))
        .flatten()
        .any(|v| v.contains("${containerEnv:"))
    {
        podman::environment(executor, id)?
    } else {
        Vec::new()
    };
    let vars = devcontainer::Variables {
        source,
        folder: workspace_folder,
        workspace,
        provider: executor.provider_name(),
    };
    let mut resolved = BTreeMap::new();
    for (key, value) in inherited {
        let value = value
            .as_deref()
            .map(|value| image_variable(&vars, value, Some(&container_env)))
            .transpose()?;
        resolved.insert(key.clone(), value);
    }
    for (key, value) in environment {
        let value = value
            .as_deref()
            .map(|value| {
                vars.substitute(value, |key| executor.environment(key), Some(&container_env))
            })
            .transpose()?;
        resolved.insert(key.clone(), value);
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        devcontainer::{ConfigOrigin, parse_bytes},
        provider::Provider,
    };

    #[test]
    fn image_environment_cannot_read_provider_variables() -> Result<()> {
        let vars = devcontainer::Variables {
            source: "/checkout",
            folder: "/workspaces/test",
            workspace: "test",
            provider: "local",
        };
        for value in ["${localEnv:TOKEN}", "${env:TOKEN:default}"] {
            let error = image_variable(&vars, value, None)
                .err()
                .context("accepted provider lookup")?;
            assert!(!error.to_string().contains("TOKEN"));
        }
        assert_eq!(
            image_variable(
                &vars,
                "${containerEnv:PATH}",
                Some(&["PATH=/usr/bin".into()])
            )?,
            "/usr/bin"
        );
        Ok(())
    }

    #[test]
    fn renders_readonly_bind_modes_after_variable_resolution() -> Result<()> {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        for (source, resolved) in [
            (
                "${localWorkspaceFolder}/key with spaces;$x",
                "/src/key with spaces;$x",
            ),
            (
                "${localEnv:SSHPOD_TEST_UNSET_VARIABLE:/fallback}/key",
                "/fallback/key",
            ),
        ] {
            for (readonly, expected) in [
                (
                    Some(true),
                    format!("type=bind,source={resolved},target=/workspace/key,readonly"),
                ),
                (
                    Some(false),
                    format!("type=bind,source={resolved},target=/workspace/key"),
                ),
                (
                    None,
                    format!("type=bind,source={resolved},target=/workspace/key"),
                ),
            ] {
                let mut mount = serde_json::json!({
                    "type":"bind", "source":source, "target":"${containerWorkspaceFolder}/key"
                });
                if let Some(value) = readonly {
                    mount
                        .as_object_mut()
                        .context("mount must be an object")?
                        .insert("readonly".into(), value.into());
                }
                let document = serde_json::json!({
                    "image":"base", "workspaceMount":"type=bind,source=/src,target=/workspace",
                    "mounts":[mount]
                });
                let config = parse_bytes(
                    ConfigOrigin::from_path("devcontainer.json".into(), None),
                    &serde_json::to_vec(&document)?,
                )?
                .validate()?;
                assert_eq!(
                    resolved_mounts(&executor, &config, "/src", "/workspace", "project", None)?,
                    [
                        "type=bind,source=/src,target=/workspace".to_owned(),
                        expected
                    ]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn readonly_binds_retain_field_and_absolute_path_checks() -> Result<()> {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        for property in ["source", "target"] {
            for (value, message) in [
                (
                    "/path,readonly=false",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
                (
                    "/quote\"",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
                (
                    "/line\nnext",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
                (
                    "/line\rnext",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
                (
                    "/nul\0",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
                (
                    "",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
                (
                    "relative",
                    if property == "source" {
                        "object bind mount source must be absolute"
                    } else {
                        "object mount target must be absolute"
                    },
                ),
                (
                    "${localWorkspaceFolder}",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
            ] {
                let document = serde_json::json!({
                    "image":"base", "workspaceMount":"type=bind,source=/src,target=/workspace",
                    "mounts":[{
                        "type":"bind",
                        "source":if property == "source" { value } else { "/host/path" },
                        "target":if property == "target" { value } else { "/data" },
                        "readonly":true
                    }]
                });
                let config = parse_bytes(
                    ConfigOrigin::from_path("devcontainer.json".into(), None),
                    &serde_json::to_vec(&document)?,
                )?
                .validate()?;
                let error = resolved_mounts(
                    &executor,
                    &config,
                    "/quote\"",
                    "/workspace",
                    "project",
                    None,
                )
                .err()
                .context("invalid object field must fail")?;
                assert_eq!(error.to_string(), message, "{property}: {value:?}");
            }
        }
        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            br#"{"image":"base","workspaceMount":"type=bind,source=/src,target=/workspace",
                "mounts":[{"type":"bind","target":"/data","readonly":true}]}"#,
        )?
        .validate()?;
        assert_eq!(
            resolved_mounts(&executor, &config, "/src", "/workspace", "project", None)
                .err()
                .context("bind source is required")?
                .to_string(),
            "object bind mount requires source"
        );
        Ok(())
    }

    #[test]
    fn library_readonly_volumes_fail_after_field_validation() -> Result<()> {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let mut config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            br#"{"image":"base","workspaceMount":"type=bind,source=/src,target=/workspace"}"#,
        )?
        .validate()?;
        for source in [Some("cache"), None] {
            for (target, message) in [
                ("/data", "internal error: read-only object volume mount"),
                ("relative", "object mount target must be absolute"),
                (
                    "/data,readonly=false",
                    "invalid object mount field: empty value or unsupported CSV character",
                ),
            ] {
                config.workspace.mounts = vec![Mount::Object {
                    kind: devcontainer::MountType::Volume,
                    source: source.map(str::to_owned),
                    target: target.into(),
                    read_only: true,
                }];
                assert_eq!(
                    resolved_mounts(&executor, &config, "/src", "/workspace", "project", None)
                        .err()
                        .context("invalid library mount must fail")?
                        .to_string(),
                    message
                );
            }
        }
        config.workspace.mounts = vec![Mount::Object {
            kind: devcontainer::MountType::Volume,
            source: Some("cache,readonly=false".into()),
            target: "/data".into(),
            read_only: true,
        }];
        assert_eq!(
            resolved_mounts(&executor, &config, "/src", "/workspace", "project", None)
                .err()
                .context("source validation precedes the internal error")?
                .to_string(),
            "invalid object mount field: empty value or unsupported CSV character"
        );
        Ok(())
    }

    #[test]
    fn renders_named_and_anonymous_volumes_and_rejects_extra_mount_options() -> Result<()> {
        let e = Executor::new(
            "local",
            &Provider::Local {
                podman: "podman".into(),
            },
        );
        let mounts = |target: &str| -> Result<Vec<String>> {
            let document = serde_json::json!({"image":"base",
                "workspaceMount":"type=bind,source=/src,target=/workspace","mounts":[
                {"type":"volume","source":"cache","target":target},
                {"type":"volume","target":"/anonymous"}
            ]});
            let config = parse_bytes(
                ConfigOrigin::from_path("devcontainer.json".into(), None),
                &serde_json::to_vec(&document)?,
            )?
            .validate()?;
            resolved_mounts(&e, &config, "/src", "/workspace", "project", None)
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

    #[test]
    fn default_workspace_mount_uses_shared_relabel() -> Result<()> {
        let temp = std::process::Command::new("mktemp").arg("-d").output()?;
        ensure!(temp.status.success(), "mktemp failed");
        let source =
            std::path::PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?;
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            br#"{"image":"base"}"#,
        )?
        .validate()?;
        assert_eq!(
            resolved_mounts(
                &executor,
                &config,
                &source.to_string_lossy(),
                "/workspace",
                "project",
                Some(&DefaultMountSource::validate(
                    &executor,
                    &source.to_string_lossy()
                )?)
            )?,
            [format!(
                "type=bind,source={},target=/workspace,relabel=shared",
                source.display()
            )]
        );
        std::fs::remove_dir(&source)?;
        Ok(())
    }

    #[test]
    fn explicit_mounts_keep_their_options() -> Result<()> {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        for option in [
            "",
            ",z",
            ",Z",
            ",relabel=shared",
            ",relabel=private",
            ",readonly",
        ] {
            let workspace_mount =
                format!("type=bind,source=${{localWorkspaceFolder}},target=/workspace{option}");
            let additional = "type=bind,source=/etc,target=/additional,Z";
            let volume =
                "type=volume,source=infra-mise-data,target=/home/vscode/.local/share/mise,U=true";
            let document = serde_json::json!({
                "image":"base", "workspaceMount":workspace_mount, "mounts":[additional, volume]
            });
            let config = parse_bytes(
                ConfigOrigin::from_path("devcontainer.json".into(), None),
                &serde_json::to_vec(&document)?,
            )?
            .validate()?;
            // Even protected or nonexistent sources bypass automatic relabel policy.
            for source in ["/", "/missing/checkout"] {
                assert_eq!(
                    resolved_mounts(&executor, &config, source, "/workspace", "project", None)?,
                    [
                        format!("type=bind,source={source},target=/workspace{option}"),
                        additional.to_owned(),
                        volume.to_owned()
                    ]
                );
            }
        }
        Ok(())
    }

    #[test]
    fn explicit_workspace_mount_rejects_commas_in_workspace_source() -> Result<()> {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            br#"{"image":"base","workspaceMount":"type=bind,source=${localWorkspaceFolder},target=/workspace"}"#,
        )?
        .validate()?;
        let Err(error) = resolved_mounts(
            &executor,
            &config,
            "/checkout,extra",
            "/workspace",
            "project",
            None,
        ) else {
            anyhow::bail!("workspace source containing a comma must be rejected");
        };
        assert_eq!(
            error.to_string(),
            "workspace source paths containing commas are not supported yet"
        );
        Ok(())
    }
}

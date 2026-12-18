use super::*;
use serde_json::json;

const OMITTED: &str = "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b";
const IMAGE_COMMAND: &str = "v1:9bc5eaed07a5515d2434fcdd24a09cbff97979be898dc2e122092e4dca326692";

struct Planned {
    command: podman::ContainerCommand,
    bytes: String,
    fingerprint: String,
    legacy_default: String,
}

fn planned(document: &serde_json::Value, override_command: Option<bool>) -> Result<Planned> {
    let mut document = document.clone();
    if let Some(value) = override_command {
        document
            .as_object_mut()
            .context("config object")?
            .insert("overrideCommand".into(), value.into());
    }
    let project = namespace_project(&document, None)?;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let mut plan = CreationPlan::without_restart(
        &executor,
        &project,
        "project",
        PlanPurpose::Create,
        project.runtime_options()?,
    )?;
    Ok(Planned {
        command: plan.command,
        bytes: String::from_utf8(plan.fingerprint_bytes()?)?,
        fingerprint: plan.fingerprint()?,
        legacy_default: plan.legacy_default_fingerprint("/src")?,
    })
}

#[test]
fn only_false_adds_a_fingerprint_field_and_true_keeps_existing_v1_digests() -> Result<()> {
    let document =
        json!({"image":"base","workspaceMount":"type=bind,source=/src,target=/workspace"});
    let omitted = planned(&document, None)?;
    let enabled = planned(&document, Some(true))?;
    let disabled = planned(&document, Some(false))?;
    assert_eq!(omitted.command, podman::ContainerCommand::Override);
    assert_eq!(enabled.command, podman::ContainerCommand::Override);
    assert_eq!(disabled.command, podman::ContainerCommand::Image);
    assert_eq!(omitted.fingerprint, OMITTED);
    assert_eq!(enabled.fingerprint, OMITTED);
    assert_eq!(enabled.bytes, omitted.bytes);
    assert!(!omitted.bytes.contains("override_command"));
    assert_eq!(disabled.fingerprint, IMAGE_COMMAND);
    assert_eq!(
        disabled.bytes,
        format!(
            "{},\"override_command\":false}}",
            omitted.bytes.trim_end_matches('}')
        )
    );
    Ok(())
}

/// The command a Dockerfile-built project plans; the plan reads the
/// Dockerfile, so the project lives in a fresh directory.
fn dockerfile_command(override_command: Option<bool>) -> Result<podman::ContainerCommand> {
    let output = std::process::Command::new("mktemp").arg("-d").output()?;
    ensure!(output.status.success(), "mktemp failed");
    let root = String::from_utf8(output.stdout)?.trim().to_owned();
    let command = (|| {
        std::fs::write(
            format!("{root}/Dockerfile"),
            "FROM base\nENTRYPOINT [\"/usr/bin/serve\"]\n",
        )?;
        let mut document = json!({"build":{"dockerfile":"Dockerfile"},
            "workspaceMount":"type=bind,source=/src,target=/workspace"});
        if let Some(value) = override_command {
            document
                .as_object_mut()
                .context("config object")?
                .insert("overrideCommand".into(), value.into());
        }
        let config = parse_bytes(
            ConfigOrigin::from_path(
                format!("{root}/devcontainer.json").into(),
                Some(root.clone().into()),
            ),
            &serde_json::to_vec(&document)?,
        )?
        .validate()?;
        let runtime = super::super::super::project::RuntimeState::normalize(&config);
        let project = Project::Local {
            root: root.clone().into(),
            subdir_root: None,
            config_directory: root.clone().into(),
            config_path: "devcontainer.json".into(),
            config,
            runtime,
        };
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let plan = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            project.runtime_options()?,
        )?;
        Ok(plan.command)
    })();
    std::fs::remove_dir_all(&root)?;
    command
}

#[test]
fn a_dockerfile_source_runs_its_image_command_only_when_false() -> Result<()> {
    assert_eq!(
        dockerfile_command(Some(false))?,
        podman::ContainerCommand::Image
    );
    for value in [None, Some(true)] {
        assert_eq!(
            dockerfile_command(value)?,
            podman::ContainerCommand::Override
        );
    }
    Ok(())
}

#[test]
fn false_never_admits_a_raw_entrypoint() -> Result<()> {
    for arguments in [
        json!(["--entrypoint=/bin/true"]),
        json!(["--entrypoint", "/bin/true"]),
    ] {
        let document = json!({"image":"base","runArgs":arguments});
        let error = planned(&document, Some(false))
            .err()
            .context("a raw entrypoint must be rejected")?;
        assert!(format!("{error:#}").contains("--entrypoint"), "{error:#}");
    }
    Ok(())
}

#[test]
fn the_legacy_default_mount_fallback_never_hides_a_mode_change() -> Result<()> {
    let document = json!({"image":"base","workspaceMount":"type=bind,source=/src,target=/workspace,relabel=shared"});
    let enabled = planned(&document, None)?;
    let disabled = planned(&document, Some(false))?;
    for (from, to) in [(&enabled, &disabled), (&disabled, &enabled)] {
        assert_ne!(from.fingerprint, to.fingerprint);
        assert_ne!(from.fingerprint, to.legacy_default);
        assert_ne!(from.legacy_default, to.legacy_default);
    }
    Ok(())
}

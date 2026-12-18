use super::*;
use serde_json::json;

#[test]
fn repository_cannot_enable_forwarding_and_operator_mount_does_not_change_fingerprint() -> Result<()>
{
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let project = namespace_project(
        &json!({
            "image":"base","workspaceMount":"type=bind,source=/src,target=/workspace","forwardAgent":true
        }),
        None,
    )?;
    let mut plan = CreationPlan::without_restart(
        &executor,
        &project,
        "project",
        PlanPurpose::Create,
        project.runtime_options()?,
    )?;
    assert!(!plan.forward_agent);
    assert!(!plan.mapped_secrets);
    plan.mapped_secrets = true;
    plan.forward_agent = true;
    assert_eq!(
        plan.fingerprint()?,
        "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b"
    );
    Ok(())
}

#[test]
fn all_repository_mount_forms_must_leave_agent_tree_unshadowed() -> Result<()> {
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    // /var/run is commonly a symlink to /run, so its forms are reserved too.
    let allowed = [
        "/run/sshpod-agent-neighbor",
        "/var/run/sshpod-agent-neighbor",
        "/var/lib/data",
        "/var/run/docker.sock",
        "/run/sshpod-secrets-neighbor",
    ];
    for target in [
        "/",
        "/run",
        "/run/sshpod-agent",
        "/run/sshpod-secrets",
        "/var/run/sshpod-secrets",
        "/run//sshpod-secrets/files",
        "/var/./run/sshpod-secrets/child",
        "/run//sshpod-agent/sub",
        "/run/./sshpod-agent",
        "/./run/sshpod-agent",
        "/run/./sshpod-agent/sub",
        "/run/.",
        "/.",
        "//run///sshpod-agent//",
        "/elsewhere/../workspace",
        "/var",
        "/var/run",
        "/var/run/",
        "/var/./run",
        "/var/run/sshpod-agent",
        "/var/run/sshpod-agent/sub",
        "//var//run/./sshpod-agent",
    ]
    .into_iter()
    .chain(allowed)
    {
        let mount = format!("type=bind,src=/src,dst={target}");
        for document in [
            json!({"image":"base","workspaceMount":mount}),
            json!({"image":"base","workspaceMount":"type=bind,src=/src,target=/workspace","mounts":[mount]}),
            json!({"image":"base","workspaceMount":"type=bind,src=/src,target=/workspace","mounts":[{"type":"volume","target":target}]}),
        ] {
            let project = namespace_project(&document, None)?;
            let plan = CreationPlan::without_restart(
                &executor,
                &project,
                "project",
                PlanPurpose::Create,
                project.runtime_options()?,
            )?;
            assert_eq!(
                crate::workspace::agent::validate_mounts(&plan.mounts, true).is_ok(),
                allowed.contains(&target),
                "{document}"
            );
        }
    }
    Ok(())
}

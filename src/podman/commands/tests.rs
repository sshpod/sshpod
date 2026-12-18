use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use super::{ContainerSpec, Delivery, UserNamespace, availability_output, create_args, exec_args};
use crate::devcontainer::capability::GrantableCapability;

const SENTINEL: &str = "sentinel-4c1d";
use crate::provider::{CommandOutput, Executor, Provider};

fn output(code: i32, stderr: &str) -> CommandOutput {
    CommandOutput {
        status: ExitStatus::from_raw(code << 8),
        stdout: String::new(),
        stderr: stderr.to_owned(),
    }
}

#[test]
fn create_preserves_mount_argument_boundaries() -> anyhow::Result<()> {
    let capabilities = ["CHOWN", "NET_RAW"]
        .into_iter()
        .map(|name| {
            GrantableCapability::parse(name)
                .ok_or_else(|| anyhow::anyhow!("invalid test capability"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let environment = BTreeMap::from([
        ("MODE".to_owned(), SENTINEL.to_owned()),
        ("SSHPOD".to_owned(), "true".to_owned()),
    ]);
    let mounts = vec![
        "type=bind,source=/source two words;$x,target=/workspaces/demo,relabel=shared".to_owned(),
        "type=volume,source=cache,target=/cache".to_owned(),
        "type=bind,source=/host/key with spaces;$x,target=/run/secrets/key,readonly".to_owned(),
    ];
    let invocation = create_args(&ContainerSpec {
        restart: crate::config::RestartPolicy::No,
        secrets: None,
        agent: None,
        name: "sshpod-demo-local",
        workspace: "demo",
        provider: "local",
        image: "alpine",
        command: super::ContainerCommand::Override,
        folder: "/workspaces/demo",
        user_namespace: None,
        init: true,
        security_options: &["label=disable", "no-new-privileges"],
        cap_add: &capabilities,
        network_mode: Some(super::NetworkMode::Host),
        published_ports: &[],
        raw_run_args: &[],
        features: None,
        image_user: None,
        image_defaults: None,
        mapping: &crate::identity::Mapping::Disabled,
        fingerprint: "v1:test",
        creation_details: None,
        subdir_identity: None,
        rebuild_token: None,
        mounts: &mounts,
        environment: &environment,
        user: Some("developer"),
    })?;
    let args = &invocation.args;
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--name", "sshpod-demo-local"])
    );
    assert!(args.contains(&"sshpod.managed=true".to_owned()));
    assert!(args.contains(&"sshpod.workspace=demo".to_owned()));
    assert!(args.contains(&"sshpod.provider=local".to_owned()));
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--label", "sshpod.raw-run-args=v1:v1:test:"])
    );
    assert!(!args.iter().any(|arg| arg.contains(SENTINEL)));
    assert!(
        !args
            .iter()
            .any(|arg| arg.contains("MODE") || arg == "--env")
    );
    assert_eq!(
        invocation.env_file,
        format!("MODE={SENTINEL}\nSSHPOD=true\n")
    );
    assert_eq!(
        args.get(invocation.env_at.saturating_sub(2)..invocation.env_at),
        Some(["--cap-add".to_owned(), "NET_RAW".to_owned()].as_slice())
    );
    assert_eq!(args.iter().filter(|arg| *arg == "--network").count(), 1);
    assert!(
        args.windows(3)
            .any(|args| args == ["--network", "host", "--entrypoint"])
    );
    let mounted = args
        .windows(2)
        .filter(|pair| pair.first().is_some_and(|arg| arg == "--mount"))
        .filter_map(|pair| pair.get(1))
        .collect::<Vec<_>>();
    assert_eq!(mounted, mounts.iter().collect::<Vec<_>>());
    let security = args
        .windows(2)
        .take_while(|pair| pair.first().is_some_and(|arg| arg != "--entrypoint"))
        .filter(|pair| pair.first().is_some_and(|arg| arg == "--security-opt"))
        .filter_map(|pair| pair.get(1).map(String::as_str))
        .collect::<Vec<_>>();
    assert_eq!(security, ["label=disable", "no-new-privileges"]);
    let capabilities = args
        .windows(2)
        .take_while(|pair| pair.first().is_some_and(|arg| arg != "--entrypoint"))
        .filter(|pair| pair.first().is_some_and(|arg| arg == "--cap-add"))
        .filter_map(|pair| pair.get(1).map(String::as_str))
        .collect::<Vec<_>>();
    assert_eq!(capabilities, ["CHOWN", "NET_RAW"]);
    Ok(())
}

#[test]
fn create_labels_and_mounts_the_agent_generation() -> anyhow::Result<()> {
    for (relabel, suffix) in [
        (None, ""),
        (Some(false), ""),
        (Some(true), ",relabel=private"),
    ] {
        let agent = relabel.map(|relabel| super::AgentMount {
            generation: "1234567890abcdef",
            source: "/run/user/1000/sshpod-agent/1234567890abcdef",
            relabel,
        });
        let args = create_args(&ContainerSpec {
            restart: crate::config::RestartPolicy::No,
            secrets: None,
            agent,
            name: "sshpod-demo-local",
            workspace: "demo",
            provider: "local",
            image: "base",
            command: super::ContainerCommand::Override,
            image_user: None,
            image_defaults: None,
            mapping: &crate::identity::Mapping::Disabled,
            fingerprint: "v1:test",
            creation_details: None,
            subdir_identity: None,
            rebuild_token: None,
            folder: "/workspace",
            user_namespace: None,
            init: false,
            security_options: &[],
            cap_add: &[],
            network_mode: None,
            published_ports: &[],
            raw_run_args: &[],
            features: None,
            mounts: &[],
            environment: &BTreeMap::new(),
            user: None,
        })?
        .args;
        let mount = format!(
            "type=bind,source=/run/user/1000/sshpod-agent/1234567890abcdef,target=/run/sshpod-agent,bind-propagation=rprivate{suffix}"
        );
        assert_eq!(
            args.windows(2).any(|pair| pair == ["--mount", &mount]),
            agent.is_some()
        );
        // Always labelled, so an image's label never names a generation.
        let label = format!(
            "sshpod.agent-generation={}",
            agent.map_or("", |agent| agent.generation)
        );
        assert!(args.windows(2).any(|pair| pair == ["--label", &label]));
        assert_eq!(
            args.iter()
                .filter(|arg| arg.starts_with("sshpod.agent-generation="))
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
fn create_places_raw_options_between_host_network_and_entrypoint() -> anyhow::Result<()> {
    use crate::devcontainer::{ConfigOrigin, normalize_runtime, parse_bytes};

    let config = parse_bytes(
        ConfigOrigin::from_path("devcontainer.json".into(), None),
        br#"{"image":"base","runArgs":["--shm-size=1g","--ulimit=nofile=1:2"]}"#,
    )?
    .validate()?;
    let options = normalize_runtime(&config)
        .and_then(|template| template.resolve_with(|_| anyhow::bail!("unexpected variable")))
        .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    let invocation = create_args(&ContainerSpec {
        restart: crate::config::RestartPolicy::No,
        secrets: None,
        agent: None,
        name: "sshpod-demo-local",
        workspace: "demo",
        provider: "local",
        image: "base",
        command: super::ContainerCommand::Override,
        image_user: None,
        image_defaults: None,
        mapping: &crate::identity::Mapping::Disabled,
        fingerprint: "v1:test",
        creation_details: None,
        subdir_identity: None,
        rebuild_token: None,
        folder: "/workspace",
        user_namespace: None,
        init: true,
        security_options: &[],
        cap_add: &[],
        network_mode: Some(super::NetworkMode::Host),
        published_ports: &[],
        raw_run_args: options.raw_run_args(),
        features: None,
        mounts: &[],
        environment: &BTreeMap::new(),
        user: None,
    })?;
    // An empty environment needs no private file.
    assert!(invocation.private_file().is_none());
    let args = invocation.args;
    assert!(!args.iter().any(|arg| arg.starts_with("--env")));
    assert!(args.windows(2).any(|pair| pair
        == [
            "--label",
            "sshpod.raw-run-args=v1:v1:test:--shm-size,--ulimit"
        ]));
    let expected = [
        "--init",
        "--network",
        "host",
        "--shm-size=1g",
        "--ulimit=nofile=1:2",
        "--entrypoint",
    ];
    assert!(
        args.windows(expected.len())
            .any(|window| window == expected)
    );
    Ok(())
}

#[test]
fn create_emits_exactly_one_joined_namespace_argument() -> anyhow::Result<()> {
    for (namespace, expected) in [
        (None, None),
        (Some(UserNamespace::KeepId), Some("--userns=keep-id")),
        (
            Some(UserNamespace::KeepIdMapped {
                uid: "0001",
                gid: "02",
            }),
            Some("--userns=keep-id:uid=0001,gid=02"),
        ),
    ] {
        for init in [false, true] {
            let args = create_args(&ContainerSpec {
                restart: crate::config::RestartPolicy::No,
                secrets: None,
                agent: None,
                name: "sshpod-demo-local",
                workspace: "demo",
                provider: "local",
                image: "base",
                command: super::ContainerCommand::Override,
                folder: "/workspace",
                user_namespace: namespace,
                init,
                security_options: &[],
                cap_add: &[],
                network_mode: None,
                published_ports: &[],
                raw_run_args: &[],
                features: None,
                image_user: None,
                image_defaults: None,
                mapping: &crate::identity::Mapping::Explicit,
                fingerprint: "v1:test",
                creation_details: None,
                subdir_identity: None,
                rebuild_token: None,
                mounts: &[],
                environment: &BTreeMap::new(),
                user: None,
            })?
            .args;
            assert_eq!(
                args.iter()
                    .filter(|arg| arg.starts_with("--userns"))
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                expected.into_iter().collect::<Vec<_>>()
            );
            assert_eq!(
                args.iter().filter(|arg| arg.starts_with("--init")).count(),
                usize::from(init)
            );
            assert_eq!(
                args.iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "--init"),
                init
            );
            assert!(args.windows(2).any(|pair| pair == ["--", "base"]));
            assert!(!args.iter().any(|arg| arg.starts_with("--net")));
        }
    }
    Ok(())
}

#[test]
fn create_ends_with_the_override_shell_or_only_the_image() -> anyhow::Result<()> {
    use super::ContainerCommand;

    let shell = "trap 'exit 0' TERM INT; while :; do sleep 1000 & wait $!; done";
    for (command, suffix) in [
        (
            ContainerCommand::Override,
            ["--entrypoint", "/bin/sh", "--", "base", "-c", shell].as_slice(),
        ),
        (ContainerCommand::Image, ["--", "base"].as_slice()),
    ] {
        let args = create_args(&ContainerSpec {
            restart: crate::config::RestartPolicy::No,
            secrets: None,
            agent: None,
            name: "sshpod-demo-local",
            workspace: "demo",
            provider: "local",
            image: "base",
            command,
            image_user: None,
            image_defaults: None,
            mapping: &crate::identity::Mapping::Disabled,
            fingerprint: "v1:test",
            creation_details: None,
            subdir_identity: None,
            rebuild_token: None,
            folder: "/workspace",
            user_namespace: None,
            init: true,
            security_options: &[],
            cap_add: &[],
            network_mode: Some(super::NetworkMode::Host),
            published_ports: &[],
            raw_run_args: &[],
            features: None,
            mounts: &[],
            environment: &BTreeMap::new(),
            user: None,
        })?
        .args;
        let tail = args
            .get(args.len().saturating_sub(suffix.len() + 2)..)
            .ok_or_else(|| anyhow::anyhow!("short argument list"))?;
        // Every option precedes the command; nothing follows the image
        // when the image keeps its own ENTRYPOINT and CMD.
        assert_eq!(
            tail.iter().map(String::as_str).collect::<Vec<_>>(),
            [["--network", "host"].as_slice(), suffix].concat(),
            "{command:?}"
        );
        assert_eq!(
            args.iter().any(|arg| arg.starts_with("--entrypoint")),
            command == ContainerCommand::Override
        );
    }
    Ok(())
}

#[test]
fn create_rejects_forbidden_capabilities_even_if_the_type_invariant_is_broken() {
    for capability in GrantableCapability::forbidden_test_values() {
        let spec = ContainerSpec {
            restart: crate::config::RestartPolicy::No,
            secrets: None,
            agent: None,
            name: "sshpod-demo-local",
            workspace: "demo",
            provider: "local",
            image: "base",
            command: super::ContainerCommand::Override,
            image_user: None,
            image_defaults: None,
            mapping: &crate::identity::Mapping::Disabled,
            fingerprint: "v1:test",
            creation_details: None,
            subdir_identity: None,
            rebuild_token: None,
            folder: "/workspace",
            user_namespace: None,
            init: false,
            security_options: &[],
            cap_add: &[capability],
            network_mode: None,
            published_ports: &[],
            raw_run_args: &[],
            features: None,
            mounts: &[],
            environment: &BTreeMap::new(),
            user: None,
        };
        assert!(create_args(&spec).is_err());
    }
}

#[test]
fn exec_keeps_remote_environment_values_out_of_arguments() {
    let environment = BTreeMap::from([
        ("EDITOR".to_owned(), Some(SENTINEL.to_owned())),
        ("REMOVED".to_owned(), None),
    ]);
    let mut invocation = exec_args(
        "sshpod-demo-local",
        "/workspaces/demo",
        Some("developer"),
        &environment,
        "sh",
        &["-c".to_owned(), "true".to_owned()],
        Delivery::File,
    );
    assert!(!invocation.args.iter().any(|arg| arg.contains(SENTINEL)));
    assert!(!invocation.args.iter().any(|arg| arg.contains("EDITOR")));
    assert_eq!(invocation.env_file, format!("EDITOR={SENTINEL}\n"));
    assert!(
        invocation
            .args
            .windows(2)
            .any(|pair| pair == ["--user", "developer"])
    );
    assert!(
        invocation
            .args
            .windows(2)
            .any(|pair| pair == ["-u", "REMOVED"])
    );
    invocation.insert(1, "-i");
    let file = invocation
        .private_file()
        .map(|file| (file.option, file.at, file.contents));
    assert_eq!(
        file,
        Some(("--env-file", 6, format!("EDITOR={SENTINEL}\n").as_bytes()))
    );
    assert_eq!(
        invocation.args.get(6),
        Some(&"sshpod-demo-local".to_owned())
    );
}

#[test]
fn exec_without_values_needs_no_private_file() {
    let environment = BTreeMap::from([("REMOVED".to_owned(), None)]);
    let invocation = exec_args("cid", "/w", None, &environment, "true", &[], Delivery::File);
    assert!(invocation.private_file().is_none());
}

#[test]
fn interactive_ssh_sessions_keep_values_in_arguments() {
    // Documented residual: an SSH session's stdin belongs to the client.
    let environment = BTreeMap::from([("EDITOR".to_owned(), Some(SENTINEL.to_owned()))]);
    let invocation = exec_args(
        "cid",
        "/w",
        None,
        &environment,
        "sh",
        &[],
        Delivery::Arguments,
    );
    assert!(invocation.private_file().is_none());
    assert!(
        invocation
            .args
            .windows(2)
            .any(|pair| pair == ["--env".to_owned(), format!("EDITOR={SENTINEL}")])
    );
}

#[test]
fn unset_environment_preserves_special_executable_names() -> anyhow::Result<()> {
    for name in ["SSHPOD_X=1", "-"] {
        let args = exec_args(
            "cid",
            "/work",
            None,
            &BTreeMap::from([("INHERITED".into(), None)]),
            name,
            &[],
            Delivery::File,
        )
        .args;
        let mut command = args.iter().skip_while(|word| *word != "cid").skip(1);
        let program = command
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing program"))?;
        let result = std::process::Command::new(program)
            .env_clear()
            .args(command)
            .output()?;
        assert!(!result.status.success(), "missing executable {name:?}");
        assert_eq!(result.stdout, [] as [u8; 0]);
    }
    Ok(())
}

#[test]
fn distinguishes_remote_availability_failures() {
    let executor = Executor::new(
        "sandbox",
        &Provider::Ssh {
            host: "sandbox".to_owned(),
            podman: "podman".to_owned(),
            ssh_args: Vec::new(),
        },
    );
    let unreachable = availability_output(&executor, &output(255, "connection refused"));
    assert!(
        unreachable
            .err()
            .is_some_and(|error| error.to_string().contains("unreachable"))
    );
    let missing = availability_output(&executor, &output(127, "podman: not found"));
    assert!(
        missing
            .err()
            .is_some_and(|error| error.to_string().contains("not installed"))
    );
}

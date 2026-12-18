use crate::Patch as _;
use crate::require_success as must_succeed;
use std::{fs, os::unix::fs::PermissionsExt, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{Fixture, namespace_fixture, script};

const INITIAL: &str = "fixture-env-before";
const UPDATED: &str = "fixture-env-after";
const BUILD_INITIAL: &str = "fixture-build-before";
const BUILD_UPDATED: &str = "fixture-build-after";

fn write_config(
    fixture: &Fixture,
    pids: u32,
    environment: &str,
    build_arg: &str,
    add_mount: bool,
    session: &str,
) -> Result<()> {
    let mounts = if add_mount {
        vec!["type=volume,source=worktrees,target=/workspace/worktrees"]
    } else {
        Vec::new()
    };
    let document = json!({
        "build": { "dockerfile": "Dockerfile", "args": {"BUILD_INPUT": build_arg} },
        "workspaceFolder": "/workspace",
        "workspaceMount": "type=bind,source=/src,target=/workspace",
        "runArgs": [format!("--pids-limit={pids}")],
        "mounts": mounts,
        "containerEnv": {"ENV_INPUT": environment},
        "remoteEnv": {"SESSION_INPUT": session}
    });
    fs::write(
        fixture.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&document)?,
    )?;
    Ok(())
}

fn run(fixture: &Fixture, provider: &str, action: &str) -> Result<Output> {
    Ok(fixture
        .command(provider)
        .args([
            action,
            "demo",
            "--provider",
            provider,
            "--allow",
            "raw-run-args",
        ])
        .output()?)
}

#[test]
fn reports_creation_changes_and_redacts_values_on_both_transports() -> Result<()> {
    for provider in ["local", "remote"] {
        let fixture = namespace_fixture(serde_json::Value::Null)?;
        script(
            &fixture.0.join("custom podman"),
            &include_str!("../../fixtures/podman-rebuild.sh")
                .patch("    create)", "    build) echo \"$CID\" ;;\n    create)"),
        )?;
        fs::write(fixture.0.join("project/Dockerfile"), "FROM base\n")?;
        write_config(&fixture, 4096, INITIAL, BUILD_INITIAL, false, "first")?;
        must_succeed(&run(&fixture, provider, "up")?)?;
        let key = fixture.0.join("sshpod/creation-details-key");
        assert_eq!(fs::metadata(&key)?.permissions().mode() & 0o777, 0o600);
        let original = fixture
            .0
            .join(format!("containers/{:064x}/creation-details", 1));
        let record = fs::read_to_string(&original)?;
        assert!(!record.contains(INITIAL));
        assert!(!record.contains(BUILD_INITIAL));
        assert!(!record.contains("ENV_INPUT"));
        assert!(!record.contains("BUILD_INPUT"));

        write_config(&fixture, 4096, INITIAL, BUILD_INITIAL, false, "second")?;
        must_succeed(&run(&fixture, provider, "up")?)?;

        write_config(&fixture, 4097, UPDATED, BUILD_UPDATED, true, "second")?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        for expected in [
            "runArgs[0]: --pids-limit=4096 -> --pids-limit=4097",
            "mounts: + volume worktrees -> /workspace/worktrees",
            "containerEnv.ENV_INPUT: changed",
            "build.args.BUILD_INPUT: changed",
            "The existing container has been preserved",
        ] {
            assert!(error.contains(expected), "{provider}: {error}");
        }
        for value in [INITIAL, UPDATED, BUILD_INITIAL, BUILD_UPDATED, "remoteEnv"] {
            assert!(!error.contains(value), "{provider}: {error}");
        }
        assert_eq!(fs::read_to_string(fixture.0.join("sequence"))?.trim(), "1");

        must_succeed(&run(&fixture, provider, "rebuild")?)?;
        write_config(&fixture, 4098, UPDATED, BUILD_UPDATED, true, "second")?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains("runArgs[0]: --pids-limit=4097 -> --pids-limit=4098"),
            "{error}"
        );

        let replacement = fixture
            .0
            .join(format!("containers/{:064x}/creation-details", 2));
        let record = fs::read_to_string(&replacement)?;
        let mut tampered = record.into_bytes();
        let byte = tampered
            .get_mut(12)
            .context("short creation details record")?;
        *byte = if *byte == b'A' { b'B' } else { b'A' };
        fs::write(&replacement, tampered)?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains(
                "Creation setting details are unavailable: this client cannot read the container's record."
            ),
            "{error}"
        );
        // Nothing from a record that fails authentication is repeated.
        assert!(!error.contains("Changed creation settings:"), "{error}");
        assert!(!error.contains("--pids-limit=4097"), "{error}");
        fs::remove_file(replacement)?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains(
                "Creation setting details are unavailable: the container has no record of them."
            ),
            "{error}"
        );
    }
    Ok(())
}

const PROBE: &str = "type=volume,source=probe,target=/workspaces/probe";

/// Three mounts of different kinds, then enough volumes that a positional
/// comparison of an insertion would overflow the report.
fn base_mounts() -> Vec<serde_json::Value> {
    let mut mounts = vec![
        json!("type=volume,source=cache,target=/cache"),
        json!({"type": "volume", "source": "home", "target": "/home/dev"}),
        json!("type=bind,source=/opt/tools,target=/tools,readonly"),
    ];
    mounts.extend((0..11).map(|index| {
        json!(format!(
            "type=volume,source=data-{index},target=/data/{index}"
        ))
    }));
    mounts
}

fn write_mounts(
    fixture: &Fixture,
    mounts: &[serde_json::Value],
    pids: u32,
    environment: &str,
) -> Result<()> {
    let document = json!({
        "image": "base",
        "workspaceFolder": "/workspace",
        "workspaceMount": "type=bind,source=/src,target=/workspace",
        "runArgs": [format!("--pids-limit={pids}")],
        "mounts": mounts,
        "containerEnv": {"ENV_INPUT": environment}
    });
    fs::write(
        fixture.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&document)?,
    )?;
    Ok(())
}

fn mount_fixture() -> Result<Fixture> {
    let fixture = namespace_fixture(serde_json::Value::Null)?;
    script(
        &fixture.0.join("custom podman"),
        include_str!("../../fixtures/podman-rebuild.sh"),
    )?;
    Ok(fixture)
}

/// The settings `up` lists when it refuses the existing container.
fn reported_changes(fixture: &Fixture) -> Result<Vec<String>> {
    let output = run(fixture, "local", "up")?;
    ensure!(
        !output.status.success(),
        "up accepted a changed configuration"
    );
    let error = String::from_utf8(output.stderr)?;
    let (_, changes) = error
        .split_once("Changed creation settings:\n")
        .with_context(|| format!("no creation settings in {error}"))?;
    Ok(changes
        .lines()
        .take_while(|line| line.starts_with("  "))
        .map(|line| line.trim().to_owned())
        .collect())
}

#[test]
fn reports_each_mount_change_once_by_target() -> Result<()> {
    let fixture = mount_fixture()?;
    let base = base_mounts();
    write_mounts(&fixture, &base, 4096, INITIAL)?;
    must_succeed(&run(&fixture, "local", "up")?)?;

    let with = |index: usize, mount: serde_json::Value| {
        let mut mounts = base.clone();
        mounts.insert(index, mount);
        mounts
    };
    let replaced = |index: usize, mount: serde_json::Value| {
        let mut mounts = base.clone();
        if let Some(slot) = mounts.get_mut(index) {
            *slot = mount;
        }
        mounts
    };
    let mut without_home = base.clone();
    without_home.remove(1);
    let mut reordered = base.clone();
    reordered.swap(0, 2);
    for (case, mounts, expected) in [
        (
            "appended",
            with(base.len(), json!(PROBE)),
            "mounts: + volume probe -> /workspaces/probe",
        ),
        (
            "inserted",
            with(0, json!(PROBE)),
            "mounts: + volume probe -> /workspaces/probe",
        ),
        (
            "removed",
            without_home,
            "mounts: - volume home -> /home/dev",
        ),
        (
            "changed source",
            replaced(
                1,
                json!({"type": "volume", "source": "other", "target": "/home/dev"}),
            ),
            "mounts: /home/dev: source home -> other",
        ),
        (
            "changed options",
            replaced(2, json!("type=bind,source=/opt/tools,target=/tools")),
            "mounts: /tools: options readonly -> none",
        ),
        ("reordered", reordered, "mounts: order changed"),
    ] {
        write_mounts(&fixture, &mounts, 4096, INITIAL)?;
        assert_eq!(reported_changes(&fixture)?, [expected], "{case}");
    }

    // The object and the string syntax of one mount are the same setting.
    write_mounts(
        &fixture,
        &replaced(1, json!("type=volume,source=home,target=/home/dev")),
        4096,
        INITIAL,
    )?;
    must_succeed(&run(&fixture, "local", "up")?)?;

    // One inserted mount leaves room for every other change.
    write_mounts(&fixture, &with(0, json!(PROBE)), 4097, UPDATED)?;
    assert_eq!(
        reported_changes(&fixture)?,
        [
            "mounts: + volume probe -> /workspaces/probe",
            "containerEnv.ENV_INPUT: changed",
            "runArgs[0]: --pids-limit=4096 -> --pids-limit=4097",
        ]
    );
    assert_eq!(fs::read_to_string(fixture.0.join("sequence"))?.trim(), "1");
    Ok(())
}

/// What sshpod 0.8.2 recorded for `base_mounts` under `DUMMY_KEY`: the
/// container's fingerprint, then its creation details (positions and digests
/// only). Captured from the 0.8.2 sources with this fixture's configuration.
const RECORDED_BY_0_8_2: &str = include_str!("../../fixtures/drift-record-0.8.2.txt");
/// Not a secret: the fixture record above is encrypted with it.
const DUMMY_KEY: &str = "2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a";

#[test]
fn explains_changes_for_containers_recorded_by_0_8_2() -> Result<()> {
    let fixture = mount_fixture()?;
    let key = fixture.0.join("sshpod/creation-details-key");
    fs::write(&key, DUMMY_KEY)?;
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600))?;
    let base = base_mounts();
    write_mounts(&fixture, &base, 4096, INITIAL)?;
    must_succeed(&run(&fixture, "local", "up")?)?;

    // Give the container the labels 0.8.2 wrote for this configuration.
    let (fingerprint, record) = RECORDED_BY_0_8_2
        .trim_end()
        .split_once('\n')
        .context("fixture has a fingerprint and a record")?;
    let container = fixture.0.join(format!("containers/{:064x}", 1));
    let current = fs::read_to_string(container.join("fingerprint"))?;
    // The fingerprint format did not change, so the 0.8.2 record authenticates
    // against this container and the container still resumes.
    assert_eq!(current, fingerprint);
    fs::write(container.join("creation-details"), record)?;
    must_succeed(&run(&fixture, "local", "up")?)?;

    let mut appended = base.clone();
    appended.push(json!(PROBE));
    let mut inserted = base.clone();
    inserted.insert(0, json!(PROBE));
    let mut removed = base.clone();
    removed.remove(1);
    let mut changed = base.clone();
    if let Some(slot) = changed.get_mut(1) {
        *slot = json!({"type": "volume", "source": "other", "target": "/home/dev"});
    }
    let mut reordered = base.clone();
    reordered.swap(0, 2);
    for (case, mounts, expected) in [
        (
            "appended",
            appended,
            "mounts: + volume probe -> /workspaces/probe",
        ),
        (
            "inserted",
            inserted.clone(),
            "mounts: + volume probe -> /workspaces/probe",
        ),
        (
            "removed",
            removed,
            "mounts: - earlier mounts[1] (not described in this container's record)",
        ),
        (
            "changed source",
            changed,
            "mounts: mounts[1] changed; now volume other -> /home/dev (its earlier value was not recorded)",
        ),
        ("reordered", reordered, "mounts: order changed"),
    ] {
        write_mounts(&fixture, &mounts, 4096, INITIAL)?;
        assert_eq!(reported_changes(&fixture)?, [expected], "{case}");
    }
    write_mounts(&fixture, &inserted, 4097, UPDATED)?;
    assert_eq!(
        reported_changes(&fixture)?,
        [
            "mounts: + volume probe -> /workspaces/probe",
            "containerEnv.ENV_INPUT: changed",
            "runArgs[0]: --pids-limit=4096 -> --pids-limit=4097",
        ]
    );
    Ok(())
}

#[test]
fn a_mount_field_brought_in_by_a_variable_is_not_repeated() -> Result<()> {
    let fixture = mount_fixture()?;
    let mut mounts = base_mounts();
    // The variable is expanded before the mount is split into fields, so its
    // value can hold a separator and a source of its own.
    mounts.push(json!(
        "type=tmpfs,target=/expanded,tmpfs-mode=${localEnv:FIXTURE_MODE}"
    ));
    write_mounts(&fixture, &mounts, 4096, INITIAL)?;
    let up = |mode: Option<&str>| -> Result<Output> {
        let mut command = fixture.command("local");
        command.args([
            "up",
            "demo",
            "--provider",
            "local",
            "--allow",
            "raw-run-args",
        ]);
        match mode {
            Some(mode) => command.env("FIXTURE_MODE", mode),
            None => command.env_remove("FIXTURE_MODE"),
        };
        Ok(command.output()?)
    };
    let smuggled = "1777,source=fixture-marker";
    must_succeed(&up(Some(smuggled))?)?;
    must_succeed(&up(Some(smuggled))?)?;

    // Neither the changed mount nor the record of the earlier one repeats it.
    for mode in [Some("0755,source=fixture-other-marker"), None] {
        let output = up(mode)?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(error.contains("Changed creation settings:"), "{error}");
        assert!(error.contains("mounts[14]"), "{error}");
        assert!(!error.contains("marker"), "{error}");
    }
    mounts.pop();
    write_mounts(&fixture, &mounts, 4096, INITIAL)?;
    let error = String::from_utf8(up(None)?.stderr)?;
    assert!(
        error.contains("mounts: - earlier mounts[14] (not described in this container's record)"),
        "{error}"
    );
    assert!(!error.contains("marker"), "{error}");
    Ok(())
}

fn mount_create_fixture(workspace_mount: &str, mounts: &[&str]) -> Result<Fixture> {
    let fixture = namespace_fixture(serde_json::Value::Null)?;
    let config = json!({
        "image": "base",
        "workspaceFolder": "/workspaces/project",
        "workspaceMount": workspace_mount,
        "mounts": mounts,
        "containerEnv": {"FIXTURE_FILE": "example"}
    });
    fs::write(
        fixture.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    let podman = fixture.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.patch(
            "    create)\n",
            r#"    create)
        case " $* " in *" --env-file "*) ;; *) exit 96 ;; esac
        for arg do
            case "$arg" in
                *bind-propagation=fixture-*)
                    printf 'fixture refusal: %s\n' "${arg##*bind-propagation=}" >&2
                    printf 'fixture refusal: %s\n' "${arg##*bind-propagation=}"
                    exit 125
                    ;;
            esac
        done
        exit 96
        ;;
    unused-create)
"#,
        ),
    )?;
    Ok(fixture)
}

const WORKSPACE_BIND: &str = "type=bind,source=/src,target=/workspace";
const VARIABLE_WORKSPACE_BIND: &str =
    "type=bind,source=/src,target=/workspace,bind-propagation=${localEnv:FIXTURE_MOUNT_OPTION}";
const VARIABLE_LISTED_BIND: &str =
    "type=bind,source=/src,target=/probe,bind-propagation=${localEnv:FIXTURE_MOUNT_OPTION}";

#[test]
fn create_failure_streams_diagnostics_for_a_literal_mount() -> Result<()> {
    for provider in ["local", "remote"] {
        let fixture = mount_create_fixture(
            WORKSPACE_BIND,
            &["type=bind,source=/src,target=/probe,bind-propagation=fixture-invalid-option"],
        )?;
        let output = fixture
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(
            stderr
                .matches("fixture refusal: fixture-invalid-option")
                .count(),
            2,
            "{provider}: expected both live and returned Podman diagnostics"
        );
        assert!(!stderr.contains("diagnostics withheld"));
    }
    Ok(())
}

#[test]
fn create_failure_withholds_private_mount_diagnostics() -> Result<()> {
    for provider in ["local", "remote"] {
        for (value, setting, workspace_mount, mounts) in [
            (
                "fixture-invalid-option",
                "workspaceMount",
                VARIABLE_WORKSPACE_BIND,
                &[][..],
            ),
            (
                "fixture-hostile-' ` $HOME \\ café\n\u{1b}[2J",
                "mounts[1]",
                WORKSPACE_BIND,
                &["type=tmpfs,target=/scratch", VARIABLE_LISTED_BIND],
            ),
        ] {
            let fixture = mount_create_fixture(workspace_mount, mounts)?;
            let output = fixture
                .command(provider)
                .env("FIXTURE_MOUNT_OPTION", value)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr)?;
            let stdout = String::from_utf8(output.stdout)?;
            assert!(
                !stderr.contains("fixture refusal"),
                "create diagnostic reached stderr"
            );
            assert!(
                !stdout.contains("fixture refusal"),
                "create diagnostic reached stdout"
            );
            assert!(!stderr.contains("fixture-hostile") && !stderr.contains("fixture-invalid"));
            assert!(!stderr.contains('\u{1b}'));
            assert!(stderr.contains("exit status: 125"), "missing Podman status");
            assert!(stderr.contains("Podman create diagnostics withheld"));
            assert!(stderr.contains(&format!("variable value in {setting}")));
            assert!(stderr.contains("failure may be unrelated to the mount"));
            assert!(stderr.contains("devcontainer.json to see Podman's message"));
            assert!(stderr.contains(&format!("on provider \"{provider}\"")));
        }
    }
    Ok(())
}

#[test]
fn private_mount_create_reports_ssh_and_delivery_failures() -> Result<()> {
    let fixture = mount_create_fixture(WORKSPACE_BIND, &[VARIABLE_LISTED_BIND])?;
    let ssh = fixture.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.patch(
            r#"exec /bin/sh -c "$6""#,
            r#"case "$6" in
    *'did not arrive intact'*)
        if [ "$FIXTURE_CREATE_EXIT" = 124 ]; then
            head -c 3 | /bin/sh -c "$6"
            exit "$?"
        fi
        printf 'fixture refusal: %s\n' "$FIXTURE_MOUNT_OPTION" >&2
        exit "$FIXTURE_CREATE_EXIT"
        ;;
esac
exec /bin/sh -c "$6""#,
        ),
    )?;
    for status in ["255", "124", "129", "130", "143"] {
        let output = fixture
            .command("remote")
            .env("FIXTURE_MOUNT_OPTION", "fixture-invalid-option")
            .env("FIXTURE_CREATE_EXIT", status)
            .args(["up", "demo", "--provider", "remote"])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        let expected = if status == "255" {
            "the SSH connection failed during container creation"
        } else {
            "private environment setup or delivery failed"
        };
        assert!(
            stderr.contains(expected),
            "missing failure context for status {status}"
        );
        assert!(stderr.contains(&format!("exit status: {status}")));
        assert!(!stderr.contains("diagnostics withheld") && !stderr.contains("mounts["));
        assert!(!stderr.contains("fixture-invalid-option") && !stderr.contains("fixture refusal"));
        assert!(
            !fs::read_to_string(fixture.0.join("operations"))?
                .lines()
                .any(|operation| operation == "create")
        );
    }
    Ok(())
}

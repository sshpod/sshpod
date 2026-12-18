//! Provider variables are read once per operation, through the fake SSH host,
//! without Podman or SSH.

use crate::Patch as _;
use std::{collections::BTreeSet, fmt::Write, fs, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Fixture, ID, script};

/// The value each variable has on the provider. `VALUE` differs on the
/// client, which shows where `${localEnv:...}` reads from.
const PROVIDER: [(&str, &str); 27] = [
    ("EMPTY", ""),
    ("BUILD_ARG", "built"),
    ("STAGE", "dev"),
    ("CACHE", "layers"),
    ("PULL", "never"),
    ("IMAGE", "base"),
    ("FOLDER", "project"),
    ("MOUNT_TARGET", "project"),
    ("CONTAINER_USER", "builder"),
    ("NS", "keep-id"),
    ("FEATURE", "feature"),
    ("VOLUME", "cache"),
    ("VALUE", "a=b c"),
    ("REMOTE", "remote"),
    ("USER_NAME", "developer"),
    ("TITLE", "title"),
    ("CUSTOM", "custom"),
    ("LABEL", "label"),
    ("OTHER_LABEL", "other"),
    ("SHM", "1g"),
    ("INITIALIZE", "init"),
    ("WORD", "word"),
    ("UPDATE", "update"),
    ("PARALLEL", "par"),
    ("STARTED", "start"),
    ("ATTACH", "attach"),
    ("UNSET", ""),
];

/// Names that must never be read: fallback text and inert properties.
const NEVER_READ: [&str; 3] = ["FALLBACK_ONLY", "INERT_SECRET", "INERT_EXTENSION"];

/// Names only the Dockerfile document reads; the image document reads `IMAGE`.
const BUILD_ONLY: [&str; 4] = ["BUILD_ARG", "STAGE", "CACHE", "PULL"];

const FEATURE: &str = "example.invalid/features/tool:1";

fn every_field(build: bool) -> Result<Value> {
    let mut config = every_common_field();
    let fields = config.as_object_mut().context("configuration object")?;
    if build {
        fields.insert(
            "build".into(),
            json!({
                "dockerfile": "Dockerfile${localEnv:EMPTY}",
                "context": ".${localEnv:EMPTY}",
                "args": {"ARG": "${localEnv:BUILD_ARG}"},
                "target": "${localEnv:STAGE}",
                "cacheFrom": "cache/${localEnv:CACHE}",
                "options": ["--pull=${localEnv:PULL}"]
            }),
        );
    } else {
        fields.insert("image".into(), json!("${localEnv:IMAGE}"));
    }
    Ok(config)
}

fn every_common_field() -> Value {
    json!({
        "workspaceFolder": "/workspaces/${localEnv:FOLDER}",
        "workspaceMount": "type=bind,source=${localWorkspaceFolder},target=/workspaces/${localEnv:MOUNT_TARGET}",
        "containerUser": "${localEnv:CONTAINER_USER}",
        "features": {FEATURE: {"option": "${localEnv:FEATURE}"}},
        "mounts": [
            "type=volume,source=${localEnv:VOLUME},target=/cache",
            {"type": "volume", "source": "${localEnv:VOLUME}", "target": "/data/${localEnv:FOLDER}"}
        ],
        "containerEnv": {
            "VALUE": "${localEnv:VALUE}",
            "ALIAS": "${env:VALUE}",
            "UNSET": "${localEnv:UNSET:fallback}",
            "EMPTY": "${localEnv:EMPTY:fallback}",
            "NESTED": "${localEnv:VALUE:${localEnv:FALLBACK_ONLY}}"
        },
        "remoteEnv": {"REMOTE": "${localEnv:REMOTE}", "CLEARED": null},
        "remoteUser": "${localEnv:USER_NAME}",
        "name": "${localEnv:TITLE}",
        "customizations": {"tool": {"setting": ["${localEnv:CUSTOM}"]}},
        "portsAttributes": {"3000": {"label": "${localEnv:LABEL}"}},
        "otherPortsAttributes": {"label": "${localEnv:OTHER_LABEL}"},
        "runArgs": ["--shm-size=${localEnv:SHM}", "--userns", "${localEnv:NS}"],
        "initializeCommand": [
            "/bin/sh", "-c", "printf '%s' \"$1\" > \"$HOME/initialize\"", "sh",
            "${localEnv:INITIALIZE}"
        ],
        "onCreateCommand": "echo ${localEnv:WORD} > created",
        "updateContentCommand": [
            "/bin/sh", "-c", "printf '%s' \"$1\" > updated", "sh", "${localEnv:UPDATE}"
        ],
        "postCreateCommand": {
            "one": ["/bin/sh", "-c", "printf '%s' \"$1\" > parallel", "sh", "${localEnv:PARALLEL}"]
        },
        "postStartCommand": [
            "/bin/sh", "-c", "printf '%s|%s' \"$1\" \"$REMOTE\" > started", "sh",
            "${localEnv:STARTED}"
        ],
        "postAttachCommand": "echo ${localEnv:ATTACH}",
        "secrets": {"TOKEN": {"description": "${localEnv:INERT_SECRET}"}},
        "x-extension": "${localEnv:INERT_EXTENSION}"
    })
}

/// A fixture whose SSH host logs each provider-variable read and applies
/// `remote` shell assignments, and whose printenv logs each requested name.
fn fixture(config: &Value, remote: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    script(
        &f.0.join("custom podman"),
        &include_str!("../fixtures/podman-lifecycle.sh").patch(
            "    create)",
            "    build) printf '%s\\n' \"$@\" > build-args; echo \"$CID\" ;;\n    create)",
        ),
    )?;
    patch(
        &f,
        "ssh",
        "exec /bin/sh",
        &format!(
            "case \"$6\" in *printenv*) echo read >> \"$HOME/environment-reads\" ;; esac\n{remote}\nexec /bin/sh"
        ),
    )?;
    script(
        &f.0.join("printenv"),
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$HOME/printenv-names\"\nexec /usr/bin/printenv \"$@\"\n",
    )?;
    fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(config)?,
    )?;
    Ok(f)
}

/// A Dev Container CLI that records the Feature configuration it receives,
/// and Podman support for the temporary Feature image.
fn with_features(f: &Fixture) -> Result<()> {
    script(
        &f.0.join("devcontainer"),
        r#"#!/bin/sh
set -eu
case "$1" in
    --version) echo 0.92.0 ;;
    build)
        cp "$TMPDIR/project/.devcontainer/devcontainer.json" "$HOME/feature-config"
        touch "$HOME/feature-built" ;;
    *) exit 96 ;;
esac
"#,
    )?;
    let label = json!([{"id": FEATURE}, {"containerUser": "builder"}]).to_string();
    let inspection = serde_json::to_string(&json!([ID, label, ""]))?;
    patch(
        f,
        "custom podman",
        "    create)",
        &format!(
            r#"    buildx) echo fixture ;;
    untag) rm feature-built ;;
    image)
        printf '%s %s\n' "$2" "${{5:-$3}}" >> image-operations
        for reference do :; done
        case "$2:$reference" in
            exists:localhost/sshpod-feature-*) test -f feature-built ;;
            exists:*) true ;;
            inspect:localhost/sshpod-feature-*) printf '%s' '{inspection}' ;;
            inspect:*) printf '["%s",null,""]' "$CID" ;;
            *) exit 96 ;;
        esac ;;
    create)"#
        ),
    )
}

fn patch(f: &Fixture, name: &str, from: &str, to: &str) -> Result<()> {
    let path = f.0.join(name);
    let contents = fs::read_to_string(&path)?;
    ensure!(contents.contains(from), "{name} fixture changed");
    script(&path, &contents.replacen(from, to, 1))
}

fn read(f: &Fixture, name: &str) -> Result<String> {
    match fs::read_to_string(f.0.join(name)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        result => Ok(result?),
    }
}

fn reads(f: &Fixture) -> Result<usize> {
    Ok(read(f, "environment-reads")?.lines().count())
}

fn exports(pairs: &[(&str, &str)]) -> Result<String> {
    let mut assignments = String::new();
    for (name, value) in pairs {
        writeln!(assignments, "{name}='{value}'; export {name}")?;
    }
    Ok(assignments)
}

fn run(f: &Fixture, provider: &str, args: &[&str]) -> Result<Output> {
    let mut command = f.command(provider);
    for name in NEVER_READ.iter().chain(["OTHER", "LATE"].iter()) {
        command.env_remove(name);
    }
    Ok(command
        .args(args)
        .args(["demo", "--provider", provider])
        .output()?)
}

fn succeeded(output: &Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn failure(output: &Output) -> Result<String> {
    ensure!(!output.status.success(), "the command must fail");
    Ok(String::from_utf8(output.stderr.clone())?)
}

fn assert_creation_inputs_resolved(f: &Fixture, build: bool) -> Result<()> {
    let created = read(f, "create-args")?;
    for line in ["--shm-size=1g", "--userns=keep-id"] {
        assert!(created.lines().any(|l| l == line), "{line}: {created}");
    }
    for text in [
        "source=cache,target=/data/project",
        ",target=/workspaces/project\n",
        "--user\nbuilder\n",
    ] {
        assert!(created.contains(text), "{text}: {created}");
    }
    let feature = read(f, "feature-config")?;
    for text in [r#"{"option":"feature"}"#, r#""containerUser":"builder""#] {
        assert!(feature.contains(text), "{feature}");
    }
    if build {
        assert!(read(f, "build-args")?.contains("ARG=built\n"));
    } else {
        let operations = read(f, "image-operations")?;
        assert!(operations.contains("inspect base\n"), "{operations}");
    }
    Ok(())
}

#[test]
fn up_reads_every_provider_variable_in_one_round_trip_per_operation() -> Result<()> {
    for (provider, build) in [
        ("local", true),
        ("remote", true),
        ("local", false),
        ("remote", false),
    ] {
        let mut remote = exports(&PROVIDER)?;
        remote.push_str("unset UNSET\n");
        let f = fixture(&every_field(build)?, &remote)?;
        with_features(&f)?;
        let client = PROVIDER
            .iter()
            .filter(|(name, _)| *name != "UNSET")
            .map(|&(name, value)| (name, if name == "VALUE" { "client" } else { value }));
        let up = |f: &Fixture| -> Result<()> {
            let mut command = f.command(provider);
            command.env_remove("UNSET").envs(client.clone());
            for name in NEVER_READ {
                command.env(name, "never");
            }
            let output = command
                .args([
                    "up",
                    "demo",
                    "--provider",
                    provider,
                    "--allow",
                    "raw-run-args",
                ])
                .output()?;
            succeeded(&output)
        };
        up(&f)?;
        let value = if provider == "local" {
            "client"
        } else {
            "a=b c"
        };
        let environment = read(&f, "create-env")?;
        for line in [
            format!("VALUE={value}"),
            format!("ALIAS={value}"),
            "UNSET=fallback".to_owned(),
            "EMPTY=".to_owned(),
            format!("NESTED={value}}}"),
        ] {
            assert!(environment.lines().any(|l| l == line), "{provider} {line}");
        }
        assert_creation_inputs_resolved(&f, build)?;
        assert_eq!(read(&f, "initialize")?, "init");
        assert_eq!(read(&f, "created")?, "word\n");
        assert_eq!(read(&f, "updated")?, "update");
        assert_eq!(read(&f, "parallel")?, "par");
        assert_eq!(read(&f, "started")?, "start|remote");
        if provider == "local" {
            assert_eq!(reads(&f)?, 0);
            assert_eq!(read(&f, "printenv-names")?, "");
            continue;
        }
        // Every collected name was read once, together, and no resolver
        // needed another: the collection equals what substitution requests.
        assert_eq!(reads(&f)?, 1);
        let names = read(&f, "printenv-names")?;
        let requested = names.lines().collect::<BTreeSet<_>>();
        assert_eq!(names.lines().count(), requested.len(), "{names}");
        assert_eq!(
            requested,
            PROVIDER
                .iter()
                .map(|(name, _)| *name)
                .filter(|name| if build {
                    *name != "IMAGE"
                } else {
                    !BUILD_ONLY.contains(name)
                })
                .collect::<BTreeSet<_>>()
        );
        up(&f)?;
        assert_eq!(reads(&f)?, 2);
    }
    Ok(())
}

#[test]
fn digit_leading_names_take_a_call_each_and_a_failed_read_publishes_nothing() -> Result<()> {
    let config = json!({
        "image": "alpine",
        "containerEnv": {
            "A": "${localEnv:IDENT}",
            "B": "${localEnv:1ST:one}",
            "C": "${localEnv:2ND:two}"
        }
    });
    // The direct read of 2ND fails while `fail` exists, after the batch and
    // the read of 1ST succeeded.
    let mut remote = exports(&[("IDENT", "ident")])?;
    remote.push_str(
        "case \"$6\" in *2ND*) [ ! -e \"$HOME/fail\" ] || { echo leaked >&2; exit 42; } ;; esac",
    );
    let f = fixture(&config, &remote)?;
    fs::write(f.0.join("fail"), "")?;
    let error = failure(&run(&f, "remote", &["up"])?)?;
    assert!(
        error.contains("reading variables on provider \"remote\" failed (exit status: 42)"),
        "{error}"
    );
    assert!(!error.contains("leaked"), "{error}");
    assert_eq!(reads(&f)?, 3);
    assert_eq!(read(&f, "create-env")?, "");

    fs::remove_file(f.0.join("fail"))?;
    succeeded(&run(&f, "remote", &["up"])?)?;
    // One batch for IDENT and one call for each digit-leading name; the
    // retry reads IDENT again because the failed read published nothing.
    assert_eq!(reads(&f)?, 6);
    let names = read(&f, "printenv-names")?;
    assert_eq!(
        names.lines().filter(|name| *name == "IDENT").count(),
        2,
        "{names}"
    );
    // The fake host's dash does not pass digit-leading names on, so both
    // resolve to their fallbacks.
    let environment = read(&f, "create-env")?;
    for line in ["A=ident", "B=one", "C=two"] {
        assert!(
            environment.lines().any(|l| l == line),
            "{line}: {environment}"
        );
    }
    Ok(())
}

#[test]
fn variable_reads_run_in_the_callers_process_group() -> Result<()> {
    // SSH prompts for a password or key passphrase on the controlling
    // terminal; outside the terminal's foreground group the prompt stops it.
    let config = json!({"image": "alpine", "containerEnv": {"A": "${localEnv:FIRST}"}});
    let f = fixture(
        &config,
        "case \"$6\" in *printenv*) ps -o pgid= -p $$ > \"$HOME/read-group\" ;; esac",
    )?;
    succeeded(&run(&f, "remote", &["up"])?)?;
    let group: i32 = read(&f, "read-group")?.trim().parse()?;
    assert_eq!(group, rustix::process::getpgrp().as_raw_nonzero().get());
    Ok(())
}

#[test]
fn a_configuration_without_provider_variables_reads_none() -> Result<()> {
    let f = fixture(
        &json!({"image": "alpine", "containerEnv": {"A": "literal"}}),
        "",
    )?;
    succeeded(&run(&f, "remote", &["up"])?)?;
    assert_eq!(reads(&f)?, 0);
    Ok(())
}

#[test]
fn a_name_added_before_the_session_reload_is_read_once_and_never_as_unset() -> Result<()> {
    let hook = json!(["/bin/sh", "-c", "cp late.json project/.devcontainer.json"]);
    let first = json!({
        "image": "alpine",
        "containerEnv": {"A": "${localEnv:FIRST}"},
        "remoteEnv": {"B": "${localEnv:FIRST}"},
        "postCreateCommand": hook
    });
    let f = fixture(&first, &exports(&[("FIRST", "first"), ("LATE", "late")])?)?;
    let mut late = first;
    late.as_object_mut()
        .context("configuration object")?
        .insert(
            "remoteEnv".into(),
            json!({"B": "${localEnv:FIRST}", "LATE": "${localEnv:LATE}"}),
        );
    fs::write(f.0.join("late.json"), serde_json::to_vec(&late)?)?;
    succeeded(&run(&f, "remote", &["ssh", "--start"])?)?;
    assert_eq!(read(&f, "printenv-names")?, "FIRST\nLATE\n");
    assert_eq!(reads(&f)?, 2);
    let session = read(&f, "exec-args")?;
    assert!(session.contains("LATE=late\n"), "{session}");
    assert!(session.contains("B=first\n"), "{session}");
    Ok(())
}

#[test]
fn ssh_start_against_a_running_container_reads_variables_once() -> Result<()> {
    let config = json!({
        "image": "alpine",
        "containerEnv": {"A": "${localEnv:FIRST}"},
        "remoteEnv": {"B": "${localEnv:FIRST}"}
    });
    let f = fixture(&config, &exports(&[("FIRST", "first")])?)?;
    succeeded(&run(&f, "remote", &["up"])?)?;
    assert_eq!(reads(&f)?, 1);
    fs::remove_file(f.0.join("environment-reads"))?;
    succeeded(&run(&f, "remote", &["ssh", "--start"])?)?;
    assert_eq!(reads(&f)?, 1);
    let session = read(&f, "exec-args")?;
    assert!(session.contains("B=first\n"), "{session}");
    Ok(())
}

#[test]
fn a_provider_edited_after_startup_never_passes_its_old_values_to_the_session() -> Result<()> {
    // The last startup hook repoints the provider at another host before the
    // session reloads the configuration.
    let edit = "sed -i.bak 's/host: my-alias/host: other-alias/' sshpod/config.yaml";
    let config = json!({
        "image": "alpine",
        "remoteEnv": {"B": "${localEnv:VALUE}"},
        "postStartCommand": ["/bin/sh", "-c", edit]
    });
    let f = fixture(
        &config,
        "if [ \"$5\" = other-alias ]; then VALUE=second; else VALUE=first; fi; export VALUE",
    )?;
    patch(
        &f,
        "ssh",
        "[ \"$5\" = \"my-alias\" ]",
        "{ [ \"$5\" = my-alias ] || [ \"$5\" = other-alias ]; }",
    )?;
    succeeded(&run(&f, "remote", &["ssh", "--start"])?)?;
    let settings = read(&f, "sshpod/config.yaml")?;
    assert!(settings.contains("host: other-alias"), "{settings}");
    assert_eq!(reads(&f)?, 2);
    let session = read(&f, "exec-args")?;
    assert!(session.contains("B=second\n"), "{session}");
    assert!(!session.contains("first"), "{session}");
    Ok(())
}

#[test]
fn ssh_features_fail_closed_on_provider_values_holding_expressions() -> Result<()> {
    let feature = "ghcr.io/devcontainers/features/common-utils:2";
    for (config, message) in [
        (
            json!({"image": "alpine", "features": {feature: {"value": "${localEnv:HELD}"}}}),
            "Feature option expands to another variable expression",
        ),
        (
            json!({"image": "alpine", "remoteUser": "${localEnv:HELD}", "features": {feature: {}}}),
            "invalid user for Feature installation",
        ),
    ] {
        for provider in ["local", "remote"] {
            let f = fixture(&config, "")?;
            let output = f
                .command(provider)
                .env("HELD", "${localEnv:OTHER}")
                .env("OTHER", "expanded")
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let error = failure(&output)?;
            if provider == "local" {
                // The local provider keeps expanding the second pass.
                assert!(!error.contains(message), "{error}");
                continue;
            }
            assert!(error.contains(message), "{error}");
            assert_eq!(read(&f, "printenv-names")?, "HELD\n");
            assert_eq!(reads(&f)?, 1);
        }
    }
    Ok(())
}

#[test]
fn transport_failures_never_become_unset_values() -> Result<()> {
    let config = json!({"image": "alpine", "containerEnv": {"A": "${localEnv:SECRET_NAME}"}});
    // More than the 1 MiB aggregate output cap.
    let flood = "yes leaked-payload | head -c 1200000";
    for (case, message, unreachable) in [
        (
            "printf 'SECRET_NAME\\0leaked-value\\n'; echo leaked-stderr >&2; exit 255".to_owned(),
            "provider \"remote\" is unreachable: reading provider variables failed (exit status: 255)",
            true,
        ),
        (
            "printf 'leaked-banner\\n'".to_owned(),
            "expected the record for \"SECRET_NAME\"",
            false,
        ),
        (
            format!("{flood}; exit 255"),
            "provider \"remote\" is unreachable",
            true,
        ),
        (
            format!("{flood}; exit 0"),
            "reading provider variables (limit 1 MiB in total) on provider \"remote\" returned too much output",
            false,
        ),
    ] {
        let f = fixture(
            &config,
            &format!("case \"$6\" in *printenv*) {case} ;; esac"),
        )?;
        let error = failure(&run(&f, "remote", &["up"])?)?;
        assert!(error.contains(message), "{error}");
        assert_eq!(error.contains("is unreachable"), unreachable, "{error}");
        assert!(!error.contains("leaked"), "{error}");
        assert_eq!(read(&f, "create-env")?, "");
    }
    for (printenv, message) in [
        (
            "exit 127",
            "printenv is not available on provider \"remote\"",
        ),
        (
            "echo leaked-stderr >&2; exit 42",
            "reading variables on provider \"remote\" failed (exit status: 3); its output is withheld",
        ),
    ] {
        let f = fixture(&config, "")?;
        script(&f.0.join("printenv"), &format!("#!/bin/sh\n{printenv}\n"))?;
        let output = run(&f, "remote", &["up"])?;
        let error = failure(&output)?;
        assert!(error.contains(message), "{error}");
        assert!(!error.contains("is unreachable"), "{error}");
        assert!(!error.contains("leaked"), "{error}");
        assert!(!String::from_utf8(output.stdout)?.contains("leaked"));
    }
    Ok(())
}

#[test]
fn check_notes_provider_variables_only_when_resolution_reads_them() -> Result<()> {
    for (config, noted) in [
        (
            json!({"image": "alpine", "containerEnv": {"A": "${env:A}"}}),
            true,
        ),
        (
            json!({"image": "alpine", "x-extension": "${localEnv:A}"}),
            false,
        ),
        (
            json!({"image": "alpine", "runArgs": ["--userns", "${localEnv:NS}"]}),
            true,
        ),
    ] {
        let f = fixture(&config, "")?;
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(["check", "--config", ".devcontainer.json"])
            .output()?;
        succeeded(&output)?;
        let report = String::from_utf8(output.stdout)?;
        assert_eq!(
            report.contains(
                "Note: ${localEnv:NAME} and ${env:NAME} read the selected provider's environment"
            ),
            noted,
            "{report}"
        );
        assert_eq!(read(&f, "printenv-names")?, "");
    }
    Ok(())
}

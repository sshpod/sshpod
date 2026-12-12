use super::{Executor, Prompts, shell_quote};
use crate::provider::Provider;

#[test]
fn payload_commands_refuse_ssh_prompts_only_without_a_terminal() {
    let provider = Provider::Ssh {
        host: "sandbox".to_owned(),
        podman: "podman".to_owned(),
        ssh_args: vec!["-o".to_owned(), "BatchMode=no".to_owned()],
    };
    let args = ["exec".to_owned()];
    let executor = Executor::new("sandbox", &provider);
    let spec = |executor: &Executor, terminal: bool| {
        executor
            .transport(
                "podman",
                &args,
                None,
                false,
                Prompts::for_payload(|| terminal),
            )
            .args
    };
    assert_eq!(
        spec(&executor, true),
        [
            "-o",
            "BatchMode=no",
            "-oConnectTimeout=10",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
            "-T",
            "--",
            "sandbox",
            "podman exec"
        ]
    );
    assert_eq!(
        spec(&executor, false),
        [
            "-o",
            "BatchMode=yes",
            "-o",
            "BatchMode=no",
            "-oConnectTimeout=10",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
            "-T",
            "--",
            "sandbox",
            "podman exec"
        ]
    );
    let noninteractive = executor.noninteractive();
    let options = spec(&noninteractive, false);
    assert_eq!(
        options.iter().filter(|arg| *arg == "BatchMode=yes").count(),
        1
    );
    let local = Executor::new(
        "local",
        &Provider::Local {
            podman: "podman".into(),
        },
    );
    assert_eq!(spec(&local, false), ["exec"]);
}

#[test]
fn constructs_local_command() {
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "podman".into(),
        },
    );
    let spec = executor.command_spec("podman", &["--version".to_owned()]);
    assert_eq!(spec.program, "podman");
    assert_eq!(spec.args, ["--version"]);
}

#[test]
fn constructs_quoted_ssh_command() {
    let executor = Executor::new(
        "sandbox",
        &Provider::Ssh {
            host: "sandbox".to_owned(),
            podman: "podman".to_owned(),
            ssh_args: Vec::new(),
        },
    );
    let spec = executor.command_spec(
        "podman",
        &["create".to_owned(), "name with space".to_owned()],
    );
    assert_eq!(spec.program, "ssh");
    assert_eq!(
        spec.args,
        [
            "-oConnectTimeout=10",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
            "-T",
            "--",
            "sandbox",
            "podman create 'name with space'"
        ]
    );
    assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
}

#[test]
fn concurrent_private_commands_never_inherit_each_others_file() -> anyhow::Result<()> {
    use std::{
        fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command, sync::Barrier, thread,
    };

    use anyhow::{Context, anyhow, ensure};

    use crate::provider::PrivateFile;

    const ROUNDS: usize = 20;
    let output = Command::new("mktemp").arg("-d").output()?;
    ensure!(output.status.success(), "mktemp failed");
    let root = PathBuf::from(String::from_utf8(output.stdout)?.trim());
    let podman = root.join("podman");
    fs::write(
        &podman,
        r#"#!/bin/sh
[ "$1" = --env-file ] || exit 1
# Record every other inherited regular file, then a NUL and this command's
# own file, without stopping early: on failure the test prints the record.
# Descriptors are probed by number because /dev/fd listings are not
# portable, and only regular files are read: an inherited pipe, such as a
# CI runner's, would block `cat` forever.
exec > "$3" 2>&1
fd=3
while [ "$fd" -le 255 ]; do
    path=/dev/fd/$fd
    if [ "$path" != "$2" ] && [ -f "$path" ]; then
        printf 'open %s\n' "$path"
        cat < "$path" || printf 'unreadable %s\n' "$path"
    fi
    fd=$((fd + 1))
done
printf '\000'
cat "$2" || printf 'own file %s unreadable\n' "$2"
"#,
    )?;
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o755))?;
    let program = podman.to_str().context("fixture path is not UTF-8")?;
    let directory = root.to_str().context("fixture path is not UTF-8")?;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: podman.clone(),
        },
    );
    // Start both invocations together in every round, so one thread's
    // spawn overlaps the other's handling of its private descriptor.
    let barrier = Barrier::new(2);
    let outcomes = thread::scope(|scope| {
        let workers = [0, 1].map(|id| {
            let (executor, barrier) = (&executor, &barrier);
            scope.spawn(move || {
                let contents = format!("K=sentinel-{id}\n");
                let mut outcome = Ok(());
                for round in 0..ROUNDS {
                    barrier.wait();
                    let result = executor.run_logged_private(
                        program,
                        &[format!("{directory}/record-{id}-{round}")],
                        PrivateFile {
                            option: "--env-file",
                            at: 0,
                            contents: contents.as_bytes(),
                        },
                    );
                    // Keep meeting the other thread so it never waits forever.
                    outcome = outcome.and(result);
                }
                outcome
            })
        });
        workers.map(|worker| worker.join().map_err(|_| anyhow!("worker panicked")))
    });
    let mut records = Vec::with_capacity(2 * ROUNDS);
    for id in 0..2 {
        for round in 0..ROUNDS {
            records.push((
                id,
                fs::read_to_string(root.join(format!("record-{id}-{round}"))),
            ));
        }
    }
    fs::remove_dir_all(&root)?;
    for outcome in outcomes {
        outcome??;
    }
    for (id, record) in records {
        let record = record?;
        let (_, own) = record
            .rsplit_once('\0')
            .with_context(|| format!("missing --env-file record: {record}"))?;
        assert!(own.contains(&format!("sentinel-{id}")), "{record}");
        assert!(
            !record.contains(&format!("sentinel-{}", 1 - id)),
            "{record}"
        );
    }
    Ok(())
}

#[test]
fn timed_capture_discards_stderr_and_private_capture_budgets_it_separately() -> anyhow::Result<()> {
    use crate::provider::probe::ProbeOutput;
    use std::time::Duration;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "podman".into(),
        },
    );
    // Existing callers keep sending stderr to /dev/null.
    let discarded = executor.timed_capture_in(
        None,
        "sh",
        &[
            "-c".into(),
            "test /dev/stderr -ef /dev/null && printf ok".into(),
        ],
        16,
        Duration::from_secs(5),
        "discarding probe",
    )?;
    assert!(
        matches!(discarded, ProbeOutput::Completed(status, ref bytes, _) if status.success() && bytes == b"ok")
    );
    // Harmless stderr far beyond the stdout limit does not end the capture.
    let budgeted = executor.timed_private_capture(
        "sh",
        &[
            "-c".into(),
            "head -c 65536 /dev/zero | tr '\\0' w >&2; printf ok".into(),
        ],
        16,
        Duration::from_secs(5),
        "private probe",
    )?;
    assert!(
        matches!(budgeted, ProbeOutput::Completed(status, ref bytes, ref kept) if status.success() && bytes == b"ok" && kept.is_empty())
    );
    Ok(())
}

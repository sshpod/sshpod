//! How each provider discovers and reads the selected configuration, and
//! which read failures stay errors instead of permitting recovery.

use crate::Patch as _;
use std::fs;

use anyhow::Result;

use super::{
    Labels, NOTICE, VALID, assert_unrecovered, clean_stderr, count, fixture, run, save_selection,
    ssh_prelude,
};

/// The largest configuration either provider reads.
const LIMIT: usize = 1024 * 1024;

fn exec_recover(f: &super::Fixture, target: &str) -> Result<std::process::Output> {
    run(
        f,
        target,
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )
}

/// A `cd` that fails with status 1, as `test` reports an absent file, on the
/// first discovery probe only: the probe must fail, not skip that path and
/// let a later probe select another configuration.
#[test]
fn a_failed_cd_during_discovery_is_fatal() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    ssh_prelude(
        &f,
        r#"case "$6" in *sshpod-discovery*'test -f'*)
    if [ ! -e "$HOME/cd-failed" ]; then
        : > "$HOME/cd-failed"
        printf 'SENTINEL\033[31m' >&2
        mv "$HOME/project" "$HOME/project-moved"
    fi;;
esac"#,
    )?;
    let output = exec_recover(&f, "remote")?;
    assert!(f.0.join("cd-failed").exists());
    assert_unrecovered(
        &f,
        &output,
        "failed to inspect devcontainer config on provider \"remote\" (exit status: 2)",
        "failed cd",
    )
}

/// Both providers refuse a folder name that is not UTF-8 before selecting
/// among names, so it cannot be confused with one holding U+FFFD.
#[test]
#[cfg(target_os = "linux")] // APFS rejects non-UTF-8 file names before sshpod can inspect them.
fn discovery_rejects_folder_names_that_are_not_utf8() -> Result<()> {
    use std::os::unix::ffi::OsStrExt;

    for (target, saved) in [
        ("local", false),
        ("remote", false),
        ("local", true),
        ("remote", true),
    ] {
        let f = fixture(VALID.as_bytes())?;
        if saved {
            save_selection(&f, ".devcontainer/�/devcontainer.json")?;
        }
        fs::remove_file(f.0.join("project/.devcontainer.json"))?;
        for name in [b"\xff".as_slice(), "\u{fffd}".as_bytes()] {
            let directory =
                f.0.join("project/.devcontainer")
                    .join(std::ffi::OsStr::from_bytes(name));
            fs::create_dir_all(&directory)?;
            fs::write(directory.join("devcontainer.json"), VALID)?;
        }
        for args in [["--recover", "--", "true"].as_slice(), &["--", "true"]] {
            let output = run(&f, target, &Labels::default(), "exec", args)?;
            assert_unrecovered(
                &f,
                &output,
                "configuration folder name is not valid UTF-8",
                &format!("{target} {args:?}"),
            )?;
        }
    }
    Ok(())
}

/// A provider that streams past the budget and never closes the stream is
/// stopped at the budget, long before the read deadline. Only stdout counts:
/// a flood on stderr is discarded.
#[test]
fn remote_reads_stop_at_the_budget() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    super::script(
        &f.0.join("stream.py"),
        r#"import os
from pathlib import Path
count = Path(os.environ["HOME"]) / "bytes-produced"
total = 0
while True:
    total += 4096
    with count.open("a") as record:
        record.write(str(total) + "\n")
    os.write(1, b"x" * 4096)
"#,
    )?;
    ssh_prelude(
        &f,
        r#"case "$6" in *sshpod-config*) exec python3 "$HOME/stream.py";; esac"#,
    )?;
    let output = exec_recover(&f, "remote")?;
    let produced: usize = fs::read_to_string(f.0.join("bytes-produced"))?
        .lines()
        .last()
        .ok_or_else(|| anyhow::anyhow!("missing byte count"))?
        .parse()?;
    assert!(
        (LIMIT + 1..=LIMIT + 256 * 1024).contains(&produced),
        "{produced}"
    );
    assert_unrecovered(
        &f,
        &output,
        "the Dev Container configuration \".devcontainer.json\" exceeds the 1 MiB limit",
        "endless stream",
    )?;

    let f = fixture(VALID.as_bytes())?;
    ssh_prelude(
        &f,
        r#"case "$6" in *sshpod-config*) head -c 2000000 /dev/zero >&2;; esac"#,
    )?;
    let output = exec_recover(&f, "remote")?;
    let stderr = clean_stderr(&output)?;
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains(NOTICE), "{stderr}");
    assert_eq!(count(&f, "sessions")?, 1);
    Ok(())
}

/// A read that fails after the file was found, with partial malformed stdout
/// and hostile stderr, names the operation, the escaped path, the provider,
/// and the status, never what the provider printed.
#[test]
fn failed_remote_reads_withhold_provider_output() -> Result<()> {
    for saved in [false, true] {
        for (code, expected) in [
            (
                1,
                "failed on provider \"remote\" (exit status: 1)".to_owned(),
            ),
            (
                3,
                "failed on provider \"remote\" (exit status: 3)".to_owned(),
            ),
            (
                255,
                "provider \"remote\" is unreachable: reading Dev Container configuration"
                    .to_owned(),
            ),
        ] {
            let f = fixture(VALID.as_bytes())?;
            if saved {
                save_selection(&f, ".devcontainer.json")?;
            }
            ssh_prelude(
                &f,
                &format!(
                    r#"case "$6" in *sshpod-config*) printf '{{"image": SENTINEL'; printf 'SENTINEL\033[31m' >&2; exit {code};; esac"#
                ),
            )?;
            let output = exec_recover(&f, "remote")?;
            let case = format!("exit {code}, saved selection: {saved}");
            let path = format!(
                "{:?}",
                f.0.join("project/.devcontainer.json").display().to_string()
            );
            assert_unrecovered(&f, &output, &expected, &case)?;
            let stderr = clean_stderr(&output)?;
            assert!(
                stderr.contains(&format!("reading Dev Container configuration {path}")),
                "{case}: {stderr}"
            );
            assert!(
                stderr.contains(&format!("exit status: {code}")),
                "{case}: {stderr}"
            );
            assert_eq!(count(&f, "probes")?, 0, "{case}");
        }
    }
    Ok(())
}

#[test]
fn parse_notices_locate_a_syntax_error_by_line_and_column() -> Result<()> {
    let config = "{\n  \"image\": \"alpine\",\n  \"remoteEnv\": {\"A\" \"SENTINEL\"}\n}";
    for target in ["local", "remote"] {
        let f = fixture(config.as_bytes())?;
        let output = exec_recover(&f, target)?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "{NOTICE} \".devcontainer.json\" could not be parsed at line 3, column 21;"
            )),
            "{target}: {stderr}"
        );
        assert_eq!(count(&f, "sessions")?, 1, "{target}");
        let log = fs::read_to_string(f.0.join(format!("sshpod/logs/demo/{target}.log")))?;
        assert!(!log.contains("SENTINEL"), "{log}");
    }
    Ok(())
}

/// Both providers parse a file of exactly [`LIMIT`] bytes and refuse one
/// byte more before parsing, valid or not, so it never permits recovery.
#[test]
fn both_providers_apply_one_size_limit() -> Result<()> {
    let padded = |config: &str, len: usize| -> Vec<u8> {
        let (body, close) = config.split_at(config.len() - 1);
        let mut bytes = body.as_bytes().to_vec();
        bytes.resize(len - close.len(), b' ');
        bytes.extend_from_slice(close.as_bytes());
        bytes
    };
    let malformed = VALID.patch(r#""image":"#, r#""image" "#);
    for target in ["local", "remote"] {
        for (config, len) in [
            (VALID, LIMIT),
            (malformed.as_str(), LIMIT),
            (VALID, LIMIT + 1),
            (malformed.as_str(), LIMIT + 1),
        ] {
            let bytes = padded(config, len);
            assert_eq!(bytes.len(), len);
            let f = fixture(&bytes)?;
            let output = exec_recover(&f, target)?;
            let case = format!("{target}, {len} bytes, valid: {}", config == VALID);
            if len > LIMIT {
                assert_unrecovered(&f, &output, "exceeds the 1 MiB limit", &case)?;
                continue;
            }
            let stderr = clean_stderr(&output)?;
            assert!(output.status.success(), "{case}: {stderr}");
            assert_eq!(stderr.contains(NOTICE), config != VALID, "{case}: {stderr}");
            assert_eq!(count(&f, "sessions")?, 1, "{case}");
        }
    }
    Ok(())
}

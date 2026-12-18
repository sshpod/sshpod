//! Rebuild rollback and committed recovery with `overrideCommand: false`.
//! Container fates name the fixture points in `podman-rebuild.sh`.

use crate::Patch as _;
use std::{fs, path::PathBuf};

use anyhow::Result;
use serde_json::json;

use super::{
    REBUILD,
    bounds::{SHORT, bounded},
    configure, failure, fixture, lines, pending_hook, run, success,
};
use crate::{Fixture, hashed_demo_name, script};

const IMAGE: &str = r#"{"image":"alpine","overrideCommand":false}"#;

fn id(sequence: u32) -> String {
    format!("{sequence:064x}")
}

fn container(f: &Fixture, sequence: u32) -> PathBuf {
    f.0.join("containers").join(id(sequence))
}

fn settings(f: &Fixture) -> Result<String> {
    Ok(fs::read_to_string(f.0.join("sshpod/config.yaml"))?)
}

fn starts(f: &Fixture, sequence: u32) -> Result<usize> {
    lines(&container(f, sequence).join("starts"))
}

fn state(f: &Fixture, sequence: u32) -> Result<String> {
    Ok(fs::read_to_string(container(f, sequence).join("state"))?)
}

fn fate(f: &Fixture, sequence: u32, fate: &str) -> Result<()> {
    Ok(fs::write(
        container(f, sequence).join("fate"),
        format!("{fate}\n"),
    )?)
}

/// A workspace whose original container 1 runs with the override shell,
/// configured for an `overrideCommand: false` rebuild.
fn rebuilding(provider: &str) -> Result<Fixture> {
    let f = fixture(REBUILD, &json!({"image":"alpine"}))?;
    success(&run(&f, provider, "up", &[])?)?;
    configure(&f, &serde_json::from_str(IMAGE)?)?;
    Ok(f)
}

#[test]
fn a_directory_sync_failure_at_promotion_keeps_the_committed_replacement() -> Result<()> {
    if rustix::process::getuid().is_root() {
        return Ok(());
    }
    let f = rebuilding("local")?;
    // Allow the rename but deny opening the directory for sync between
    // promotion and backup removal. Record which container gets removed.
    let podman = REBUILD
        .patch(
            "befall \"$container\" renamed",
            r#"if [ -s "$container/token" ]; then chmod 300 "$HOME/sshpod"; fi"#,
        )
        .patch(
            "rm -r -- \"$container\"",
            r#"chmod 700 "$HOME/sshpod"
        cp "$HOME/sshpod/config.yaml" promoted
        echo "$3" >> removed
        rm -r -- "$container""#,
        );
    script(&f.0.join("custom podman"), &podman)?;
    let output = run(&f, "local", "rebuild", &[])?;
    success(&output)?;
    let warning = String::from_utf8(output.stderr)?;
    assert!(
        warning.contains("could not sync its directory"),
        "{warning}"
    );
    assert!(fs::read_to_string(f.0.join("promoted"))?.contains("committed: true"));
    assert_eq!(
        fs::read_to_string(f.0.join("removed"))?,
        format!("{}\n", id(1))
    );
    assert_eq!(state(&f, 2)?, "running\n");
    assert_eq!(
        fs::read_to_string(container(&f, 2).join("name"))?.trim(),
        hashed_demo_name("local")
    );
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn rebuild_rolls_back_a_candidate_that_dies_before_commit() -> Result<()> {
    for provider in ["local", "remote"] {
        for (point, hooks) in [("start", "hook\n"), ("renamed", "hook\nhook\n")] {
            let f = fixture(
                REBUILD,
                &json!({"image":"alpine","postCreateCommand":"echo hook >> hooks"}),
            )?;
            success(&run(&f, provider, "up", &[])?)?;
            configure(
                &f,
                &json!({"image":"alpine","overrideCommand":false,"postCreateCommand":"echo hook >> hooks"}),
            )?;
            let error = failure(&run(
                &f,
                provider,
                "rebuild",
                &[("CANDIDATE_FATE", &format!("{point} 7"))],
            )?)?;
            assert!(error.contains("exit code 7"), "{error}");
            assert!(error.contains("set overrideCommand to true"), "{error}");
            assert!(
                error.contains(
                    "restored original workspace container; the failed replacement's logs are not retained because the rollback removed it"
                ),
                "{error}"
            );
            let original = container(&f, 1);
            assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
            assert_eq!(
                fs::read_to_string(original.join("name"))?.trim(),
                hashed_demo_name(provider)
            );
            assert_eq!(starts(&f, 1)?, 2);
            assert!(!container(&f, 2).exists());
            assert!(!settings(&f)?.contains("rebuild:"));
            assert_eq!(fs::read_to_string(f.0.join("hooks"))?, hooks);
        }
    }
    Ok(())
}

#[test]
fn rebuild_reports_an_original_that_does_not_keep_running_after_rollback() -> Result<()> {
    let f = rebuilding("local")?;
    fate(&f, 1, "start 9")?;
    let error = failure(&run(
        &f,
        "local",
        "rebuild",
        &[("CANDIDATE_FATE", "start 7")],
    )?)?;
    assert!(error.contains("exit code 7"), "{error}");
    assert!(
        error.contains("restored the original workspace container, but it is not running"),
        "{error}"
    );
    assert!(error.contains("exit code 9"), "{error}");
    assert!(error.contains("sshpod up demo --provider local"), "{error}");
    assert!(!settings(&f)?.contains("rebuild:"));
    assert_eq!(pending_hook(&f)?.as_deref(), Some("postStart"));
    assert!(!container(&f, 2).exists());
    Ok(())
}

#[test]
fn rollback_verifies_an_original_that_was_already_running() -> Result<()> {
    // The original was never stopped, but exits while the candidate is
    // removed; the snapshot taken before cleanup still said running.
    let f = rebuilding("local")?;
    fs::write(f.0.join("fail-stop"), "")?;
    fate(&f, 1, "rm 9")?;
    let error = failure(&run(&f, "local", "rebuild", &[])?)?;
    assert!(
        error.contains("restored the original workspace container, but it is not running"),
        "{error}"
    );
    assert!(error.contains("exit code 9"), "{error}");
    assert!(
        !error.contains("restored original workspace container"),
        "{error}"
    );
    assert!(!container(&f, 2).exists());
    assert_eq!(starts(&f, 1)?, 1);
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn rollback_confirms_an_already_running_original_across_two_samples() -> Result<()> {
    // The stop fails, so the original keeps running; the rollback's ownership
    // inspection is the first sample and the probe that follows the second.
    for (point, expected, stopped) in [
        ("probe 9", "exit code 9", true),
        ("probe restart", "was restarted during startup", false),
    ] {
        let f = rebuilding("local")?;
        fs::write(f.0.join("fail-stop"), "")?;
        fate(&f, 1, point)?;
        let error = failure(&run(&f, "local", "rebuild", &[])?)?;
        assert!(error.contains(expected), "{error}");
        assert_eq!(error.contains("not running"), stopped, "{error}");
        assert_eq!(
            error.contains("a different instance of it is running"),
            !stopped,
            "{error}"
        );
        // The failed configuration switched overrideCommand to false, which
        // the original's creation settings do not match.
        assert!(
            error.contains(
                "restore the original creation settings in the Dev Container configuration, then run sshpod up demo --provider local"
            ),
            "{error}"
        );
        assert!(
            !error.contains("restored original workspace container"),
            "{error}"
        );
        assert_eq!(lines(&container(&f, 1).join("probes"))?, 1);
        assert_eq!(starts(&f, 1)?, 1);
        assert!(!container(&f, 2).exists());
        assert!(!settings(&f)?.contains("rebuild:"));
    }
    Ok(())
}

/// Plant an interrupted rebuild that never recorded a replacement.
fn plant_journal(f: &Fixture) -> Result<()> {
    let journal = settings(f)?.replacen(
        "      remote:\n",
        &format!(
            "        rebuild:\n          token: '0123456789abcdef0123456789abcdef'\n          original: '{}'\n          wasRunning: true\n          committed: false\n          containerName: '{}'\n      remote:\n",
            id(1),
            hashed_demo_name("local")
        ),
        1,
    );
    Ok(fs::write(f.0.join("sshpod/config.yaml"), journal)?)
}

#[test]
fn recovery_never_reports_a_renamed_original_as_restored() -> Result<()> {
    let f = fixture(REBUILD, &json!({"image":"alpine"}))?;
    success(&run(&f, "local", "up", &[])?)?;
    fs::write(container(&f, 1).join("name"), "renamed-away\n")?;
    plant_journal(&f)?;
    let error = failure(&run(&f, "local", "rebuild", &[])?)?;
    assert!(
        error.contains(&format!(
            "the original container {} no longer holds the workspace name {}",
            id(1),
            hashed_demo_name("local")
        )),
        "{error}"
    );
    assert!(error.contains("so it was not restored"), "{error}");
    assert!(!error.contains("restored the original"), "{error}");
    assert_eq!(starts(&f, 1)?, 1);
    assert_eq!(state(&f, 1)?, "running\n");
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn a_candidate_removal_with_an_unknown_outcome_names_no_logs_command() -> Result<()> {
    // SSH drops right after Podman removed the failed candidate.
    let f = rebuilding("remote")?;
    fate(&f, 1, "rm disconnect")?;
    let error = failure(&run(
        &f,
        "remote",
        "rebuild",
        &[("CANDIDATE_FATE", "start 7")],
    )?)?;
    assert!(error.contains("rollback also failed"), "{error}");
    assert!(
        error.contains("the failed replacement's logs are not retained"),
        "{error}"
    );
    assert!(!error.contains("logs --tail"), "{error}");
    assert!(!error.contains("was not removed"), "{error}");
    assert!(!container(&f, 2).exists());
    Ok(())
}

#[test]
fn recovery_without_a_replacement_verifies_the_original() -> Result<()> {
    let f = fixture(REBUILD, &json!({"image":"alpine"}))?;
    success(&run(&f, "local", "up", &[])?)?;
    fs::write(container(&f, 1).join("state"), "exited\n")?;
    plant_journal(&f)?;
    let error = failure(&run(&f, "local", "rebuild", &[])?)?;
    assert!(
        error.contains(
            "restored the original container after an interrupted rebuild, but it is not running"
        ),
        "{error}"
    );
    // Recovery reports the stopped original and never starts it itself.
    assert_eq!(starts(&f, 1)?, 1);
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn an_unreadable_restored_original_is_unknown_not_stopped() -> Result<()> {
    let f = rebuilding("remote")?;
    fate(&f, 1, "probe disconnect")?;
    let error = failure(&run(
        &f,
        "remote",
        "rebuild",
        &[("CANDIDATE_FATE", "start 7")],
    )?)?;
    assert!(
        error.contains("restored the original workspace container, but its state is unknown"),
        "{error}"
    );
    assert!(
        error.contains("run sshpod up demo --provider remote to check it"),
        "{error}"
    );
    assert!(!error.contains("not running"), "{error}");
    // Started once by up and once by rollback, never again after the probe.
    assert_eq!(starts(&f, 1)?, 2);
    assert_eq!(pending_hook(&f)?.as_deref(), Some("postStart"));
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn a_candidate_left_by_a_failed_rollback_keeps_its_logs() -> Result<()> {
    let f = rebuilding("local")?;
    fs::write(f.0.join("fail-rm"), "")?;
    let error = failure(&run(
        &f,
        "local",
        "rebuild",
        &[("CANDIDATE_FATE", "start 7")],
    )?)?;
    let candidate = id(2);
    assert!(error.contains("rollback also failed"), "{error}");
    assert!(
        error.contains(&format!(
            "the failed replacement {candidate} was not removed; show its output with `'{}/custom podman' logs --tail 20 {candidate}` as the same user",
            f.0.display()
        )),
        "{error}"
    );
    assert!(!error.contains("not retained"), "{error}");
    assert!(container(&f, 2).exists());
    Ok(())
}

/// A committed `overrideCommand: false` rebuild whose backup removal failed,
/// run through a Podman executable whose path needs quoting.
fn committed(provider: &str) -> Result<Fixture> {
    let f = fixture(REBUILD, &json!({"image":"alpine"}))?;
    script(&f.0.join("it's podman"), REBUILD)?;
    fs::write(
        f.0.join("sshpod/config.yaml"),
        settings(&f)?.patch("custom podman", "it''s podman"),
    )?;
    success(&run(&f, provider, "up", &[])?)?;
    configure(&f, &serde_json::from_str(IMAGE)?)?;
    fs::write(f.0.join("fail-rm"), "")?;
    let error = failure(&run(&f, provider, "rebuild", &[])?)?;
    assert!(error.contains("replacement committed"), "{error}");
    fs::remove_file(f.0.join("fail-rm"))?;
    let journal = settings(&f)?;
    assert!(journal.contains("committed: true"), "{journal}");
    assert!(journal.contains("imageCommand: true"), "{journal}");
    Ok(f)
}

#[test]
fn committed_recovery_confirms_the_replacement_before_removing_the_original() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = committed(provider)?;
        let preserved = |error: &str| -> Result<()> {
            assert!(
                error.contains(&format!("preserved as sshpod-previous-{}", id(1))),
                "{error}"
            );
            assert!(container(&f, 1).exists());
            assert!(settings(&f)?.contains("committed: true"));
            Ok(())
        };
        let started = container(&f, 2).join("started-at");
        let marker = fs::read_to_string(&started)?;
        fs::write(&started, "garbage\n")?;
        let error = failure(&run(&f, provider, "rebuild", &[])?)?;
        assert!(error.contains("invalid state"), "{error}");
        preserved(&error)?;
        fs::write(&started, marker)?;

        fate(&f, 2, "probe restart")?;
        let error = failure(&run(&f, provider, "rebuild", &[])?)?;
        assert!(error.contains("was restarted during startup"), "{error}");
        preserved(&error)?;

        fate(&f, 2, "backup 7")?;
        let error = failure(&run(&f, provider, "rebuild", &[])?)?;
        assert!(error.contains("exit code 7"), "{error}");
        assert!(
            error.contains(&format!(
                "make sure the replacement runs, for example with `'{}/it'\"'\"'s podman' start {}`, then run sshpod rebuild demo --provider {provider} again to finish cleanup",
                f.0.display(),
                id(2)
            )),
            "{error}"
        );
        preserved(&error)?;

        // A crash after the backup was removed leaves only the journal; an
        // exited replacement must not lock the workspace out.
        fs::remove_dir_all(container(&f, 1))?;
        let recovered = success(&run(&f, provider, "rebuild", &[])?)?;
        assert!(recovered.contains("finished cleanup"), "{recovered}");
        assert!(!settings(&f)?.contains("rebuild:"));
        success(&run(&f, provider, "up", &[])?)?;
        assert_eq!(
            fs::read_to_string(container(&f, 2).join("state"))?,
            "running\n"
        );
    }
    Ok(())
}

#[test]
fn committed_recovery_of_an_override_replacement_needs_no_running_check() -> Result<()> {
    let f = fixture(REBUILD, &json!({"image":"alpine"}))?;
    success(&run(&f, "local", "up", &[])?)?;
    fs::write(f.0.join("fail-rm"), "")?;
    failure(&run(&f, "local", "rebuild", &[])?)?;
    fs::remove_file(f.0.join("fail-rm"))?;
    assert!(!settings(&f)?.contains("imageCommand"));
    // As after a reboot: the replacement exited, which its shell never does
    // on its own.
    fs::write(container(&f, 2).join("state"), "exited\n")?;
    let recovered = success(&run(&f, "local", "rebuild", &[])?)?;
    assert!(recovered.contains("finished cleanup"), "{recovered}");
    assert!(!container(&f, 1).exists());
    assert!(!container(&f, 2).join("probes").exists());
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

/// The original is preserved and the committed journal kept for a retry.
fn assert_preserved(f: &Fixture) -> Result<()> {
    assert_eq!(
        fs::read_to_string(container(f, 1).join("name"))?.trim(),
        format!("sshpod-previous-{}", id(1))
    );
    assert!(settings(f)?.contains("committed: true"));
    Ok(())
}

#[test]
fn committed_recovery_with_both_containers_gone_clears_the_journal() -> Result<()> {
    let f = committed("local")?;
    fs::remove_dir_all(container(&f, 1))?;
    fs::remove_dir_all(container(&f, 2))?;
    let recovered = success(&run(&f, "local", "rebuild", &[])?)?;
    assert!(recovered.contains("finished cleanup"), "{recovered}");
    assert!(!settings(&f)?.contains("rebuild:"));
    success(&run(&f, "local", "up", &[])?)?;
    assert_eq!(state(&f, 3)?, "running\n");
    assert_eq!(
        fs::read_to_string(container(&f, 3).join("name"))?.trim(),
        hashed_demo_name("local")
    );
    Ok(())
}

#[test]
fn a_backup_started_during_cleanup_is_kept_with_the_journal() -> Result<()> {
    let f = committed("local")?;
    // Someone starts the backup while the replacement's last probe runs.
    fate(&f, 1, "any-probe start")?;
    let error = failure(&run(&f, "local", "rebuild", &[])?)?;
    assert!(
        error.contains(&format!(
            "the original container {} was started during cleanup, so it has been kept as sshpod-previous-{}",
            id(1),
            id(1)
        )),
        "{error}"
    );
    assert_eq!(state(&f, 1)?, "running\n");
    assert_preserved(&f)?;

    // Once it is stopped again, cleanup finishes.
    fs::write(container(&f, 1).join("state"), "exited\n")?;
    let recovered = success(&run(&f, "local", "rebuild", &[])?)?;
    assert!(recovered.contains("finished cleanup"), "{recovered}");
    assert!(!container(&f, 1).exists());
    Ok(())
}

#[test]
fn a_replacement_renamed_during_the_backup_inspection_preserves_the_original() -> Result<()> {
    let f = committed("local")?;
    let probes = container(&f, 2).join("probes");
    let before = lines(&probes)?;
    fate(&f, 2, "backup rename")?;
    let error = failure(&run(&f, "local", "rebuild", &[])?)?;
    assert!(
        error.contains("replacement container disappeared; preserving original"),
        "{error}"
    );
    assert_preserved(&f)?;
    assert_eq!(lines(&probes)?, before);
    Ok(())
}

#[test]
fn a_candidate_renamed_before_the_commit_is_never_committed() -> Result<()> {
    // Another client moves the candidate off the workspace name as soon as it
    // takes it, before the commit point.
    let f = rebuilding("local")?;
    let error = failure(&run(
        &f,
        "local",
        "rebuild",
        &[("CANDIDATE_FATE", "renamed rename")],
    )?)?;
    assert!(error.contains(&id(2)), "{error}");
    assert!(
        error.contains("rebuild failed; restored original workspace container"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(container(&f, 1).join("name"))?.trim(),
        hashed_demo_name("local")
    );
    assert_eq!(state(&f, 1)?, "running\n");
    assert!(!settings(&f)?.contains("rebuild:"));
    // The renamed candidate is no longer this workspace's to remove.
    assert_eq!(
        fs::read_to_string(container(&f, 2).join("name"))?,
        "renamed-away\n"
    );
    Ok(())
}

#[test]
fn committed_recovery_keeps_the_journal_while_the_original_still_exists() -> Result<()> {
    let f = committed("local")?;
    fs::write(container(&f, 1).join("name"), "renamed-away\n")?;
    fs::remove_dir_all(container(&f, 2))?;
    let error = failure(&run(&f, "local", "rebuild", &[])?)?;
    assert!(
        error.contains(&format!(
            "the original container {} on provider \"local\" no longer holds the backup name sshpod-previous-{} but still exists, so the rebuild journal remains",
            id(1),
            id(1)
        )),
        "{error}"
    );
    assert!(container(&f, 1).exists());
    assert!(settings(&f)?.contains("committed: true"));
    Ok(())
}

/// Neither CLI stream nor the provisioning log may hold a diagnostic.
fn assert_withheld(f: &Fixture, provider: &str, error: &str, diagnostic: &str) -> Result<()> {
    let log = success(&run(f, provider, "logs", &[])?)?;
    for text in [error, &log] {
        assert!(
            !text.contains(diagnostic) && !text.contains('\u{1b}'),
            "{provider}: {text:?}"
        );
    }
    Ok(())
}

#[test]
fn an_unrecognized_replacement_state_is_unknown_and_never_shown() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = committed(provider)?;
        let marker = fs::read_to_string(container(&f, 2).join("started-at"))?;
        fs::write(
            container(&f, 2).join("probe-output"),
            format!(
                r#"{{"Id":"{}","Status":"sentinelstatus","Running":false,"ExitCode":0,"StartedAt":"{}"}}"#,
                id(2),
                marker.trim()
            ),
        )?;
        let error = failure(&run(&f, provider, "rebuild", &[])?)?;
        assert!(
            error.contains("Podman reported a state that sshpod does not recognize"),
            "{error}"
        );
        assert!(!error.contains("instead of running"), "{error}");
        assert_withheld(&f, provider, &error, "sentinelstatus")?;
        assert_preserved(&f)?;
    }
    Ok(())
}

#[test]
fn a_failed_backup_removal_never_shows_podman_diagnostics() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = committed(provider)?;
        fs::write(f.0.join("fail-rm"), "rm-sentinel\u{1b}[2J")?;
        let error = failure(&run(&f, provider, "rebuild", &[])?)?;
        assert!(
            error.contains(&format!(
                "podman rm failed for container {} on provider \"{provider}\" (exit status: 1)",
                id(1)
            )),
            "{error}"
        );
        assert_withheld(&f, provider, &error, "rm-sentinel")?;
        assert_preserved(&f)?;
    }
    Ok(())
}

#[test]
fn duplicate_inspection_fields_keep_the_backup() -> Result<()> {
    let f = committed("local")?;
    let marker = fs::read_to_string(container(&f, 2).join("started-at"))?;
    let valid = format!(
        r#""Id":"{}","Status":"running","Running":true,"ExitCode":0,"StartedAt":"{}"}}"#,
        id(2),
        marker.trim()
    );
    // Each duplicate comes first, so keeping the last value would pass.
    for duplicate in [
        format!(r#""Id":"{}","#, id(1)),
        r#""Running":false,"#.to_owned(),
        r#""StartedAt":"0001-01-01T00:00:00Z","#.to_owned(),
    ] {
        fs::write(
            container(&f, 2).join("probe-output"),
            format!("{{{duplicate}{valid}"),
        )?;
        let error = failure(&run(&f, "local", "rebuild", &[])?)?;
        assert!(error.contains("invalid state"), "{duplicate}: {error}");
        assert_preserved(&f)?;
    }
    fs::remove_file(container(&f, 2).join("probe-output"))?;
    success(&run(&f, "local", "rebuild", &[])?)?;
    assert!(!container(&f, 1).exists());
    Ok(())
}

#[test]
fn rebuild_replaces_a_legacy_container_as_up_advises() -> Result<()> {
    let f = fixture(REBUILD, &json!({"image":"alpine"}))?;
    success(&run(&f, "local", "up", &[])?)?;
    // Created before configuration fingerprints were recorded.
    fs::remove_file(container(&f, 1).join("fingerprint"))?;
    configure(&f, &serde_json::from_str(IMAGE)?)?;
    let error = failure(&run(&f, "local", "up", &[])?)?;
    assert!(
        error.contains("run sshpod rebuild demo --provider local to replace it"),
        "{error}"
    );
    success(&run(&f, "local", "rebuild", &[])?)?;
    assert!(!container(&f, 1).exists());
    assert_eq!(state(&f, 2)?, "running\n");
    assert!(!settings(&f)?.contains("rebuild:"));
    success(&run(&f, "local", "up", &[])?)?;
    Ok(())
}

#[test]
fn hung_inspections_during_rebuild_and_recovery_fail_within_their_bound() -> Result<()> {
    let hang = [SHORT, ("INSPECT_HANG", "1")];
    let timed_out =
        "podman container inspect on provider \"local\" did not finish within 2 seconds";
    let f = rebuilding("local")?;
    let error = bounded(|| run(&f, "local", "rebuild", &hang))?;
    assert!(error.contains(timed_out), "{error}");
    assert_eq!(state(&f, 1)?, "running\n");
    assert!(!container(&f, 2).exists());
    assert!(!settings(&f)?.contains("rebuild:"));

    let f = committed("local")?;
    let error = bounded(|| run(&f, "local", "rebuild", &hang))?;
    assert!(error.contains(timed_out), "{error}");
    assert_preserved(&f)?;
    Ok(())
}

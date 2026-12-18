//! Verify that the bindings sharing a legacy checkout are only asked whether
//! they own a container, so their own conflicts never block another target.

use crate::Patch as _;
use std::{fs, path::PathBuf, process::Output};

use anyhow::{Result, ensure};

use super::{
    Fixture,
    checkout_naming::{checkouts, legacy_bindings, remote, settings, succeed},
    naming::{assert_running_as, container_count, plant},
    script,
    source::{URL, git_fixture},
};

const REBUILD_PODMAN: &str = include_str!("../fixtures/podman-rebuild.sh");

/// Each SSH host has its own runtime. A container file holds the workspace and
/// provider labels of the container with that name.
const HOST_SSH: &str = r#"#!/bin/sh
while [ "$1" = -o ]; do shift 2; done
while [ "${1#-o}" != "$1" ]; do shift; done
[ "$1" = -T ] && [ "$2" = -- ] || exit 98
[ "$3" != down ] || exit 255
cd "$HOME" || exit 97
FIXTURE_HOST=$3 exec /bin/sh -c "$4"
"#;

const HOST_PODMAN: &str = r#"#!/bin/sh
dir="$HOME/runtime/$FIXTURE_HOST"
case "$1 $2" in
'--version ') echo 'podman version fixture';;
'container exists') [ -f "$dir/$3" ];;
'container inspect')
 case "$4" in *NetworkMode*) printf '{"NetworkMode":"bridge"}'; exit 0;; esac
 [ -f "$dir/$5" ] || exit 125
 read -r workspace provider < "$dir/$5"
 printf '[{"Id":"%s","State":{"Status":"running"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"%s","sshpod.provider":"%s"}}}]' "$CID" "$workspace" "$provider";;
*) exit 99;;
esac
"#;

fn fail(output: Output) -> Result<String> {
    ensure!(
        !output.status.success(),
        "unexpected success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stderr)?)
}

fn assert_ambiguous(error: &str, found: &str) {
    for expected in [
        "share the remote checkout a-b-",
        found,
        "sshpod delete <workspace> --provider <provider>",
    ] {
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

/// Recreate the owner `a.b` the way an earlier release left it: a container
/// at the legacy name and no recorded names.
fn legacy_owner(f: &Fixture) -> Result<(String, PathBuf)> {
    script(&f.0.join("custom podman"), REBUILD_PODMAN)?;
    let owner = legacy_bindings(f, &["a.b"])?;
    succeed(remote(f, &["up", "a.b", "--provider", "remote"])?)?;
    let path = f.0.join("containers").join(format!("{:064x}", 1));
    fs::write(path.join("name"), "sshpod-a-b-remote\n")?;
    fs::write(settings(f), &owner)?;
    Ok((owner, path))
}

#[test]
fn compose_rival_does_not_block_the_owner_of_the_legacy_checkout() -> Result<()> {
    let f = git_fixture()?;
    let (owner, path) = legacy_owner(&f)?;
    let config = format!(
        "{owner}  a-b:\n    targets:\n      remote:\n        source: '{URL}'\n        gitRef: topic\ntargetOptions:\n  a-b:\n    remote:\n      compose:\n        project: sshpod-{}\n        file: /compose.yaml\n        fingerprint: compose-v2:{}\n",
        "0".repeat(32),
        "0".repeat(64)
    );
    fs::write(settings(&f), &config)?;
    let error = fail(remote(&f, &["up", "a-b", "--provider", "remote"])?)?;
    assert!(
        error.contains("sshpod-a-b-remote is held by a container that does not belong"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(settings(&f))?, config);

    let up = succeed(remote(&f, &["up", "a.b", "--provider", "remote"])?)?;
    assert!(
        up.contains("reused on provider \"remote\" (sshpod-a-b-remote)"),
        "{up}"
    );
    let checkout = checkouts(&f).join("a-b-remote");
    fs::write(checkout.join("work-in-progress"), "keep")?;
    let saved = fs::read_to_string(settings(&f))?;
    assert!(saved.contains("checkout: a-b-remote\n"), "{saved}");
    assert!(
        saved.contains("containerName: sshpod-a-b-remote\n"),
        "{saved}"
    );

    fail(remote(&f, &["up", "a-b", "--provider", "remote"])?)?;
    assert_running_as(&path, "sshpod-a-b-remote")?;
    assert_eq!(container_count(&f)?, 1);
    assert_eq!(
        fs::read_to_string(checkout.join("work-in-progress"))?,
        "keep"
    );
    Ok(())
}

const RIVAL_CHECKOUT: &str = "a-b-remote.49edf62220f458b6712e0db7";
const RIVAL_CONTAINER: &str = "sshpod-a-b-remote.49edf62220f458b6712e0db7";

#[test]
fn non_owner_of_a_shared_legacy_checkout_moves_to_hashed_names_in_either_order() -> Result<()> {
    for owner_first in [true, false] {
        let f = git_fixture()?;
        let (owner, path) = legacy_owner(&f)?;
        let shared = checkouts(&f).join("a-b-remote");
        fs::write(shared.join("work-in-progress"), "keep")?;
        fs::write(
            settings(&f),
            format!(
                "{owner}  a-b:\n    targets:\n      remote:\n        source: '{URL}'\n        gitRef: topic\n"
            ),
        )?;
        let up = |workspace: &str| -> Result<String> {
            succeed(remote(&f, &["up", workspace, "--provider", "remote"])?)
        };
        if owner_first {
            let reused = up("a.b")?;
            assert!(
                reused.contains("reused on provider \"remote\" (sshpod-a-b-remote)"),
                "{reused}"
            );
        }

        let created = up("a-b")?;
        assert!(
            created.contains(&format!(
                "created and started on provider \"remote\" ({RIVAL_CONTAINER})"
            )),
            "owner first {owner_first}: {created}"
        );
        assert!(
            checkouts(&f)
                .join(RIVAL_CHECKOUT)
                .join(".devcontainer.json")
                .is_file()
        );
        for (workspace, name) in [("a.b", "sshpod-a-b-remote"), ("a-b", RIVAL_CONTAINER)] {
            let resumed = up(workspace)?;
            assert!(
                resumed.contains(&format!("reused on provider \"remote\" ({name})")),
                "owner first {owner_first}: {resumed}"
            );
        }

        let saved = fs::read_to_string(settings(&f))?;
        for record in [
            "checkout: a-b-remote\n".to_owned(),
            "containerName: sshpod-a-b-remote\n".to_owned(),
            format!("checkout: {RIVAL_CHECKOUT}\n"),
            format!("containerName: {RIVAL_CONTAINER}\n"),
        ] {
            assert!(
                saved.contains(&record),
                "owner first {owner_first}: {saved}"
            );
        }
        assert_running_as(&path, "sshpod-a-b-remote")?;
        assert_eq!(container_count(&f)?, 2);
        assert_eq!(fs::read_to_string(shared.join("work-in-progress"))?, "keep");
    }
    Ok(())
}

#[test]
fn foreign_occupant_of_a_rival_hashed_name_is_not_an_owner() -> Result<()> {
    let f = git_fixture()?;
    script(&f.0.join("custom podman"), REBUILD_PODMAN)?;
    legacy_bindings(&f, &["a.b", "a-b"])?;
    let foreign = RIVAL_CONTAINER;
    let planted = plant(&f, foreign, "other")?;
    let before = fs::read(settings(&f))?;
    for action in ["status", "up"] {
        let error = fail(remote(&f, &[action, "a.b", "--provider", "remote"])?)?;
        assert_ambiguous(&error, "none of them has a container");
        assert!(!error.contains("another workspace/provider"), "{error}");
    }
    assert_running_as(&planted, foreign)?;
    assert_eq!(container_count(&f)?, 1);
    assert!(!checkouts(&f).exists());
    assert_eq!(fs::read(settings(&f))?, before);
    Ok(())
}

fn two_hosts() -> Result<Fixture> {
    let f = Fixture::new()?;
    script(&f.0.join("ssh"), HOST_SSH)?;
    script(&f.0.join("custom podman"), HOST_PODMAN)?;
    let root = f.0.display();
    fs::write(
        settings(&f),
        format!(
            "providers:\n  c:\n    type: ssh\n    host: first\n    podman: '{root}/custom podman'\n  b-c:\n    type: ssh\n    host: second\n    podman: '{root}/custom podman'\nworkspaces:\n  a-b:\n    targets:\n      c:\n        source: '{URL}'\n  a:\n    targets:\n      b-c:\n        source: '{URL}'\n"
        ),
    )?;
    Ok(f)
}

fn own(f: &Fixture, host: &str, workspace: &str, provider: &str) -> Result<()> {
    let runtime = f.0.join("runtime").join(host);
    fs::create_dir_all(&runtime)?;
    fs::write(
        runtime.join("sshpod-a-b-c"),
        format!("{workspace} {provider}\n"),
    )?;
    Ok(())
}

fn up_on_c(f: &Fixture) -> Result<Output> {
    Ok(f.command("c")
        .args(["up", "a-b", "--provider", "c"])
        .output()?)
}

#[test]
fn colliding_targets_on_two_ssh_providers_refuse_until_one_owner_is_known() -> Result<()> {
    let f = two_hosts()?;
    let before = fs::read(settings(&f))?;
    assert_ambiguous(&fail(up_on_c(&f)?)?, "none of them has a container");

    own(&f, "first", "a-b", "c")?;
    own(&f, "second", "a", "b-c")?;
    assert_ambiguous(
        &fail(up_on_c(&f)?)?,
        "more than one of them has a container",
    );
    assert_eq!(fs::read(settings(&f))?, before);
    assert!(!checkouts(&f).exists());
    Ok(())
}

#[test]
fn unreachable_rival_provider_refuses_without_hiding_the_target() -> Result<()> {
    let f = two_hosts()?;
    own(&f, "first", "a-b", "c")?;
    let config = fs::read_to_string(settings(&f))?.patch("host: second", "host: down");
    fs::write(settings(&f), &config)?;

    let error = fail(up_on_c(&f)?)?;
    assert_ambiguous(
        &error,
        "provider \"b-c\" could not be reached to check ownership",
    );
    assert!(!error.contains("unreachable"), "{error}");
    assert_eq!(fs::read_to_string(settings(&f))?, config);

    let status = succeed(
        f.command("c")
            .args(["status", "a-b", "--provider", "c"])
            .output()?,
    )?;
    for expected in ["sshpod-a-b-c", "State: running", URL] {
        assert!(status.contains(expected), "{expected}: {status}");
    }
    assert!(!status.contains("unreachable"), "{status}");
    Ok(())
}

#[test]
fn deleted_workspace_checkout_with_another_origin_is_named_and_kept() -> Result<()> {
    let f = git_fixture()?;
    let providers = fs::read_to_string(settings(&f))?;
    script(&f.0.join("custom podman"), REBUILD_PODMAN)?;
    legacy_bindings(&f, &["a.b"])?;
    succeed(remote(&f, &["up", "a.b", "--provider", "remote"])?)?;
    let leftover = checkouts(&f).join("a-b-remote");
    fs::write(leftover.join("work-in-progress"), "keep")?;
    succeed(remote(&f, &["delete", "a.b", "--provider", "remote"])?)?;

    fs::write(
        settings(&f),
        format!(
            "{providers}workspaces:\n  a-b:\n    targets:\n      remote:\n        source: 'git@example.invalid:org/other.git'\n        gitRef: topic\n"
        ),
    )?;
    let error = fail(remote(&f, &["up", "a-b", "--provider", "remote"])?)?;
    let path = leftover.display().to_string();
    for expected in [
        format!("remote checkout {path} on provider \"remote\" has a different Git origin"),
        "does not remove it automatically".to_owned(),
        format!("Remove {path} on the provider"),
    ] {
        assert!(error.contains(&expected), "{expected}: {error}");
    }
    assert_eq!(
        fs::read_to_string(leftover.join("work-in-progress"))?,
        "keep"
    );
    assert_eq!(container_count(&f)?, 0);
    Ok(())
}

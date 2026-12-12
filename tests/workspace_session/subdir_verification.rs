//! Races, adoption, and pre-save checks for workspace subdirectories.
use super::*;

/// Run `prelude` in the SSH shim before every remote command. It may replace
/// the remote command in `$6` with `set --`.
fn before_remote_commands(f: &Fixture, prelude: &str) -> Result<()> {
    let ssh = f.0.join("ssh");
    let shim = fs::read_to_string(&ssh)?;
    ensure!(shim.contains("exec /bin/sh"), "ssh fixture changed");
    script(
        &ssh,
        &shim.replacen("exec /bin/sh", &format!("{prelude}\nexec /bin/sh"), 1),
    )
}

fn with_hook(config: &str, marker: &str) -> String {
    config.replace(
        "\"image\":",
        &format!("\"initializeCommand\":\"touch \\\"$HOME/{marker}\\\"\",\"image\":"),
    )
}

fn path(path: &Path) -> Result<&str> {
    path.to_str().context("fixture path is not UTF-8")
}

#[test]
fn a_configuration_link_retargeted_before_the_read_is_never_parsed() -> Result<()> {
    let f = monorepo(
        &[("linked/real.json", &with_hook(PLAIN_CONFIG, "init"))],
        &[("linked/.devcontainer.json", "real.json")],
    )?;
    let outside = f.0.join("outside.json");
    fs::write(&outside, with_hook(PLAIN_CONFIG, "outside-hook"))?;
    let link = checkout(&f).join("linked/.devcontainer.json");
    // The link is valid when the subdirectory and the selected file are
    // resolved, and leads outside only when the configuration is read.
    before_remote_commands(
        &f,
        &format!(
            r#"case "$6" in *sshpod-config*)
    [ -e "$HOME/retargeted" ] || {{ ln -sfn "{}" "{}" && touch "$HOME/retargeted"; }} ;;
esac"#,
            path(&outside)?,
            path(&link)?
        ),
    )?;
    let unbound = settings(&f)?;
    let error = failure(up(&f, "linked")?)?;
    assert!(f.0.join("retargeted").exists());
    assert!(
        error.contains("resolves outside the workspace subdirectory"),
        "{error}"
    );
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    assert!(!f.0.join("outside-hook").exists());

    // A link that stays inside the subdirectory is read.
    retarget(&link, "real.json")?;
    success(up(&f, "linked")?)?;
    assert!(f.0.join("init").exists());
    assert!(!f.0.join("outside-hook").exists());
    Ok(())
}

#[test]
fn a_selected_configuration_link_inside_the_subdirectory_is_read() -> Result<()> {
    let f = monorepo(
        &[
            ("profiles/shared.json", &with_hook(PLAIN_CONFIG, "shared")),
            ("profiles/.devcontainer/chosen/keep", ""),
        ],
        &[(
            "profiles/.devcontainer/chosen/devcontainer.json",
            "../../shared.json",
        )],
    )?;
    success(sshpod(
        &f,
        &[
            "up",
            URL,
            "--provider",
            "remote",
            "--subdir",
            "profiles",
            "--config",
            ".devcontainer/chosen/devcontainer.json",
        ],
    )?)?;
    assert!(f.0.join("shared").exists());
    assert!(settings(&f)?.contains("devcontainer: .devcontainer/chosen/devcontainer.json"));
    Ok(())
}

#[test]
fn a_checkout_replaced_while_entering_it_is_refused() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let checkout = checkout(&f);
    let moved = f.0.join("moved");
    script(
        &f.0.join("swap"),
        &format!(
            "#!/bin/sh\n[ -e \"$HOME/swapped\" ] && exit 0\n/bin/mv \"{0}\" \"{1}\" && ln -s \"{1}\" \"{0}\" && touch \"$HOME/swapped\"\n",
            path(&checkout)?,
            path(&moved)?
        ),
    )?;
    // Replace the checkout after the resolver tested it for a link and
    // before it enters it.
    before_remote_commands(
        &f,
        r#"case "$6" in *sshpod-subdir*)
    set -- "$1" "$2" "$3" "$4" "$5" "$(printf '%s\n' "$6" | sed 's|^if ! cd -P -- "./$leaf"|"$HOME/swap"; &|')" ;;
esac"#,
    )?;
    let error = failure(sshpod(
        &f,
        &["exec", "demo", "--provider", "remote", "--", "true"],
    )?)?;
    assert!(f.0.join("swapped").exists(), "{error}");
    assert!(error.contains("symbolic link"), "{error}");
    Ok(())
}

#[test]
fn a_new_subdirectory_target_adopts_only_a_container_of_the_same_directory() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let unbound = settings(&f)?;
    // A root target's container is left behind by a lost configuration.
    success(sshpod(&f, &["up", URL, "--provider", "remote"])?)?;
    fs::write(f.0.join("sshpod/config.yaml"), &unbound)?;
    fs::remove_file(f.0.join("init"))?;
    let error = failure(up(&f, "current")?)?;
    assert!(
        error.contains("was not created for this workspace subdirectory"),
        "{error}"
    );
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    let exec = failure(sshpod(
        &f,
        &["exec", "demo", "--provider", "remote", "--", "true"],
    )?)?;
    assert!(exec.contains("is not configured"), "{exec}");

    // The container of the same subdirectory and configuration is adopted.
    fs::remove_dir_all(f.0.join("runtime/containers"))?;
    success(up(&f, "current")?)?;
    fs::write(f.0.join("sshpod/config.yaml"), &unbound)?;
    assert!(success(up(&f, "current")?)?.contains("reused"));
    assert!(settings(&f)?.contains("physicalSubdir: services/api"));
    Ok(())
}

#[test]
fn configuration_only_creation_inputs_are_checked_before_saving() -> Result<()> {
    for (config, message) in [
        (r#"{"image":"-bad"}"#, "invalid container image reference"),
        (r#"{"image":""}"#, ""),
        (
            r#"{"build":{"dockerfile":"Docker\u0001file"}}"#,
            "build.dockerfile",
        ),
    ] {
        let config = config.replacen('{', r#"{"initializeCommand":"touch \"$HOME/init\"","#, 1);
        let f = monorepo(&[("bad/.devcontainer.json", &config)], &[])?;
        let unbound = settings(&f)?;
        let error = failure(up(&f, "bad")?)?;
        assert!(error.contains(message), "{config}: {error}");
        assert_eq!(settings(&f)?, unbound, "{config}");
        assert!(!f.0.join("init").exists(), "{config}");
        success(up(&f, "current")?)?;
    }
    Ok(())
}

#[test]
fn saved_sources_that_cannot_hold_a_subdirectory_are_refused_before_ssh() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let unbound = settings(&f)?;
    success(up(&f, "current")?)?;
    let saved = settings(&f)?;
    ensure!(saved.contains(URL), "saved source changed");
    script(
        &f.0.join("ssh"),
        "#!/bin/sh\ntouch \"$HOME/ssh-called\"\nexit 99\n",
    )?;
    let config = f.0.join("sshpod/config.yaml");
    for (source, message) in [
        ("file:///srv/monorepo.git", "requires a network Git URL"),
        (
            "https://user:secret@example.invalid/org/monorepo.git",
            "must omit user information",
        ),
    ] {
        fs::write(&config, saved.replace(URL, source))?;
        let error = failure(sshpod(
            &f,
            &["exec", "demo", "--provider", "remote", "--", "true"],
        )?)?;
        assert!(error.contains(message), "{source}: {error}");
        assert!(!error.contains("secret"), "{error}");
    }
    fs::write(
        &config,
        format!(
            "{unbound}workspaces:\n  demo:\n    targets:\n      remote:\n        source: /srv/monorepo\n"
        ),
    )?;
    let error = failure(sshpod(
        &f,
        &["up", "demo", "--provider", "remote", "--subdir", "api"],
    )?)?;
    assert!(error.contains("already uses the checkout root"), "{error}");
    assert!(!f.0.join("ssh-called").exists());
    Ok(())
}

#[test]
fn reusing_a_container_applies_the_resume_mount_policy_before_the_hook() -> Result<()> {
    let f = monorepo(&[], &[])?;
    before_remote_commands(
        &f,
        r#"set -- "$1" "$2" "$3" "$4" "$5" "$(printf '%s' "$6" | sed "s|/sys/fs/selinux/enforce|$HOME/selinux-enforce|g")"
HOME=${PROVIDER_HOME:-$HOME}
export HOME"#,
    )?;
    success(up(&f, "current")?)?;
    fs::write(f.0.join("selinux-enforce"), "1")?;
    // With SELinux enforcing, creation refuses to relabel a directory that
    // holds the provider home; reusing the container relabels nothing.
    let api = physical(&f, "services/api")?;
    let start = |f: &Fixture| {
        command(f)
            .env("PROVIDER_HOME", &api)
            .args(["up", "demo", "--provider", "remote"])
            .output()
    };
    assert!(success(start(&f)?)?.contains("reused"));
    fs::remove_dir_all(f.0.join("runtime/containers"))?;
    let refused = failure(start(&f)?)?;
    assert!(refused.contains("refusing to relabel"), "{refused}");
    Ok(())
}

#[test]
fn status_reports_a_configuration_that_no_longer_verifies_and_a_lost_read() -> Result<()> {
    let f = monorepo(
        &[("linked/real.json", PLAIN_CONFIG)],
        &[("linked/.devcontainer.json", "real.json")],
    )?;
    success(up(&f, "linked")?)?;
    retarget(
        &checkout(&f).join("linked/.devcontainer.json"),
        "../services/other/.devcontainer.json",
    )?;
    let status = |args: &[&str]| {
        sshpod(
            &f,
            &[&["status", "demo", "--provider", "remote"], args].concat(),
        )
    };
    let text = success(status(&[])?)?;
    assert!(text.contains("State: running"), "{text}");
    assert!(
        text.contains("Subdirectory verification:")
            && text.contains("resolves outside the workspace subdirectory"),
        "{text}"
    );
    let json: serde_json::Value = serde_json::from_str(&success(status(&["--output", "json"])?)?)?;
    assert!(
        json.get("subdir_error")
            .and_then(serde_json::Value::as_str)
            .context("subdir_error")?
            .contains("resolves outside the workspace subdirectory")
    );

    // A dropped connection while reading the configuration is not a
    // verification failure and must not erase the known container state.
    before_remote_commands(&f, "case \"$6\" in *sshpod-config*) exit 255 ;; esac")?;
    let json: serde_json::Value = serde_json::from_str(&success(status(&["--output", "json"])?)?)?;
    assert_eq!(json.get("state").context("state")?, "running");
    assert!(
        json.get("requested_ports")
            .context("requested_ports")?
            .is_null()
    );
    assert!(json.get("subdir_error").context("subdir_error")?.is_null());
    Ok(())
}

#[test]
fn a_backslash_in_the_physical_path_does_not_break_the_dockerfile_checksum() -> Result<()> {
    let f = monorepo(
        &[
            (
                "back\\slash/.devcontainer/devcontainer.json",
                r#"{"build":{"dockerfile":"Dockerfile"}}"#,
            ),
            ("back\\slash/.devcontainer/Dockerfile", "FROM base\n"),
        ],
        &[],
    )?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-lifecycle.sh"),
    )?;
    success(
        command(&f)
            .env("IMAGE_ID", "b".repeat(64))
            .args(["up", URL, "--provider", "remote", "--subdir", "back\\slash"])
            .output()?,
    )?;
    let create = fs::read_to_string(f.0.join("create-args"))?;
    assert!(
        create.contains(&format!("source={},", physical(&f, "back\\slash")?)),
        "{create}"
    );
    Ok(())
}

#[test]
#[cfg(target_os = "linux")] // macOS rejects paths this long before sshpod can validate them.
fn check_reports_the_subdirectory_only_for_ssh_and_refuses_unnameable_ones() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let project = f.0.join("project");
    let deep = (0..6).fold(project.clone(), |path, _| path.join("a".repeat(200)));
    fs::create_dir_all(&deep)?;
    fs::write(deep.join(".devcontainer.json"), PLAIN_CONFIG)?;
    let check = |directory: &Path, provider: &str| -> Result<(bool, String)> {
        let output = command(&f)
            .current_dir(directory)
            .args(["check", "--provider", provider])
            .output()?;
        Ok((output.status.success(), String::from_utf8(output.stdout)?))
    };
    let (_, root) = check(&project, "remote")?;
    assert!(!root.contains("subdir"), "{root}");
    let api = project.join("services/api");
    let (_, local) = check(&api, "local")?;
    assert!(!local.contains("Workspace subdirectory"), "{local}");
    let (_, remote) = check(&api, "remote")?;
    assert_eq!(
        remote
            .lines()
            .filter(|line| line.contains("subdirectory"))
            .collect::<Vec<_>>(),
        [
            "Workspace subdirectory: \"services/api\" (an SSH target cloned from this repository needs --subdir=services/api)"
        ],
        "{remote}"
    );
    let (passed, deep) = check(&deep, "remote")?;
    assert!(!passed);
    assert!(
        deep.contains("Unsupported: this directory cannot be the --subdir of an SSH target: the workspace subdirectory is longer than 1024 bytes"),
        "{deep}"
    );
    assert!(!deep.contains("Workspace subdirectory:"), "{deep}");
    Ok(())
}

#[test]
fn a_plain_ssh_session_runs_the_subdirectory_attach_command() -> Result<()> {
    let attach = |name: &str| {
        format!(
            r#"{{"image":"alpine","remoteUser":"{name}-user","postAttachCommand":"echo {name} >> \"$HOME/attached\""}}"#
        )
    };
    let (root, api) = (attach("root"), attach("api"));
    let f = monorepo(
        &[
            (".devcontainer.json", &root),
            ("services/api/.devcontainer/devcontainer.json", &api),
        ],
        &[],
    )?;
    success(up(&f, "current")?)?;
    let attached = f.0.join("attached");
    if attached.exists() {
        fs::remove_file(&attached)?;
    }
    success(sshpod(&f, &["ssh", "demo", "--provider", "remote"])?)?;
    assert_eq!(fs::read_to_string(&attached)?, "api\n");
    let exec = fs::read_to_string(f.0.join("runtime/exec-args"))?;
    assert!(exec.lines().any(|line| line == "api-user"), "{exec}");
    Ok(())
}

#[test]
fn concurrent_first_starts_with_different_subdirectories_bind_exactly_one() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let start = |subdir: &str| {
        command(&f)
            .args(["up", URL, "--provider", "remote", "--subdir", subdir])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
    };
    let api = start("current")?;
    let other = start("services/other")?;
    let (api, other) = (api.wait_with_output()?, other.wait_with_output()?);
    ensure!(
        api.status.success() != other.status.success(),
        "exactly one start must win: {} / {}",
        String::from_utf8_lossy(&api.stderr),
        String::from_utf8_lossy(&other.stderr)
    );
    let saved = settings(&f)?;
    let init = fs::read_to_string(f.0.join("init"))?;
    if api.status.success() {
        assert!(saved.contains("subdir: current\n"), "{saved}");
        assert_eq!(init, format!("{}\n", physical(&f, "services/api")?));
    } else {
        assert!(saved.contains("subdir: services/other\n"), "{saved}");
        assert_eq!(init, "root\n");
    }
    Ok(())
}

#[test]
fn a_link_to_a_sibling_sharing_the_checkout_name_prefix_is_outside() -> Result<()> {
    let sibling = format!("{DEMO_REMOTE_CHECKOUT}-sibling");
    let escape = format!("../{sibling}/api");
    let f = monorepo(&[], &[("escape", &escape)])?;
    let api =
        f.0.join(".local/share/sshpod/workspaces")
            .join(&sibling)
            .join("api");
    fs::create_dir_all(&api)?;
    fs::write(
        api.join(".devcontainer.json"),
        with_hook(PLAIN_CONFIG, "init"),
    )?;
    let unbound = settings(&f)?;
    let error = failure(up(&f, "escape")?)?;
    assert!(error.contains("outside the checkout"), "{error}");
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    Ok(())
}

#[test]
fn an_existing_checkout_with_another_git_top_level_is_refused() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let checkout = checkout(&f);
    fs::remove_dir_all(checkout.join(".git"))?;
    let parent = checkout.parent().context("checkout has no parent")?;
    fixture_git(parent, &["init", "-q"])?;
    let error = failure(up(&f, "current")?)?;
    assert!(
        error.contains("existing checkout is not the expected repository root"),
        "{error}"
    );
    Ok(())
}

#[path = "subdir_d110.rs"]
mod final_review;

#[test]
fn publishing_checks_precede_new_subdirectory_binding_and_adoption() -> Result<()> {
    let config =
        r#"{"image":"alpine","appPort":[8080],"initializeCommand":"touch \"$HOME/init\""}"#;
    let f = monorepo(&[("publishing/.devcontainer.json", config)], &[])?;
    let podman = f.0.join("custom podman");
    let shim = fs::read_to_string(&podman)?;
    script(
        &podman,
        &shim.replacen(
            "#!/bin/sh\n",
            r#"#!/bin/sh
if [ "$1" = info ] && [ "${3:-}" = '{{json .Host.ServiceIsRemote}}' ]; then
    echo "${ENGINE_REMOTE:-false}"
    exit 0
fi
"#,
            1,
        ),
    )?;
    let unbound = settings(&f)?;
    let start = |remote: &str| {
        command(&f)
            .env("ENGINE_REMOTE", remote)
            .env("NETWORK_MODE", "pasta")
            .args(["up", URL, "--provider", "remote", "--subdir", "publishing"])
            .output()
    };
    let denied = failure(start("true")?)?;
    assert!(denied.contains("is a remote service"), "{denied}");
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    success(start("false")?)?;
    let args = fs::read_to_string(f.0.join("runtime/create-args"))?;
    assert!(
        args.contains("--publish\n127.0.0.1:8080:8080/tcp\n"),
        "{args}"
    );
    assert!(args.contains("sshpod.subdir-identity="), "{args}");

    fs::write(f.0.join("sshpod/config.yaml"), &unbound)?;
    fs::remove_file(f.0.join("init"))?;
    let denied = failure(start("true")?)?;
    assert!(denied.contains("is a remote service"), "{denied}");
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    success(start("false")?)?;
    assert!(settings(&f)?.contains("subdir: publishing"));
    assert!(f.0.join("init").exists());
    Ok(())
}

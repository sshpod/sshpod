use super::*;

#[path = "mounts.rs"]
mod mounts;

const DEST: &str = "/run/sshpod-secrets/files/config";

fn container(f: &Fixture, number: u32) -> std::path::PathBuf {
    f.0.join(format!("containers/{number:064x}"))
}

fn object<'a>(doc: &'a mut Value, path: &str) -> Result<&'a mut serde_json::Map<String, Value>> {
    doc.pointer_mut(path)
        .and_then(Value::as_object_mut)
        .with_context(|| format!("missing fixture object at {path}"))
}

// Simulate a container's separate mount namespace with the fixture's
// private directory. Translate paths only at the procfs/control boundary.
fn mapped_runtime() -> Result<Fixture> {
    let f = fixture()?;
    fs::remove_file(f.0.join("state"))?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{
        "image":"alpine", "remoteUser":"123:456","updateRemoteUserUID":false,
        "onCreateCommand":"cmp -s input \"$SECRETS_DIR/files/config\" && echo create >> hooks",
        "postCreateCommand":"cmp -s input \"$SECRETS_DIR/files/config\" && echo post >> hooks",
        "postStartCommand":"cmp -s input \"$SECRETS_DIR/files/config\" && echo start >> hooks",
        "postAttachCommand":"cmp -s input \"$SECRETS_DIR/files/config\" && echo attach >> hooks"
    }"#,
    )?;
    let engine = f.0.join("custom podman");
    let script_text = include_str!("../../fixtures/podman-rebuild.sh")
        .replace("    create)", "    build) echo \"$CID\" ;;\n    create)")
        .replace("echo start >> \"$container/starts\"", r#"mkdir -p "$container/s"
                echo start >> "$container/starts""#)
        .replace("echo exited > \"$container/state\"", r#"chmod -R u+w "$container/s"
                rm -r "$container/s"
                if [ "$FAULT" = rotate ]; then printf changed > input; fi
                echo exited > "$container/state""#)
        .replace("rm -r -- \"$container\"", r#"chmod -R u+w "$container"
        rm -r -- "$container""#)
        .replace("        exec \"$@\" ;;", r#"        export SECRETS_DIR="$HOME/$container/s"
        exec "$@" ;;"#)
        .replace("sshpod.fingerprint=*)", "sshpod.secret-user=?*) echo \"${arg#*=}\" > \"$container/secret-user\" ;;\n                sshpod.fingerprint=*)")
        .replace("identity=\n", r#"identity=
                if test -s "$container/secret-user"; then
                    fingerprint=$fingerprint$(printf '"sshpod.secret-user":"%s",' "$(cat "$container/secret-user")")
                fi
"#)
        .replace("# Creation-time bindings", r#"case "$4" in *HostConfig.Tmpfs*)
                    printf '["/run/sshpod-secrets",null]'; exit ;;
                esac
                # Creation-time bindings"#)
        .replace("    exec)\n", r#"    exec)
        if [ "${3:-}" = --detach-keys= ]; then
        test "$2" = -i
        shift 3
        user=
        if [ "$1" = --user ]; then user=$2; shift 2; fi
        lookup "$1"
        export SECRETS_DIR="$HOME/$container/s"
        export SELECTOR=@
        if test -s "$container/secret-user"; then SELECTOR=$(cat "$container/secret-user"); fi
        if [ "$SELECTOR" = @ ]; then
            test -z "$user"
            test "$6" != owner
        elif [ "$6" = owner ]; then
            test "$user" = 0:0
            test "$7" = "$SELECTOR"
            test "$FAULT" != owner
        else
            test "$user" = "$SELECTOR"
        fi
        test "$(cat "$container/state")" = running
        echo "$1" >> deliveries
        prog=$(printf '%s\n' "$4" | sed -e 's|/proc/self/mountinfo|"$HOME/mountinfo"|g' -e 's|/proc/self/fdinfo/3|"$HOME/fdinfo"|g')
        shift 4
        case "$2" in
            file)
                if [ "$FAULT" = short ]; then prog=$(printf '%s\n' "$prog" | sed 's/exec cat >\&3/head -c 4 >\&3/'); fi
                set -- sh file "$SECRETS_DIR${3#/run/sshpod-secrets}" "$4" "$5" "${6:-}" ;;
            owner|mapped|put|rm)
                set -- sh "$2" "$3" "$SECRETS_DIR${4#/run/sshpod-secrets}"
                prog=$(printf '%s\n' "$prog" | sed -e 's|^printf .mounts-v1 .*|echo mounts-v1 /run/sshpod-secrets|' -e '/^read -r M mid/a\
M=$SECRETS_DIR
')
                ;;
        esac
        exec /bin/sh -c "chown() { test \"\$1\" = \"\$SELECTOR\"; }
$prog" "$@"
        fi
"#);
    script(&engine, &script_text)?;
    fs::write(
        f.0.join("mountinfo"),
        "42 1 0:3 / /run/sshpod-secrets rw - tmpfs none rw\n",
    )?;
    Ok(f)
}

#[test]
fn mapped_dockerfile_creation_delivers_as_the_implicit_session_user() -> Result<()> {
    let f = mapped_runtime()?;
    fs::write(f.0.join("project/Dockerfile"), "FROM alpine\n")?;
    let path = f.0.join("project/.devcontainer.json");
    let mut project: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let config = object(&mut project, "")?;
    config.remove("remoteUser");
    config.remove("image");
    config.insert("build".into(), json!({"dockerfile":"Dockerfile"}));
    fs::write(path, project.to_string())?;
    check(map(&f, "local", "input", DEST)?, true)?;
    check(command(&f, "local", &["up", "demo"]).output()?, true)?;
    let original = container(&f, 1);
    assert_eq!(fs::read_to_string(original.join("secret-user"))?, "@\n");
    assert_eq!(fs::read(original.join("s/files/config"))?, CONTENT);
    Ok(())
}

#[test]
fn provisions_before_hooks_and_reconciles_running_targets() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = mapped_runtime()?;
        let up = || command(&f, provider, &["up", "demo"]);
        let second = "/run/sshpod-secrets/files/other";
        check(map(&f, provider, "input", DEST)?, true)?;
        check(map(&f, provider, "empty", second)?, true)?;
        let error = check(up().env("FAULT", "short").output()?, false)?;
        assert!(error.contains("provision mapped secrets"), "{error}");
        assert!(!f.0.join("hooks").exists());
        let dir = container(&f, 1).join("s/files");
        assert!(!dir.exists());
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert!(
            args.contains(
                "--mount\ntype=tmpfs,destination=/run/sshpod-secrets,tmpfs-mode=0700,U=true\n"
            ),
            "{args}"
        );
        check(up().output()?, true)?;
        assert_eq!(fs::read(dir.join("config"))?, CONTENT);
        assert_eq!(
            fs::metadata(dir.join("config"))?.permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o500);
        assert!(dir.join("other").is_file());
        let status = check(
            command(&f, provider, &["status", "demo", "--output", "json"]).output()?,
            true,
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&status)?.pointer("/secret_mappings/0/to"),
            Some(&json!(DEST))
        );
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\npost\nstart\n"
        );
        unmap(&f, provider, second)?;
        fs::rename(f.0.join("input"), f.0.join("renamed"))?;
        symlink("renamed", f.0.join("input"))?;
        let error = check(up().output()?, false)?;
        assert!(
            error.contains("without symlinks or parent traversal"),
            "{error}"
        );
        assert!(dir.join("other").is_file());
        assert_eq!(fs::read(dir.join("config"))?, CONTENT);
        fs::remove_file(f.0.join("input"))?;
        fs::write(f.0.join("input"), "new")?;
        check(up().output()?, true)?;
        assert!(!dir.join("other").exists());
        assert_eq!(fs::read(dir.join("config"))?, b"new");
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\npost\nstart\n"
        );
        fs::write(f.0.join("input"), "again")?;
        check(
            command(&f, provider, &["ssh", "demo", "--start"]).output()?,
            true,
        )?;
        assert_eq!(fs::read(dir.join("config"))?, b"again");
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\npost\nstart\nattach\n"
        );
        fs::write(f.0.join("input"), "rebuilt")?;
        check(command(&f, provider, &["rebuild", "demo"]).output()?, true)?;
        let tmpfs = container(&f, 2).join("s");
        assert_eq!(fs::read(tmpfs.join("files/config"))?, b"rebuilt");
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\npost\nstart\nattach\ncreate\npost\nstart\n"
        );
        assert_eq!(
            fs::read_to_string(f.0.join("deliveries"))?.lines().last(),
            Some(format!("{:064x}", 2).as_str())
        );
        unmap(&f, provider, DEST)?;
        check(up().output()?, true)?;
        assert_eq!(fs::read_dir(tmpfs)?.count(), 0);
    }
    Ok(())
}

#[test]
fn warm_attach_refreshes_before_post_attach_without_reinitializing() -> Result<()> {
    let f = mapped_runtime()?;
    let path = f.0.join("project/.devcontainer.json");
    let mut project: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let hooks = object(&mut project, "")?;
    hooks.insert(
        "initializeCommand".into(),
        json!("echo init >> initialized"),
    );
    hooks.insert("postAttachCommand".into(), json!(
        r#"if test -f input; then cmp -s input "$SECRETS_DIR/files/config"; else test ! -e "$SECRETS_DIR/files"; fi && echo attach >> hooks"#
    ));
    fs::write(&path, project.to_string())?;
    check(map(&f, "local", "input", DEST)?, true)?;
    check(command(&f, "local", &["up", "demo"]).output()?, true)?;
    let attach = || command(&f, "local", &["ssh", "demo", "--start"]);
    for _ in 0..2 {
        check(attach().output()?, true)?;
    }
    fs::write(f.0.join("input"), "rotated")?;
    let error = check(attach().env("FAULT", "short").output()?, false)?;
    assert!(error.contains("provision mapped secrets"), "{error}");
    check(attach().output()?, true)?;
    unmap(&f, "local", DEST)?;
    fs::write(
        &path,
        r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/work",
            "remoteUser":"123:456","updateRemoteUserUID":false,"postAttachCommand":"echo stale >> hooks"}"#,
    )?;
    let error = check(attach().output()?, false)?;
    assert!(error.contains("before switching to Compose"), "{error}");
    fs::write(path, project.to_string())?;
    fs::remove_file(f.0.join("input"))?;
    check(attach().output()?, true)?;
    assert_eq!(
        fs::read_to_string(f.0.join("project/initialized"))?,
        "init\n"
    );
    assert_eq!(
        fs::read_to_string(f.0.join("hooks"))?,
        "create\npost\nstart\nattach\nattach\nattach\nattach\n"
    );
    assert_eq!(fs::read_dir(container(&f, 1).join("s"))?.count(), 0);
    Ok(())
}

#[test]
fn interrupted_rollback_reprovisions_an_already_running_original() -> Result<()> {
    let f = running_mapped()?;
    let original = container(&f, 1);
    check(command(&f, "local", &["down", "demo"]).output()?, true)?;
    // Simulate interruption just after rollback started the original.
    fs::create_dir(original.join("s"))?;
    fs::write(original.join("state"), "running")?;
    fs::write(original.join("started-at"), "2026-01-01T00:00:02Z")?;
    let config = f.0.join("sshpod/config.yaml");
    let mut doc: Value = serde_saphyr::from_str(&fs::read_to_string(&config)?)?;
    let target = object(&mut doc, "/workspaces/demo/targets/local")?;
    target.insert("pendingHook".into(), json!("postStart"));
    target.insert(
        "rebuild".into(),
        json!({
            "token": "0123456789abcdef0123456789abcdef",
            "original": format!("{:064x}", 1), "replacement": format!("{:064x}", 2),
            "containerName": super::super::DEMO_LOCAL, "wasRunning": true, "committed": false
        }),
    );
    fs::write(&config, serde_saphyr::to_string(&doc)?)?;
    fs::write(f.0.join("input"), "recovered")?;
    check(command(&f, "local", &["rebuild", "demo"]).output()?, true)?;
    assert_eq!(fs::read(original.join("s/files/config"))?, b"recovered");
    assert_eq!(
        fs::read_to_string(original.join("started-at"))?,
        "2026-01-01T00:00:02Z"
    );
    assert_pending_start(&f)
}

fn running_mapped() -> Result<Fixture> {
    let f = mapped_runtime()?;
    check(map(&f, "local", "input", DEST)?, true)?;
    check(command(&f, "local", &["up", "demo"]).output()?, true)?;
    Ok(f)
}

#[test]
fn rebuild_preserves_mapping_removal_during_image_preparation() -> Result<()> {
    let f = running_mapped()?;
    let config = f.0.join("sshpod/config.yaml");
    let mut edited: Value = serde_saphyr::from_str(&fs::read_to_string(&config)?)?;
    object(&mut edited, "/targetOptions/demo/local")?.remove("secretMappings");
    fs::write(f.0.join("edited.yaml"), serde_saphyr::to_string(&edited)?)?;
    let engine = f.0.join("custom podman");
    let script_text = fs::read_to_string(&engine)?.replace(
        "image) test",
        "image) if test -f edited.yaml; then mv edited.yaml sshpod/config.yaml; fi; test",
    );
    script(&engine, &script_text)?;
    check(command(&f, "local", &["rebuild", "demo"]).output()?, true)?;
    assert!(!fs::read_to_string(config)?.contains(DEST));
    check(command(&f, "local", &["up", "demo"]).output()?, true)?;
    assert!(!container(&f, 2).join("s/files").is_symlink());
    Ok(())
}

fn assert_pending_start(f: &Fixture) -> Result<()> {
    let saved = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    assert!(!saved.contains("rebuild:"));
    assert!(saved.contains("pendingHook: postStart"));
    assert_eq!(
        fs::read_to_string(f.0.join("hooks"))?,
        "create\npost\nstart\n"
    );
    Ok(())
}

#[test]
fn rollback_uses_the_originals_recorded_session_user() -> Result<()> {
    let f = running_mapped()?;
    fs::write(f.0.join("input"), "rotated")?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","remoteUser":"234:567","updateRemoteUserUID":false,
            "onCreateCommand":"test \"$(cat \"$SECRETS_DIR/files/config\")\" = rotated && touch observed; exit 1"}"#,
    )?;
    let error = check(
        command(&f, "local", &["rebuild", "demo"])
            .env("FAULT", "rotate")
            .output()?,
        false,
    )?;
    assert_eq!(fs::read(f.0.join("input"))?, b"changed");
    assert!(f.0.join("observed").exists());
    assert!(error.contains("onCreateCommand failed"), "{error}");
    assert!(
        error.contains("restored original workspace container"),
        "{error}"
    );
    assert_eq!(
        fs::read(container(&f, 1).join("s/files/config"))?,
        b"rotated"
    );
    assert!(!container(&f, 2).exists());
    assert_pending_start(&f)
}

#[test]
fn invalid_inputs_preserve_the_running_original_and_its_generation() -> Result<()> {
    let f = running_mapped()?;
    let original = container(&f, 1);
    let files = original.join("s/files");
    let generation = fs::read_link(&files)?;
    let started = fs::read(original.join("started-at"))?;
    let hooks = fs::read(f.0.join("hooks"))?;
    let deliveries = fs::read(f.0.join("deliveries"))?;
    let check_invalid = |reason: &str| -> Result<()> {
        let error = check(command(&f, "local", &["rebuild", "demo"]).output()?, false)?;
        assert!(
            error.contains("before stopping the original") && error.contains(reason),
            "{error}"
        );
        assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
        assert_eq!(fs::read(original.join("started-at"))?, started);
        assert_eq!(fs::read_link(&files)?, generation);
        assert_eq!(fs::read(files.join("config"))?, CONTENT);
        assert_eq!(fs::read(f.0.join("hooks"))?, hooks);
        assert_eq!(fs::read(f.0.join("deliveries"))?, deliveries);
        Ok(())
    };
    #[cfg(target_os = "linux")]
    {
        // procfs reports zero length but returns data on read.
        let to = "/run/sshpod-secrets/files/version";
        check(map(&f, "local", "/proc/version", to)?, true)?;
        check_invalid("changed length during reading")?;
        unmap(&f, "local", to)?;
    }
    invalid_sources(&f, check_invalid)
}

fn invalid_sources(f: &Fixture, check_invalid: impl Fn(&str) -> Result<()>) -> Result<()> {
    let input = f.0.join("input");
    fs::remove_file(&input)?;
    check_invalid("cannot open or read a client file")?;
    symlink("empty", &input)?;
    check_invalid("without symlinks or parent traversal")?;
    fs::remove_file(&input)?;
    fs::File::create(&input)?.set_len((1 << 20) + 1)?;
    check_invalid("1 MiB total limit")
}

#[test]
fn rollback_delivery_failure_resumes_with_up() -> Result<()> {
    let f = running_mapped()?;
    let error = check(
        command(&f, "local", &["rebuild", "demo"])
            .env("CANDIDATE_START_FAIL", "1")
            .env("FAULT", "owner")
            .output()?,
        false,
    )?;
    for message in [
        "restored the original container",
        "fix the secret mappings",
        "sshpod up demo --provider local",
        "assign the verified secret tmpfs",
    ] {
        assert!(error.contains(message), "{error}");
    }
    assert!(!error.contains("sshpod rebuild demo"), "{error}");
    assert_pending_start(&f)?;
    assert!(!container(&f, 1).join("s/files").exists());
    check(command(&f, "local", &["up", "demo"]).output()?, true)?;
    assert_eq!(
        fs::read_to_string(f.0.join("hooks"))?,
        "create\npost\nstart\nstart\n"
    );
    Ok(())
}

#[test]
fn repeated_map_revalidates_the_client_input_offline() -> Result<()> {
    let f = fixture()?;
    check(map(&f, "local", "input", DEST)?, true)?;
    let config = f.0.join("sshpod/config.yaml");
    let saved = fs::read(&config)?;
    for path in ["input/", "input/."] {
        let error = check(map(&f, "local", path, DEST)?, false)?;
        assert!(error.contains("use regular client files"), "{error}");
        assert_eq!(fs::read(&config)?, saved);
        assert!(!f.0.join("invocations").exists());
    }
    invalid_sources(&f, |reason| {
        let error = check(map(&f, "local", "input", DEST)?, false)?;
        assert!(error.contains(reason), "{error}");
        assert_eq!(fs::read(&config)?, saved);
        assert!(!f.0.join("invocations").exists());
        Ok(())
    })
}

#[test]
fn stopped_restarts_retry_delivery_before_pending_start_and_attach() -> Result<()> {
    for (args, suffix) in [
        (&["up", "demo"][..], "start\n"),
        (&["ssh", "demo", "--start"][..], "start\nattach\n"),
    ] {
        let f = running_mapped()?;
        let files = container(&f, 1).join("s/files");
        check(command(&f, "local", &["down", "demo"]).output()?, true)?;
        assert!(!files.exists());
        let status = check(command(&f, "local", &["status", "demo"]).output()?, true)?;
        let mapping = format!("{} -> {DEST}", f.0.join("input").display());
        assert!(
            status
                .lines()
                .any(|line| line.contains("Secret mapping") && line.contains(&mapping)),
            "{status}"
        );
        fs::write(f.0.join("input"), "rotated")?;
        let restart = || command(&f, "local", args);
        let error = check(restart().env("FAULT", "short").output()?, false)?;
        assert!(error.contains("provision mapped secrets"), "{error}");
        assert!(!files.exists());
        assert_pending_start(&f)?;
        check(restart().output()?, true)?;
        assert_eq!(fs::read(files.join("config"))?, b"rotated");
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            format!("create\npost\nstart\n{suffix}")
        );
        assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("pendingHook"));
        assert_eq!(
            fs::read_to_string(container(&f, 1).join("starts"))?,
            "start\nstart\n"
        );
    }
    Ok(())
}

#[test]
fn update_content_and_dotfiles_see_the_published_generation() -> Result<()> {
    use super::super::fixture_git;
    let f = mapped_runtime()?;
    let repo = f.0.join(".local/share/sshpod/dotfiles");
    let url = "https://example.invalid/personal.git";
    fs::create_dir_all(&repo)?;
    fixture_git(&repo, &["init", "-q"])?;
    fixture_git(&repo, &["remote", "add", "origin", url])?;
    fs::write(
        repo.join("bootstrap.sh"),
        r#"cmp -s "$HOME/input" "$SECRETS_DIR/files/config" && echo dotfiles >> "$HOME/hooks""#,
    )?;
    fixture_git(&repo, &["add", "bootstrap.sh"])?;
    fixture_git(&repo, &["commit", "--no-gpg-sign", "-qm", "Personal setup"])?;
    let config = f.0.join("sshpod/config.yaml");
    let mut doc: Value = serde_saphyr::from_str(&fs::read_to_string(&config)?)?;
    object(&mut doc, "")?.insert(
        "targetOptions".into(),
        json!({"demo":{"local":{"dotfiles":{"repository":url,"script":"bootstrap.sh"}}}}),
    );
    fs::write(config, serde_saphyr::to_string(&doc)?)?;
    let path = f.0.join("project/.devcontainer.json");
    let mut project: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    object(&mut project, "")?.insert(
        "updateContentCommand".into(),
        json!(r#"cmp -s input "$SECRETS_DIR/files/config" && echo update >> hooks"#),
    );
    fs::write(path, project.to_string())?;
    check(map(&f, "local", "input", DEST)?, true)?;
    let up = || command(&f, "local", &["up", "demo"]);
    let error = check(up().env("FAULT", "short").output()?, false)?;
    assert!(error.contains("provision mapped secrets"), "{error}");
    assert!(!f.0.join("hooks").exists());
    check(up().output()?, true)?;
    assert_eq!(
        fs::read_to_string(f.0.join("hooks"))?,
        "create\nupdate\npost\ndotfiles\nstart\n"
    );
    Ok(())
}

#[test]
fn compose_mapping_registration_checks_the_physical_mount_before_delivery() -> Result<()> {
    use super::super::compose;
    let f = compose::fixture()?;
    let podman = f.0.join("custom podman");
    let runtime = fs::read_to_string(&podman)?.replace(
        "case \"$1 ${2-}\" in",
        r#"case "$1:${4-}" in
    info:*) echo false; exit 0 ;;
    container:*HostConfig.Tmpfs*) printf '["/run/sshpod-secrets",null]'; exit 0 ;;
    container:*ExitCode*)
        printf '{"Id":"%s","Status":"running","Running":true,"ExitCode":0,"StartedAt":"2026-01-01T00:00:00Z"}' "$CID"
        exit 0 ;;
    exec:*) case " $* " in
    *' sh file '*)
        printf 'ready\n'
        cat > "$HOME/delivered-compose-secret"
        exit 0 ;;
    *' sh verify '*|*' sh mapped '*|*' sh rm '*)
        printf 'mounts-v1 /run/sshpod-secrets\n1 0 0:3 / / rw - overlay overlay rw\n'
        if [ -f "$HOME/physical-tmpfs" ]; then
            printf '2 1 0:42 / /run/sshpod-secrets rw - tmpfs tmpfs rw\n'
        fi
        printf 'end\n'
        case " $* " in
            *' sh mapped '*)
                read -r manifest
                printf 'ready\n'
                read -r publish
                test "$publish" = publish
                echo published ;;
            *' sh rm '*)
                read -r manifest
                rm "$HOME/delivered-compose-secret"
                echo removed ;;
        esac
        exit 0 ;;
    esac ;;
esac
case "$1 ${2-}" in"#,
    );
    script(&podman, &runtime)?;
    fs::write(f.0.join("input"), CONTENT)?;
    check(compose::workspace_command(&f, "local", "up", &[])?, true)?;
    let missing = check(map(&f, "local", "input", DEST)?, false)?;
    assert!(
        missing.contains("require a dedicated, writable tmpfs"),
        "{missing}"
    );
    fs::write(f.0.join("physical-tmpfs"), "")?;
    check(map(&f, "local", "input", DEST)?, true)?;
    let config = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    assert!(config.contains("secret_mount:"), "{config}");
    assert!(!config.contains(std::str::from_utf8(CONTENT)?), "{config}");
    check(compose::workspace_command(&f, "local", "up", &[])?, true)?;
    let delivered = f.0.join("delivered-compose-secret");
    assert_eq!(fs::read(&delivered)?, CONTENT);
    unmap(&f, "local", DEST)?;
    check(
        compose::workspace_command(&f, "local", "ssh", &["--start"])?,
        true,
    )?;
    assert!(!delivered.exists());
    let config = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    assert!(!config.contains("secret_mount:"), "{config}");
    // With no mount registration, another attach must skip reconciliation.
    fs::remove_file(f.0.join("physical-tmpfs"))?;
    check(
        compose::workspace_command(&f, "local", "ssh", &["--start"])?,
        true,
    )?;
    Ok(())
}

#[test]
fn compose_rejects_unverified_mapping_edits_and_hand_edited_startup() -> Result<()> {
    use super::super::compose;
    let f = compose::fixture()?;
    fs::write(f.0.join("input"), CONTENT)?;
    check(compose::workspace_command(&f, "local", "up", &[])?, true)?;
    let config = f.0.join("sshpod/config.yaml");
    let saved = fs::read_to_string(&config)?;
    let reason = "Compose secret mappings require a dedicated, writable tmpfs at /run/sshpod-secrets on the selected service";
    let error = check(map(&f, "local", "input", DEST)?, false)?;
    assert!(error.contains(reason), "{error}");
    assert_eq!(fs::read_to_string(&config)?, saved);
    let mut doc: Value = serde_saphyr::from_str(&saved)?;
    object(&mut doc, "/targetOptions/demo/local")?.insert(
        "secretMappings".into(),
        json!([{"client":f.0.join("input"),"to":DEST}]),
    );
    fs::write(config, serde_saphyr::to_string(&doc)?)?;
    for (op, args) in [("up", &[][..]), ("ssh", &["--start"][..])] {
        let error = check(compose::workspace_command(&f, "local", op, args)?, false)?;
        assert!(error.contains(reason), "{error}");
    }
    Ok(())
}

fn running_unmapped() -> Result<Fixture> {
    let f = mapped_runtime()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine"}"#,
    )?;
    check(command(&f, "local", &["up", "demo"]).output()?, true)?;
    Ok(f)
}

#[test]
fn mapping_on_existing_container_requires_rebuild() -> Result<()> {
    let f = running_unmapped()?;
    check(command(&f, "local", &["down", "demo"]).output()?, true)?;
    check(map(&f, "local", "input", DEST)?, true)?;
    let config = f.0.join("sshpod/config.yaml");
    let saved = fs::read(&config)?;
    let original = container(&f, 1);
    let error = check(command(&f, "local", &["up", "demo"]).output()?, false)?;
    assert!(
        error.contains("sshpod rebuild demo --provider local"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(original.join("state"))?, "exited\n");
    assert_eq!(fs::read_to_string(original.join("starts"))?, "start\n");
    assert_eq!(fs::read(config)?, saved);
    assert!(!f.0.join("deliveries").exists());
    Ok(())
}

#[test]
fn mapping_on_running_container_requires_rebuild_even_after_rollback() -> Result<()> {
    let f = running_unmapped()?;
    check(map(&f, "local", "input", DEST)?, true)?;
    let error = check(command(&f, "local", &["up", "demo"]).output()?, false)?;
    assert!(
        error.contains("sshpod rebuild demo --provider local"),
        "{error}"
    );
    assert!(!f.0.join("deliveries").exists());
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","remoteUser":"123:456","updateRemoteUserUID":false,"onCreateCommand":"exit 1"}"#,
    )?;
    let error = check(command(&f, "local", &["rebuild", "demo"]).output()?, false)?;
    for message in [
        "onCreateCommand failed",
        "fix the replacement",
        "sshpod rebuild demo --provider local",
        "unmap",
        "sshpod up demo --provider local",
    ] {
        assert!(error.contains(message), "{error}");
    }
    assert!(!error.contains("retry delivery"), "{error}");
    let config = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    assert!(config.contains("pendingHook: postStart"));
    assert!(!config.contains("rebuild:"));
    Ok(())
}

fn map(f: &Fixture, provider: &str, file: &str, to: &str) -> Result<Output> {
    Ok(base(f, provider)
        .args([
            "secret",
            "map",
            "demo",
            file,
            "--to",
            to,
            "--provider",
            provider,
        ])
        .output()?)
}

fn unmap(f: &Fixture, provider: &str, to: &str) -> Result<()> {
    check(
        base(f, provider)
            .args([
                "secret",
                "unmap",
                "demo",
                "--to",
                to,
                "--provider",
                provider,
            ])
            .output()?,
        true,
    )?;
    Ok(())
}

#[test]
fn offline_edits_round_trip_only_paths_and_keep_other_targets() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("sshpod/config.yaml");
    let mut original: Value = serde_saphyr::from_str(&fs::read_to_string(&config)?)?;
    object(&mut original, "/workspaces/demo/targets/remote")?
        .insert("source".into(), json!("https://example.invalid/demo.git"));
    let options = json!({
        "gitRef":"topic",
        "dotfiles":{"repository":"https://example.invalid/personal.git","script":"bootstrap.sh"},
        "agentGenerations":[{"name":"0123456789abcdef0123456789abcdef","directory":"/run/user/1000/sshpod/0123456789abcdef0123456789abcdef"}]
    });
    object(&mut original, "")?.insert("targetOptions".into(), json!({"demo":{"remote":options}}));
    fs::write(&config, serde_saphyr::to_string(&original)?)?;
    let list = |provider| {
        check(
            base(&f, provider)
                .args(["secret", "maps", "demo", "--provider", provider])
                .output()?,
            true,
        )
    };
    for _ in 0..2 {
        check(map(&f, "remote", "input", DEST)?, true)?;
    }
    let client = f.0.join("input");
    assert_eq!(list("remote")?, format!("{} -> {DEST}\n", client.display()));
    assert_eq!(list("local")?, "");
    let saved = fs::read_to_string(&config)?;
    let document: Value = serde_saphyr::from_str(&saved)?;
    let mut expected = original.clone();
    object(&mut expected, "/targetOptions/demo/remote")?.insert(
        "secretMappings".into(),
        json!([{"client":client,"to":DEST}]),
    );
    assert_eq!(document, expected);
    assert!(!saved.contains("ephemeral-marker"));
    let error = check(map(&f, "remote", "empty", DEST)?, false)?;
    assert!(
        error.contains("secret destination already mapped to a different file"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(&config)?, saved);
    for _ in 0..2 {
        unmap(&f, "remote", DEST)?;
    }
    assert_eq!(
        serde_saphyr::from_str::<Value>(&fs::read_to_string(&config)?)?,
        original
    );
    assert!(!f.0.join("invocations").exists());
    assert!(!f.0.join("ssh-args").exists());
    Ok(())
}

#[test]
fn mapping_limits_apply_across_all_destinations() -> Result<()> {
    let f = fixture()?;
    let half = fs::File::create(f.0.join("half"))?;
    half.set_len(1 << 19)?;
    for n in 0..64 {
        let name = if n < 2 { "half" } else { "empty" };
        let to = format!("/run/sshpod-secrets/files/item-{n}");
        check(map(&f, "local", name, &to)?, true)?;
    }
    let config = f.0.join("sshpod/config.yaml");
    let saved = fs::read(&config)?;
    let error = check(map(&f, "local", "empty", DEST)?, false)?;
    assert!(error.contains("between 1 and 64"), "{error}");
    fs::write(f.0.join("one"), b"x")?;
    unmap(&f, "local", "/run/sshpod-secrets/files/item-63")?;
    let error = check(map(&f, "local", "one", DEST)?, false)?;
    assert!(error.contains("1 MiB total limit"), "{error}");
    check(
        map(&f, "local", "empty", "/run/sshpod-secrets/files/item-63")?,
        true,
    )?;
    assert_eq!(fs::read(&config)?, saved);
    assert!(!f.0.join("invocations").exists());
    Ok(())
}

#[test]
fn invalid_inputs_and_hand_edited_duplicates_are_rejected_offline() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&config)?;
    symlink("input", f.0.join("alias"))?;
    fs::File::create(f.0.join("big"))?.set_len((1 << 20) + 1)?;
    for (path, reason) in [
        ("alias", "without symlinks or parent traversal"),
        ("big", "1 MiB total limit"),
        ("project/../input", "without symlinks or parent traversal"),
    ] {
        let error = check(map(&f, "local", path, DEST)?, false)?;
        assert!(error.contains(reason), "{error}");
    }
    for path in [
        "relative",
        "/workspaces/demo/key",
        "/run/sshpod-agent/key",
        "/run/sshpod-secrets/files",
        "/run/sshpod-secrets/files/..",
        "/run/sshpod-secrets/files/a/b",
        "/run/sshpod-secrets/files/a;echo",
        "/run/sshpod-secrets/files/.sshpod-x",
    ] {
        let error = check(map(&f, "local", "input", path)?, false)?;
        assert!(
            error.contains("use --to /run/sshpod-secrets/files/<name>"),
            "{error}"
        );
    }
    assert_eq!(fs::read_to_string(&config)?, original);
    for (paths, reason) in [
        (vec!["relative"], "use an absolute client file path"),
        (
            vec!["/tmp/a", "/tmp/b"],
            "duplicate secret mapping destination",
        ),
    ] {
        let mut doc: Value = serde_saphyr::from_str(&original)?;
        let items = paths
            .iter()
            .map(|path| json!({"client":path,"to":DEST}))
            .collect::<Vec<_>>();
        doc.as_object_mut().context("config object")?.insert(
            "targetOptions".into(),
            json!({"demo":{"local":{"secretMappings":items}}}),
        );
        fs::write(&config, serde_saphyr::to_string(&doc)?)?;
        let error = check(
            base(&f, "local")
                .args(["secret", "maps", "demo", "--provider", "local"])
                .output()?,
            false,
        )?;
        assert!(error.contains(reason), "{error}");
    }
    assert!(!f.0.join("invocations").exists());
    Ok(())
}

use super::*;

#[test]
fn mapped_creation_rejects_a_workspace_folder_inside_the_reserved_tmpfs() -> Result<()> {
    let f = mapped_runtime()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/run/sshpod-secrets/work"}"#,
    )?;
    check(map(&f, "local", "input", DEST)?, true)?;
    let error = check(command(&f, "local", &["up", "demo"]).output()?, false)?;
    assert!(
        error.contains("overlaps the reserved secret directory"),
        "{error}"
    );
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

fn manual(f: &Fixture, operation: &str, path: &str) -> Result<Output> {
    let mut cli = base(f, "local");
    cli.args([
        "secret",
        operation,
        "demo",
        "--provider",
        "local",
        "--to",
        path,
    ]);
    if operation == "put" {
        cli.arg("input");
    }
    Ok(cli.output()?)
}

#[test]
fn manual_tmpfs_survives_recreation_and_allows_replacement_and_removal() -> Result<()> {
    let f = mapped_runtime()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","mounts":["type=tmpfs,destination=/run/sshpod-secrets,tmpfs-mode=0700,U=true"]}"#,
    )?;
    for action in ["up", "rebuild"] {
        check(command(&f, "local", &[action, "demo"]).output()?, true)?;
    }
    let current = container(&f, 2);
    assert!(!current.join("secret-user").exists());
    for name in ["app", "files"] {
        let path = format!("/run/sshpod-secrets/{name}");
        let link = current.join("s").join(name);
        for content in [CONTENT, b"replacement"] {
            fs::write(f.0.join("input"), content)?;
            check(manual(&f, "put", &path)?, true)?;
            let file = link.join("input");
            assert_eq!(fs::read(&file)?, content);
            assert_eq!(fs::metadata(file)?.permissions().mode() & 0o777, 0o600);
        }
        check(manual(&f, "rm", &path)?, true)?;
        assert!(!link.is_symlink());
    }
    assert_eq!(fs::read_to_string(current.join("state"))?, "running\n");
    check(map(&f, "local", "input", DEST)?, true)?;
    let error = check(command(&f, "local", &["rebuild", "demo"]).output()?, false)?;
    assert!(error.contains("reserved secret directory"), "{error}");
    Ok(())
}

#[test]
fn dedicated_mount_stays_reserved_after_last_unmap() -> Result<()> {
    let f = running_mapped()?;
    unmap(&f, "local", DEST)?;
    for operation in ["put", "rm"] {
        for path in ["/run/sshpod-secrets/files", "/var/run/sshpod-secrets/app"] {
            let error = check(manual(&f, operation, path)?, false)?;
            assert!(error.contains("reserved secret directory"), "{error}");
        }
    }
    assert_eq!(fs::read(container(&f, 1).join("s/files/config"))?, CONTENT);
    Ok(())
}

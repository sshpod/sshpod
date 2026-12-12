use std::{os::unix::fs::symlink, process::Command, sync::mpsc, thread, time::Duration};

use super::*;

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const BASE: &str = "services:\n  app: {image: alpine}\n";
const OVERRIDE: &str = "services:\n  app:\n    environment: {MODE: dev}\n";

fn checkout() -> Result<(Directory, String, String)> {
    let temp = Command::new("mktemp").arg("-d").output()?;
    ensure!(temp.status.success(), "mktemp failed");
    let directory =
        Directory(PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?);
    let root = directory.0.join("project");
    fs::create_dir_all(root.join(".devcontainer"))?;
    fs::write(root.join("compose.yaml"), BASE)?;
    fs::write(root.join(".devcontainer/compose.dev.yml"), OVERRIDE)?;
    let config = root.join(".devcontainer").display().to_string();
    let root = root.display().to_string();
    Ok((directory, root, config))
}

fn local() -> Executor {
    Executor::new(
        "local",
        &Provider::Local {
            podman: "podman".into(),
        },
    )
}

fn read(root: &str, config: &str, listed: &[&str]) -> Result<ComposeFiles> {
    let listed = listed
        .iter()
        .map(|entry| (*entry).to_owned())
        .collect::<Vec<_>>();
    ComposeFiles::read(&local(), root, config, &listed)
}

fn error<T>(result: Result<T>) -> String {
    result
        .map(|_| ())
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_default()
}

fn labels(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("dockerComposeFile[{index}] \"e{index}\""))
        .collect()
}

#[test]
fn resolves_entries_from_the_configuration_directory_in_order() -> Result<()> {
    let (_directory, root, config) = checkout()?;
    let files = read(&root, &config, &["../compose.yaml", "compose.dev.yml"])?;
    assert_eq!(
        files.paths(),
        [
            format!("{root}/compose.yaml"),
            format!("{root}/.devcontainer/compose.dev.yml")
        ]
    );
    assert!(files.single().is_none());
    let digest = |contents: &str| <[u8; 32]>::from(Sha256::digest(contents));
    assert_eq!(
        files.fingerprint_entries()?,
        [
            (0, "compose.yaml", digest(BASE)),
            (1, ".devcontainer/compose.dev.yml", digest(OVERRIDE))
        ]
    );
    let single = read(&root, &config, &["../compose.yaml"])?;
    assert_eq!(single.single().map(|(contents, _)| contents), Some(BASE));
    Ok(())
}

#[test]
fn keeps_duplicates_and_aliases_and_reads_each_canonical_file_once() -> Result<()> {
    let (_directory, root, config) = checkout()?;
    symlink(
        format!("{root}/compose.yaml"),
        format!("{root}/.devcontainer/alias.yaml"),
    )?;
    let files = read(
        &root,
        &config,
        &[
            "../compose.yaml",
            "./../compose.yaml",
            "alias.yaml",
            "compose.dev.yml",
        ],
    )?;
    assert_eq!(files.documents.len(), 2);
    let entries = files.fingerprint_entries()?;
    let relative = entries.iter().map(|(_, path, _)| *path).collect::<Vec<_>>();
    assert_eq!(
        relative,
        [
            "compose.yaml",
            "compose.yaml",
            "compose.yaml",
            ".devcontainer/compose.dev.yml"
        ]
    );
    // Spelling an entry differently does not change what is hashed.
    let respelled = read(
        &root,
        &config,
        &[&format!("{root}/compose.yaml"), "alias.yaml"],
    )?;
    let plain = read(&root, &config, &["../compose.yaml", "../compose.yaml"])?;
    assert_eq!(
        respelled.fingerprint_entries()?,
        plain.fingerprint_entries()?
    );
    Ok(())
}

#[test]
fn rejects_missing_escaping_and_irregular_entries_with_their_index() -> Result<()> {
    let (directory, root, config) = checkout()?;
    fs::write(directory.0.join("outside.yaml"), BASE)?;
    symlink(
        directory.0.join("outside.yaml"),
        format!("{root}/.devcontainer/escape.yaml"),
    )?;
    fs::write(format!("{config}/compose\n.yml"), BASE)?;
    symlink("compose\n.yml", format!("{config}/alias.yml"))?;
    let fifo = format!("{config}/pipe.yml");
    ensure!(
        Command::new("mkfifo").arg(&fifo).status()?.success(),
        "mkfifo failed"
    );
    for (listed, expected) in [
        (
            &["../compose.yaml", "missing.yml"][..],
            "dockerComposeFile[1] \"missing.yml\": file does not exist",
        ),
        (
            &["../compose.yaml", "escape.yaml"][..],
            "dockerComposeFile[1] \"escape.yaml\": must resolve to a file within the workspace checkout",
        ),
        (
            &["../../outside.yaml"][..],
            "dockerComposeFile[0] \"../../outside.yaml\": must resolve to a file within",
        ),
        (
            &["../compose.yaml", ".."][..],
            "dockerComposeFile[1] \"..\": must resolve to a file within",
        ),
        (
            &["../compose.yaml", "."][..],
            "dockerComposeFile[1] \".\": must be a regular file",
        ),
        (
            &["../compose.yaml", ""][..],
            "dockerComposeFile[1] \"\": must be a regular file",
        ),
        // Located from metadata: nothing waits for a writer.
        (
            &["../compose.yaml", "pipe.yml"][..],
            "dockerComposeFile[1] \"pipe.yml\": must be a regular file",
        ),
        (
            &["../compose.yaml", "alias.yml"][..],
            "dockerComposeFile[1] \"alias.yml\": resolved path contains control characters",
        ),
        // Real absence is missing; a file used as a directory cannot be resolved.
        (
            &["../compose.yaml", "missing/x.yml"][..],
            "dockerComposeFile[1] \"missing/x.yml\": file does not exist",
        ),
        (
            &["../compose.yaml", "compose.dev.yml/x"][..],
            "dockerComposeFile[1] \"compose.dev.yml/x\": could not resolve the path on the provider",
        ),
    ] {
        let message = error(read(&root, &config, listed));
        assert!(message.contains(expected), "{message}");
    }
    Ok(())
}

#[test]
fn control_characters_in_an_entry_fail_before_any_path_is_resolved() -> Result<()> {
    let (_directory, root, config) = checkout()?;
    for (entry, expected) in [
        (
            "compose\n.yml",
            r#"dockerComposeFile[1] "compose\n.yml": contains control characters"#,
        ),
        (
            "a\0b.yml",
            r#"dockerComposeFile[1] "a\0b.yml": contains control characters"#,
        ),
        (
            "tab\t.yml",
            r#"dockerComposeFile[1] "tab\t.yml": contains control characters"#,
        ),
    ] {
        // The root is missing, so anything past the entry check would fail differently.
        let message = error(read("/nonexistent", &config, &["../compose.yaml", entry]));
        assert_eq!(message, expected);
        let message = error(read(&root, &config, &["../compose.yaml", entry]));
        assert_eq!(message, expected);
    }
    Ok(())
}

#[test]
fn a_symlinked_checkout_records_the_same_entries() -> Result<()> {
    let (directory, root, config) = checkout()?;
    let linked = directory.0.join("linked");
    symlink(&root, &linked)?;
    let linked = linked.display().to_string();
    let listed = ["../compose.yaml", "compose.dev.yml"];
    let direct = read(&root, &config, &listed)?;
    let through = read(&linked, &format!("{linked}/.devcontainer"), &listed)?;
    assert_eq!(through.paths(), direct.paths());
    assert_eq!(
        through.fingerprint_entries()?,
        direct.fingerprint_entries()?
    );
    Ok(())
}

#[test]
fn a_fifo_at_the_read_boundary_fails_without_waiting_for_a_writer() -> Result<()> {
    let (directory, _, _) = checkout()?;
    let fifo = directory.0.join("compose.fifo");
    ensure!(
        Command::new("mkfifo").arg(&fifo).status()?.success(),
        "mkfifo failed"
    );
    let path = fifo.display().to_string();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(error(read_local(&path, 16))));
    // A blocking open would wait here for a writer that never comes.
    let message = receiver
        .recv_timeout(Duration::from_secs(30))
        .context("reading a FIFO blocked")?;
    assert_eq!(message, "not a regular file");
    Ok(())
}

#[test]
fn validates_every_document_including_later_overrides() -> Result<()> {
    let (_directory, root, config) = checkout()?;
    for (contents, expected) in [
        (
            "services:\n  db: {container_name: fixed}\n",
            "Compose container_name is not supported",
        ),
        ("include: [x.yaml]\n", "Compose include is not supported"),
        (
            "services:\n  app: {extends: {service: db}}\n",
            "Compose extends is not supported",
        ),
        (
            "services: {}\n---\nservices: {}\n",
            "must contain a single YAML document",
        ),
        (
            "services: {}\n---\nnull\n",
            "must contain a single YAML document",
        ),
    ] {
        fs::write(format!("{config}/compose.dev.yml"), contents)?;
        let message = error(read(
            &root,
            &config,
            &["../compose.yaml", "compose.dev.yml"],
        ));
        assert!(
            message.starts_with(&format!(
                "dockerComposeFile[1] \"compose.dev.yml\": {expected}"
            )),
            "{message}"
        );
    }
    fs::write(
        format!("{config}/compose.dev.yml"),
        [b"services: {}\n# ".as_slice(), &[0xff]].concat(),
    )?;
    let message = error(read(
        &root,
        &config,
        &["../compose.yaml", "compose.dev.yml"],
    ));
    // Fixed text: no decoder offsets.
    assert_eq!(
        message,
        "dockerComposeFile[1] \"compose.dev.yml\": file is not valid UTF-8"
    );
    Ok(())
}

#[test]
fn limits_count_and_size_across_every_occurrence() -> Result<()> {
    let (_directory, root, config) = checkout()?;
    // The count is checked before any path is resolved.
    let many = vec!["missing.yml"; MAX_FILES + 1];
    let message = error(read(&root, &config, &many));
    assert!(
        message.contains("lists 17 files; sshpod accepts at most 16"),
        "{message}"
    );
    read(&root, &config, &vec!["../compose.yaml"; MAX_FILES])?;

    let mut large = BASE.to_owned();
    large.push('#');
    large.push_str(&"x".repeat(MAX_FILE_BYTES - large.len() - 1));
    large.push('\n');
    fs::write(format!("{root}/large.yaml"), &large)?;
    let four = vec!["../large.yaml"; 4];
    read(&root, &config, &four)?;
    let mut five = four;
    five.push("compose.dev.yml");
    let message = error(read(&root, &config, &five));
    assert_eq!(
        message,
        "dockerComposeFile[4] \"compose.dev.yml\": dockerComposeFile entries exceed the 4 MiB limit in total"
    );

    large.push('x');
    fs::write(format!("{root}/large.yaml"), &large)?;
    let message = error(read(&root, &config, &["../large.yaml"]));
    assert!(
        message.contains("[0] \"../large.yaml\": exceeds the 1 MiB limit"),
        "{message}"
    );
    Ok(())
}

#[test]
fn enforces_the_aggregate_while_reading_when_sizes_were_understated() {
    // Every file was reported small, but each read returns 1 MiB.
    let mut large = BASE.to_owned();
    large.push('#');
    large.push_str(&"x".repeat(MAX_FILE_BYTES - large.len() - 1));
    large.push('\n');
    let mut files = ComposeFiles::new("/src".into(), MAX_FILES);
    let mut remaining = MAX_TOTAL_BYTES;
    let mut fetched = Vec::new();
    let mut failure = None;
    for index in 0..MAX_FILES {
        let result = files.load(
            &format!("dockerComposeFile[{index}] \"{index}.yaml\""),
            format!("/src/{index}.yaml"),
            &mut remaining,
            |path, limit| {
                fetched.push((path.to_owned(), limit));
                Ok(large.as_bytes().iter().copied().take(limit).collect())
            },
        );
        if let Err(error) = result {
            failure = Some(format!("{error:#}"));
            break;
        }
    }
    assert_eq!(
        failure.as_deref(),
        Some(
            "dockerComposeFile[4] \"4.yaml\": dockerComposeFile entries exceed the 4 MiB limit in total"
        )
    );
    // The fifth read asks for one byte past the exhausted budget; nothing later is fetched.
    let limits = fetched.iter().map(|(_, limit)| *limit).collect::<Vec<_>>();
    assert_eq!(
        limits,
        [MAX_FILE_BYTES + 1; 4]
            .into_iter()
            .chain([1])
            .collect::<Vec<_>>()
    );

    // Repeated occurrences are charged without another read.
    let mut files = ComposeFiles::new("/src".into(), MAX_FILES);
    let mut remaining = MAX_TOTAL_BYTES;
    let mut reads = 0;
    let mut outcome = Ok(());
    for index in 0..5 {
        outcome = files.load(
            &format!("dockerComposeFile[{index}] \"same.yaml\""),
            "/src/same.yaml".into(),
            &mut remaining,
            |_, limit| {
                reads += 1;
                Ok(large.as_bytes().iter().copied().take(limit).collect())
            },
        );
        if outcome.is_err() {
            break;
        }
    }
    assert_eq!(
        error(outcome),
        "dockerComposeFile[4] \"same.yaml\": dockerComposeFile entries exceed the 4 MiB limit in total"
    );
    assert_eq!((reads, files.entries.len()), (1, 4));
}

#[test]
fn the_resolution_limit_holds_sixteen_records_of_maximum_length() -> Result<()> {
    // Linux PATH_MAX counts the terminating NUL, so a path has at most 4095
    // bytes. The largest size field is the 20 digits of u64::MAX.
    let root = format!("/{}", "r".repeat(4094));
    let mut output = format!("{root}\0").into_bytes();
    let mut expected = Vec::with_capacity(MAX_FILES);
    for index in 0..MAX_FILES {
        let name = format!("{index:02}");
        let path = format!("/{}/{name}", "p".repeat(4095 - 2 - name.len()));
        assert_eq!(path.len(), 4095);
        output.extend_from_slice(format!("file\0{path}\0{}\0", u64::MAX).as_bytes());
        expected.push(Located::File(path, u64::MAX));
    }
    assert!(output.len() > 64 * 1024, "{}", output.len());
    assert!(output.len() <= RESOLUTION_LIMIT, "{}", output.len());
    assert_eq!(
        decode_located(&output, &labels(MAX_FILES))?,
        (root, expected)
    );
    Ok(())
}

#[test]
fn decodes_remote_records_strictly() -> Result<()> {
    let output =
        b"/src\0file\0/src/compose.yaml\x0042\0missing\0\0\0other\0/src/dir\0\0error\0\0\0";
    assert_eq!(
        decode_located(output, &labels(4))?,
        (
            "/src".to_owned(),
            vec![
                Located::File("/src/compose.yaml".into(), 42),
                Located::Missing,
                Located::Other("/src/dir".into()),
                Located::Unresolved,
            ]
        )
    );
    for (output, count) in [
        (&b"/src\0file\0/src/a\x0042\0"[..], 2),
        (&b"src\0missing\0\0\0"[..], 1),
        (&b"/src/\0missing\0\0\0"[..], 1),
        (&b"/src/../x\0missing\0\0\0"[..], 1),
        (&b"/s\xffrc\0missing\0\0\0"[..], 1),
        (&b"/src\0missing\0/src/a\0\0"[..], 1),
        (&b"/src\0file\0/src/a\0-1\0"[..], 1),
        (&b"/src\0file\0/src/a\0 42\0"[..], 1),
        (&b"/src\0missing\0\0"[..], 1),
        (&b"/src\0missing\0\0\0extra"[..], 1),
    ] {
        assert!(
            decode_located(output, &labels(count)).is_err(),
            "{output:?}"
        );
    }
    Ok(())
}

#[test]
fn remote_records_name_the_entry_and_must_be_canonical() {
    for (record, expected) in [
        (
            &b"file\0/src/\xffa\x0042\0"[..],
            "dockerComposeFile[1] \"e1\": resolved path is not UTF-8",
        ),
        (
            b"file\0/src/../outside/base.yml\x0042\0",
            "dockerComposeFile[1] \"e1\": resolved path is not canonical",
        ),
        (
            b"file\0/src/./a.yml\x0042\0",
            "dockerComposeFile[1] \"e1\": resolved path is not canonical",
        ),
        (
            b"other\0/src//dir\0\0",
            "dockerComposeFile[1] \"e1\": resolved path is not canonical",
        ),
        (
            b"file\0relative.yml\x0042\0",
            "dockerComposeFile[1] \"e1\": resolved path is not canonical",
        ),
    ] {
        let output = [b"/src\0missing\0\0\0".as_slice(), record].concat();
        let message = error(decode_located(&output, &labels(2)));
        assert_eq!(message, expected);
    }
    assert!(canonical_form("/"));
    assert!(canonical_form("/src/a b/c.yml"));
}

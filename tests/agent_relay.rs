//! Exercise the invocation-owned helper with real Unix sockets, not an SSH agent.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Result<Self> {
        // Under /tmp: a long $TMPDIR, as on macOS, overflows socket paths.
        let output = Command::new("mktemp")
            .args(["-d", "/tmp/sshpod-test.XXXXXXXXXX"])
            .output()?;
        ensure!(output.status.success(), "mktemp failed");
        Ok(Self(PathBuf::from(
            String::from_utf8(output.stdout)?.trim(),
        )))
    }
    fn relay(&self, private: bool) -> Result<Child> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sshpod"));
        cmd.arg("agent-relay")
            .arg(self.0.join("relay"))
            .env("SSH_AUTH_SOCK", self.0.join("agent"));
        if private {
            cmd.arg("--private");
        }
        Ok(cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn receive(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let size = usize::try_from(u32::from_be_bytes(length))?;
    ensure!(size <= 1024);
    let mut message = vec![0; size];
    stream.read_exact(&mut message)?;
    Ok(message)
}
fn reply(stream: &mut UnixStream, bytes: &[u8]) -> Result<()> {
    stream.write_all(&u32::try_from(bytes.len())?.to_be_bytes())?;
    Ok(stream.write_all(bytes)?)
}
fn connect(path: &Path) -> Result<UnixStream> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    Ok(stream)
}

#[test]
fn relay_filters_operations_bounds_peers_and_revokes_on_eof() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("relay");
    let identities = [12, 0, 0, 0, 0];
    for private in [true, false] {
        let listener = UnixListener::bind(f.0.join("agent"))?;
        let worker = thread::spawn(move || -> Result<()> {
            for commands in [vec![11], vec![11, 13]] {
                let (mut stream, _) = listener.accept()?;
                for operation in commands {
                    let request = receive(&mut stream)?;
                    assert_eq!(request.first(), Some(&operation));
                    reply(
                        &mut stream,
                        if operation == 11 {
                            &identities
                        } else {
                            &[14, 1, 2]
                        },
                    )?;
                }
                stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                assert_eq!(stream.read(&mut [0])?, 0);
            }
            Ok(())
        });
        let mut relay = f.relay(private)?;
        let mut ready = String::new();
        BufReader::new(relay.stdout.take().context("missing stdout")?).read_line(&mut ready)?;
        assert_eq!(ready, "ready\n");
        assert_eq!(
            fs::metadata(&path)?.permissions().mode() & 0o777,
            if private { 0o600 } else { 0o666 }
        );
        let mut client = connect(&path)?;
        reply(&mut client, &[11])?;
        assert_eq!(receive(&mut client)?, identities);
        for forbidden in [17, 18, 19, 22, 23, 27] {
            reply(&mut client, &[forbidden])?;
            assert_eq!(receive(&mut client)?, [5]);
        }
        reply(&mut client, &[13, 0, 0, 0, 1, 1, 0, 0, 0, 1, 2, 0, 0, 0, 0])?;
        assert_eq!(receive(&mut client)?, [14, 1, 2]);
        // Reuse this upstream connection so a missing parser check cannot
        // masquerade as a disconnect caused by a missing upstream listener.
        reply(&mut client, &[13, 0, 0, 0, 1, 1, 0, 0, 0, 1, 2, 0, 0, 0])?;
        assert_eq!(client.read(&mut [0])?, 0);
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
        for invalid in [0, 262_145_u32] {
            let mut client = connect(&path)?;
            client.write_all(&invalid.to_be_bytes())?;
            assert_eq!(client.read(&mut [0])?, 0);
        }
        let mut peers = Vec::new();
        for _ in 0..64 {
            let mut peer = connect(&path)?;
            reply(&mut peer, &[17])?;
            assert_eq!(receive(&mut peer)?, [5]);
            peers.push(peer);
        }
        let mut extra = connect(&path)?;
        assert_eq!(extra.read(&mut [0])?, 0);
        drop(relay.stdin.take());
        assert!(relay.wait()?.success());
        for mut peer in peers {
            assert_eq!(peer.read(&mut [0])?, 0);
        }
        assert!(!path.exists());
        fs::remove_file(f.0.join("agent"))?;
    }
    Ok(())
}

#[test]
fn dead_upstream_never_publishes_a_listener() -> Result<()> {
    let f = Fixture::new()?;
    drop(UnixListener::bind(f.0.join("agent"))?);
    let output = f.relay(false)?.wait_with_output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, b"");
    assert!(!f.0.join("relay").exists());
    Ok(())
}

//! One foreground helper process per lease. Returning from `run` exits that
//! process, closing even connections blocked waiting for user confirmation.

use anyhow::{Context, Result, ensure};
use rustix::event::{PollFd, PollFlags, poll};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{
        fs::FileTypeExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

const LIMIT: usize = 256 * 1024;

fn frame(stream: &mut UnixStream) -> Result<Vec<u8>> {
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let size = usize::try_from(u32::from_be_bytes(header))?;
    ensure!((1..=LIMIT).contains(&size), "invalid agent frame length");
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn send(stream: &mut UnixStream, bytes: &[u8]) -> Result<()> {
    stream.write_all(&u32::try_from(bytes.len())?.to_be_bytes())?;
    stream.write_all(bytes)?;
    Ok(())
}

fn serve(mut client: UnixStream, path: &Path) -> Result<()> {
    let mut agent = None;
    loop {
        let request = frame(&mut client)?;
        if matches!(request.first(), Some(11 | 13)) {
            ensure!(valid_request(&request), "malformed agent request");
            let upstream = match &mut agent {
                Some(socket) => socket,
                None => agent.insert(UnixStream::connect(path)?),
            };
            send(upstream, &request)?;
            send(&mut client, &frame(upstream)?)?;
        } else {
            send(&mut client, &[5])?;
        }
    }
}

fn string(input: &[u8]) -> Option<&[u8]> {
    let (size, rest) = input.split_first_chunk::<4>()?;
    rest.get(usize::try_from(u32::from_be_bytes(*size)).ok()?..)
}

fn valid_request(request: &[u8]) -> bool {
    match request {
        [11] => true,
        [13, payload @ ..] => string(payload)
            .and_then(string)
            .is_some_and(|flags| flags.len() == 4),
        _ => false,
    }
}

fn identities(message: &[u8]) -> bool {
    let [12, payload @ ..] = message else {
        return false;
    };
    let Some((count, mut rest)) = payload.split_first_chunk::<4>() else {
        return false;
    };
    for _ in 0..u32::from_be_bytes(*count) {
        let Some(next) = string(rest).and_then(string) else {
            return false;
        };
        rest = next;
    }
    rest.is_empty()
}

fn preflight(path: &Path) -> Result<()> {
    super::paths::socket_path(path)?;
    ensure!(
        fs::metadata(path)?.file_type().is_socket(),
        "SSH_AUTH_SOCK is not a socket"
    );
    let mut agent = UnixStream::connect(path)?;
    agent.set_read_timeout(Some(Duration::from_secs(3)))?;
    agent.set_write_timeout(Some(Duration::from_secs(3)))?;
    send(&mut agent, &[11])?;
    ensure!(
        identities(&frame(&mut agent)?),
        "agent refused to list identities"
    );
    Ok(())
}

struct Unlink<'a>(&'a Path);
impl Drop for Unlink<'_> {
    fn drop(&mut self) {
        // The generation may already have been removed by workspace deletion.
        let _ = fs::remove_file(self.0);
    }
}

pub(crate) fn run(path: &Path, private: bool) -> Result<()> {
    let upstream = PathBuf::from(env::var_os("SSH_AUTH_SOCK").context("SSH_AUTH_SOCK is unset")?);
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let probe_path = upstream.clone();
    // A blocking Unix connect (full backlog) or a trickling response can
    // exceed per-read timeouts. The process exits on a whole-probe timeout.
    thread::Builder::new().spawn(move || {
        let _ = sender.send(preflight(&probe_path));
    })?;
    receiver
        .recv_timeout(Duration::from_secs(4))
        .context("client SSH agent probe timed out")??;
    super::paths::socket_path(path)?;
    // Set the mode at bind time: a chmod by pathname after bind could
    // follow a link substituted from inside the writable container mount.
    rustix::process::umask(rustix::fs::Mode::from_bits_truncate(if private {
        0o177
    } else {
        0o111
    }));
    let listener = UnixListener::bind(path)?;
    let _unlink = Unlink(path);
    let stdin = io::stdin();
    io::stdout().lock().write_all(b"ready\n")?;
    let mut workers = Vec::<thread::JoinHandle<()>>::new();
    loop {
        let mut events = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(&listener, PollFlags::IN),
        ];
        if let Err(error) = poll(&mut events, None) {
            if error == rustix::io::Errno::INTR {
                continue;
            }
            return Err(error.into());
        }
        let [lifetime, incoming] = events;
        if !lifetime.revents().is_empty() {
            return Ok(());
        }
        if !incoming.revents().is_empty() {
            let socket = match listener.accept() {
                Ok((socket, _)) => socket,
                Err(error) if retry_accept(&error) => {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            workers.retain(|worker| !worker.is_finished());
            if workers.len() < 64 {
                let path = upstream.clone();
                workers.push(thread::Builder::new().spawn(move || {
                    // A malformed frame or disconnect closes this peer only.
                    let _ = serve(socket, &path);
                })?);
            }
        }
    }
}

fn retry_accept(error: &io::Error) -> bool {
    use rustix::io::Errno;
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::ConnectionAborted
    ) || [Errno::MFILE, Errno::NFILE, Errno::NOBUFS, Errno::NOMEM]
        .iter()
        .any(|e| Some(e.raw_os_error()) == error.raw_os_error())
}

pub(super) fn probe_socket() -> rustix::io::Result<rustix::fd::OwnedFd> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, socket_with};

    #[cfg(not(target_vendor = "apple"))]
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    #[cfg(target_vendor = "apple")]
    let flags = SocketFlags::empty();

    let socket = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
    #[cfg(target_vendor = "apple")]
    {
        use rustix::{
            fs::{OFlags, fcntl_getfl, fcntl_setfl},
            io::{FdFlags, fcntl_setfd},
        };
        // Lease setup does not spawn children concurrently with the probe.
        fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
        fcntl_setfl(&socket, fcntl_getfl(&socket)? | OFlags::NONBLOCK)?;
    }
    Ok(socket)
}

pub(super) fn clean_stale(directory: &Path, prefix: &str) -> Result<()> {
    use rustix::net::{SocketAddrUnix, connect};
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_socket()
            || !entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_prefix(prefix))
                .and_then(|s| s.strip_suffix(".sock"))
                .is_some_and(super::paths::valid_hex)
        {
            continue;
        }
        let socket = probe_socket()?;
        if connect(socket, &SocketAddrUnix::new(entry.path())?)
            == Err(rustix::io::Errno::CONNREFUSED)
            && match fs::symlink_metadata(entry.path()) {
                Ok(meta) => {
                    meta.file_type().is_socket()
                        && meta
                            .modified()?
                            .elapsed()
                            .is_ok_and(|age| age > Duration::from_secs(60))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            }
            && let Err(error) = fs::remove_file(entry.path())
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::retry_accept;
    use rustix::io::Errno;

    #[test]
    fn probe_socket_is_nonblocking_and_close_on_exec() -> rustix::io::Result<()> {
        use rustix::{
            fs::{OFlags, fcntl_getfl},
            io::{FdFlags, fcntl_getfd},
        };
        let socket = super::probe_socket()?;
        assert!(fcntl_getfd(&socket)?.contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfl(&socket)?.contains(OFlags::NONBLOCK));
        Ok(())
    }

    #[test]
    fn interrupted_connections_and_resource_shortages_are_retryable() {
        for error in [
            Errno::INTR,
            Errno::AGAIN,
            Errno::CONNABORTED,
            Errno::MFILE,
            Errno::NFILE,
            Errno::NOBUFS,
            Errno::NOMEM,
        ] {
            assert!(retry_accept(&error.into()), "{error}");
        }
        assert!(!retry_accept(&Errno::BADF.into()));
    }
}

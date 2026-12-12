use std::{
    io::{self, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    process::Child,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use signal_hook::{
    consts::signal::{SIGCHLD, SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};

use super::{Relay, settings::Binding};
use crate::provider::Executor;

const MAX_PEERS: usize = 64;

struct Port {
    listener: TcpListener,
    address: SocketAddr,
    command: Vec<String>,
}

enum Event {
    Connection(usize, TcpStream),
    Failure(io::Error),
    Reap,
    Stop,
}

pub(super) fn serve(
    executor: &Executor,
    exec: &[String],
    relay: Relay,
    bindings: &[Binding],
    diagnostics: &mut impl Write,
) -> Result<()> {
    let ports: Vec<_> = bindings
        .iter()
        .map(|binding| {
            let listener = bind(binding)?;
            let address = listener.local_addr()?;
            Ok(Port {
                listener,
                address,
                command: relay.command(exec, binding),
            })
        })
        .collect::<Result<_>>()?;
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP, SIGCHLD])?;
    let handle = signals.handle();
    let stopping = AtomicBool::new(false);
    thread::scope(|scope| {
        let (sender, receiver) = sync_channel(MAX_PEERS);
        let mut peers = Vec::new();
        let outcome = (|| {
            let notify = sender.clone();
            let flag = &stopping;
            thread::Builder::new().spawn_scoped(scope, move || {
                for sig in signals.forever() {
                    if sig == SIGCHLD {
                        if notify.send(Event::Reap).is_err() {
                            break;
                        }
                    } else {
                        flag.store(true, Ordering::Release);
                        let _closed = notify.send(Event::Stop);
                        break;
                    }
                }
            })?;
            for (i, port) in ports.iter().enumerate() {
                let notify = sender.clone();
                let flag = &stopping;
                thread::Builder::new().spawn_scoped(scope, move || {
                    accept(&port.listener, i, &notify, flag);
                })?;
            }
            for (port, binding) in ports.iter().zip(bindings) {
                if !binding.silent {
                    write!(
                        diagnostics,
                        "Forwarding {}://{} -> {}:{}",
                        binding.scheme, port.address, binding.host, binding.port
                    )?;
                    if let Some(label) = &binding.label {
                        write!(diagnostics, " ({label:?})")?;
                    }
                    writeln!(diagnostics)?;
                }
            }
            drop(sender);
            relay_connections(
                &receiver,
                &stopping,
                executor,
                &ports,
                &mut peers,
                diagnostics,
            )
        })();
        stopping.store(true, Ordering::Release);
        drop(receiver);
        handle.close();
        // Wake blocking accept calls. Listeners stay bound until these threads
        // finish, so a new process cannot accidentally receive a wakeup.
        for port in &ports {
            let _wakeup = TcpStream::connect_timeout(&port.address, Duration::from_millis(250));
        }
        close_peers(&mut peers);
        outcome
    })
}

fn bind(binding: &Binding) -> Result<TcpListener> {
    match TcpListener::bind((Ipv4Addr::LOCALHOST, binding.local)) {
        Ok(listener) => Ok(listener),
        Err(e) if binding.elevate && e.kind() == io::ErrorKind::PermissionDenied => {
            bail!(
                "cannot bind local port {}: {e}; select an unprivileged local port explicitly",
                binding.local
            )
        }
        Err(e)
            if !binding.exact
                && matches!(
                    e.kind(),
                    io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                ) =>
        {
            Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?)
        }
        Err(e) => Err(e).with_context(|| {
            format!(
                "cannot bind 127.0.0.1:{}; choose a free local port",
                binding.local
            )
        }),
    }
}

fn accept(listener: &TcpListener, id: usize, sender: &SyncSender<Event>, stopping: &AtomicBool) {
    while !stopping.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((sock, _)) => {
                if sender.send(Event::Connection(id, sock)).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                let _closed = sender.send(Event::Failure(e));
                return;
            }
        }
    }
}

struct Peer {
    socket: TcpStream,
    child: Child,
}

impl Drop for Peer {
    fn drop(&mut self) {
        // On error paths as well as normal shutdown, reap every spawned client.
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _closed = self.socket.shutdown(Shutdown::Both);
            let _killed = self.child.kill();
            let _waited = self.child.wait();
        }
    }
}

fn relay_connections(
    events: &Receiver<Event>,
    stopping: &AtomicBool,
    executor: &Executor,
    ports: &[Port],
    peers: &mut Vec<Peer>,
    diagnostics: &mut impl Write,
) -> Result<()> {
    while !stopping.load(Ordering::Acquire) {
        match events.recv()? {
            Event::Stop => break,
            Event::Failure(error) => return Err(error).context("accept loopback connection"),
            Event::Reap => {
                let mut index = 0;
                while let Some(peer) = peers.get_mut(index) {
                    match peer.child.try_wait() {
                        Ok(None) => index += 1,
                        Ok(Some(status)) => {
                            peers.swap_remove(index);
                            if !status.success() {
                                writeln!(diagnostics, "Port relay exited with {status}")?;
                            }
                        }
                        Err(error) => {
                            peers.swap_remove(index);
                            writeln!(diagnostics, "Could not reap port relay: {error}")?;
                        }
                    }
                }
            }
            Event::Connection(id, socket) => {
                if peers.len() == MAX_PEERS {
                    writeln!(
                        diagnostics,
                        "Port forwarding reached its limit of {MAX_PEERS} connections"
                    )?;
                    continue;
                }
                let port = ports.get(id).context("unknown forwarding listener")?;
                match executor.stream(&port.command, &socket) {
                    Ok(child) => peers.push(Peer { socket, child }),
                    Err(error) => {
                        writeln!(
                            diagnostics,
                            "Port relay on {} failed: {error:#}",
                            port.address
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn close_peers(peers: &mut Vec<Peer>) {
    // Disconnect every socket first, letting SSH send EOF to all relays at
    // once. An idle or unreachable remote cannot hold up foreground shutdown.
    for peer in &*peers {
        let _closed = peer.socket.shutdown(Shutdown::Both);
    }
    let deadline = Instant::now() + Duration::from_millis(750);
    while !peers.is_empty() && Instant::now() < deadline {
        peers.retain_mut(|p| !matches!(p.child.try_wait(), Ok(Some(_))));
        if !peers.is_empty() {
            thread::sleep(Duration::from_millis(25));
        }
    }
    peers.clear();
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, Read},
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        process::Command,
        time::Instant,
    };

    use anyhow::{Context, ensure};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    use super::{
        AtomicBool, Binding, Duration, Event, Executor, Ipv4Addr, Port, Result, Shutdown,
        TcpListener, TcpStream, Write, bind, close_peers, relay_connections, sync_channel, thread,
    };
    use crate::provider::Provider;

    #[test]
    fn port_conflict_uses_a_fallback_only_when_allowed() -> Result<()> {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = occupied.local_addr()?.port();
        let mut binding = Binding {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port,
            local: port,
            exact: false,
            label: None,
            scheme: "tcp",
            silent: false,
            elevate: false,
        };
        let fallback = bind(&binding)?.local_addr()?;
        assert!(fallback.ip().is_loopback());
        assert_ne!(fallback.port(), port);

        binding.exact = true;
        let Err(error) = bind(&binding) else {
            anyhow::bail!("an exact mapping must report the occupied port");
        };
        assert!(error.to_string().contains("choose a free local port"));
        Ok(())
    }

    struct TempDirectory(PathBuf);

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _removed = fs::remove_dir_all(&self.0);
        }
    }

    /// Wait for bytes or EOF, retaining one deadline across partial reads.
    fn read_until(
        stream: &mut TcpStream,
        bytes: &mut [u8],
        deadline: Instant,
    ) -> io::Result<usize> {
        stream.set_nonblocking(true)?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay did not send bytes or EOF before the deadline",
                ));
            }
            // Keep one deadline across readiness waits and partial reads,
            // without changing SO_RCVTIMEO for each read.
            let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
            match poll(&mut [PollFd::new(&*stream, PollFlags::IN)], Some(&timeout)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
            match stream.read(bytes) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                result => return result,
            }
        }
    }

    #[test]
    fn relay_recovers_from_spawn_failure_and_streams_binary_data() -> Result<()> {
        const ISOLATED: &str = "SSHPOD_RELAY_FIXTURE_PROCESS";
        if std::env::var_os(ISOLATED).is_none() {
            // A fork in any other test temporarily owns every open socket,
            // even with CLOEXEC. Exercise the real relay in its own process
            // so EOF and half-close assertions have no unrelated fd owners.
            let output = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "workspace::forward::listeners::tests::relay_recovers_from_spawn_failure_and_streams_binary_data",
                    "--nocapture",
                ])
                .env(ISOLATED, "1")
                .output()?;
            ensure!(
                output.status.success(),
                "isolated relay failed ({}):\n{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }
        relay_round_trip()
    }

    fn relay_round_trip() -> Result<()> {
        let created = Command::new("mktemp").arg("-d").output()?;
        ensure!(created.status.success(), "could not create relay fixture");
        let directory = TempDirectory(PathBuf::from(String::from_utf8(created.stdout)?.trim()));
        let program = directory.0.join("podman");
        let executor = Executor::new(
            "fixture",
            &Provider::Local {
                podman: program.clone(),
            },
        );
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let acceptor = listener.try_clone()?;
        let (send, events) = sync_channel(2);
        let ports = [Port {
            listener,
            address,
            command: Vec::new(),
        }];
        let payload = [0, 255, b'\n'];

        thread::scope(|scope| -> Result<()> {
            let relay = scope.spawn(move || {
                let mut peers = Vec::new();
                let mut diagnostics = Vec::new();
                relay_connections(
                    &events,
                    &AtomicBool::new(false),
                    &executor,
                    &ports,
                    &mut peers,
                    &mut diagnostics,
                )?;
                close_peers(&mut peers);
                Ok::<_, anyhow::Error>(diagnostics)
            });
            let connect = || -> Result<TcpStream> {
                let client = TcpStream::connect(address)?;
                let (socket, _) = acceptor.accept()?;
                send.send(Event::Connection(0, socket))?;
                Ok(client)
            };
            let round_trip = (|| -> Result<_> {
                let deadline = Instant::now() + Duration::from_secs(60);
                assert_eq!(
                    read_until(&mut connect()?, &mut [0], deadline)
                        .context("read EOF after failed relay spawn")?,
                    0
                );
                // Multicall coreutils reject a cat symlink invoked as "podman".
                fs::write(&program, "#!/bin/sh\nexec /bin/cat \"$@\"\n")?;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
                let mut client = connect()?;
                client
                    .write_all(&payload)
                    .context("write binary relay payload")?;
                client
                    .shutdown(Shutdown::Write)
                    .context("half-close relay client")?;
                let mut echoed = [0; 3];
                let mut pending = echoed.as_mut_slice();
                while !pending.is_empty() {
                    let count = read_until(&mut client, pending, deadline)
                        .context("read binary relay response")?;
                    ensure!(count != 0, "relay closed before echoing the full payload");
                    pending = pending
                        .get_mut(count..)
                        .context("read exceeded the buffer")?;
                }
                Ok((client, echoed))
            })();
            let stopped = send.send(Event::Stop);
            let diagnostics = relay
                .join()
                .map_err(|_| anyhow::anyhow!("relay thread panicked"))??;
            stopped?;
            let (mut client, echoed) = round_trip?;
            assert!(String::from_utf8(diagnostics)?.contains("could not start port relay"));
            assert_eq!(echoed, payload);
            assert_eq!(
                read_until(
                    &mut client,
                    &mut [0],
                    Instant::now() + Duration::from_secs(60)
                )?,
                0
            );
            Ok(())
        })
    }
}

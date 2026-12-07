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
                    if let Some(status) = peer.child.try_wait()? {
                        peers.swap_remove(index);
                        if !status.success() {
                            writeln!(diagnostics, "Port relay exited with {status}")?;
                        }
                    } else {
                        index += 1;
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
                let child = executor.stream(&port.command, &socket)?;
                peers.push(Peer { socket, child });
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

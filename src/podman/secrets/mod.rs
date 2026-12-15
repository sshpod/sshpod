//! Session-user execution. Only the per-file process can receive binary input.
mod protocol;
pub(crate) use protocol::{DESTINATIONS, destinations};

use std::{
    fmt::{self, Write},
    time::{Duration, Instant},
};

use crate::{
    file_manifest::{Payload, absolute},
    identity::Selector,
    provider::{Conversation, Deadline, Executor, WithheldOutput},
};
use protocol::{LIMIT, Mount};

const SESSION: &str = include_str!("session.sh");
const FILE: &str = include_str!("file.sh");
const CLEANUP_GRACE: Duration = Duration::from_secs(2);

pub(crate) struct Inventory {
    pub(crate) observations: Vec<Observation>,
    pub(crate) skipped: bool,
    pub(crate) incomplete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sweep {
    Complete,
    Skipped,
}

#[derive(serde::Serialize)]
pub(crate) struct Observation {
    pub(crate) path: String,
    pub(crate) entries: Vec<String>,
    pub(crate) current: bool,
    pub(crate) published_at: i64,
    pub(crate) age_seconds: i64,
}

#[derive(Debug)]
pub(crate) enum SecretRuntimeError {
    Unsupported(&'static str),
    Engine,
    InspectionTimeout,
    TransferTimeout,
    Disconnected,
    RemovalUnconfirmed,
    CleanupAfter(Box<Self>),
    Storage,
    Link,
    Rename,
    Busy,
    Inaccessible,
    Unmanaged,
    Interrupted,
    Short,
    Cleanup,
    PublishedCleanup,
    Unknown,
    Protocol,
    Transfer(anyhow::Error),
}
use SecretRuntimeError as Error;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsupported(tool) => return write!(f, "missing or unsupported container tool {tool}"),
            Self::Engine => "session secrets require native Podman on the provider; disable remote mode",
            Self::InspectionTimeout => "session secret inspection timed out",
            Self::TransferTimeout => "session secret transfer timed out",
            Self::Disconnected => "provider disconnected during session secret inspection",
            Self::RemovalUnconfirmed => "secret removal outcome unconfirmed, inspect or retry removal",
            Self::CleanupAfter(error) => return write!(f, "{error}, secret cleanup incomplete"),
            Self::Storage => "cannot verify writable Podman tmpfs storage; check the physical parent, mount and session user",
            Self::Link => "cannot create secret symlink, check tmpfs space and permissions",
            Self::Rename => "cannot replace secret symlink, check tmpfs space and permissions",
            Self::Busy => "secret mount busy, retry later or restart the workspace to clear a stale lock",
            Self::Inaccessible => "cannot access secret metadata as the session user",
            Self::Unmanaged => "refusing unmanaged secret target; check the link and session user",
            Self::Interrupted => "session secret operation interrupted",
            Self::Short => "secret transfer incomplete; staging failed verification",
            Self::Cleanup => "secret cleanup incomplete",
            Self::PublishedCleanup => "partial success, secrets published but cleanup incomplete",
            Self::Unknown => "secret publication outcome unknown",
            Self::Protocol => "invalid secret session response; output withheld",
            Self::Transfer(_) => "private session transfer failed; check /bin/sh and the session user",
        })
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transfer(error) => Some(error.as_ref()),
            Self::CleanupAfter(primary) => primary.source(),
            _ => None,
        }
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Self::Transfer(error)
    }
}

fn failure(line: &str) -> Error {
    if let Some(primary) = line.strip_suffix(" cleanup") {
        return Error::CleanupAfter(Box::new(primary_failure(primary)));
    }
    primary_failure(line)
}

fn primary_failure(line: &str) -> Error {
    match line {
        "storage" => Error::Storage,
        "busy" => Error::Busy,
        "inaccessible" => Error::Inaccessible,
        "unmanaged" => Error::Unmanaged,
        "short" => Error::Short,
        "cleanup" => Error::Cleanup,
        "published-cleanup" => Error::PublishedCleanup,
        "unknown" => Error::Unknown,
        "link" => Error::Link,
        "rename" => Error::Rename,
        _ => [
            "cat", "mkdir", "ln", "mv", "mv -T", "rm", "rmdir", "chmod", "wc",
        ]
        .into_iter()
        .find(|&tool| line.strip_prefix("missing ") == Some(tool))
        .map_or(Error::Protocol, Error::Unsupported),
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Put,
    Mapped,
    Owner,
    Remove,
    Status,
    File,
    Verify,
}

// A legacy manual destination can have exactly the same path as a mapped set.
#[derive(Clone, Copy)]
pub(crate) enum Destination<'a> {
    Manual(&'a str),
    Mapped,
}

pub(crate) struct Session<'a> {
    executor: &'a Executor,
    id: &'a str,
    user: Option<&'a str>,
}

impl<'a> Session<'a> {
    pub(crate) fn new(executor: &'a Executor, id: &'a str, user: Option<&'a str>) -> Result<Self> {
        if !super::inspect::valid_id(id) || user.is_some_and(|u| Selector::parse(u).is_err()) {
            return Err(Error::Inaccessible);
        }
        Ok(Self { executor, id, user })
    }

    fn args(&self, mode: Mode) -> Vec<String> {
        let mut args = vec!["exec".into(), "-i".into(), "--detach-keys=".into()];
        if mode == Mode::Owner {
            args.extend(["--user".into(), "0:0".into()]);
        } else if let Some(user) = self.user {
            args.extend(["--user".into(), user.into()]);
        }
        args.extend([
            self.id.into(),
            "/bin/sh".into(),
            "-c".into(),
            if mode == Mode::File { FILE } else { SESSION }.into(),
            "sh".into(),
            match mode {
                Mode::Put => "put",
                Mode::Mapped => "mapped",
                Mode::Owner => "owner",
                Mode::Remove => "rm",
                Mode::Status => "status",
                Mode::File => "file",
                Mode::Verify => "verify",
            }
            .into(),
        ]);
        if mode != Mode::File {
            args.push(self.user.unwrap_or("@").into());
        }
        args
    }

    fn capture(&self, args: &[String], deadline: Deadline<'_>) -> Result<Vec<u8>> {
        let result = self.executor.withheld_output(
            &self.executor.provider().podman(),
            args,
            "inspect session secrets",
            LIMIT,
            deadline,
        );
        if deadline.interrupted() {
            return Err(Error::Interrupted);
        }
        match result? {
            WithheldOutput::Completed(status, bytes) if status.success() => Ok(bytes),
            WithheldOutput::Completed(..) => Err(Error::Inaccessible),
            WithheldOutput::Exceeded => Err(Error::Protocol),
            WithheldOutput::Disconnected => Err(Error::Disconnected),
            WithheldOutput::TimedOut => Err(Error::InspectionTimeout),
        }
    }

    pub(crate) fn observe(&self, mounts: &[String]) -> Result<Option<Inventory>> {
        let mut args = self.args(Mode::Status);
        // A managed target cannot descend from a mount outside its path grammar.
        args.extend(mounts.iter().filter(|m| absolute(m)).cloned());
        let timeout = super::time_limit(Duration::from_secs(10));
        match self.capture(&args, timeout.into()) {
            Ok(bytes) => Ok(protocol::status(
                &bytes,
                mounts,
                jiff::Timestamp::now().as_second(),
            )),
            Err(Error::Protocol | Error::Disconnected | Error::InspectionTimeout) => Ok(None),
            Err(error) => Err(error),
        }
    }

    // Never authorize delivery with best-effort status data.
    pub(crate) fn inspect(&self, deadline: Deadline<'_>) -> Result<Vec<String>> {
        let location = self.capture(
            &[
                "info".into(),
                "--format".into(),
                "{{json .Host.ServiceIsRemote}}".into(),
            ],
            deadline,
        )?;
        match location.as_slice() {
            b"false" | b"false\n" => {}
            b"true" | b"true\n" => return Err(Error::Engine),
            _ => return Err(Error::Protocol),
        }
        let bytes = self.capture(
            &[
                "container".into(),
                "inspect".into(),
                "--format".into(),
                DESTINATIONS.into(),
                self.id.into(),
            ],
            deadline,
        )?;
        serde_json::from_slice(&bytes)
            .ok()
            .as_ref()
            .and_then(destinations)
            .filter(|mounts| !mounts.is_empty())
            .ok_or(Error::Storage)
    }

    fn start(&self, args: &[String]) -> Result<Conversation> {
        Ok(self
            .executor
            .private_conversation(&self.executor.provider().podman(), args)?)
    }

    /// Verify the physical tmpfs and the session user's access without
    /// sending a manifest. EOF releases the waiting coordinator.
    pub(crate) fn verify_mapped_mount(
        &self,
        recorded: &[String],
        deadline: Deadline<'_>,
    ) -> Result<()> {
        let mut args = self.args(Mode::Verify);
        args.push(crate::file_manifest::MAPPED.into());
        let mut control = self.start(&args)?;
        evidence(&mut control, Destination::Mapped, recorded, deadline)?;
        if !control.complete(deadline)?.success() {
            return Err(Error::Inaccessible);
        }
        Ok(())
    }

    /// Podman's U option follows the process user, not an explicit session
    /// override. Give only the verified mount root to the latter. This
    /// process receives a mount ID, never a manifest or file contents.
    pub(crate) fn prepare_owner(&self, recorded: &[String], deadline: Deadline<'_>) -> Result<()> {
        use crate::file_manifest::{MAPPED, MOUNT};
        if self.user.is_none() {
            return Ok(());
        }
        let mut args = self.args(Mode::Owner);
        args.push(MAPPED.into());
        let mut control = self.start(&args)?;
        let mount = evidence(&mut control, Destination::Mapped, recorded, deadline)?;
        if mount.path != MOUNT {
            return Err(Error::Storage);
        }
        control.write(format!("{MOUNT} {}\n", mount.id).as_bytes(), deadline)?;
        if !control.complete(deadline)?.success() {
            return Err(Error::Inaccessible);
        }
        Ok(())
    }

    pub(crate) fn change(
        &self,
        destination: Destination<'_>,
        generation: &str,
        files: Option<&[Payload]>,
        recorded: &[String],
        deadline: Deadline<'_>,
    ) -> Result<Sweep> {
        if let Some(reason) = stopped(deadline) {
            return Err(reason);
        }
        let (target, mode) = match destination {
            Destination::Manual(path) => (path, Mode::Put),
            Destination::Mapped => (crate::file_manifest::MAPPED, Mode::Mapped),
        };
        let mode = if files.is_some() { mode } else { Mode::Remove };
        let mut args = self.args(mode);
        args.push(target.into());
        let mut control = self.start(&args)?;
        let mount = evidence(&mut control, destination, recorded, deadline).map_err(|error| {
            // Before the manifest, a stalled peer cannot own a lock or stage.
            if let Some(reason) = stopped(deadline) {
                control.terminate();
                return reason;
            }
            error
        })?;
        let mut request = format!(
            "{} {} {generation} {}",
            mount.path,
            mount.id,
            jiff::Timestamp::now().as_second()
        );
        for file in files.unwrap_or_default() {
            write!(request, " {}:{}", file.name, file.bytes.len()).map_err(|_| Error::Protocol)?;
        }
        request.push('\n');
        control.write(request.as_bytes(), deadline)?;
        let Some(files) = files else {
            return acknowledge(&mut control, Mode::Remove, deadline);
        };
        let response = control.line(256, deadline).map_err(|error| {
            let primary = stopped(deadline).unwrap_or_else(|| error.into());
            abort(&mut control, primary)
        })?;
        if response != "ready" {
            return Err(failure(&response));
        }
        let directory = format!("{}/.sshpod-secret-v1-{generation}/files", mount.path);
        for file in files {
            let mut args = self.args(Mode::File);
            args.extend([directory.clone(), file.name.clone(), mount.id.to_string()]);
            if mode == Mode::Mapped {
                args.push("400".into());
            }
            let result = self
                .start(&args)
                .and_then(|mut writer| Ok(writer.binary("ready", &file.bytes, deadline)?));
            if let Err(error) = result {
                // EOF cancels staging. The coordinator exits nonzero, silently
                // unless its trap also encountered an error during retirement.
                let primary = stopped(deadline).unwrap_or(error);
                return Err(abort(&mut control, primary));
            }
        }
        if let Some(error) = stopped(deadline) {
            return Err(abort(&mut control, error));
        }
        control
            .write(b"publish\n", deadline)
            .map_err(|_| Error::Unknown)?;
        acknowledge(&mut control, Mode::Put, deadline)
    }
}

fn evidence(
    control: &mut Conversation,
    destination: Destination<'_>,
    recorded: &[String],
    deadline: Deadline<'_>,
) -> Result<Mount> {
    let header = control.line(4120, deadline)?;
    let Some(physical) = header.strip_prefix("mounts-v1 ") else {
        return Err(failure(&header));
    };
    let parent = match destination {
        Destination::Manual(path) => path.rsplit_once('/').ok_or(Error::Storage)?.0,
        Destination::Mapped => crate::file_manifest::MOUNT,
    };
    if parent != physical {
        return Err(Error::Storage);
    }
    let mut lines = String::new();
    loop {
        let line = control.line(
            LIMIT.saturating_sub(lines.len()).max("mounts-error".len()),
            deadline,
        )?;
        if line == "end" {
            break;
        }
        if line == "mounts-error" {
            return Err(Error::Storage);
        }
        if lines.len() + line.len() >= LIMIT {
            return Err(Error::Storage);
        }
        lines.push_str(&line);
        lines.push('\n');
    }
    protocol::verify(
        parent,
        &lines,
        recorded,
        matches!(destination, Destination::Mapped),
    )
}

fn stopped(deadline: Deadline<'_>) -> Option<Error> {
    if deadline.interrupted() {
        Some(Error::Interrupted)
    } else if Instant::now() >= deadline.until {
        Some(Error::TransferTimeout)
    } else {
        None
    }
}

fn abort(control: &mut Conversation, primary: Error) -> Error {
    // A cancelled transfer still needs a bounded opportunity to acknowledge EOF.
    // EOF normally produces no output. Readiness may have raced EOF.
    // Any other reply (including "cleanup") means we cannot confirm cleanup.
    match control.cancel(CLEANUP_GRACE.into()) {
        Ok((status, reply))
            if status.code() == Some(1) && matches!(reply.as_slice(), b"" | b"ready\n") =>
        {
            primary
        }
        _ => Error::CleanupAfter(Box::new(primary)),
    }
}

fn acknowledge(control: &mut Conversation, mode: Mode, deadline: Deadline<'_>) -> Result<Sweep> {
    let uncertain = |control: &mut Conversation| {
        // Best effort only. Even a clean exit after the deadline cannot
        // confirm the outcome. Bound EOF cleanup as for an aborted transfer.
        let _ = control.cancel(CLEANUP_GRACE.into());
        if mode == Mode::Remove {
            Error::RemovalUnconfirmed
        } else {
            Error::Unknown
        }
    };
    let expected = if mode == Mode::Remove {
        "removed"
    } else {
        "published"
    };
    let line = control
        .line(256, deadline)
        .map_err(|_| uncertain(control))?;
    let (reply, sweep) = line
        .strip_suffix(" skipped")
        .map_or((line.as_str(), Sweep::Complete), |reply| {
            (reply, Sweep::Skipped)
        });
    if reply != expected {
        return Err(match failure(reply) {
            Error::Protocol => uncertain(control),
            error => {
                // Shutdown is best effort once the coordinator has reported the failure.
                let _ = control.cancel(CLEANUP_GRACE.into());
                error
            }
        });
    }
    match control.complete(deadline) {
        Ok(status) if status.success() => Ok(sweep),
        _ => Err(uncertain(control)),
    }
}

#[cfg(test)]
mod tests;

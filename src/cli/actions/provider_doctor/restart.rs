//! Classify the boot policy from the unit files systemd will load on boot.

use crate::podman::version_triple;

use super::{CheckResult, Outcome};

const UNIT: &str = "\nsshpod-restart:unit\n";
const UNIT_COMPLETE: &str = "\nsshpod-restart:unit-complete\n";
const UNIT_UNREADABLE: &str = "\nsshpod-restart:unit-unreadable\n";
const START_RELEASE: (u32, u32, u32) = (5, 8, 0);
const STOP_RELEASE: (u32, u32, u32) = (5, 8, 2);

pub(super) fn split(output: &str) -> (&str, Option<&str>) {
    output
        .split_once(UNIT)
        .map_or((output, None), |(readiness, unit)| (readiness, Some(unit)))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum Support {
    #[default]
    Unknown,
    UnrecognizedUnit,
    ExecutableUnavailable,
    ExecutableMismatch,
    UnverifiedRelease,
    AlwaysOnly,
    StopsAsUser,
    Supported,
    Unreadable(Option<(u32, u32, u32)>),
}

impl Support {
    pub(super) fn parse(tail: Option<&str>) -> Self {
        let Some((executable, (version, unit))) = tail
            .and_then(|tail| tail.split_once('\n'))
            .and_then(|(executable, tail)| Some((executable, tail.split_once('\n')?)))
        else {
            return Self::Unknown;
        };
        let release = podman_release(version);
        if let Some(unit) = unit.strip_suffix(UNIT_COMPLETE) {
            return match classify(unit, executable) {
                Some(Self::Supported) if release.is_none_or(|release| release < STOP_RELEASE) => {
                    Self::UnverifiedRelease
                }
                Some(Self::StopsAsUser)
                    if release.is_some_and(|release| release < START_RELEASE) =>
                {
                    Self::UnverifiedRelease
                }
                Some(support) => support,
                None => Self::UnrecognizedUnit,
            };
        }
        if unit.ends_with(UNIT_UNREADABLE) {
            return Self::Unreadable(release);
        }
        Self::Unknown
    }

    /// The unit was read and starts only `always` containers at boot.
    pub(super) fn ignores_unless_stopped(&self) -> bool {
        *self == Self::AlwaysOnly
    }

    pub(super) fn check(&self, connected: bool, matching_manager: bool) -> CheckResult {
        let (status, detail) = match (connected, matching_manager, self) {
            (false, _, _) => (Outcome::Skip, "provider unavailable"),
            (_, false, _) => (
                Outcome::Warn,
                "unknown; could not match the Podman engine to the provider's systemd manager",
            ),
            (_, _, Self::AlwaysOnly) => (
                Outcome::Warn,
                "installed unit starts only containers with restart policy always, as upstream Podman older than 5.8.0 ships it; run sshpod up after a reboot",
            ),
            (_, _, Self::StopsAsUser) => (
                Outcome::Warn,
                "installed unit selects unless-stopped at boot, but its shutdown command can prevent restart; run sshpod up after a reboot",
            ),
            (_, _, Self::Supported) => (
                Outcome::Pass,
                "installed unit selects eligible unless-stopped containers at boot and preserves their restart eligibility at shutdown",
            ),
            (_, _, Self::ExecutableUnavailable) => (
                Outcome::Warn,
                "unknown; could not verify the provider's Podman executable path",
            ),
            (_, _, Self::ExecutableMismatch) => (
                Outcome::Warn,
                "unknown; installed unit's Podman executable differs from the provider's resolved executable",
            ),
            (_, _, Self::UnverifiedRelease) => (
                Outcome::Warn,
                "unknown; installed unit uses newer restart options, but the Podman release does not establish support for them",
            ),
            (_, _, Self::UnrecognizedUnit) => (
                Outcome::Warn,
                "unknown; installed unit uses an unrecognized command or override",
            ),
            (_, _, Self::Unreadable(Some(version))) if *version < START_RELEASE => (
                Outcome::Warn,
                "unknown; could not read the unit, and upstream Podman older than 5.8.0 starts only always containers at boot; run sshpod up if needed",
            ),
            (_, _, Self::Unreadable(Some(version))) if *version < STOP_RELEASE => (
                Outcome::Warn,
                "unknown; could not read the unit, and upstream Podman 5.8.0 and 5.8.1 can leave unless-stopped containers stopped after shutdown",
            ),
            (_, _, Self::Unreadable(Some(_))) => (
                Outcome::Warn,
                "unknown; upstream Podman supports unless-stopped at boot since 5.8.0, with the shutdown fix since 5.8.2, but the installed unit could not be read",
            ),
            (_, _, Self::Unreadable(None)) => (
                Outcome::Warn,
                "unknown; could not read the installed unit or determine the Podman release",
            ),
            (_, _, Self::Unknown) => (
                Outcome::Warn,
                "unknown; inspection of the restart service did not finish",
            ),
        };
        CheckResult {
            check: "Podman unless-stopped",
            status,
            detail: detail.into(),
        }
    }
}

fn podman_release(output: &str) -> Option<(u32, u32, u32)> {
    let version = output.trim_ascii().strip_prefix("podman version ")?;
    // A prerelease string does not establish the upstream release baseline.
    let release = version
        .split_once('+')
        .map_or(version, |(release, _)| release);
    if release.contains('-') {
        return None;
    }
    version_triple(version)
}

#[derive(Default)]
struct Unit<'a> {
    start: Option<&'a str>,
    stop: Option<&'a str>,
    oneshot: bool,
    remain_after_exit: bool,
    logging: bool,
}

/// Accept the upstream unit and simple packaging variants. Systemd supports
/// many more command and environment forms, so an unfamiliar directive is
/// ambiguous. In particular, guessing how an environment directive expands
/// could hide an extra filter, a different engine, or a different store.
fn classify(unit: &str, executable: &str) -> Option<Support> {
    if unit.contains('\u{fffd}')
        || unit
            .bytes()
            .any(|b| b.is_ascii_control() && !matches!(b, b'\n' | b'\t'))
    {
        return None;
    }
    let mut section = "";
    let mut config = Unit::default();
    for line in unit.lines().map(str::trim_ascii) {
        // systemctl cat prefixes each fragment with its absolute path.
        // Systemd starts each file outside any section. These headers are
        // indistinguishable from absolute-path comments, so either can
        // cause an unknown result if the following directives lack a section.
        if line.starts_with("# /") {
            section = "";
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        match line {
            "[Unit]" | "[Service]" | "[Install]" => {
                section = line;
                continue;
            }
            _ => {}
        }
        let (key, value) = line.split_once('=')?;
        let (key, value) = (key.trim_ascii(), value.trim_ascii());
        match (section, key) {
            (
                "[Unit]",
                "Description" | "Documentation" | "After" | "Wants" | "StartLimitIntervalSec",
            )
            | ("[Service]", "TimeoutStopFailureMode")
            | ("[Install]", _) => {}
            ("[Service]", "Type") => config.oneshot = value == "oneshot",
            ("[Service]", "RemainAfterExit") => {
                config.remain_after_exit = matches!(value, "true" | "yes" | "on" | "1");
            }
            ("[Service]", "Environment") => {
                config.logging = match value {
                    "" => false,
                    "LOGGING=--log-level=info"
                    | r#"LOGGING="--log-level=info""#
                    | r#""LOGGING=--log-level=info""# => true,
                    _ => return None,
                };
            }
            ("[Service]", "ExecStart") => update_command(&mut config.start, value),
            ("[Service]", "ExecStop") => update_command(&mut config.stop, value),
            _ => return None,
        }
    }
    classify_commands(&config, executable)
}

fn update_command<'a>(slot: &mut Option<&'a str>, value: &'a str) {
    // An empty assignment resets the list. Until then, multiple commands are
    // ambiguous even if one of them looks like an upstream command.
    *slot = match (slot.is_some(), value) {
        (_, "") => None,
        (true, _) => Some(""),
        (false, _) => Some(value),
    };
}

fn classify_commands(unit: &Unit<'_>, executable: &str) -> Option<Support> {
    if !unit.oneshot || !unit.remain_after_exit {
        return None;
    }
    let (start_program, start) = arguments(unit.start?, unit.logging)?;
    match start.as_slice() {
        ["start", "--all" | "-a", "--filter", "restart-policy=always"]
        | ["start", "--all" | "-a", "--filter=restart-policy=always"] => Some(Support::AlwaysOnly),
        [
            "start",
            "--all" | "-a",
            "--filter",
            "should-start-on-boot=true",
        ]
        | [
            "start",
            "--all" | "-a",
            "--filter=should-start-on-boot=true",
        ] => {
            let (found, resolved) = executable
                .split_once(' ')
                .map_or((executable, None), |(found, resolved)| {
                    (found, Some(resolved))
                });
            if !absolute_executable(found)
                || resolved.is_some_and(|path| !absolute_executable(path))
            {
                return Some(Support::ExecutableUnavailable);
            }
            let (stop_program, stop) = arguments(unit.stop?, unit.logging)?;
            // The provider names its executable as found and, when that
            // differs, as resolved through symbolic links: two names at most.
            let named = |program| found == program || resolved == Some(program);
            if !named(start_program) || !named(stop_program) {
                return Some(Support::ExecutableMismatch);
            }
            match stop.as_slice() {
                ["stop", "--service", "--all" | "-a"] | ["stop", "--all" | "-a", "--service"] => {
                    Some(Support::Supported)
                }
                [
                    "stop",
                    "--all" | "-a",
                    "--filter",
                    "should-start-on-boot=true",
                ]
                | ["stop", "--all" | "-a", "--filter=should-start-on-boot=true"] => {
                    Some(Support::StopsAsUser)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn absolute_executable(path: &str) -> bool {
    path.starts_with('/')
        && !path.ends_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
}

fn arguments(command: &str, logging: bool) -> Option<(&str, Vec<&str>)> {
    let mut arguments = command.split_ascii_whitespace().peekable();
    let executable = arguments.next()?;
    if !executable.ends_with("/podman") || !absolute_executable(executable) {
        return None;
    }
    match arguments.peek() {
        Some(&("$LOGGING" | "${LOGGING}")) if logging => {
            arguments.next();
        }
        Some(&"--log-level=info") => {
            arguments.next();
        }
        _ => {}
    }
    if arguments.peek() == Some(&"container") {
        arguments.next();
    }
    Some((executable, arguments.collect()))
}

#[cfg(test)]
mod tests;

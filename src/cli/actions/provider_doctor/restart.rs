//! Classify the boot policy from the unit files systemd will load on boot.

use crate::podman::version_triple;

use super::{CheckResult, Outcome};

const UNIT: &str = "\nsshpod-restart:unit\n";
const UNIT_COMPLETE: &str = "\nsshpod-restart:unit-complete\n";
const VERSION: &str = "\nsshpod-restart:version\n";
const VERSION_COMPLETE: &str = "\nsshpod-restart:version-complete\n";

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
    AlwaysOnly,
    StopsAsUser,
    Supported,
    Unreadable(Option<(u32, u32, u32)>),
}

impl Support {
    pub(super) fn parse(tail: Option<&str>) -> Self {
        let Some(tail) = tail else {
            return Self::Unknown;
        };
        if let Some(unit) = tail.strip_suffix(UNIT_COMPLETE) {
            return classify(unit).unwrap_or(Self::UnrecognizedUnit);
        }
        let release = tail
            .rsplit_once(VERSION)
            .and_then(|(_, version)| version.strip_suffix(VERSION_COMPLETE))
            .and_then(|version| version.trim_ascii().strip_prefix("podman version "))
            .and_then(|version| {
                // A prerelease string does not establish the upstream release baseline.
                let release = version
                    .split_once('+')
                    .map_or(version, |(release, _)| release);
                if release.contains('-') {
                    return None;
                }
                version_triple(version)
            });
        Self::Unreadable(release)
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
                "installed unit starts only containers with restart policy always; run sshpod up after a reboot",
            ),
            (_, _, Self::StopsAsUser) => (
                Outcome::Warn,
                "installed unit selects unless-stopped at boot, but its shutdown command can prevent restart; run sshpod up after a reboot",
            ),
            (_, _, Self::Supported) => (
                Outcome::Pass,
                "installed unit starts eligible unless-stopped containers when enabled",
            ),
            (_, _, Self::UnrecognizedUnit) => (
                Outcome::Warn,
                "unknown; installed unit uses an unrecognized command or override",
            ),
            (_, _, Self::Unreadable(Some(version))) if *version < (5, 8, 0) => (
                Outcome::Warn,
                "unknown; could not read the unit, and upstream Podman older than 5.8.0 starts only always containers at boot; run sshpod up if needed",
            ),
            (_, _, Self::Unreadable(Some(version))) if *version < (5, 8, 2) => (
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
fn classify(unit: &str) -> Option<Support> {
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
    classify_commands(&config)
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

fn classify_commands(unit: &Unit<'_>) -> Option<Support> {
    if !unit.oneshot || !unit.remain_after_exit {
        return None;
    }
    let start = arguments(unit.start?, unit.logging)?;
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
            let stop = arguments(unit.stop?, unit.logging)?;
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

fn arguments(command: &str, logging: bool) -> Option<Vec<&str>> {
    let mut arguments = command.split_ascii_whitespace().peekable();
    let executable = arguments.next()?;
    if !executable.starts_with('/')
        || !executable.ends_with("/podman")
        || !executable
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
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
    Some(arguments.collect())
}

#[cfg(test)]
mod tests;

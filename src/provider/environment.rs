//! Read the provider variables an operation needs in one batched round trip,
//! plus one per name that starts with a digit.
//!
//! `${localEnv:NAME}` and `${env:NAME}` read the selected provider's
//! environment. On SSH that is the environment of a non-interactive remote
//! command: login profiles are not sourced, and `SendEnv`/`AcceptEnv` decide
//! which client variables arrive. An operation reads every name it can foresee
//! once, before resolving the project, and keeps the values for its lifetime.
//! Values are therefore frozen at their first read: a change a hook publishes
//! is not seen until the next operation.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    process::ExitStatus,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};

use super::Provider;

/// A fixed POSIX `sh` program. Names arrive as positional parameters and the
/// script uses no named variables, so no requested name (`PATH`, `LC_ALL`,
/// `n`, `status`) is shadowed or changes how it runs. Each record is `NAME`,
/// NUL, printenv's output (nothing when unset, the value and a line feed when
/// set), and NUL. Names are validated by the client and never start with `-`,
/// so printenv needs no `--`, which some implementations read as a name.
pub(super) const SCRIPT: &str = r#"while [ $# -gt 0 ]; do
printf '%s\0' "$1"
printenv "$1"
case $? in 0|1) printf '\0' ;; 127) exit 127 ;; *) exit 3 ;; esac
shift
done
"#;

const MAX_NAMES: usize = 256;
const MAX_NAME_BYTES: usize = 16 * 1024;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_TOTAL_VALUE_BYTES: usize = 1024 * 1024;
/// Names, separators, and line feeds fit in the 64 KiB above the value cap.
pub(super) const MAX_OUTPUT_BYTES: usize = MAX_TOTAL_VALUE_BYTES + 64 * 1024;
/// Separate from the SSH connect timeout, which covers only connecting.
pub(super) const TIMEOUT: Duration = Duration::from_secs(30);
/// Names the aggregate limit in a read that exceeds the output cap.
pub(super) const OPERATION: &str = "reading provider variables (limit 1 MiB in total)";
/// Explains every failed read: printenv's stdout carries values, and a
/// remote shell or wrapper can echo them on stderr.
pub(super) const WITHHELD: &str = "its output is withheld because it can contain variable values";

type Values = BTreeMap<String, Option<String>>;
type FetchedValues = Vec<(String, Option<String>)>;

/// Provider variables read during one operation. Unset (`None`) and empty
/// values stay distinct. Clones share the values, so every phase of the
/// operation, including concurrent hooks, sees one frozen view.
///
/// A mutex rather than a once-initialized map: a name the prefetch did not
/// foresee is read later and added. The lock is held only to read or insert,
/// never across a provider call. Values are never logged or serialized.
#[derive(Clone, Default)]
pub(super) struct EnvironmentSnapshot(Arc<Mutex<Values>>);

impl fmt::Debug for EnvironmentSnapshot {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("EnvironmentSnapshot(<redacted>)")
    }
}

impl EnvironmentSnapshot {
    fn values(&self) -> Result<MutexGuard<'_, Values>> {
        self.0
            .lock()
            .map_err(|_| anyhow!("internal error: provider variables are unavailable"))
    }

    pub(super) fn contains(&self, name: &str) -> Result<bool> {
        Ok(self.values()?.contains_key(name))
    }

    /// The value read for `name`; `None` means unset on the provider.
    pub(super) fn value(&self, name: &str) -> Result<Option<String>> {
        self.values()?
            .get(name)
            .cloned()
            .with_context(|| format!("internal error: provider variable {name:?} was not read"))
    }

    /// Distinct names not read yet, in first-request order.
    pub(super) fn missing<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<&'a str>> {
        let values = self.values()?;
        let mut seen = BTreeSet::new();
        Ok(names
            .into_iter()
            .filter(|name| !values.contains_key(*name) && seen.insert(*name))
            .collect())
    }

    /// The first value read for a name wins, keeping the view frozen.
    pub(super) fn publish(&self, fetched: FetchedValues) -> Result<()> {
        let mut values = self.values()?;
        for (name, value) in fetched {
            values.entry(name).or_insert(value);
        }
        Ok(())
    }
}

/// Provider variables bound to the exact provider record they were read from.
/// Another operation adopts them only for the same provider name and record,
/// so values read before the provider was edited never reach a session.
#[derive(Clone, Debug)]
pub(crate) struct BoundEnvironment {
    provider_name: String,
    provider: Provider,
    snapshot: EnvironmentSnapshot,
}

impl BoundEnvironment {
    pub(super) const fn new(
        provider_name: String,
        provider: Provider,
        snapshot: EnvironmentSnapshot,
    ) -> Self {
        Self {
            provider_name,
            provider,
            snapshot,
        }
    }

    /// The values, only when they were read from this provider record.
    pub(super) fn values_for(
        self,
        provider_name: &str,
        provider: &Provider,
    ) -> Option<EnvironmentSnapshot> {
        (self.provider_name == provider_name && self.provider == *provider).then_some(self.snapshot)
    }
}

/// A provider variable that was read but cannot be used. It names the
/// variable so callers can say where it was referenced, and never holds the
/// value.
#[derive(Debug)]
pub(crate) struct VariableError {
    name: String,
    problem: Problem,
}

#[derive(Clone, Copy, Debug)]
enum Problem {
    NotUtf8,
    TooLarge,
    TotalTooLarge,
}

impl VariableError {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    #[cfg(test)]
    pub(crate) fn not_utf8(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            problem: Problem::NotUtf8,
        }
    }
}

impl fmt::Display for VariableError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        match self.problem {
            Problem::NotUtf8 => write!(out, "provider variable {name:?} is not valid UTF-8"),
            Problem::TooLarge => {
                write!(out, "provider variable {name:?} exceeds the 64 KiB limit")
            }
            Problem::TotalTooLarge => write!(
                out,
                "provider variables exceed the 1 MiB limit in total at {name:?}"
            ),
        }
    }
}

impl std::error::Error for VariableError {}

/// The validated names one read covers, split by how each is read.
///
/// Some shells, dash among them, drop environment entries whose names are not
/// shell identifiers (`1`, `01`, `9LEADING`) from the environment they pass
/// on, so the script's nested `sh` would report those names unset. Each of
/// them is read by its own `printenv`, which the remote login shell runs
/// directly, as every name was read before reads were batched.
pub(super) struct Request<'a> {
    batched: Vec<&'a str>,
    direct: Vec<&'a str>,
}

impl<'a> Request<'a> {
    /// The limits cover every name in the operation, however it is read.
    pub(super) fn new(names: &[&'a str]) -> Result<Self> {
        ensure!(
            names.len() <= MAX_NAMES,
            "the configuration reads {} provider variables; at most {MAX_NAMES} are supported in one operation",
            names.len()
        );
        let mut bytes = 0;
        for name in names {
            ensure!(
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid environment variable name {name:?}"
            );
            bytes += name.len();
        }
        ensure!(
            bytes <= MAX_NAME_BYTES,
            "provider variable names exceed the 16 KiB limit in one operation"
        );
        let (direct, batched) = names
            .iter()
            .partition(|name| name.starts_with(|c: char| c.is_ascii_digit()));
        Ok(Self { batched, direct })
    }

    /// Arguments for `sh`: the script, then each batched name as a
    /// positional parameter. `None` when every name is read directly.
    pub(super) fn script_arguments(&self) -> Option<Vec<String>> {
        if self.batched.is_empty() {
            return None;
        }
        let mut args = Vec::with_capacity(self.batched.len() + 3);
        args.extend(["-c", SCRIPT, "sh"].map(str::to_owned));
        args.extend(self.batched.iter().map(|name| (*name).to_owned()));
        Some(args)
    }

    pub(super) fn batched(&self) -> &[&'a str] {
        &self.batched
    }

    pub(super) fn direct(&self) -> &[&'a str] {
        &self.direct
    }
}

/// Values gathered by the reads of one operation. The value limits apply
/// across all of them, and the caller publishes the values only after every
/// read succeeded. Errors name the provider, the variable, or the limit and
/// never include output or values.
pub(super) struct Fetched<'p> {
    provider: &'p str,
    values: FetchedValues,
    total: usize,
}

impl<'p> Fetched<'p> {
    pub(super) const fn new(provider: &'p str) -> Self {
        Self {
            provider,
            values: Vec::new(),
            total: 0,
        }
    }

    pub(super) fn into_values(self) -> FetchedValues {
        self.values
    }

    /// The batch script's records, in request order.
    pub(super) fn records(
        &mut self,
        names: &[&str],
        status: ExitStatus,
        output: &[u8],
    ) -> Result<()> {
        self.succeeded(status)?;
        let provider = self.provider;
        self.parse(names, output)
            .with_context(|| format!("cannot read variables on provider {provider:?}"))
    }

    /// One `printenv NAME`: it exits 0 with the value and a line feed when
    /// set, and 1 with no output when unset.
    pub(super) fn direct(&mut self, name: &str, status: ExitStatus, output: &[u8]) -> Result<()> {
        let value = if status.code() == Some(1) && output.is_empty() {
            None
        } else {
            self.succeeded(status)?;
            let provider = self.provider;
            let value = output
                .strip_suffix(b"\n")
                .with_context(|| {
                    format!("invalid provider output: the value of {name:?} is malformed")
                })
                .and_then(|value| Ok(self.value(name, value)?))
                .with_context(|| format!("cannot read variables on provider {provider:?}"))?;
            Some(value)
        };
        self.values.push((name.to_owned(), value));
        Ok(())
    }

    fn succeeded(&self, status: ExitStatus) -> Result<()> {
        let provider = self.provider;
        ensure!(
            status.code() != Some(127),
            "printenv is not available on provider {provider:?} ({status})"
        );
        ensure!(
            status.success(),
            "reading variables on provider {provider:?} failed ({status}); {WITHHELD}"
        );
        Ok(())
    }

    fn value(&mut self, name: &str, value: &[u8]) -> Result<String, VariableError> {
        let invalid = |problem| VariableError {
            name: name.to_owned(),
            problem,
        };
        if value.len() > MAX_VALUE_BYTES {
            return Err(invalid(Problem::TooLarge));
        }
        self.total += value.len();
        if self.total > MAX_TOTAL_VALUE_BYTES {
            return Err(invalid(Problem::TotalTooLarge));
        }
        String::from_utf8(value.to_vec()).map_err(|_| invalid(Problem::NotUtf8))
    }

    /// Parse every requested record, in request order, from the output.
    fn parse(&mut self, names: &[&str], output: &[u8]) -> Result<()> {
        let mut rest = output;
        self.values.reserve(names.len());
        for name in names {
            let record = rest
                .strip_prefix(name.as_bytes())
                .and_then(|record| record.strip_prefix(b"\0"))
                .with_context(|| {
                    format!("invalid provider output: expected the record for {name:?}")
                })?;
            let mut parts = record.splitn(2, |byte| *byte == 0);
            let (Some(payload), Some(tail)) = (parts.next(), parts.next()) else {
                bail!("invalid provider output: the record for {name:?} is incomplete");
            };
            rest = tail;
            let value = match payload.strip_suffix(b"\n") {
                None if payload.is_empty() => None,
                None => bail!("invalid provider output: the record for {name:?} is malformed"),
                Some(value) => Some(self.value(name, value)?),
            };
            self.values.push(((*name).to_owned(), value));
        }
        ensure!(
            rest.is_empty(),
            "invalid provider output: unexpected data after the last record"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{os::unix::process::ExitStatusExt, process::Command};

    use anyhow::{Context, Result, ensure};

    use super::{
        BoundEnvironment, EnvironmentSnapshot, Fetched, FetchedValues, MAX_NAMES,
        MAX_TOTAL_VALUE_BYTES, MAX_VALUE_BYTES, Request, VariableError,
    };
    use crate::{devcontainer::Variables, provider::Provider};

    fn run_script(names: &[&str], environment: &[(&str, &str)]) -> Result<(Option<i32>, Vec<u8>)> {
        let request = Request::new(names)?;
        ensure!(request.direct().is_empty(), "every name must be batched");
        let output = Command::new("/bin/sh")
            .args(request.script_arguments().context("no batched names")?)
            .env_clear()
            .envs(environment.iter().copied())
            .output()?;
        Ok((output.status.code(), output.stdout))
    }

    fn fetch(names: &[&str], environment: &[(&str, &str)]) -> Result<FetchedValues> {
        let (status, stdout) = run_script(names, environment)?;
        ensure!(status == Some(0), "script failed: {status:?}");
        parse(names, &stdout)
    }

    fn parse(names: &[&str], output: &[u8]) -> Result<FetchedValues> {
        let mut fetched = Fetched::new("remote");
        fetched.parse(names, output)?;
        Ok(fetched.into_values())
    }

    fn exited(code: i32) -> std::process::ExitStatus {
        std::process::ExitStatus::from_raw(code << 8)
    }

    fn expected(pairs: &[(&str, Option<&str>)]) -> FetchedValues {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    const PATH: (&str, &str) = ("PATH", "/usr/bin:/bin");

    #[test]
    fn script_distinguishes_unset_from_empty_and_keeps_values_verbatim() -> Result<()> {
        let names = [
            "UNSET", "EMPTY", "LINES", "TRAILING", "ASSIGN", "UNICODE", "SPACES", "PATH",
        ];
        let environment = [
            PATH,
            ("EMPTY", ""),
            ("LINES", "first\nsecond"),
            ("TRAILING", "value\n\n"),
            ("ASSIGN", "a=b=c"),
            ("UNICODE", "caf\u{e9} \u{2713}"),
            ("SPACES", "  padded  "),
        ];
        assert_eq!(
            fetch(&names, &environment)?,
            expected(&[
                ("UNSET", None),
                ("EMPTY", Some("")),
                ("LINES", Some("first\nsecond")),
                ("TRAILING", Some("value\n\n")),
                ("ASSIGN", Some("a=b=c")),
                ("UNICODE", Some("caf\u{e9} \u{2713}")),
                ("SPACES", Some("  padded  ")),
                ("PATH", Some("/usr/bin:/bin")),
            ])
        );
        Ok(())
    }

    #[test]
    fn script_names_cannot_change_how_it_runs() -> Result<()> {
        let names = ["n", "status", "PATH", "LC_ALL", "IFS", "_", "_1"];
        let environment = [
            PATH,
            ("n", "-n"),
            ("status", "%s\\0"),
            ("LC_ALL", "C.UTF-8"),
            ("IFS", "/"),
            ("_1", "digit after underscore"),
        ];
        let fetched = fetch(&names, &environment)?;
        let value = |wanted: &str| {
            fetched
                .iter()
                .find(|(name, _)| name == wanted)
                .and_then(|(_, value)| value.as_deref())
        };
        assert_eq!(value("n"), Some("-n"));
        assert_eq!(value("status"), Some("%s\\0"));
        assert_eq!(value("PATH"), Some("/usr/bin:/bin"));
        assert_eq!(value("LC_ALL"), Some("C.UTF-8"));
        // Shells reset IFS at startup, so only its harmlessness is checked.
        assert!(value("IFS").is_some());
        assert_eq!(value("_1"), Some("digit after underscore"));
        let order = fetched
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(order, names);
        Ok(())
    }

    #[test]
    fn script_reports_a_missing_printenv_as_127() -> Result<()> {
        let (status, _) = run_script(&["HOME"], &[("PATH", "/nonexistent"), ("HOME", "/h")])?;
        assert_eq!(status, Some(127));
        Ok(())
    }

    #[test]
    fn names_that_are_not_shell_identifiers_are_read_directly() -> Result<()> {
        let request = Request::new(&["ORDINARY", "1", "_2", "01", "9LEADING", "9MISSING"])?;
        assert_eq!(request.batched(), ["ORDINARY", "_2"]);
        assert_eq!(request.direct(), ["1", "01", "9LEADING", "9MISSING"]);
        assert_eq!(
            request
                .script_arguments()
                .context("batched names")?
                .get(3..),
            Some(&["ORDINARY".to_owned(), "_2".to_owned()][..])
        );
        assert!(Request::new(&["1"])?.script_arguments().is_none());
        assert!(Request::new(&[])?.script_arguments().is_none());

        // The values come straight from printenv's own environment, as on a
        // remote login shell that runs `printenv NAME` itself.
        let environment = [
            PATH,
            ("1", "one"),
            ("01", "a=b\nc"),
            ("9LEADING", "kept"),
            ("ORDINARY", "x"),
            ("_2", "y"),
        ];
        let mut fetched = Fetched::new("remote");
        let (status, stdout) = run_script(request.batched(), &environment)?;
        fetched.records(
            request.batched(),
            exited(status.context("signal")?),
            &stdout,
        )?;
        for name in request.direct() {
            let output = Command::new("printenv")
                .arg(name)
                .env_clear()
                .envs(environment.iter().copied())
                .output()?;
            fetched.direct(name, output.status, &output.stdout)?;
        }
        let values = fetched.into_values();
        assert_eq!(
            values,
            expected(&[
                ("ORDINARY", Some("x")),
                ("_2", Some("y")),
                ("1", Some("one")),
                ("01", Some("a=b\nc")),
                ("9LEADING", Some("kept")),
                ("9MISSING", None),
            ])
        );
        let vars = Variables {
            source: "/src",
            folder: "/work",
            workspace: "demo",
            provider: "remote",
        };
        let lookup = |name: &str| {
            values
                .iter()
                .find(|(found, _)| found == name)
                .map(|(_, value)| value.clone())
                .context("not read")
        };
        assert_eq!(
            vars.substitute(
                "${localEnv:9LEADING}|${localEnv:9MISSING:fallback}",
                lookup,
                None
            )?,
            "kept|fallback"
        );
        Ok(())
    }

    #[test]
    fn direct_reads_map_statuses_and_enforce_limits_without_values() -> Result<()> {
        for (code, output, message) in [
            (
                127,
                &b""[..],
                "printenv is not available on provider \"remote\"",
            ),
            (
                2,
                b"SENTINEL\n",
                "reading variables on provider \"remote\" failed",
            ),
            (
                1,
                b"SENTINEL\n",
                "reading variables on provider \"remote\" failed",
            ),
            (0, b"SENTINEL", "the value of \"1\" is malformed"),
            (
                0,
                b"SENTINEL\xff\n",
                "provider variable \"1\" is not valid UTF-8",
            ),
        ] {
            let error = Fetched::new("remote")
                .direct("1", exited(code), output)
                .err()
                .context("the read must fail")?;
            let text = format!("{error:#}");
            assert!(text.contains(message), "{text}");
            assert!(!text.contains("SENTINEL"), "{text}");
        }

        // The total limit spans the batch and the direct reads.
        let mut fetched = Fetched::new("remote");
        let mut line = vec![b'v'; MAX_VALUE_BYTES];
        line.push(b'\n');
        for index in 0..MAX_TOTAL_VALUE_BYTES / MAX_VALUE_BYTES {
            let mut record = format!("V{index}\0").into_bytes();
            record.extend(&line);
            record.push(0);
            fetched.records(&[&format!("V{index}")], exited(0), &record)?;
        }
        let error = fetched
            .direct("9OVER", exited(0), &line)
            .err()
            .context("the total must be enforced")?;
        assert_eq!(
            error
                .downcast_ref::<VariableError>()
                .map(VariableError::name),
            Some("9OVER")
        );
        Ok(())
    }

    #[test]
    fn requests_reject_invalid_names_and_enforce_limits() -> Result<()> {
        for name in ["", "A-B", "A B", "-n", "A=B", "caf\u{e9}", "$X", "A\0"] {
            let error = Request::new(&["OK", name])
                .err()
                .context("invalid name must fail")?;
            assert!(
                error
                    .to_string()
                    .starts_with("invalid environment variable name")
            );
        }
        let many = (0..=MAX_NAMES).map(|i| format!("V{i}")).collect::<Vec<_>>();
        let many = many.iter().map(String::as_str).collect::<Vec<_>>();
        let error = Request::new(&many).err().context("too many names")?;
        assert!(error.to_string().contains("at most 256"), "{error}");
        let allowed = many.get(..MAX_NAMES).context("allowed names")?;
        let args = Request::new(allowed)?.script_arguments();
        assert_eq!(args.map(|args| args.len()), Some(MAX_NAMES + 3));
        let long = "N".repeat(8 * 1024 + 1);
        let error = Request::new(&[&long, &long])
            .err()
            .context("too many name bytes")?;
        assert!(error.to_string().contains("16 KiB"), "{error}");
        Ok(())
    }

    fn rejected(names: &[&str], output: &[u8]) -> Result<String> {
        Ok(parse(names, output)
            .err()
            .context("output must be rejected")?
            .to_string())
    }

    #[test]
    fn parser_requires_each_record_once_in_request_order() -> Result<()> {
        let names = ["A", "B"];
        assert_eq!(
            parse(&names, b"A\0x\n\0B\0\0")?,
            expected(&[("A", Some("x")), ("B", None)])
        );
        assert_eq!(
            parse(&["1", "9L"], b"1\0a=b\n\n\09L\0\n\0")?,
            expected(&[("1", Some("a=b\n")), ("9L", Some(""))])
        );
        for (output, message) in [
            (&b"A\0x\n\0"[..], "expected the record for \"B\""),
            (b"B\0\0A\0x\n\0", "expected the record for \"A\""),
            (b"A\0x\n\0A\0x\n\0", "expected the record for \"B\""),
            (b"Welcome!\nA\0x\n\0B\0\0", "expected the record for \"A\""),
            (
                b"A\0x\n\0B\0\0extra",
                "unexpected data after the last record",
            ),
            (b"A\0x\n\0B\0\0\0", "unexpected data after the last record"),
            (b"A\0x\n\0B\0", "the record for \"B\" is incomplete"),
            (b"A\0x\0B\0\0", "the record for \"A\" is malformed"),
            (b"AB\0x\n\0B\0\0", "expected the record for \"A\""),
            (b"", "expected the record for \"A\""),
        ] {
            let error = rejected(&names, output)?;
            assert!(error.ends_with(message), "{error}");
            assert!(!error.contains("Welcome") && !error.contains("extra"));
        }
        Ok(())
    }

    #[test]
    fn parser_rejects_invalid_utf8_and_enforces_value_limits() -> Result<()> {
        let error = rejected(&["A"], b"A\0\xff\n\0")?;
        assert_eq!(error, "provider variable \"A\" is not valid UTF-8");
        let typed = parse(&["OK", "A"], b"OK\0\n\0A\0\xff\n\0")
            .err()
            .context("invalid UTF-8 must fail")?;
        assert_eq!(
            typed
                .downcast_ref::<VariableError>()
                .map(VariableError::name),
            Some("A")
        );

        let mut largest = b"A\0".to_vec();
        largest.extend(std::iter::repeat_n(b'v', MAX_VALUE_BYTES));
        largest.extend(b"\n\0");
        assert!(parse(&["A"], &largest).is_ok());
        let mut over = b"A\0".to_vec();
        over.extend(std::iter::repeat_n(b'v', MAX_VALUE_BYTES + 1));
        over.extend(b"\n\0");
        assert_eq!(
            rejected(&["A"], &over)?,
            "provider variable \"A\" exceeds the 64 KiB limit"
        );

        let count = MAX_TOTAL_VALUE_BYTES / MAX_VALUE_BYTES + 1;
        let names = (0..count).map(|i| format!("V{i}")).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let mut output = Vec::new();
        for name in &names {
            output.extend(name.as_bytes());
            output.push(0);
            output.extend(std::iter::repeat_n(b'v', MAX_VALUE_BYTES));
            output.extend(b"\n\0");
        }
        let error = rejected(&names, &output)?;
        assert_eq!(
            error,
            format!(
                "provider variables exceed the 1 MiB limit in total at \"V{}\"",
                count - 1
            )
        );
        Ok(())
    }

    #[test]
    fn snapshot_keeps_first_values_and_reports_missing_names_once() -> Result<()> {
        let snapshot = EnvironmentSnapshot::default();
        assert_eq!(snapshot.missing(["A", "B", "A"])?, ["A", "B"]);
        snapshot.publish(expected(&[("A", Some("first")), ("B", None)]))?;
        snapshot.publish(expected(&[("A", Some("second"))]))?;
        assert_eq!(snapshot.value("A")?.as_deref(), Some("first"));
        assert_eq!(snapshot.value("B")?, None);
        assert!(snapshot.contains("B")?);
        assert!(!snapshot.contains("C")?);
        assert!(snapshot.value("C").is_err());
        assert_eq!(snapshot.missing(["A", "C", "B"])?, ["C"]);
        assert_eq!(snapshot.clone().value("A")?.as_deref(), Some("first"));
        assert_eq!(format!("{snapshot:?}"), "EnvironmentSnapshot(<redacted>)");
        Ok(())
    }

    #[test]
    fn bound_values_are_adopted_only_for_the_same_provider_record() -> Result<()> {
        let provider = |host: &str, args: &[&str]| Provider::Ssh {
            host: host.to_owned(),
            podman: "podman".to_owned(),
            ssh_args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        };
        let original = provider("first", &["-p", "22"]);
        let snapshot = EnvironmentSnapshot::default();
        snapshot.publish(expected(&[("A", Some("first"))]))?;
        let bound = BoundEnvironment::new("remote".to_owned(), original.clone(), snapshot);
        let adopted = bound
            .clone()
            .values_for("remote", &original)
            .context("same record")?;
        assert_eq!(adopted.value("A")?.as_deref(), Some("first"));
        let mut podman = original.clone();
        if let Provider::Ssh { podman, .. } = &mut podman {
            "/opt/podman".clone_into(podman);
        }
        for (name, other) in [
            ("remote", provider("second", &["-p", "22"])),
            ("remote", provider("first", &["-p", "2222"])),
            ("remote", podman),
            ("other", original),
        ] {
            assert!(
                bound.clone().values_for(name, &other).is_none(),
                "{other:?}"
            );
        }
        Ok(())
    }
}

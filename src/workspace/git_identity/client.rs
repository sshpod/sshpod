use std::{
    env, fmt, fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};

use crate::provider::probe::{self, ProbeOutput};

use super::ClientIdentity;

const LIMIT: usize = 4096;

#[derive(Debug)]
pub(crate) struct ClientError {
    key: &'static str,
    reason: &'static str,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "client {} {}; correct it or omit --git-identity",
            self.key, self.reason
        )
    }
}

impl std::error::Error for ClientError {}

fn setup(reason: &'static str) -> ClientError {
    ClientError {
        key: "Git identity",
        reason,
    }
}

// Git can silently skip an inaccessible global file. Check the same paths
// Git will use, preserving ENOENT as the normal unconfigured case.
fn check_file(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            Err(setup("has a directory as a global Git configuration file").into())
        }
        Ok(_) => {
            rustix::fs::accessat(
                rustix::fs::CWD,
                path,
                rustix::fs::Access::READ_OK,
                rustix::fs::AtFlags::EACCESS,
            )
            .map_err(io::Error::from)
            .context(setup("cannot access the global Git configuration"))?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context(setup("cannot access the global Git configuration")),
    }
}

pub(crate) struct ClientConfigPaths {
    home: Option<PathBuf>,
    xdg: Option<PathBuf>,
    explicit: Option<PathBuf>,
}

impl ClientConfigPaths {
    pub(crate) fn from_environment() -> Result<Self> {
        Ok(Self {
            home: config_path("HOME")?,
            xdg: config_path("XDG_CONFIG_HOME")?,
            explicit: config_path("GIT_CONFIG_GLOBAL")?,
        })
    }

    pub(crate) fn read_identity(self) -> Result<Option<ClientIdentity>> {
        let Self {
            home,
            xdg,
            explicit,
        } = self;
        // Git checks its current directory even when it is also the ceiling.
        match fs::symlink_metadata("/.git") {
            Ok(_) => {
                return Err(
                    setup("cannot isolate repository discovery because /.git exists").into(),
                );
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context(setup("cannot check /.git")),
        }
        if let Some(path) = &explicit
            && (path.as_os_str().is_empty() || !check_file(path)?)
        {
            return Ok(None);
        }
        let path =
            env::var_os("PATH").ok_or_else(|| setup("requires git on an absolute PATH entry"))?;
        let search = env::join_paths(env::split_paths(&path).filter(|p| p.is_absolute()))
            .context(setup("cannot resolve git"))?;
        if search.is_empty() {
            return Err(setup("requires git on an absolute PATH entry").into());
        }
        let mut git = Command::new("git");
        git.current_dir("/").env("PATH", search);
        for (name, _) in env::vars_os().filter(|(n, _)| n.as_bytes().starts_with(b"GIT_")) {
            git.env_remove(name);
        }
        git.env("GIT_TRACE2", "0")
            .env("GIT_TRACE2_EVENT", "0")
            .env("GIT_TRACE2_PERF", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", "/")
            .arg("config");
        if let Some(path) = explicit {
            // Read the selected file exactly once, through --file (older Git
            // ignores GIT_CONFIG_GLOBAL). Pointing the variable at /dev/null
            // keeps current Git from parsing the default global files at
            // startup, and from consuming a pipe such as /dev/fd/N before
            // the query reads it.
            git.env("GIT_CONFIG_GLOBAL", "/dev/null")
                .arg("--file")
                .arg(path);
        } else {
            if let Some(home) = &home {
                check_file(&home.join(".gitconfig"))?;
            }
            let xdg = xdg
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| home.map(|home| home.join(".config")));
            if let Some(xdg) = xdg {
                check_file(&xdg.join("git/config"))?;
            }
        }
        git.args([
            "--includes",
            "--null",
            "--get-regexp",
            r"^user\.(name|email)$",
        ]);
        read_git(git)
    }
}

fn config_path(key: &'static str) -> Result<Option<PathBuf>> {
    let path = env::var_os(key).map(PathBuf::from);
    // An empty XDG override selects the default. An empty explicit Git file
    // disables the global configuration.
    if path
        .as_ref()
        .is_some_and(|p| p.is_relative() && (key == "HOME" || !p.as_os_str().is_empty()))
    {
        return Err(ClientError {
            key,
            reason: "must be an absolute path",
        }
        .into());
    }
    Ok(path)
}

fn read_git(git: Command) -> Result<Option<ClientIdentity>> {
    // Include room for overridden records while bounding the entire read.
    let output = probe::client_read(git, 64 * 1024, "client Git identity read")
        .context(setup("could not be read with git"))?;
    match output {
        ProbeOutput::Completed(status, bytes, stderr) => {
            Ok(interpret(status.code(), &bytes, !stderr.is_empty())?)
        }
        ProbeOutput::Exceeded(_) => Err(setup("read exceeds 64 KiB").into()),
        ProbeOutput::TimedOut(..) => Err(setup("read timed out").into()),
        ProbeOutput::Matched => Err(setup("read ended unexpectedly").into()),
    }
}

fn interpret(
    status: Option<i32>,
    bytes: &[u8],
    diagnostic: bool,
) -> Result<Option<ClientIdentity>, ClientError> {
    if !diagnostic && status == Some(1) && bytes.is_empty() {
        return Ok(None);
    }
    if diagnostic || status != Some(0) {
        return Err(setup("could not be read from the global Git configuration"));
    }
    let framing = || setup("has invalid Git output framing");
    let records = bytes.strip_suffix(&[0]).ok_or_else(framing)?;
    let mut name = None;
    let mut email = None;
    for record in records.split(|&b| b == 0) {
        let mut fields = record.splitn(2, |&b| b == b'\n');
        let slot = match fields.next() {
            Some(b"user.name") => &mut name,
            Some(b"user.email") => &mut email,
            _ => return Err(framing()),
        };
        // A valueless entry has only its key in --null --get-regexp output.
        *slot = Some(fields.next().unwrap_or_default());
    }
    Ok(Some(ClientIdentity {
        name: name.map(|raw| validate("user.name", raw)).transpose()?,
        email: email.map(|raw| validate("user.email", raw)).transpose()?,
    }))
}

fn validate(key: &'static str, raw: &[u8]) -> Result<String, ClientError> {
    let error = |reason| ClientError { key, reason };
    if raw.len() > LIMIT {
        return Err(error("exceeds 4 KiB"));
    }
    let value = std::str::from_utf8(raw).map_err(|_| error("is not valid UTF-8"))?;
    if value.chars().any(|c| {
        c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return Err(error("contains control characters"));
    }
    if value.trim().is_empty() {
        return Err(error("is empty or whitespace-only"));
    }
    Ok(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{LIMIT, interpret};

    #[test]
    fn git_identity_spawn_error_keeps_its_os_cause() -> anyhow::Result<()> {
        let error = super::read_git(std::process::Command::new(""))
            .err()
            .ok_or_else(|| anyhow::anyhow!("missing executable succeeded"))?;
        assert_eq!(
            error
                .root_cause()
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::NotFound)
        );
        Ok(())
    }

    #[test]
    fn git_identity_read_status_and_framing() -> anyhow::Result<()> {
        assert!(interpret(Some(1), b"", false)?.is_none());
        for (code, bytes, diagnostic) in [
            (Some(1), &b""[..], true),
            (Some(0), b"user.name\nvalue\0", true),
            (Some(1), b"value", false),
            (Some(2), b"", false),
            (None, b"", false),
            (Some(0), b"unframed", false),
            (Some(0), b"a\0b\0", false),
        ] {
            assert!(interpret(code, bytes, diagnostic).is_err());
        }
        Ok(())
    }

    #[test]
    fn git_identity_validates_bytes_without_changing_literals() -> anyhow::Result<()> {
        let parse = |raw: &[u8]| super::validate("user.name", raw);
        let literal = "  Å ' \" ` $ = # , مرحبا  ";
        assert_eq!(parse(literal.as_bytes())?, literal);
        assert_eq!(parse(&vec![b'a'; LIMIT])?.len(), LIMIT);
        for value in [&b""[..], b"  ", &[0xff], &vec![b'a'; LIMIT + 1]] {
            assert!(parse(value).is_err());
        }
        for ch in [
            '\0', '\t', '\n', '\u{7f}', '\u{85}', '\u{061c}', '\u{200e}', '\u{200f}', '\u{2028}',
            '\u{2029}',
        ]
        .into_iter()
        .chain('\u{202a}'..='\u{202e}')
        .chain('\u{2066}'..='\u{2069}')
        {
            let error = parse(format!("sentinel{ch}value").as_bytes())
                .err()
                .ok_or_else(|| anyhow::anyhow!("accepted prohibited character"))?;
            assert_eq!(
                error.to_string(),
                "client user.name contains control characters; correct it or omit --git-identity"
            );
        }
        Ok(())
    }
}

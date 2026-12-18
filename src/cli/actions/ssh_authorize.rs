//! Validate and collect client public keys before opening a workspace session.

use std::{
    collections::HashSet,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{Mode, OFlags, open};

use crate::provider::probe::{self, ProbeOutput};

const PAYLOAD_LIMIT: usize = 64 * 1024;
const LINE_LIMIT: usize = 16 * 1024;
const COMPANION_LINE_LIMIT: usize = 8 * 1024;
const KEY_LIMIT: usize = 64;

#[derive(Clone, Copy, Default)]
pub(super) enum KeyPolicy {
    #[default]
    OpenSsh,
    Companion,
}

/// Validated public keys for the installer, and how many distinct keys each
/// source contributed. A key in both is counted for the files.
pub(super) struct Collected {
    pub(super) payload: String,
    files: usize,
    agent: usize,
}

impl Collected {
    /// What was sent for authorization: counts and sources, never key material.
    pub(super) fn summary(&self) -> String {
        let total = self.files + self.agent;
        let keys = if total == 1 {
            "public key"
        } else {
            "public keys"
        };
        match (self.files, self.agent) {
            (_, 0) => format!("{total} {keys} from --authorize-key"),
            (0, _) => format!("{total} {keys} from the local SSH agent"),
            (files, agent) => format!(
                "{total} {keys} ({files} from --authorize-key, {agent} from the local SSH agent)"
            ),
        }
    }
}

pub(super) fn collect(agent: bool, files: &[PathBuf], policy: KeyPolicy) -> Result<Collected> {
    ensure!(
        files.len() <= KEY_LIMIT,
        "pass at most {KEY_LIMIT} --authorize-key files"
    );
    let mut keys = Keys {
        policy,
        ..Keys::default()
    };
    for path in files {
        let source = || {
            format!(
                "read public keys from --authorize-key {}",
                crate::diagnostics::bounded_quote(&path.to_string_lossy())
            )
        };
        let bytes = read_file(path).with_context(source)?;
        keys.add(&bytes).with_context(source)?;
    }
    let from_files = keys.identities.len();
    if agent {
        keys.add(&agent_keys()?)
            .context("validate public keys from the local SSH agent")?;
    }
    ensure!(
        !keys.payload.is_empty(),
        "no public keys found; load a key into the local SSH agent or pass a populated --authorize-key file"
    );
    // The installer commits only after this empty terminator arrives.
    keys.payload.push('\n');
    Ok(Collected {
        files: from_files,
        agent: keys.identities.len() - from_files,
        payload: keys.payload,
    })
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    // Inspect the opened descriptor. NONBLOCK keeps a FIFO from blocking open.
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .context("open a public key file without following symlinks")?;
    let file = File::from(fd);
    ensure!(
        file.metadata()?.is_file(),
        "select a regular public key file"
    );
    let mut bytes = Vec::new();
    file.take(PAYLOAD_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= PAYLOAD_LIMIT,
        "public key file exceeds 64 KiB"
    );
    Ok(bytes)
}

fn agent_keys() -> Result<Vec<u8>> {
    let mut command = Command::new("ssh-add");
    command
        .args(["-L"])
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("LC_ALL", "C");
    match probe::client_read(command, PAYLOAD_LIMIT, "read local SSH agent public keys")? {
        ProbeOutput::Completed(status, stdout, _) if status.success() => Ok(stdout),
        // OpenSSH reports an empty agent on stdout with status 1.
        ProbeOutput::Completed(status, stdout, _)
            if status.code() == Some(1) && stdout == b"The agent has no identities.\n" =>
        {
            Ok(Vec::new())
        }
        ProbeOutput::Completed(..) => {
            bail!("ssh-add -L failed; check SSH_AUTH_SOCK and load a key into the local SSH agent")
        }
        ProbeOutput::TimedOut(..) => bail!("ssh-add -L timed out; check the local SSH agent"),
        ProbeOutput::Exceeded(_) => bail!("ssh-add -L returned more than 64 KiB"),
        ProbeOutput::Matched => bail!("local SSH agent read ended early"),
    }
}

#[derive(Default)]
struct Keys {
    policy: KeyPolicy,
    identities: HashSet<(String, String)>,
    count: usize,
    payload: String,
}

impl Keys {
    fn add(&mut self, bytes: &[u8]) -> Result<()> {
        let text = std::str::from_utf8(bytes).context("public keys must be UTF-8")?;
        ensure!(
            !text.contains("PRIVATE KEY"),
            "private key material rejected; select the corresponding .pub file"
        );
        for (index, line) in text.split_terminator('\n').enumerate() {
            self.add_line(line)
                .with_context(|| format!("invalid public key input on line {}", index + 1))?;
        }
        Ok(())
    }

    fn add_line(&mut self, line: &str) -> Result<()> {
        ensure!(
            !line.chars().any(char::is_control),
            "control character in public key input"
        );
        let (limit, message) = match self.policy {
            KeyPolicy::OpenSsh => (LINE_LIMIT, "public key line exceeds 16 KiB"),
            KeyPolicy::Companion => (
                COMPANION_LINE_LIMIT,
                "public key line exceeds sshpod-agent's 8 KiB limit",
            ),
        };
        ensure!(line.len() <= limit, "{message}");
        let line = line.trim_matches(' ');
        if line.is_empty() || line.starts_with('#') {
            return Ok(());
        }
        let mut fields = line.splitn(2, ' ');
        let kind = fields.next().unwrap_or_default();
        let standard = matches!(
            kind,
            "ssh-ed25519"
                | "ssh-rsa"
                | "ecdsa-sha2-nistp256"
                | "ecdsa-sha2-nistp384"
                | "ecdsa-sha2-nistp521"
        );
        if matches!(self.policy, KeyPolicy::Companion) {
            ensure!(
                standard,
                "sshpod-agent supports Ed25519, RSA, and NIST ECDSA public keys. If the local SSH agent holds an sk-* key, select a compatible public key file with --authorize-key on its own"
            );
        }
        ensure!(
            standard
                || matches!(
                    kind,
                    "sk-ssh-ed25519@openssh.com" | "sk-ecdsa-sha2-nistp256@openssh.com"
                ),
            "use a supported OpenSSH public key type without authorized_keys options"
        );
        let rest = fields.next().unwrap_or_default().trim_start_matches(' ');
        let encoded = rest.split(' ').next().unwrap_or_default();
        ensure!(valid_base64(encoded), "invalid public key base64");
        self.count += 1;
        ensure!(
            self.count <= KEY_LIMIT,
            "select at most {KEY_LIMIT} public keys"
        );
        if self
            .identities
            .insert((kind.to_owned(), encoded.to_owned()))
        {
            ensure!(
                self.payload.len() + line.len() + 1 < PAYLOAD_LIMIT,
                "public key payload exceeds 64 KiB"
            );
            self.payload.push_str(line);
            self.payload.push('\n');
        }
        Ok(())
    }
}

fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn valid_base64(encoded: &str) -> bool {
    if !(16..=8192).contains(&encoded.len()) || !encoded.len().is_multiple_of(4) {
        return false;
    }
    let data = encoded.trim_end_matches('=');
    let padding = encoded.len() - data.len();
    let mask = match padding {
        0 => 0,
        1 => 0b11,
        2 => 0b1111,
        _ => return false,
    };
    data.bytes().all(|byte| sextet(byte).is_some())
        && data
            .bytes()
            .last()
            .and_then(sextet)
            .is_some_and(|last| last & mask == 0)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    fn summary_names_counts_and_sources_only() {
        let summary = |files, agent| {
            Collected {
                payload: "ssh-ed25519 AAAAAAAAAAAAAAAA\n\n".into(),
                files,
                agent,
            }
            .summary()
        };
        assert_eq!(summary(0, 1), "1 public key from the local SSH agent");
        assert_eq!(summary(2, 0), "2 public keys from --authorize-key");
        assert_eq!(
            summary(1, 2),
            "3 public keys (1 from --authorize-key, 2 from the local SSH agent)"
        );
        assert!(!summary(1, 2).contains("AAAA"));
    }

    #[test]
    fn companion_accepts_its_five_key_types_and_rejects_security_keys() -> Result<()> {
        let mut companion = Keys {
            policy: KeyPolicy::Companion,
            ..Keys::default()
        };
        for kind in [
            "ssh-ed25519",
            "ssh-rsa",
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp384",
            "ecdsa-sha2-nistp521",
        ] {
            companion.add(format!("{kind} AAAAAAAAAAAAAAAA\n").as_bytes())?;
        }
        assert_eq!(companion.count, 5);
        let mut openssh = Keys::default();
        for kind in [
            "sk-ssh-ed25519@openssh.com",
            "sk-ecdsa-sha2-nistp256@openssh.com",
        ] {
            let key = format!("{kind} AAAAAAAAAAAAAAAA token");
            openssh.add(key.as_bytes())?;
            let error = companion
                .add(key.as_bytes())
                .err()
                .context("companion accepted a security key")?;
            let error = format!("{error:#}");
            assert!(error.contains("Ed25519, RSA, and NIST ECDSA"));
            assert!(error.contains("--authorize-key"));
            assert!(!companion.payload.contains("sk-"));
        }
        Ok(())
    }

    #[test]
    fn rejects_options_private_keys_controls_and_invalid_base64() {
        for line in [
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "ssh-ed25519 AAAAAAAAAAAAAAAA PRIVATE KEY",
            "command=\"true\" ssh-ed25519 AAAAAAAAAAAAAAAA",
            "ssh-dss AAAAAAAAAAAAAAAA",
            "ssh-ed25519 AAAAAAAAAAAAAAAA\tcomment",
            "ssh-ed25519 AAAAAAAAAAAAAAAA\r",
            "ssh-ed25519 AAAAAAAAAAAAAAAA\u{85}",
            "ssh-ed25519 AAAAAAAAAAAAAAAA\ninjected directive",
            "ssh-ed25519 AAAAAAAAAAAAAAA!",
            "ssh-ed25519 AAAAAAAAAAAAAB==",
            "ssh-ed25519 AAAAAAAAAAAAA===",
            "ssh-ed25519 AAAAAAAAAA=AAAAA",
            "ssh-ed25519",
        ] {
            assert!(Keys::default().add(line.as_bytes()).is_err(), "{line:?}");
        }
    }

    #[test]
    fn preserves_order_and_first_comment() -> Result<()> {
        let mut keys = Keys::default();
        keys.add(
            b"# ignored\n  \n ssh-ed25519 AAAAAAAAAAAAAAAA first\nssh-rsa AAAAAAAAAAAAAAA= second",
        )?;
        keys.add(b"ssh-ed25519 AAAAAAAAAAAAAAAA different\n")?;
        assert_eq!(
            keys.payload,
            "ssh-ed25519 AAAAAAAAAAAAAAAA first\nssh-rsa AAAAAAAAAAAAAAA= second\n"
        );
        Ok(())
    }

    #[test]
    fn bounds_key_count_line_and_payload() -> Result<()> {
        let repeated = "ssh-ed25519 AAAAAAAAAAAAAAAA\n".repeat(KEY_LIMIT + 1);
        assert!(Keys::default().add(repeated.as_bytes()).is_err());
        let oversized = format!("ssh-ed25519 AAAAAAAAAAAAAAAA {}", "x".repeat(LINE_LIMIT));
        assert!(Keys::default().add(oversized.as_bytes()).is_err());
        let mut payload = String::new();
        let comment = "x".repeat(15000);
        for byte in b'A'..=b'E' {
            let encoded = char::from(byte).to_string().repeat(16);
            writeln!(payload, "ssh-ed25519 {encoded} {comment}")?;
        }
        assert!(Keys::default().add(payload.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn companion_enforces_8_kib_line_limit() -> Result<()> {
        let prefix = "ssh-ed25519 AAAAAAAAAAAAAAAA ";
        let exact = format!(
            "{prefix}{}",
            "x".repeat(COMPANION_LINE_LIMIT - prefix.len())
        );
        assert_eq!(exact.len(), COMPANION_LINE_LIMIT);
        let over = format!("{exact}x");
        assert_eq!(over.len(), COMPANION_LINE_LIMIT + 1);

        let mut companion = Keys {
            policy: KeyPolicy::Companion,
            ..Keys::default()
        };
        companion.add(exact.as_bytes())?;
        let error = companion
            .add(over.as_bytes())
            .err()
            .context("companion accepted an 8193-byte key line")?;
        assert!(format!("{error:#}").contains("8 KiB"));
        assert!(Keys::default().add(over.as_bytes()).is_ok());
        Ok(())
    }
}

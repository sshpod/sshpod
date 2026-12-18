//! Verify release assets against the manifest pinned in the client.

use std::{
    collections::HashMap,
    io::{self, Read},
};

use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tar::{Archive, EntryType};

pub(super) const VERSION: &str = "0.1.3";
pub(super) const DEFAULT_BASE_URL: &str = "https://github.com/sshpod/agent/releases/download";
pub(super) const SUMS: &str = "SHA256SUMS";
pub(super) const SUMS_LIMIT: usize = 64 * 1024;
pub(super) const ARCHIVE_LIMIT: usize = 16 * 1024 * 1024;
const UNPACK_LIMIT: u64 = 32 * 1024 * 1024;
const SUMS_SHA256: &str = "06ed83adabf492d21f711ce7d08e1c7e493e5887d78953d006ec06165edb49ac";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Arch {
    X86_64,
    Aarch64,
}

#[derive(Clone, Copy)]
pub(super) struct Release<'a> {
    pub(super) target: &'a str,
    pub(super) archive: &'a str,
    pub(super) archive_sha256: &'a str,
    pub(super) binary_member: &'a str,
    pub(super) binary_sha256: &'a str,
    pub(super) binary_size: usize,
    pub(super) sums_sha256: &'a str,
}

impl Arch {
    pub(super) const fn release(self) -> Release<'static> {
        match self {
            Self::X86_64 => Release {
                target: "x86_64-unknown-linux-musl",
                archive: "sshpod-agent-0.1.3-x86_64-unknown-linux-musl.tar.gz",
                archive_sha256: "52bcc4854dd5c499471dbb2c4f4a73ef3c3e7b245ff612f48f95a8bc63ba2fb4",
                binary_member: "sshpod-agent-0.1.3-x86_64-unknown-linux-musl/sshpod-agent",
                binary_sha256: "b634279db9ad823d2af291fed9485db6bab5be43f76928163ad775bd71a14fe5",
                binary_size: 4_094_120,
                sums_sha256: SUMS_SHA256,
            },
            Self::Aarch64 => Release {
                target: "aarch64-unknown-linux-musl",
                archive: "sshpod-agent-0.1.3-aarch64-unknown-linux-musl.tar.gz",
                archive_sha256: "b7fd5f0f3705f28f54f51f54f6b30be08f5c1928ffe8afd06183bfe3d9350e34",
                binary_member: "sshpod-agent-0.1.3-aarch64-unknown-linux-musl/sshpod-agent",
                binary_sha256: "a13635dd143189c4edcfe5450a50c6fef689db63e0003537e7c1d13494ba3229",
                binary_size: 3_544_712,
                sums_sha256: SUMS_SHA256,
            },
        }
    }
}

fn parse_sums(bytes: &[u8]) -> Result<HashMap<&str, &str>> {
    let text = std::str::from_utf8(bytes).context("SHA256SUMS must be UTF-8")?;
    let mut sums = HashMap::new();
    for (index, line) in text.split_terminator('\n').enumerate() {
        let (digest, filename) = line
            .split_at_checked(64)
            .and_then(|(digest, rest)| {
                Some((
                    digest,
                    rest.strip_prefix("  ")
                        .or_else(|| rest.strip_prefix(" *"))?,
                ))
            })
            .with_context(|| format!("invalid SHA256SUMS line {}", index + 1))?;
        ensure!(
            digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                && !filename.is_empty()
                && !matches!(filename, "." | "..")
                && filename
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid SHA256SUMS line {}",
            index + 1
        );
        ensure!(
            sums.insert(filename, digest).is_none(),
            "duplicate SHA256SUMS filename on line {}",
            index + 1
        );
    }
    ensure!(!sums.is_empty(), "SHA256SUMS is empty");
    Ok(sums)
}

impl Release<'_> {
    pub(super) fn verify_sums(&self, bytes: &[u8]) -> Result<()> {
        ensure!(sha256(bytes) == self.sums_sha256, "SHA256SUMS pin mismatch");
        let sums = parse_sums(bytes)?;
        ensure!(
            sums.get(self.archive) == Some(&self.archive_sha256),
            "SHA256SUMS archive entry disagrees with the pinned release"
        );
        Ok(())
    }

    pub(super) fn extract(&self, compressed: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            sha256(compressed) == self.archive_sha256,
            "sshpod-agent archive SHA-256 mismatch"
        );
        let stream = GzDecoder::new(compressed).take(UNPACK_LIMIT + 1);
        let mut archive = Archive::new(stream);
        let binary = self.read_member(&mut archive);
        let mut stream = archive.into_inner();
        // tar stops at its end marker. Drain the gzip stream so padding
        // counts toward the limit and gzip checksum errors surface.
        let drained = if binary.is_ok() {
            io::copy(&mut stream, &mut io::sink()).context("finish reading sshpod-agent gzip")
        } else {
            Ok(0)
        };
        ensure!(
            stream.limit() > 0,
            "sshpod-agent archive exceeds the 32 MiB decompression limit"
        );
        drained?;
        let binary = binary?;
        self.verify_binary(&binary)?;
        Ok(binary)
    }

    fn read_member(&self, archive: &mut Archive<impl Read>) -> Result<Vec<u8>> {
        let mut binary = None;
        // The pinned member fits a standard tar header. Refuse extended
        // records that can override the path or describe a sparse file.
        for entry in archive.entries()?.raw(true) {
            let mut entry = entry.context("read sshpod-agent tar header")?;
            let kind = entry.header().entry_type();
            ensure!(
                !matches!(
                    kind,
                    EntryType::GNULongName
                        | EntryType::GNULongLink
                        | EntryType::XGlobalHeader
                        | EntryType::XHeader
                        | EntryType::GNUSparse
                ),
                "unexpected extended sshpod-agent tar header"
            );
            let path = entry.path_bytes();
            let member = path.strip_suffix(b"/").unwrap_or(&path);
            ensure!(
                !member.contains(&b'\\')
                    && member.split(|b| *b == b'/').all(|part| {
                        !part.is_empty()
                            && part != b"."
                            && part != b".."
                            && !part.iter().any(u8::is_ascii_control)
                    }),
                "unsafe path in sshpod-agent archive"
            );
            if member != self.binary_member.as_bytes() {
                continue;
            }
            ensure!(binary.is_none(), "duplicate sshpod-agent binary member");
            ensure!(
                kind.is_file() && path.as_ref() == member,
                "sshpod-agent tar member must be a regular file"
            );
            ensure!(
                entry.size() == self.binary_size as u64,
                "sshpod-agent tar member has the wrong size"
            );
            let mut contents = Vec::with_capacity(self.binary_size);
            entry.read_to_end(&mut contents)?;
            binary = Some(contents);
        }
        binary.context("sshpod-agent binary member missing from archive")
    }

    pub(super) fn verify_binary(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.starts_with(b"\x7fELF"),
            "sshpod-agent is missing ELF magic"
        );
        ensure!(
            bytes.len() == self.binary_size,
            "sshpod-agent binary size mismatch"
        );
        ensure!(
            sha256(bytes) == self.binary_sha256,
            "sshpod-agent binary SHA-256 mismatch"
        );
        Ok(())
    }
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    fn hex(nibble: u8) -> char {
        char::from(if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + (nibble - 10)
        })
    }
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        digest.push(hex(byte >> 4));
        digest.push(hex(byte & 0xf));
    }
    digest
}

#[cfg(test)]
pub(super) mod tests;

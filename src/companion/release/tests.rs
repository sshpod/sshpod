use std::io::{self, Write};

use anyhow::{Context, Result};
use flate2::{Compression, write::GzEncoder};
use tar::{Builder, Header};

use super::*;

pub(in crate::companion) const BODY: &[u8] = b"\x7fELFverified fixture";
const ARCHIVE: &str = "fixture.tar.gz";
const MEMBER: &str = "fixture/sshpod-agent";

pub(in crate::companion) struct Fixture {
    pub(super) archive: Vec<u8>,
    pub(super) archive_hash: String,
    pub(in crate::companion) sums: Vec<u8>,
    sums_hash: String,
    binary_hash: String,
}

impl Fixture {
    pub(in crate::companion) fn new() -> Result<Self> {
        Ok(Self::for_archive(archive(
            &[(MEMBER, EntryType::Regular, BODY)],
            0,
        )?))
    }

    fn for_archive(archive: Vec<u8>) -> Self {
        let archive_hash = sha256(&archive);
        Self::with_sums(archive, format!("{archive_hash}  {ARCHIVE}\n").into_bytes())
    }

    fn with_sums(archive: Vec<u8>, sums: Vec<u8>) -> Self {
        Self {
            archive_hash: sha256(&archive),
            archive,
            sums_hash: sha256(&sums),
            sums,
            binary_hash: sha256(BODY),
        }
    }

    pub(in crate::companion) fn release(&self) -> Release<'_> {
        Release {
            archive: ARCHIVE,
            target: Arch::X86_64.release().target,
            archive_sha256: &self.archive_hash,
            binary_member: MEMBER,
            binary_sha256: &self.binary_hash,
            binary_size: BODY.len(),
            sums_sha256: &self.sums_hash,
        }
    }

    pub(in crate::companion) fn write_to(&self, directory: &std::path::Path) -> Result<()> {
        std::fs::create_dir_all(directory)?;
        std::fs::write(directory.join(ARCHIVE), &self.archive)?;
        std::fs::write(directory.join(SUMS), &self.sums)?;
        Ok(())
    }
}

fn archive(entries: &[(&str, EntryType, &[u8])], padding: u64) -> Result<Vec<u8>> {
    let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (path, kind, bytes) in entries {
        let mut header = Header::new_ustar();
        header.set_entry_type(*kind);
        header.set_size(bytes.len() as u64);
        header.set_mode(0o500);
        if kind.is_symlink() || kind.is_hard_link() {
            header.set_link_name("elsewhere")?;
        }
        // Write raw path bytes so the fixture can represent paths the tar
        // builder itself would refuse.
        header
            .as_mut_bytes()
            .get_mut(..path.len())
            .context("fixture path too long")?
            .write_all(path.as_bytes())?;
        header.set_cksum();
        builder.append(&header, *bytes)?;
    }
    let mut gzip = builder.into_inner()?;
    io::copy(&mut io::repeat(0).take(padding), &mut gzip)?;
    Ok(gzip.finish()?)
}

#[test]
fn verifies_assets_in_order_and_extracts_only_the_binary() -> Result<()> {
    let fixture = Fixture::for_archive(archive(
        &[
            ("fixture/", EntryType::Directory, b""),
            ("fixture/README", EntryType::Regular, b"ignored"),
            (MEMBER, EntryType::Regular, BODY),
        ],
        0,
    )?);
    let release = fixture.release();
    release.verify_sums(&fixture.sums)?;
    assert_eq!(release.extract(&fixture.archive)?, BODY);
    for arch in [Arch::X86_64, Arch::Aarch64] {
        let pin = arch.release();
        assert!(pin.archive.contains(pin.target));
        assert!(pin.binary_member.ends_with("/sshpod-agent"));
        assert_eq!(pin.binary_sha256.len(), 64);
    }
    Ok(())
}

#[test]
fn refuses_manifest_archive_and_binary_tampering() -> Result<()> {
    let fixture = Fixture::new()?;
    let release = fixture.release();
    assert!(release.verify_sums(b"modified sums").is_err());
    assert!(release.extract(b"modified archive").is_err());
    let wrong = "0".repeat(64);
    let substituted = Fixture::with_sums(
        fixture.archive.clone(),
        format!("{wrong}  {ARCHIVE}\n").into_bytes(),
    );
    assert!(
        substituted
            .release()
            .verify_sums(&substituted.sums)
            .is_err()
    );
    let error = Release {
        binary_sha256: &wrong,
        ..release
    }
    .extract(&fixture.archive)
    .err()
    .context("expected verification failure")?;
    assert!(error.to_string().contains("binary SHA-256 mismatch"));
    assert!(
        Release {
            binary_size: 1,
            ..release
        }
        .extract(&fixture.archive)
        .is_err()
    );
    Ok(())
}

#[test]
fn strictly_parses_checksum_records() {
    let hash = "a".repeat(64);
    for text in [
        String::new(),
        format!("{hash} fixture.tar.gz"),
        format!("{hash}  "),
        format!("{hash}  ./fixture.tar.gz"),
        format!("{hash}  fixture.tar.gz\r\n"),
        format!("{hash}  fixture.tar.gz\n\n"),
        format!("{hash}  fixture.tar.gz\n{hash} *fixture.tar.gz"),
        format!("{hash}  snow☃"),
        format!("{}  fixture.tar.gz", "g".repeat(64)),
    ] {
        assert!(parse_sums(text.as_bytes()).is_err(), "{text:?}");
    }
    let text = format!("{hash} *fixture.tar.gz\n{hash}  other.zip\n");
    assert!(parse_sums(text.as_bytes()).is_ok());
    assert!(parse_sums(&[0xff]).is_err());
}

#[test]
fn refuses_unsafe_paths_types_duplicates_and_non_elf() -> Result<()> {
    let regular = (MEMBER, EntryType::Regular, BODY);
    let other = vec![b'x'; BODY.len()];
    for (entries, expected) in [
        (
            vec![regular, ("fixture/../escape", EntryType::Regular, b"")],
            "unsafe path",
        ),
        (
            vec![regular, ("/escape", EntryType::Regular, b"")],
            "unsafe path",
        ),
        (
            vec![regular, ("fixture\\escape", EntryType::Regular, b"")],
            "unsafe path",
        ),
        (
            vec![
                regular,
                ("./fixture/sshpod-agent", EntryType::Regular, BODY),
            ],
            "unsafe path",
        ),
        (vec![(MEMBER, EntryType::Symlink, b"")], "regular file"),
        (vec![(MEMBER, EntryType::Link, b"")], "regular file"),
        (vec![(MEMBER, EntryType::Directory, b"")], "regular file"),
        (vec![(MEMBER, EntryType::GNUSparse, b"")], "extended"),
        (vec![regular, regular], "duplicate"),
        (
            vec![(MEMBER, EntryType::Regular, other.as_slice())],
            "ELF magic",
        ),
        (
            vec![("unused", EntryType::Regular, b"")],
            "missing from archive",
        ),
    ] {
        let fixture = Fixture::for_archive(archive(&entries, 0)?);
        let error = fixture
            .release()
            .extract(&fixture.archive)
            .err()
            .context("expected verification failure")?;
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    Ok(())
}

#[test]
fn decompression_limit_includes_data_after_the_tar_end_marker() -> Result<()> {
    let fixture = Fixture::for_archive(archive(
        &[(MEMBER, EntryType::Regular, BODY)],
        UNPACK_LIMIT,
    )?);
    let error = fixture
        .release()
        .extract(&fixture.archive)
        .err()
        .context("expected verification failure")?;
    assert!(error.to_string().contains("decompression limit"));
    Ok(())
}

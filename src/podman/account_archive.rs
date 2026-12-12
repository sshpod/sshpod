use std::io::{self, Read};

pub(super) const STREAM_LIMIT: usize = 2 * 1024 * 1024;
const FILE_LIMIT: u64 = 1024 * 1024;

/// Never unpack an image-controlled path. Read exactly one ordinary member.
pub(super) fn account_file(data: &[u8], name: &str) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::other("invalid or oversized account-file archive");
    if data.len() > STREAM_LIMIT {
        return Err(invalid());
    }
    let mut archive = tar::Archive::new(data);
    archive.set_ignore_zeros(true);
    let mut entries = archive.entries()?;
    let mut entry = entries.next().ok_or_else(invalid)??;
    let path = entry.path_bytes();
    if !entry.header().entry_type().is_file()
        || path.strip_prefix(b"./").unwrap_or(&path) != name.as_bytes()
        || entry.size() > FILE_LIMIT
    {
        return Err(invalid());
    }
    let mut content = Vec::new();
    entry.read_to_end(&mut content)?;
    if entry.size() != content.len() as u64 || entries.next().is_some() {
        return Err(invalid());
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_passwd_after_a_pax_extended_header() -> io::Result<()> {
        let passwd = b"dev:x:123:456::/:/bin/sh\n";
        let mut archive = tar::Builder::new(Vec::new());
        archive.append_pax_extensions([("mtime", b"1700000000.123456789".as_slice())])?;
        let mut header = tar::Header::new_ustar();
        header.set_size(passwd.len() as u64);
        header.set_mode(0o644);
        archive.append_data(&mut header, "passwd", passwd.as_slice())?;
        assert_eq!(account_file(&archive.into_inner()?, "passwd")?, passwd);
        Ok(())
    }

    #[test]
    fn only_reads_one_exact_regular_member() -> io::Result<()> {
        for (kind, path, count, size, valid) in [
            (b'0', "passwd", 1, 5, true),
            (b'0', "./passwd", 1, 5, true),
            (b'2', "passwd", 1, 0, false),
            (b'1', "passwd", 1, 0, false),
            (b'3', "passwd", 1, 0, false),
            (b'0', "../passwd", 1, 5, false),
            (b'0', "group", 1, 5, false),
            (b'0', "passwd", 2, 3, false),
            (b'0', "passwd", 1, 1024 * 1024 + 1, false),
        ] {
            let mut archive = tar::Builder::new(Vec::new());
            for _ in 0..count {
                let mut header = tar::Header::new_ustar();
                header.set_entry_type(tar::EntryType::new(kind));
                header.set_size(size as u64);
                header
                    .as_mut_bytes()
                    .get_mut(..path.len())
                    .ok_or_else(|| io::Error::other("header"))?
                    .copy_from_slice(path.as_bytes());
                header.set_cksum();
                archive.append(&header, vec![42; size].as_slice())?;
            }
            let content = account_file(&archive.into_inner()?, "passwd");
            if valid {
                assert_eq!(content?, [42; 5]);
            } else {
                assert!(content.is_err(), "{kind} {path}");
            }
        }
        Ok(())
    }
}

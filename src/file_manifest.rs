//! Common constraints for client input and untrusted manifests returned by a runtime.

pub(crate) const MAX_FILES: usize = 64;
pub(crate) const MAX_BYTES: usize = 1 << 20;
pub(crate) const MOUNT: &str = "/run/sshpod-secrets";
pub(crate) const MAPPED: &str = "/run/sshpod-secrets/files";

pub(crate) struct Payload {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
}

fn component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && !value.starts_with(".sshpod-")
        && !value.contains(".sshpod-next-")
        && value.len() <= 255
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(crate) fn basename(name: &str) -> bool {
    name.len() <= 100 && component(name)
}

pub(crate) fn absolute(path: &str) -> bool {
    path.len() < 4096
        && path
            .strip_prefix('/')
            .is_some_and(|s| s.split('/').all(component))
}

/// Leave room for an adjacent temporary link and a generation's longest entry.
pub(crate) fn target(path: &str) -> bool {
    const SUFFIX: usize = ".sshpod-next-".len() + 32;
    absolute(path)
        && path.len() + SUFFIX < 4096
        && path.rsplit_once('/').is_some_and(|(parent, name)| {
            name.len() + SUFFIX <= 255
                && parent.len() + "/.sshpod-secret-v1-".len() + 32 + "/files/".len() + 100 < 4096
        })
}

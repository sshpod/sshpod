//! Finite Linux capability vocabulary shared by runtime policy and user grants.

use std::fmt;

macro_rules! capabilities {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        pub(crate) enum Capability {
            $($variant),+
        }

        impl Capability {
            pub(crate) const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            pub(crate) fn parse(value: &str) -> Option<Self> {
                match capability_name(value) {
                    $(name if name.eq_ignore_ascii_case($name) => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        impl fmt::Display for Capability {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

capabilities! {
    All => "ALL",
    Chown => "CHOWN",
    DacOverride => "DAC_OVERRIDE",
    DacReadSearch => "DAC_READ_SEARCH",
    Fowner => "FOWNER",
    Fsetid => "FSETID",
    Kill => "KILL",
    Setgid => "SETGID",
    Setuid => "SETUID",
    Setpcap => "SETPCAP",
    LinuxImmutable => "LINUX_IMMUTABLE",
    NetBindService => "NET_BIND_SERVICE",
    NetBroadcast => "NET_BROADCAST",
    NetAdmin => "NET_ADMIN",
    NetRaw => "NET_RAW",
    IpcLock => "IPC_LOCK",
    IpcOwner => "IPC_OWNER",
    SysModule => "SYS_MODULE",
    SysRawio => "SYS_RAWIO",
    SysChroot => "SYS_CHROOT",
    SysPtrace => "SYS_PTRACE",
    SysPacct => "SYS_PACCT",
    SysAdmin => "SYS_ADMIN",
    SysBoot => "SYS_BOOT",
    SysNice => "SYS_NICE",
    SysResource => "SYS_RESOURCE",
    SysTime => "SYS_TIME",
    SysTtyConfig => "SYS_TTY_CONFIG",
    Mknod => "MKNOD",
    Lease => "LEASE",
    AuditWrite => "AUDIT_WRITE",
    AuditControl => "AUDIT_CONTROL",
    Setfcap => "SETFCAP",
    MacOverride => "MAC_OVERRIDE",
    MacAdmin => "MAC_ADMIN",
    Syslog => "SYSLOG",
    WakeAlarm => "WAKE_ALARM",
    BlockSuspend => "BLOCK_SUSPEND",
    AuditRead => "AUDIT_READ",
    Perfmon => "PERFMON",
    Bpf => "BPF",
    CheckpointRestore => "CHECKPOINT_RESTORE",
}

pub(crate) fn forbidden_capability(value: &str) -> Option<&'static str> {
    value.split(',').find_map(|token| {
        match capability_name(token.trim_matches(|c: char| c.is_ascii_whitespace())) {
            name if name.eq_ignore_ascii_case("ALL") => Some("cap-add:ALL"),
            name if name.eq_ignore_ascii_case("SYS_ADMIN") || name == "21" => {
                Some("cap-add:SYS_ADMIN")
            }
            _ => None,
        }
    })
}

/// Only literal, individually grantable capabilities can enter a creation plan.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct GrantableCapability(Capability);

impl GrantableCapability {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match Capability::parse(value)? {
            Capability::All | Capability::SysAdmin => None,
            capability => Some(Self(capability)),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        self.0.as_str()
    }

    // Deliberately violate the invariant only to exercise the execution guard.
    #[cfg(test)]
    pub(crate) const fn forbidden_test_values() -> [Self; 2] {
        [Self(Capability::All), Self(Capability::SysAdmin)]
    }
}

impl fmt::Display for GrantableCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn capability_name(value: &str) -> &str {
    value
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("CAP_"))
        .and_then(|_| value.get(4..))
        .unwrap_or(value)
}

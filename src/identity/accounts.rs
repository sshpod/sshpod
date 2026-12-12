use std::fmt;

#[derive(Debug, Clone, Copy, Eq, PartialEq, serde::Serialize)]
pub(crate) struct Ids {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
}

impl fmt::Display for Ids {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.uid, self.gid)
    }
}

#[derive(Debug)]
pub(crate) enum AccountError {
    User(&'static str, String),
    Group {
        reason: &'static str,
        name: String,
        selector: String,
    },
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User(reason, selector) => write!(f, "{reason}: {selector:?}"),
            Self::Group {
                reason,
                name,
                selector,
            } => {
                write!(f, "{reason}: {name:?} for selector {selector:?}")
            }
        }
    }
}
impl std::error::Error for AccountError {}

pub(super) fn decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty()
        || !bytes.iter().all(u8::is_ascii_digit)
        || (bytes.len() > 1 && bytes.starts_with(b"0"))
    {
        return None;
    }
    std::str::from_utf8(bytes)
        .ok()?
        .parse()
        .ok()
        .filter(|v| *v != u32::MAX)
}

#[derive(Clone, Copy)]
enum Part<'a> {
    Number(u32),
    Name(&'a str),
}

impl<'a> Part<'a> {
    fn parse(value: &'a str) -> Option<Self> {
        if value.bytes().all(|b| b.is_ascii_digit()) {
            decimal(value.as_bytes()).map(Self::Number)
        } else if !value.starts_with('-')
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            Some(Self::Name(value))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Selector<'a> {
    user: Part<'a>,
    group: Option<Part<'a>>,
    text: &'a str,
}

impl<'a> Selector<'a> {
    pub(crate) fn parse(text: &'a str) -> Result<Self, AccountError> {
        let error = || AccountError::User("invalid image user", text.chars().take(256).collect());
        if text.len() > 256 {
            return Err(error());
        }
        let (user, group) = text
            .split_once(':')
            .map_or((text, None), |(u, g)| (u, Some(g)));
        Ok(Self {
            user: Part::parse(user).ok_or_else(error)?,
            group: group
                .map(|g| Part::parse(g).ok_or_else(error))
                .transpose()?,
            text,
        })
    }
    pub(crate) fn numeric(self) -> Option<Ids> {
        match (self.user, self.group) {
            (Part::Number(uid), Some(Part::Number(gid))) => Some(Ids { uid, gid }),
            _ => None,
        }
    }
    /// Whether a numeric user or group, each checked on its own, differs
    /// from `ids`; names are not resolved.
    pub(crate) fn contradicts(self, ids: Ids) -> bool {
        matches!(self.user, Part::Number(uid) if uid != ids.uid)
            || matches!(self.group, Some(Part::Number(gid)) if gid != ids.gid)
    }
    pub(crate) fn literal_root(self) -> bool {
        matches!(self.user, Part::Number(0) | Part::Name("root"))
    }
    pub(crate) fn needs_group(self) -> bool {
        matches!(self.group, Some(Part::Name(_)))
    }

    pub(crate) fn resolve(self, passwd: &[u8], group: &[u8]) -> Result<Ids, AccountError> {
        if let Some(ids) = self.numeric() {
            return Ok(ids);
        }
        let bad =
            || AccountError::User("malformed matching passwd entry for user", self.text.into());
        let mut found = None;
        if let (Part::Number(uid), Some(_)) = (self.user, self.group) {
            found = Some(Ids { uid, gid: 0 });
        } else {
            for line in passwd.split(|b| *b == b'\n') {
                let mut fields = line.split(|b| *b == b':');
                let name = fields.next().unwrap_or_default();
                let uid_field = fields.nth(1).unwrap_or_default();
                let uid = decimal(uid_field);
                let named = match self.user {
                    Part::Name(wanted) if name == wanted.as_bytes() => true,
                    Part::Number(wanted)
                        if std::str::from_utf8(uid_field)
                            .ok()
                            .and_then(|v| v.parse::<u32>().ok())
                            == Some(wanted) =>
                    {
                        false
                    }
                    _ => continue,
                };
                if found.is_some() {
                    return Err(AccountError::User("duplicate image user", self.text.into()));
                }
                let gid = fields.next().and_then(decimal).ok_or_else(bad)?;
                if name.is_empty()
                    || line.len() > 16 * 1024
                    || line.contains(&0)
                    || fields.count() != 3
                {
                    return Err(bad());
                }
                found = Some(Ids {
                    uid: uid.ok_or_else(bad)?,
                    gid,
                });
                if !named {
                    break;
                }
            }
        }
        let mut ids = found.ok_or_else(|| {
            AccountError::User(
                if matches!(self.user, Part::Number(_)) {
                    "no passwd entry; specify uid:gid"
                } else {
                    "missing image user"
                },
                self.text.into(),
            )
        })?;
        match self.group {
            None => (),
            Some(Part::Number(gid)) => ids.gid = gid,
            Some(Part::Name(wanted)) => {
                let error = |reason| AccountError::Group {
                    reason,
                    name: wanted.into(),
                    selector: self.text.into(),
                };
                let mut matched = None;
                for line in group.split(|b| *b == b'\n') {
                    let mut fields = line.split(|b| *b == b':');
                    if fields.next() != Some(wanted.as_bytes()) {
                        continue;
                    }
                    if matched.is_some() {
                        return Err(error("duplicate image group"));
                    }
                    matched = fields.nth(1).and_then(decimal);
                    if matched.is_none()
                        || fields.count() != 1
                        || line.len() > 16 * 1024
                        || line.contains(&0)
                    {
                        return Err(error("malformed matching group entry"));
                    }
                }
                ids.gid = matched.ok_or_else(|| error("missing image group"))?;
            }
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_group_errors_report_the_group_and_full_selector() -> anyhow::Result<()> {
        for (name, groups, reason) in [
            ("missing", "", "missing image group"),
            ("staff", "staff:x:3:\nstaff:x:4:", "duplicate image group"),
            (
                "staff",
                "staff:x:invalid:",
                "malformed matching group entry",
            ),
        ] {
            let selector = format!("dev:{name}");
            let result =
                Selector::parse(&selector)?.resolve(b"dev:x:1:2::/:/sh", groups.as_bytes());
            assert_eq!(
                result.err().map(|error| error.to_string()),
                Some(format!("{reason}: {name:?} for selector {selector:?}"))
            );
        }
        Ok(())
    }

    #[test]
    fn names_aliases_and_explicit_groups() -> anyhow::Result<()> {
        let passwd = b"bad\ndev:x:42:43::/:/sh\nalias:x:42:55::/:/sh\n";
        let groups = b"bad\nstaff:x:77:\n";
        for (text, expected) in [
            ("42", "42:43"),
            ("alias", "42:55"),
            ("dev:staff", "42:77"),
            ("81:staff", "81:77"),
            ("123:99", "123:99"),
        ] {
            assert_eq!(
                Selector::parse(text)?.resolve(passwd, groups)?.to_string(),
                expected
            );
        }
        assert!(
            Selector::parse("81")?
                .resolve(passwd, groups)
                .is_err_and(|e| e.to_string().contains("specify uid:gid"))
        );
        assert!(
            Selector::parse("dev")?
                .resolve(&passwd.repeat(2), groups)
                .is_err()
        );
        assert!(
            Selector::parse("dev")?
                .resolve(b"dev:bad\n", groups)
                .is_err()
        );
        assert!(
            Selector::parse("dev:staff")?
                .resolve(passwd, &groups.repeat(2))
                .is_err()
        );
        assert!(
            Selector::parse("dev:absent")?
                .resolve(passwd, groups)
                .is_err()
        );
        assert!(Selector::parse("missing")?.resolve(passwd, groups).is_err());
        assert!(
            Selector::parse("42")?
                .resolve(b"bad:x:042:1::/:/sh\nok:x:42:2::/:/sh\n", groups)
                .is_err()
        );
        assert!(
            Selector::parse("dev")?
                .resolve(
                    format!("dev:x:1:2:{}:/:/sh", "x".repeat(16384)).as_bytes(),
                    groups
                )
                .is_err()
        );
        for text in ["", "00", "1:02", "4294967295:1", "dev:-2", "-1", "dev:a:b"] {
            assert!(Selector::parse(text).is_err());
        }
        assert!(Selector::parse("0:5")?.literal_root());
        assert!(Selector::parse("root")?.literal_root());
        assert!(Selector::parse("dev:staff")?.needs_group());
        Ok(())
    }
}

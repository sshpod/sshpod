//! Inspect direct Include directives without running OpenSSH or Match exec.

use std::{
    io::{self, Write},
    ops::Range,
    path::{Component, Path},
};

use super::filesystem::read_user_config;

pub(super) fn hint(home: &Path, destination: &Path, alias: &str) {
    let ssh_dir = home.join(".ssh");
    if read_user_config(&ssh_dir.join("config"))
        .is_ok_and(|config| includes(&config, home, &ssh_dir, destination, alias))
    {
        return;
    }
    let path = destination.strip_prefix(home).map_or_else(
        |_| destination.display().to_string(),
        |relative| format!("~/{}", relative.display()),
    );
    // The hint is advisory after the managed file is already written.
    let _hint = writeln!(
        io::stderr().lock(),
        "Add this line near the top of ~/.ssh/config: Include {}",
        include_argument(&path)
    );
}

fn includes(config: &str, home: &Path, ssh_dir: &Path, destination: &Path, alias: &str) -> bool {
    let mut active = true;
    for line in config.lines() {
        let line = line.trim_start_matches([' ', '\t']);
        let keyword = line.split([' ', '\t', '=']).next().unwrap_or_default();
        if !["Include", "Host", "Match"]
            .iter()
            .any(|key| keyword.eq_ignore_ascii_case(key))
        {
            continue;
        }
        let rest = line
            .get(keyword.len()..)
            .unwrap_or_default()
            .trim_start_matches([' ', '\t']);
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        let Some(arguments) = arguments(rest) else {
            return false;
        };
        if keyword.eq_ignore_ascii_case("Host") {
            active = host_matches(&arguments, alias);
        } else if keyword.eq_ignore_ascii_case("Match") {
            active = matches!(arguments.as_slice(), [arg] if arg.eq_ignore_ascii_case("all"));
        } else if active
            && arguments
                .iter()
                .any(|arg| covers(arg, home, ssh_dir, destination))
        {
            return true;
        }
    }
    false
}

fn host_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pattern in patterns {
        if let Some(excluded) = pattern.strip_prefix('!') {
            if wildcard(excluded, alias, false) {
                return false;
            }
        } else {
            matched |= wildcard(pattern, alias, false);
        }
    }
    matched
}

// OpenSSH accepts matching single or double quotes and preserves most
// backslashes for glob(3). A comment starts at an argument boundary.
pub(super) fn arguments(line: &str) -> Option<Vec<String>> {
    Some(
        arguments_with_spans(line)?
            .into_iter()
            .map(|(word, _)| word)
            .collect(),
    )
}

pub(super) fn arguments_with_spans(line: &str) -> Option<Vec<(String, Range<usize>)>> {
    let mut result = Vec::new();
    let mut chars = line.char_indices().peekable();
    while let Some(&(start, first)) = chars.peek() {
        match first {
            ' ' | '\t' => {
                chars.next();
                continue;
            }
            '#' => break,
            _ => {}
        }
        let mut word = String::new();
        let mut quote = None;
        let mut end = line.len();
        while let Some((index, ch)) = chars.next() {
            match ch {
                ' ' | '\t' if quote.is_none() => {
                    end = index;
                    break;
                }
                '\'' | '"' if quote == Some(ch) => quote = None,
                '\'' | '"' if quote.is_none() => quote = Some(ch),
                '\\' if chars.peek().is_some_and(|&(_, next)| {
                    matches!(next, '\\' | '\'' | '"') || (next == ' ' && quote.is_none())
                }) =>
                {
                    word.extend(chars.next().map(|(_, next)| next));
                }
                _ => word.push(ch),
            }
        }
        if quote.is_some() || word.is_empty() {
            return None;
        }
        result.push((word, start..end));
    }
    Some(result)
}

fn covers(pattern: &str, home: &Path, ssh_dir: &Path, destination: &Path) -> bool {
    if pattern.len() > 4096 {
        return false;
    }
    let decoded;
    let pattern = if pattern.contains("%%") {
        decoded = pattern.replace("%%", "%");
        decoded.as_str()
    } else {
        pattern
    };
    let expanded;
    let pattern = if let Some(relative) = pattern.strip_prefix("~/") {
        expanded = home.join(relative.trim_start_matches('/'));
        &expanded
    } else if pattern.starts_with('~') {
        return false;
    } else if Path::new(pattern).is_absolute() {
        Path::new(pattern)
    } else {
        expanded = ssh_dir.join(pattern);
        &expanded
    };
    let mut patterns = pattern.components();
    let mut parts = destination.components();
    loop {
        match (patterns.next(), parts.next()) {
            (None, None) => return true,
            (Some(Component::Normal(pattern)), Some(Component::Normal(part))) => {
                let (Some(pattern), Some(part)) = (pattern.to_str(), part.to_str()) else {
                    return false;
                };
                if (part.starts_with('.')
                    && !pattern.starts_with('.')
                    && !pattern.starts_with("\\."))
                    || !wildcard(pattern, part, true)
                {
                    return false;
                }
            }
            (Some(pattern), Some(part)) if pattern == part => {}
            _ => return false,
        }
    }
}

// Retry only the latest *, so a line with many wildcards cannot cause
// recursive backtracking. Path matching calls this one component at a time.
fn wildcard(mut pattern: &str, mut value: &str, glob: bool) -> bool {
    let mut retry = None;
    while let Some(ch) = value.chars().next() {
        if let Some(tail) = pattern.strip_prefix('*') {
            pattern = tail;
            retry = Some((tail, value));
        } else if let Some(tail) = atom(pattern, ch, glob) {
            pattern = tail;
            value = value.get(ch.len_utf8()..).unwrap_or_default();
        } else if let Some((tail, remaining)) = retry
            && let Some(next) = remaining.chars().next()
        {
            pattern = tail;
            value = remaining.get(next.len_utf8()..).unwrap_or_default();
            retry = Some((tail, value));
        } else {
            return false;
        }
    }
    pattern.bytes().all(|byte| byte == b'*')
}

fn atom(pattern: &str, value: char, glob: bool) -> Option<&str> {
    let first = pattern.chars().next()?;
    let tail = pattern.get(first.len_utf8()..)?;
    match first {
        '?' => Some(tail),
        '\\' if glob => tail.strip_prefix(value),
        '[' if glob => match bracket(tail, value) {
            Some((rest, matched)) => matched.then_some(rest),
            None => (value == '[').then_some(tail),
        },
        _ => (first == value).then_some(tail),
    }
}

fn bracket(pattern: &str, value: char) -> Option<(&str, bool)> {
    let negated = pattern.starts_with(['!', '^']);
    let pattern = if negated { pattern.get(1..)? } else { pattern };
    let prefix = usize::from(pattern.starts_with(']'));
    let (part, tail) = pattern.get(prefix..)?.split_once(']')?;
    let mut chars = pattern.get(..prefix + part.len())?.chars().peekable();
    let mut matched = false;
    while let Some(first) = chars.next() {
        if chars.peek() == Some(&'-') {
            chars.next();
            if let Some(last) = chars.next() {
                matched |= (first..=last).contains(&value);
                continue;
            }
            matched |= value == '-';
        }
        matched |= first == value;
    }
    Some((tail, matched != negated))
}

fn include_argument(path: &str) -> String {
    let mut escaped = String::new();
    for ch in path.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\\\"),
            '"' => escaped.push_str(r#"\""#),
            '*' | '?' | '[' => {
                escaped.push_str(r"\\");
                escaped.push(ch);
            }
            '%' => escaped.push_str("%%"),
            '$' => escaped.push_str("[$]"),
            _ => escaped.push(ch),
        }
    }
    if path.contains([' ', '\t', '#', '\'', '"', '\\', '*', '?', '[', '$']) {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_active_direct_includes_and_openssh_globs() {
        let home = Path::new("/home/test");
        let ssh = home.join(".ssh");
        let destination = ssh.join("config.d/sshpod");
        let includes = |text| includes(text, home, &ssh, &destination, "demo.local.sshpod");
        for config in [
            "include= \"~/.ssh/config.d/*\" # useful",
            "Include nowhere config.d/sshp?d",
            "Host *.sshpod !other*\n  INCLUDE config.d/[s-t]shpod",
            "Match all\nInclude /home/test/.ssh/config.d/*",
        ] {
            assert!(includes(config), "{config}");
        }
        for config in [
            "# Include config.d/*",
            "Host other\nInclude config.d/*",
            "Host !demo* *\nInclude config.d/*",
            "Match exec whatever\nInclude config.d/*",
            "Include *",
            "Include config.d/[!s]*",
        ] {
            assert!(!includes(config), "{config}");
        }
    }

    #[test]
    fn hint_quotes_spaces_and_glob_metacharacters() {
        let home = Path::new("/home/test");
        let ssh = home.join(".ssh");
        let path = "~/.ssh/my [ssh*?] \"file\" \\ ${value} %";
        let destination = home.join(".ssh/my [ssh*?] \"file\" \\ ${value} %");
        let line = format!("Include {}", include_argument(path));
        assert!(
            includes(&line, home, &ssh, &destination, "demo.local.sshpod"),
            "{line}"
        );
    }
}

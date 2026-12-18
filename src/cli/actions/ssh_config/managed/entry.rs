//! Interpret the managed Host and its sshpod-generated `ProxyCommand`.

use std::{fmt::Write as _, ops::Range, path::Path};

use anyhow::{Context, Result, bail, ensure};

use super::include::{arguments, arguments_with_spans};
use crate::{
    cli::actions::ssh_config::{
        Transport, executable, host_alias, quote_proxy_argument, validate_sshd_config,
        write_transport,
    },
    provider::validate_name,
};

pub(super) fn directive(line: &str) -> (&str, &str) {
    let line = line.trim_start_matches([' ', '\t']);
    let end = line.find([' ', '\t', '=']).unwrap_or(line.len());
    let rest = line[end..].trim_start_matches([' ', '\t']);
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    (&line[..end], rest.trim_start_matches([' ', '\t']))
}

pub(in super::super) struct Entry<'a> {
    source: &'a str,
    pub(in super::super) workspace: &'a str,
    pub(in super::super) provider: &'a str,
    pub(in super::super) executable: String,
    executable_span: Range<usize>,
    pub(in super::super) transport: Transport,
    transport_span: Range<usize>,
    pub(in super::super) user: Option<String>,
    user_span: Option<Range<usize>>,
    forward: Option<(String, Range<usize>)>,
    host_end: usize,
    forward_end: Option<usize>,
}

impl<'a> Entry<'a> {
    pub(in super::super) fn parse(alias: &str, source: &'a str) -> Result<Self> {
        Self::read(alias, source)
            .with_context(|| format!("cannot safely parse managed OpenSSH host {alias:?}"))
    }

    fn read(alias: &str, source: &'a str) -> Result<Self> {
        let mut host_end = None;
        let mut proxy = None;
        let mut user = None;
        let mut forward = None;
        let mut forward_end = None;
        let mut offset = 0;
        for raw in source.split_inclusive('\n') {
            let line = raw.trim_end_matches(['\r', '\n']);
            let (key, value) = directive(line);
            let start = offset + line.len() - value.len();
            offset += raw.len();
            match key.to_ascii_lowercase().as_str() {
                "" => (),
                _ if key.starts_with('#') => (),
                "host" => {
                    ensure!(host_end.is_none(), "multiple Host directives");
                    ensure!(
                        arguments(value).is_some_and(|args| args.as_slice() == [alias]),
                        "Host must match its sshpod marker"
                    );
                    host_end = Some(offset);
                }
                _ => {
                    ensure!(host_end.is_some(), "directive precedes the managed Host");
                    match key.to_ascii_lowercase().as_str() {
                        "match" | "include" | "proxyjump" => bail!("ambiguous {key} directive"),
                        "proxycommand" => {
                            ensure!(proxy.is_none(), "multiple ProxyCommand directives");
                            proxy = Some((start, value));
                        }
                        "user" | "forwardagent" => {
                            let field = if key.eq_ignore_ascii_case("user") {
                                &mut user
                            } else {
                                &mut forward
                            };
                            ensure!(field.is_none(), "multiple {key} directives");
                            *field = Some(option_value(key, value, start)?);
                            if key.eq_ignore_ascii_case("forwardagent") {
                                forward_end = Some(offset);
                            }
                        }
                        _ => (),
                    }
                }
            }
        }
        let (start, proxy) = proxy.context("missing ProxyCommand")?;
        let (executable, rest) = proxy_word(proxy)?;
        ensure!(
            Path::new(&executable).is_absolute() || executable == "sshpod",
            "expected an absolute ProxyCommand executable or legacy sshpod command"
        );
        ensure!(
            rest.starts_with([' ', '\t']),
            "missing separator after ProxyCommand executable"
        );
        let args = rest.trim_start_matches([' ', '\t']);
        let mut remainder = args;
        let mut next = || {
            let (word, tail) = split_word(remainder);
            remainder = tail.trim_start_matches([' ', '\t']);
            word
        };
        ensure!(next() == "ssh-proxy", "expected sshpod ssh-proxy");
        let workspace = next();
        ensure!(next() == "--provider", "missing proxy --provider");
        let provider = next();
        validate_name(workspace, "workspace")?;
        validate_name(provider, "provider")?;
        ensure!(
            host_alias(workspace, provider) == alias,
            "proxy targets a different Host"
        );
        let tail = remainder;
        let transport = parse_transport(tail)?;
        let transport_start = start + proxy.len() - tail.len();
        Ok(Self {
            source,
            workspace,
            provider,
            executable,
            executable_span: start..start + proxy.len() - rest.len(),
            transport: transport.0,
            transport_span: transport_start..transport_start + transport.1,
            user_span: user.as_ref().map(|(_, span)| span.clone()),
            user: user.map(|(value, _)| value),
            forward,
            forward_end,
            host_end: host_end.context("missing Host directive")?,
        })
    }

    fn needs_refresh(&self, executable: &str) -> bool {
        self.executable != executable
            || (self.executable.contains(['\'', '\\'])
                && self.source[self.executable_span.clone()].starts_with('\''))
    }

    pub(in super::super) fn refresh(&self, executable: &str) -> Option<String> {
        let executable = executable::preferred(&self.executable, executable);
        self.needs_refresh(executable).then(|| {
            let mut text = self.source.to_owned();
            text.replace_range(
                self.executable_span.clone(),
                &quote_proxy_argument(executable),
            );
            text
        })
    }

    pub(in super::super) fn update(
        &self,
        executable: &str,
        transport: Option<Transport>,
        user: Option<&str>,
        forward_agent: Option<bool>,
    ) -> Result<(String, Vec<String>)> {
        let executable = executable::preferred(&self.executable, executable);
        let mut changes = Vec::new();
        let mut edits = Vec::new();
        if self.needs_refresh(executable) {
            edits.push((
                self.executable_span.clone(),
                quote_proxy_argument(executable),
            ));
            changes.push("ProxyCommand executable updated".to_owned());
        }
        if let Some(transport) = transport.filter(|transport| transport != &self.transport) {
            let mut args = Vec::new();
            write_transport(&mut args, &transport)?;
            edits.push((
                self.transport_span.clone(),
                String::from_utf8(args)?.trim_start().to_owned(),
            ));
            let change = if matches!(
                (&self.transport, &transport),
                (Transport::Stdio(Some(_)), Transport::Stdio(Some(_)))
            ) {
                "ProxyCommand sshd_config path updated".to_owned()
            } else {
                format!(
                    "ProxyCommand transport {} → {}",
                    self.transport.label(),
                    transport.label()
                )
            };
            changes.push(change);
        }
        let mut insert = String::new();
        let newline = if self.source[..self.host_end].ends_with("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        if let Some(agent) = forward_agent {
            let new = if agent { "yes" } else { "no" };
            let old = self.forward.as_ref().map(|(value, _)| value.as_str());
            if old.and_then(forwarding) != Some(agent) {
                if let Some((_, span)) = &self.forward {
                    edits.push((span.clone(), new.to_owned()));
                } else {
                    write!(insert, "  ForwardAgent {new}{newline}")?;
                }
                let old = match (old, old.and_then(forwarding)) {
                    (_, Some(true)) => "yes",
                    (_, Some(false)) => "no",
                    (Some(_), None) => "custom socket",
                    (None, None) => "unset",
                };
                changes.push(format!("ForwardAgent {old} → {new}"));
            }
        }
        if let Some(user) = user.filter(|user| Some(*user) != self.user.as_deref()) {
            if let Some(span) = &self.user_span {
                edits.push((span.clone(), user.to_owned()));
            } else {
                let position = self.forward_end.unwrap_or(self.host_end);
                if position == self.host_end {
                    write!(insert, "  User {user}{newline}")?;
                } else {
                    edits.push((position..position, format!("  User {user}{newline}")));
                }
            }
            changes.push(format!(
                "User {} → {user}",
                self.user.as_deref().unwrap_or("unset")
            ));
        }
        edits.push((self.host_end..self.host_end, insert));
        edits.sort_by_key(|(span, _)| std::cmp::Reverse((span.start, span.end)));
        let mut text = self.source.to_owned();
        for (span, value) in edits {
            text.replace_range(span, &value);
        }
        Ok((text, changes))
    }

    pub(in super::super) fn recovery_command(&self) -> String {
        let agent = if matches!(self.transport, Transport::Companion) {
            " --sshpod-agent"
        } else {
            ""
        };
        let mut command = format!(
            "sshpod ssh-config {} --provider {}{agent}",
            self.workspace, self.provider
        );
        if let Some(user) = &self.user {
            command.push_str(" --user ");
            command.push_str(user);
        }
        if self
            .forward
            .as_ref()
            .is_some_and(|(value, _)| forwarding(value) == Some(true))
        {
            command.push_str(" --forward-agent");
        }
        command.push_str(" --authorize-agent --check");
        command
    }
}

fn forwarding(value: &str) -> Option<bool> {
    if ["yes", "true"]
        .iter()
        .any(|enabled| value.eq_ignore_ascii_case(enabled))
    {
        Some(true)
    } else if ["no", "false"]
        .iter()
        .any(|disabled| value.eq_ignore_ascii_case(disabled))
    {
        Some(false)
    } else {
        None
    }
}

fn option_value(key: &str, value: &str, start: usize) -> Result<(String, Range<usize>)> {
    let mut words =
        arguments_with_spans(value).with_context(|| format!("invalid {key} directive"))?;
    ensure!(words.len() == 1, "invalid {key} directive");
    let (word, span) = words
        .pop()
        .with_context(|| format!("missing {key} value"))?;
    ensure!(!word.chars().any(char::is_control), "invalid {key} value");
    if key.eq_ignore_ascii_case("user") {
        validate_name(&word, "SSH user")?;
    }
    Ok((word, start + span.start..start + span.end))
}

fn parse_transport(tail: &str) -> Result<(Transport, usize)> {
    let (flag, rest) = split_word(tail);
    let (transport, end) = match flag {
        "--sshpod-agent" => (Transport::Companion, rest),
        "--stdio" => {
            let (option, config) = split_word(rest.trim_start_matches([' ', '\t']));
            if option == "--sshd-config" {
                let config = config.trim_start_matches([' ', '\t']);
                let (path, end) = proxy_word(config)?;
                validate_sshd_config(&path)?;
                return Ok((Transport::Stdio(Some(path)), checked_end(tail, end)?));
            }
            (Transport::Stdio(None), rest)
        }
        "--port" => {
            let (port, end) = split_word(rest.trim_start_matches([' ', '\t']));
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .context("invalid proxy port")?;
            (Transport::Loopback(port), end)
        }
        _ => bail!("unsupported ProxyCommand transport"),
    };
    Ok((transport, checked_end(tail, end)?))
}

fn checked_end(tail: &str, rest: &str) -> Result<usize> {
    ensure!(
        rest.is_empty()
            || (rest.starts_with([' ', '\t']) && {
                let rest = rest.trim_start_matches([' ', '\t']);
                rest.is_empty() || rest.starts_with('#')
            }),
        "unsupported ProxyCommand arguments"
    );
    Ok(tail.len() - rest.len())
}

fn split_word(text: &str) -> (&str, &str) {
    text.split_at(text.find([' ', '\t']).unwrap_or(text.len()))
}

fn proxy_word(input: &str) -> Result<(String, &str)> {
    if let Some(remainder) = input.strip_prefix('"') {
        let mut chars = remainder.char_indices();
        let mut word = String::new();
        while let Some((index, ch)) = chars.next() {
            match ch {
                '"' => {
                    let rest = &remainder[index + 1..];
                    let decoded = word.replace("%%", "%");
                    ensure!(
                        !decoded.is_empty()
                            && !decoded.chars().any(char::is_control)
                            && input[..input.len() - rest.len()] == quote_proxy_argument(&decoded),
                        "invalid quoted ProxyCommand argument"
                    );
                    return Ok((decoded, rest));
                }
                '\\' => {
                    let (_, escaped) = chars.next().context("incomplete ProxyCommand escape")?;
                    ensure!(
                        matches!(escaped, '"' | '\\' | '$' | '`'),
                        "invalid ProxyCommand escape"
                    );
                    word.push(escaped);
                }
                _ => word.push(ch),
            }
        }
        bail!("unterminated ProxyCommand argument");
    }
    if let Some(mut remainder) = input.strip_prefix('\'') {
        let mut word = String::new();
        loop {
            let (literal, rest) = remainder
                .split_once('\'')
                .context("unterminated ProxyCommand argument")?;
            word.push_str(literal);
            if let Some(next) = rest.strip_prefix("\\''") {
                word.push('\'');
                remainder = next;
            } else {
                let decoded = word.replace("%%", "%");
                ensure!(
                    !decoded.is_empty()
                        && !decoded.chars().any(char::is_control)
                        && input[..input.len() - rest.len()]
                            == format!("'{}'", decoded.replace('%', "%%").replace('\'', "'\\''")),
                    "invalid quoted ProxyCommand argument"
                );
                return Ok((decoded, rest));
            }
        }
    }
    let (word, rest) = split_word(input);
    ensure!(
        !word.is_empty()
            && word
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)),
        "unsupported unquoted ProxyCommand argument"
    );
    Ok((word.to_owned(), rest))
}

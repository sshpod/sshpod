//! Read checkout and origin refs without changing either Git repository.

use std::time::Duration;

use crate::provider::{Executor, WithheldOutput, validate_git_ref};

const READ_CHECKOUT: &str = r#"
set -eu
dir=$1/.git
[ -d "$dir" ] && [ ! -L "$dir" ] || exit 1
if ref=$(git --git-dir="$dir" config --local --no-includes --get sshpod.ref); then
    printf '%s\n' "$ref"
elif [ "$?" = 1 ]; then
    printf '\n'
else
    exit 1
fi
if branch=$(git --git-dir="$dir" symbolic-ref --quiet HEAD); then
    printf '%s\n' "$branch"
elif [ "$?" = 1 ]; then
    printf 'detached HEAD\n'
else
    exit 1
fi
"#;

#[derive(Default)]
pub(super) struct GitStatus {
    pub(super) reference: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) remote: Option<&'static str>,
    pub(super) warnings: Vec<&'static str>,
}

pub(super) fn inspect(
    executor: &Executor,
    checkout: &str,
    source: &str,
    configured: Option<&str>,
) -> GitStatus {
    let mut result = GitStatus::default();
    let executor = executor.clone().noninteractive();
    let output = executor.withheld_output(
        "/bin/sh",
        &[
            "-c".into(),
            READ_CHECKOUT.into(),
            "sshpod-status-git".into(),
            checkout.into(),
        ],
        "observe managed checkout Git refs",
        8 * 1024,
        Duration::from_secs(5),
    );
    if let Ok(WithheldOutput::Completed(status, bytes)) = output
        && status.success()
        && let Ok(text) = str::from_utf8(&bytes)
        && let Some((reference, branch)) = text
            .strip_suffix('\n')
            .and_then(|text| text.split_once('\n'))
    {
        result.reference = (!reference.is_empty() && validate_git_ref(reference).is_ok())
            .then(|| reference.to_owned());
        result.branch = if branch == "detached HEAD" {
            Some(branch.into())
        } else {
            branch
                .strip_prefix("refs/heads/")
                .filter(|_| validate_git_ref(branch).is_ok())
                .map(str::to_owned)
        };
        if result.reference.as_deref() != configured {
            result
                .warnings
                .push("the checkout's recorded ref differs from the client configuration");
        }
    }
    let Some(reference) = result.reference.as_deref().or(configured) else {
        return result;
    };
    if let Some(branch) = &result.branch
        && branch != "detached HEAD"
        && reference.strip_prefix("refs/heads/").unwrap_or(reference) != branch
    {
        result
            .warnings
            .push("the checked-out branch differs from the recorded ref");
    }
    result.remote = remote_ref(&executor, source, reference);
    match result.remote {
        Some("missing") => result
            .warnings
            .push("the recorded ref is missing from the configured origin"),
        Some("unavailable") => result
            .warnings
            .push("could not verify the recorded ref on the configured origin"),
        _ => (),
    }
    result
}

fn remote_ref(executor: &Executor, source: &str, reference: &str) -> Option<&'static str> {
    if matches!(reference.len(), 40 | 64) && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let mut args = [
        "GIT_TERMINAL_PROMPT=0",
        "git",
        "-C",
        "/",
        "ls-remote",
        "--exit-code",
        "--refs",
        "--",
        source,
    ]
    .map(str::to_owned)
    .to_vec();
    let patterns = if reference.starts_with("refs/") {
        vec![reference.to_owned()]
    } else {
        vec![
            format!("refs/heads/{reference}"),
            format!("refs/tags/{reference}"),
        ]
    };
    args.extend(patterns.iter().cloned());
    let state = match executor.withheld_output(
        "env",
        &args,
        "check workspace ref on origin",
        8 * 1024,
        Duration::from_secs(5),
    ) {
        Ok(WithheldOutput::Completed(status, bytes)) if status.success() => {
            if bytes.split(|byte| *byte == b'\n').any(|line| {
                line.splitn(2, |byte| *byte == b'\t')
                    .nth(1)
                    .is_some_and(|found| patterns.iter().any(|pattern| pattern.as_bytes() == found))
            }) {
                "present"
            } else {
                "missing"
            }
        }
        Ok(WithheldOutput::Completed(status, _)) if status.code() == Some(2) => "missing",
        _ => "unavailable",
    };
    Some(state)
}

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};

use crate::provider::Executor;

pub(crate) fn build_image(
    executor: &Executor,
    dockerfile: &str,
    context: &str,
    target: Option<&str>,
    arguments: &BTreeMap<String, String>,
    cache_from: &[String],
    options: &[String],
) -> Result<String> {
    executor.progress(format_args!("Building the Dockerfile"));
    let mut args = vec![
        "build".into(),
        "--quiet".into(),
        "--file".into(),
        dockerfile.into(),
    ];
    if let Some(stage) = target {
        args.extend(["--target".into(), stage.into()]);
    }
    for (key, value) in arguments {
        args.extend(["--build-arg".into(), format!("{key}={value}")]);
    }
    if !cache_from.is_empty() {
        // Buildah ignores remote cache sources unless layers are enabled.
        args.push("--layers".into());
        args.extend(
            cache_from
                .iter()
                .map(|cache| format!("--cache-from={cache}")),
        );
    }
    args.extend_from_slice(options);
    args.extend(["--".into(), context.into()]);
    let id = executor
        .run_with_live_stderr(&executor.provider().podman(), &args)
        .with_context(|| {
            format!("could not build Dockerfile {dockerfile:?} with context {context:?}")
        })?;
    let hex = id.strip_prefix("sha256:").unwrap_or(&id);
    anyhow::ensure!(
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "Podman build returned an invalid image ID"
    );
    Ok(id)
}

pub(crate) fn validate_cache_sources(cache_from: &[String]) -> Result<()> {
    for cache in cache_from {
        let last = cache.rsplit('/').next().unwrap_or_default();
        ensure!(
            !last.is_empty()
                && !last.contains(':')
                && !cache.starts_with('-')
                && cache
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric()
                        || matches!(b, b'/' | b'.' | b'_' | b'-' | b':')),
            "build.cacheFrom requires an untagged Podman cache repository without a digest"
        );
    }
    Ok(())
}

/// Normalize option values into a single argument so a value can never become
/// the next flag or replace the chosen context, image tag or Dockerfile.
pub(crate) fn build_options(options: &[String]) -> Result<Vec<String>> {
    let mut args = Vec::with_capacity(options.len());
    let mut iter = options.iter();
    while let Some(option) = iter.next() {
        let (name, attached) = option
            .split_once('=')
            .map_or((option.as_str(), None), |(n, v)| (n, Some(v)));
        match name {
            "--no-cache" => {
                ensure!(
                    attached.is_none_or(|v| matches!(v, "true" | "false")),
                    "invalid --no-cache value"
                );
                args.push(option.clone());
            }
            "--pull" => {
                let policy = match attached {
                    None | Some("true" | "always") => "always",
                    Some("false" | "missing") => "missing",
                    Some("never") => "never",
                    Some("newer") => "newer",
                    _ => bail!("invalid --pull value"),
                };
                args.push(format!("--pull={policy}"));
            }
            "--add-host" | "--platform" | "--label" | "--network" => {
                let value = attached
                    .or_else(|| iter.next().map(String::as_str))
                    .context("missing build option value")?;
                ensure!(
                    !value.is_empty()
                        && !value.starts_with('-')
                        && !value.chars().any(char::is_control),
                    "invalid {name} value"
                );
                ensure!(
                    name != "--network" || matches!(value, "none" | "default" | "private"),
                    "unsupported build network mode"
                );
                args.push(format!("{name}={value}"));
            }
            _ => bail!(
                "unsupported build.options entry; supported options are --no-cache, --pull, --add-host, --platform, --label and --network"
            ),
        }
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::build_options;

    #[test]
    fn accepts_cache_repositories_and_rejects_tagged_images() {
        for valid in ["localhost:5000/cache", "quay.io/dev/build-cache"] {
            assert!(super::validate_cache_sources(&[valid.to_owned()]).is_ok());
        }
        for invalid in [
            "quay.io/dev/cache:1",
            "registry/repo@sha256:abcd",
            "",
            "--",
            "not a repo",
        ] {
            assert!(super::validate_cache_sources(&[invalid.to_owned()]).is_err());
        }
    }

    #[test]
    fn preserves_option_boundaries_and_rejects_host_access() -> anyhow::Result<()> {
        let input = [
            "--label",
            "note=two words; $x",
            "--no-cache",
            "--pull",
            "--network=none",
        ]
        .map(str::to_owned);
        assert_eq!(
            build_options(&input)?,
            [
                "--label=note=two words; $x",
                "--no-cache",
                "--pull=always",
                "--network=none"
            ]
        );
        for option in [
            "--",
            "--tag=other",
            "--ssh=default",
            "--volume=/home:/mnt",
            "--output=/tmp/file",
            "--network=ns:/run/test",
            "--label",
            "--file=x",
        ] {
            assert!(build_options(&[option.to_owned()]).is_err(), "{option}");
        }
        Ok(())
    }
}

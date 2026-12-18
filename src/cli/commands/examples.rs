//! Usage examples for subcommand long help.

use clap::Command;

macro_rules! examples {
    ($name:literal, $($line:literal),+ $(,)?) => {
        ($name, concat!(
            "Examples:",
            $("\n  ", $line,)+
            "\n\nMore: https://www.sshpod.com/cli#", $name
        ))
    };
}

const EXAMPLES: &[(&str, &str)] = &[
    examples!(
        "up",
        "# Start the project in the current directory on a named provider",
        "sshpod up myproject --provider local",
        "# Clone a repository on an SSH provider and start it",
        "sshpod up git@github.com:org/repo.git --provider vm --name repo --ref main",
        "# Use one service of a monorepo and pick a specific devcontainer.json",
        "sshpod up api --provider vm --subdir services/api --config .devcontainer/api/devcontainer.json",
        "# Approve a runtime setting for this run only",
        "sshpod up myproject --provider local --allow cap-add:NET_RAW",
        "# Let startup hooks and dotfiles use your SSH agent",
        "sshpod up myproject --provider vm --forward-agent",
    ),
    examples!(
        "rebuild",
        "sshpod rebuild myproject --provider local",
        "sshpod rebuild myproject --provider vm --allow selinux-label-disable",
    ),
    examples!(
        "ssh",
        "# Open a shell, starting the workspace first if needed",
        "sshpod ssh myproject --provider vm --start",
        "# Commit with your client's Git name and email",
        "sshpod ssh myproject --git-identity",
        "# Pass variables for this session only",
        "sshpod ssh myproject --env TERM --env-file ./local.env",
        "# Enter a running container whose devcontainer.json no longer parses",
        "sshpod ssh myproject --recover",
    ),
    examples!(
        "exec",
        "sshpod exec myproject -- cargo test --offline",
        "sshpod exec myproject --provider vm --env APP_MODE=debug -- printenv APP_MODE",
        "sshpod exec myproject --forward-agent -- ssh-add -l",
        r#"sshpod exec myproject --git-identity -- git commit -m "Update docs""#,
    ),
    examples!(
        "forward",
        "# Forward every port the project declares",
        "sshpod forward myproject",
        "# Forward container port 8080 to local port 18080",
        "sshpod forward myproject --provider vm 18080:8080",
        "sshpod forward myproject --close-wait 10 18080:8080",
    ),
    examples!(
        "ssh-config",
        "sshpod ssh-config --verify myproject --provider vm",
        "sshpod ssh-config --refresh",
        "sshpod ssh-config myproject --provider vm --check",
        "sshpod ssh-config myproject --provider vm --authorize-key ~/.ssh/id_ed25519.pub --check",
        "sshpod ssh-config myproject --provider vm --sshpod-agent --authorize-key ~/.ssh/id_ed25519.pub --check",
        "sshpod ssh-config myproject --provider vm --port 2222 --user developer --forward-agent --stdout",
        "sshpod ssh-config myproject --provider vm --file ~/.ssh/config.d/sshpod",
        "sshpod ssh-config myproject --provider vm --remove",
    ),
    examples!(
        "delete",
        "# Remove the container and its binding; the checkout and volumes are kept",
        "sshpod delete myproject --provider vm",
        "# Also remove an exclusively owned managed Git checkout; keep all volumes",
        "sshpod delete myproject --provider vm --purge",
    ),
    examples!(
        "provider",
        "sshpod provider add local --type local",
        "sshpod provider add vm --type ssh --host devbox",
        "sshpod provider add vm --type ssh --host devbox --podman /usr/bin/podman --ssh-arg -oServerAliveInterval=30",
        "sshpod provider show vm --check",
    ),
    examples!(
        "secret",
        "sshpod secret map myproject ./config --to /run/sshpod-secrets/files/config",
        "sshpod secret maps myproject",
        "sshpod secret unmap myproject --to /run/sshpod-secrets/files/config",
        "sshpod secret put myproject ./config --to /run/secrets/app",
        "sshpod secret rm myproject --to /run/secrets/app",
    ),
    examples!(
        "status",
        "sshpod status myproject --secrets",
        "sshpod status myproject --provider vm --health --output json"
    ),
    examples!(
        "monitor",
        "sshpod monitor myproject --provider vm --once --output json",
        "sshpod monitor myproject --interval 10 --memory-threshold 85 --herdr-workspace workspace-1"
    ),
    examples!("logs", "sshpod logs myproject --provider vm"),
    examples!(
        "pull",
        "sshpod pull myproject --provider vm",
        "sshpod pull myproject --provider vm --forward-agent",
        "# Record the branch as the workspace ref, with a one-run approval",
        "sshpod pull myproject --provider vm --ref main --allow selinux-label-disable",
    ),
    examples!("down", "sshpod down myproject --provider vm"),
    examples!(
        "customizations",
        "sshpod customizations myproject --tool vscode"
    ),
    examples!("doctor", "sshpod doctor --provider vm"),
    examples!(
        "check",
        "sshpod check --config .devcontainer/devcontainer.json"
    ),
    examples!("list", "sshpod list --output json"),
];

pub(super) fn attach(command: Command) -> Command {
    let Some(&(_, block)) = EXAMPLES
        .iter()
        .find(|(name, _)| *name == command.get_name())
    else {
        return command;
    };
    if command.get_name() == "provider" {
        command.mut_subcommands(|sub| {
            if sub.get_name() == "add" {
                sub.after_long_help(block)
            } else {
                sub
            }
        })
    } else {
        command.after_long_help(block)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;
    use clap::error::ErrorKind;

    use super::{super::new, EXAMPLES};

    fn shell_words(line: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut word = String::new();
        let mut quoted = false;
        for ch in line.chars() {
            match ch {
                '"' => quoted = !quoted,
                ch if ch.is_whitespace() && !quoted => {
                    if !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                }
                ch => word.push(ch),
            }
        }
        assert!(!quoted, "unclosed quote in {line}");
        if !word.is_empty() {
            words.push(word);
        }
        words
    }

    #[test]
    fn quoted_commit_message_is_one_argument() {
        assert_eq!(shell_words(r#"-m "Update docs""#), ["-m", "Update docs"]);
    }

    #[test]
    fn every_example_parses() -> anyhow::Result<()> {
        for &(name, block) in EXAMPLES {
            let examples = block
                .strip_prefix("Examples:\n")
                .and_then(|text| {
                    text.strip_suffix(&format!("\n\nMore: https://www.sshpod.com/cli#{name}"))
                })
                .with_context(|| format!("invalid example block for {name}"))?;
            for line in examples.lines() {
                let line = line
                    .strip_prefix("  ")
                    .context("missing example indentation")?;
                if line.starts_with("# ") {
                    continue;
                }
                assert!(line.starts_with(&format!("sshpod {name} ")), "{line}");
                new()
                    .try_get_matches_from(shell_words(line))
                    .with_context(|| format!("invalid example: {line}"))?;
            }
        }
        Ok(())
    }

    fn help(name: &str, flag: &str) -> anyhow::Result<String> {
        let mut args = vec!["sshpod", name];
        if name == "provider" {
            args.push("add");
        }
        args.push(flag);
        let error = new()
            .try_get_matches_from(&args)
            .err()
            .with_context(|| format!("missing help for {args:?}"))?;
        assert_eq!(error.kind(), ErrorKind::DisplayHelp, "{args:?}");
        Ok(error.to_string())
    }

    #[test]
    fn examples_appear_only_in_long_help() -> anyhow::Result<()> {
        for &(name, block) in EXAMPLES {
            assert!(help(name, "--help")?.contains(block), "{name}");
            assert!(!help(name, "-h")?.contains("Examples:"), "{name}");
        }
        Ok(())
    }
}

use crate::devcontainer::feature_metadata::feature_name;

// The upstream install wrapper puts the unversioned reference in parentheses
// after the display name. Only echo a reference from the project's declarations.
pub(super) fn summarize<'a>(tail: &str, declared: impl Iterator<Item = &'a str>) -> String {
    if let Some(id) = tail.lines().rev().find_map(failed_install) {
        let mut matches =
            declared.filter(|reference| *reference == id || unversioned(reference) == id);
        if let Some(reference) = matches.next()
            && matches.next().is_none()
        {
            return format!(
                "Feature {} failed to install. Check its options and install script.",
                feature_name(reference)
            );
        }
        return "A Feature installer failed. Check the Feature options and install scripts.".into();
    }
    if tail.contains("Could not resolve Feature manifest") {
        return "The builder could not resolve a Feature manifest. Check the Feature references, lockfile and registry access.".into();
    }
    if tail.contains("Command failed:") && tail.contains(" buildx build ") {
        return "The Dev Container CLI reported a buildx failure. Check Podman, registry access and the Feature installers.".into();
    }
    "Check registry access, the Feature options, lockfile and install script.".into()
}

fn failed_install(line: &str) -> Option<&str> {
    let (_, message) = line.split_once("ERROR: Feature \"")?;
    let (feature, _) = message.split_once(") failed to install!")?;
    let (_, id) = feature.rsplit_once("\" (")?;
    Some(id)
}

fn unversioned(reference: &str) -> &str {
    if reference.starts_with("./") {
        return reference;
    }
    let reference = reference
        .split_once('@')
        .map_or(reference, |(name, _)| name);
    match reference.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => name,
        _ => reference,
    }
}

#[cfg(test)]
mod tests {
    use super::summarize;

    #[test]
    fn attributes_only_a_unique_project_reference() {
        let output = "STEP 7\n1.2 ERROR: Feature \"Hidden™ (name)\" (example.invalid:5000/tool) failed to install! Secret option printed here";
        let reference = "example.invalid:5000/tool:2";
        let detail = summarize(output, [reference].into_iter());
        assert!(detail.contains(reference), "{detail}");
        assert!(
            !detail.contains("Hidden") && !detail.contains("Secret"),
            "{detail}"
        );
        for declarations in [
            ["example.invalid/other:2", "./tool"],
            [reference, "example.invalid:5000/tool:3"],
        ] {
            let detail = summarize(output, declarations.into_iter());
            assert!(detail.starts_with("A Feature installer failed"), "{detail}");
            assert!(!detail.contains("example.invalid"), "{detail}");
        }
    }

    #[test]
    fn summarizes_builder_errors_without_echoing_output() {
        let detail = summarize(
            "Error: Command failed: podman buildx build private-argument",
            std::iter::empty(),
        );
        assert!(detail.contains("reported a buildx failure"), "{detail}");
        assert!(!detail.contains("private-argument"), "{detail}");
    }
}

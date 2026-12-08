//! Validate relationships that JSONC deserialization cannot express.

use super::{
    error::{ValidationErrors, ValidationIssue, json_pointer_escape},
    model::{NormalizedDevContainer, ParsedDevContainer, ShutdownAction},
    mount::RawMount,
    normalization::normalize,
    port::{AutoForwardAction, normalize_forward_port},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SourceKind {
    Unspecified,
    Image,
    Build,
    Compose,
}

impl ParsedDevContainer {
    /// Validate schema-level relationships and produce runtime-oriented types.
    ///
    /// # Errors
    ///
    /// Returns all detected semantic validation issues, including conflicting
    /// sources, invalid ports, invalid mounts, and closed-object properties.
    pub fn validate(self) -> Result<NormalizedDevContainer, ValidationErrors> {
        let mut issues = Vec::new();
        let document = &self.document;

        validate_closed_objects(document, &mut issues);
        validate_ports(document, &mut issues);
        validate_host_requirements(document, &mut issues);
        validate_secrets(document, &mut issues);
        validate_mounts(document, &mut issues);

        let has_image = document.image.is_some();
        let has_build = document.build.is_some()
            || document.docker_file.is_some()
            || document.context.is_some();
        let has_compose = document.docker_compose_file.is_some();
        let source_count =
            usize::from(has_image) + usize::from(has_build) + usize::from(has_compose);
        if source_count > 1 {
            issue(
                &mut issues,
                "/",
                "`image`, Dockerfile/build, and `dockerComposeFile` are mutually exclusive",
            );
        }

        let source_kind = if has_image {
            SourceKind::Image
        } else if has_build {
            SourceKind::Build
        } else if has_compose {
            SourceKind::Compose
        } else {
            SourceKind::Unspecified
        };

        validate_source(document, source_kind, &mut issues);

        if !issues.is_empty() {
            return Err(ValidationErrors {
                config_path: self.origin.config_path,
                issues,
            });
        }

        Ok(normalize(self, source_kind))
    }
}

fn validate_source(
    document: &super::model::RawDevContainer,
    source: SourceKind,
    issues: &mut Vec<ValidationIssue>,
) {
    if document.service.is_some() && source != SourceKind::Compose {
        issue(issues, "/service", "`service` requires `dockerComposeFile`");
    }
    if document.run_services.is_some() && source != SourceKind::Compose {
        issue(
            issues,
            "/runServices",
            "`runServices` requires `dockerComposeFile`",
        );
    }

    match source {
        SourceKind::Build => {
            validate_build_source(document, issues);
            validate_non_compose_shutdown(document, issues);
        }
        SourceKind::Compose => {
            if document.service.is_none() {
                issue(
                    issues,
                    "/service",
                    "Compose configurations require `service`",
                );
            }
            if document.workspace_folder.is_none() {
                issue(
                    issues,
                    "/workspaceFolder",
                    "Compose configurations require `workspaceFolder`",
                );
            }
            for (present, path, message) in [
                (
                    document.run_args.is_some(),
                    "/runArgs",
                    "`runArgs` is only valid for image or Dockerfile configurations",
                ),
                (
                    document.app_port.is_some(),
                    "/appPort",
                    "`appPort` is only valid for image or Dockerfile configurations",
                ),
                (
                    document.workspace_mount.is_some(),
                    "/workspaceMount",
                    "`workspaceMount` is only valid for image or Dockerfile configurations",
                ),
            ] {
                if present {
                    issue(issues, path, message);
                }
            }
            if document.shutdown_action == Some(ShutdownAction::StopContainer) {
                issue(
                    issues,
                    "/shutdownAction",
                    "Compose configurations accept only `none` or `stopCompose`",
                );
            }
        }
        SourceKind::Image => validate_non_compose_shutdown(document, issues),
        SourceKind::Unspecified => {
            for (present, path) in [
                (document.run_args.is_some(), "/runArgs"),
                (document.override_command.is_some(), "/overrideCommand"),
                (document.shutdown_action.is_some(), "/shutdownAction"),
                (document.workspace_folder.is_some(), "/workspaceFolder"),
                (document.workspace_mount.is_some(), "/workspaceMount"),
                (document.app_port.is_some(), "/appPort"),
            ] {
                if present {
                    issue(
                        issues,
                        path,
                        "property requires an image, Dockerfile, or Compose source",
                    );
                }
            }
        }
    }
}

fn validate_non_compose_shutdown(
    document: &super::model::RawDevContainer,
    issues: &mut Vec<ValidationIssue>,
) {
    if document.shutdown_action == Some(ShutdownAction::StopCompose) {
        issue(
            issues,
            "/shutdownAction",
            "image and Dockerfile configurations accept only `none` or `stopContainer`",
        );
    }
}

fn validate_build_source(
    document: &super::model::RawDevContainer,
    issues: &mut Vec<ValidationIssue>,
) {
    let nested_dockerfile = document
        .build
        .as_ref()
        .and_then(|build| build.dockerfile.as_ref());
    match (&document.docker_file, nested_dockerfile) {
        (None, None) => issue(
            issues,
            "/build/dockerfile",
            "Dockerfile configurations require `build.dockerfile` or legacy `dockerFile`",
        ),
        (Some(_), Some(_)) => issue(
            issues,
            "/",
            "`dockerFile` and `build.dockerfile` cannot be used together",
        ),
        (Some(_), None) => {}
        (None, Some(_)) => {
            if document.context.is_some() {
                issue(
                    issues,
                    "/context",
                    "current `build.dockerfile` syntax uses `build.context`",
                );
            }
        }
    }
}

fn validate_closed_objects(
    document: &super::model::RawDevContainer,
    issues: &mut Vec<ValidationIssue>,
) {
    if let Some(build) = &document.build
        && document.docker_file.is_none()
    {
        add_extra_issues(issues, "/build", &build.extra);
    }
    for (index, mount) in document.mounts.iter().enumerate() {
        if let RawMount::Object(mount) = mount {
            add_extra_issues(issues, &format!("/mounts/{index}"), &mount.extra);
        }
    }
    if let Some(attributes) = &document.other_ports_attributes {
        add_extra_issues(issues, "/otherPortsAttributes", &attributes.extra);
    }
    if let Some(requirements) = &document.host_requirements {
        add_extra_issues(issues, "/hostRequirements", &requirements.extra);
        if let Some(super::model::GpuRequirement::Detailed(gpu)) = &requirements.gpu {
            add_extra_issues(issues, "/hostRequirements/gpu", &gpu.extra);
        }
    }
    for (key, secret) in &document.secrets {
        add_extra_issues(
            issues,
            &format!("/secrets/{}", json_pointer_escape(key)),
            &secret.extra,
        );
    }
}

fn validate_ports(document: &super::model::RawDevContainer, issues: &mut Vec<ValidationIssue>) {
    for (index, port) in document.forward_ports.iter().enumerate() {
        if let Err(message) = normalize_forward_port(port) {
            issue(issues, format!("/forwardPorts/{index}"), message);
        }
    }
    for key in document.ports_attributes.keys() {
        if key.is_empty() {
            issue(
                issues,
                "/portsAttributes",
                "port attribute keys must not be empty",
            );
        }
    }
    if document
        .other_ports_attributes
        .as_ref()
        .and_then(|attributes| attributes.on_auto_forward)
        == Some(AutoForwardAction::OpenBrowserOnce)
    {
        issue(
            issues,
            "/otherPortsAttributes/onAutoForward",
            "`openBrowserOnce` is valid only in `portsAttributes`",
        );
    }
}

fn validate_host_requirements(
    document: &super::model::RawDevContainer,
    issues: &mut Vec<ValidationIssue>,
) {
    let Some(requirements) = &document.host_requirements else {
        return;
    };
    if requirements.cpus == Some(0) {
        issue(issues, "/hostRequirements/cpus", "must be at least 1");
    }
    for (path, value) in [
        ("/hostRequirements/memory", requirements.memory.as_deref()),
        ("/hostRequirements/storage", requirements.storage.as_deref()),
    ] {
        if value.is_some_and(|value| !valid_size(value)) {
            issue(
                issues,
                path,
                "must be decimal bytes or use a lowercase tb, gb, mb, or kb suffix",
            );
        }
    }
    match &requirements.gpu {
        Some(super::model::GpuRequirement::Name(value)) if value != "optional" => issue(
            issues,
            "/hostRequirements/gpu",
            "string GPU requirement must be `optional`",
        ),
        Some(super::model::GpuRequirement::Detailed(gpu)) => {
            if gpu.cores == Some(0) {
                issue(issues, "/hostRequirements/gpu/cores", "must be at least 1");
            }
            if gpu
                .memory
                .as_deref()
                .is_some_and(|value| !valid_size(value))
            {
                issue(
                    issues,
                    "/hostRequirements/gpu/memory",
                    "must be decimal bytes or use a lowercase tb, gb, mb, or kb suffix",
                );
            }
        }
        _ => {}
    }
}

fn validate_secrets(document: &super::model::RawDevContainer, issues: &mut Vec<ValidationIssue>) {
    for key in document.secrets.keys() {
        if !valid_environment_name(key) {
            issue(
                issues,
                format!("/secrets/{}", json_pointer_escape(key)),
                "secret name must match [A-Za-z_][A-Za-z0-9_]*",
            );
        }
    }
}

fn validate_mounts(document: &super::model::RawDevContainer, issues: &mut Vec<ValidationIssue>) {
    for (index, mount) in document.mounts.iter().enumerate() {
        let RawMount::Object(mount) = mount else {
            continue;
        };
        if mount.kind.is_none() {
            issue(
                issues,
                format!("/mounts/{index}/type"),
                "object mount requires `type`",
            );
        }
        if mount.target.is_none() {
            issue(
                issues,
                format!("/mounts/{index}/target"),
                "object mount requires `target`",
            );
        }
    }
}

fn add_extra_issues(
    issues: &mut Vec<ValidationIssue>,
    base: &str,
    extra: &indexmap::IndexMap<String, serde_json::Value>,
) {
    for property in extra.keys() {
        issue(
            issues,
            format!("{base}/{}", json_pointer_escape(property)),
            "property is not defined by the current Dev Container schema",
        );
    }
}

fn valid_size(value: &str) -> bool {
    let digit_count = value.bytes().take_while(u8::is_ascii_digit).count();
    digit_count > 0 && matches!(&value[digit_count..], "" | "tb" | "gb" | "mb" | "kb")
}

fn valid_environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn issue(issues: &mut Vec<ValidationIssue>, path: impl Into<String>, message: impl Into<String>) {
    issues.push(ValidationIssue {
        path: path.into(),
        message: message.into(),
    });
}

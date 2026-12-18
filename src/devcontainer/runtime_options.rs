//! Parse runtime policy independently of schema validation and execution.

use std::{
    fmt,
    iter::{Enumerate, Peekable},
    slice::Iter,
};

use super::{
    AppPortMapping, RawRunArg,
    capability::{GrantableCapability, forbidden_capability},
    error::{RuntimeErrorKind, RuntimeOptionError},
    raw_run_args::RawRunArgTemplate,
};

pub(super) const MAX_ELEMENT_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NetworkMode {
    Host,
}

impl NetworkMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SecurityOption {
    LabelDisable,
    NoNewPrivileges,
    SeccompUnconfined,
    ApparmorUnconfined,
}

impl SecurityOption {
    fn parse(value: &str) -> Result<Self, RuntimeErrorKind> {
        match value {
            "label=disable" => Ok(Self::LabelDisable),
            "no-new-privileges" => Ok(Self::NoNewPrivileges),
            "seccomp=unconfined" => Ok(Self::SeccompUnconfined),
            "apparmor=unconfined" => Ok(Self::ApparmorUnconfined),
            _ => Err(RuntimeErrorKind::UnsupportedSecurityOption),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::LabelDisable => "label=disable",
            Self::NoNewPrivileges => "no-new-privileges",
            Self::SeccompUnconfined => "seccomp=unconfined",
            Self::ApparmorUnconfined => "apparmor=unconfined",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DecimalId(String);

impl DecimalId {
    fn parse(value: &str) -> Option<Self> {
        (!value.is_empty()
            && value.bytes().all(|byte| byte.is_ascii_digit())
            && value.parse::<u32>().is_ok())
        .then(|| Self(value.to_owned()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IdMapping {
    uid: DecimalId,
    gid: DecimalId,
}

impl IdMapping {
    pub(crate) fn uid(&self) -> &str {
        &self.uid.0
    }

    pub(crate) fn gid(&self) -> &str {
        &self.gid.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UserNamespace {
    KeepId(Option<IdMapping>),
}

impl UserNamespace {
    fn parse(value: &str) -> Option<Self> {
        if value == "keep-id" {
            return Some(Self::KeepId(None));
        }
        let (uid, gid) = value.strip_prefix("keep-id:uid=")?.split_once(",gid=")?;
        Some(Self::KeepId(Some(IdMapping {
            uid: DecimalId::parse(uid)?,
            gid: DecimalId::parse(gid)?,
        })))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RuntimeOptions {
    user_namespace: Option<UserNamespace>,
    init: bool,
    security_options: Vec<SecurityOption>,
    cap_add: Vec<GrantableCapability>,
    network_mode: Option<NetworkMode>,
    raw_run_args: Vec<RawRunArg>,
    published_ports: Vec<AppPortMapping>,
}

impl RuntimeOptions {
    pub(crate) fn raw_run_args(&self) -> &[RawRunArg] {
        &self.raw_run_args
    }

    pub(crate) fn user_namespace(&self) -> Option<&UserNamespace> {
        self.user_namespace.as_ref()
    }

    pub(crate) const fn init(&self) -> bool {
        self.init
    }

    pub(crate) fn security_options(&self) -> &[SecurityOption] {
        &self.security_options
    }

    pub(crate) fn cap_add(&self) -> &[GrantableCapability] {
        &self.cap_add
    }

    pub(crate) const fn network_mode(&self) -> Option<NetworkMode> {
        self.network_mode
    }

    /// Merge one Feature's contribution with the specification's property
    /// rules: `init` is a logical OR, and capabilities and security options
    /// are canonical, deterministic unions.
    pub(super) fn merge_feature(
        &mut self,
        init: bool,
        cap_add: &[GrantableCapability],
        security_options: &[SecurityOption],
    ) {
        self.init |= init;
        self.cap_add.extend_from_slice(cap_add);
        self.cap_add
            .sort_unstable_by_key(|capability| capability.as_str());
        self.cap_add.dedup();
        self.security_options.extend_from_slice(security_options);
        self.security_options
            .sort_unstable_by_key(|option| option.as_str());
        self.security_options.dedup();
    }

    pub(crate) fn published_ports(&self) -> &[AppPortMapping] {
        &self.published_ports
    }

    /// Normalization never produces host networking with published ports,
    /// so guards behind it are tested with this combination directly.
    #[cfg(test)]
    pub(crate) fn with_host_network(self) -> Self {
        Self {
            network_mode: Some(NetworkMode::Host),
            ..self
        }
    }
}

#[derive(Clone)]
struct Origin {
    option_index: usize,
    value_index: Option<usize>,
    element: String,
}

impl Origin {
    fn index(&self) -> usize {
        self.value_index.unwrap_or(self.option_index)
    }

    fn error(&self, kind: RuntimeErrorKind) -> RuntimeOptionError {
        RuntimeOptionError::new(self.index(), &self.element, kind)
    }
}

#[derive(Clone)]
enum NamespaceSlot {
    Literal(UserNamespace),
    Deferred {
        value: String,
        origin: Origin,
        whole_argument: bool,
    },
}

impl NamespaceSlot {
    fn parse(value: &str, origin: Origin) -> Result<Self, RuntimeOptionError> {
        if value.len() > MAX_ELEMENT_BYTES {
            return Err(origin.error(RuntimeErrorKind::TooLong));
        }
        if value.is_empty() {
            return Err(origin.error(RuntimeErrorKind::EmptyValue("--userns")));
        }
        if value.contains("${") {
            return Self::deferred(value, origin, false);
        }
        UserNamespace::parse(value)
            .map(Self::Literal)
            .ok_or_else(|| origin.error(RuntimeErrorKind::InvalidValue { resolved: false }))
    }

    fn deferred(
        value: &str,
        origin: Origin,
        whole_argument: bool,
    ) -> Result<Self, RuntimeOptionError> {
        match super::Variables::project_expressions_supported(value) {
            Ok(true) => Ok(Self::Deferred {
                value: value.to_owned(),
                origin,
                whole_argument,
            }),
            supported => {
                let mut error = origin.error(RuntimeErrorKind::InvalidValue { resolved: false });
                // Static checks report the invalid expression. Loading also
                // preserves the substitution failure and its safe cause.
                error.resolution_source = supported.err().map(std::sync::Arc::new);
                Err(error)
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct RuntimeOptionsTemplate {
    user_namespace: Option<NamespaceSlot>,
    init: bool,
    security_options: Vec<SecurityOption>,
    cap_add: Vec<GrantableCapability>,
    network_mode: Option<NetworkMode>,
    raw_run_args: Vec<RawRunArgTemplate>,
    published_ports: Vec<AppPortMapping>,
}

impl fmt::Debug for RuntimeOptionsTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeOptionsTemplate")
            .field("needs_resolution", &self.needs_resolution())
            .finish_non_exhaustive()
    }
}

enum Token<'a> {
    Long {
        name: &'a str,
        value: Option<&'a str>,
    },
    Short,
    Positional,
    Separator,
    NonLiteralName,
    Empty,
}

impl<'a> Token<'a> {
    fn classify(element: &'a str) -> Self {
        let (name, value) = element
            .split_once('=')
            .map_or((element, None), |(name, value)| (name, Some(value)));
        if name.contains("${") {
            Self::NonLiteralName
        } else if element.is_empty() {
            Self::Empty
        } else if element == "--" {
            Self::Separator
        } else if name.starts_with("--") {
            Self::Long { name, value }
        } else if element.starts_with('-') {
            Self::Short
        } else {
            Self::Positional
        }
    }

    fn into_long(self) -> Result<(&'a str, Option<&'a str>), RuntimeErrorKind> {
        match self {
            Self::Long { name, value } => Ok((name, value)),
            Self::Empty => Err(RuntimeErrorKind::EmptyElement),
            Self::NonLiteralName => Err(RuntimeErrorKind::NonLiteralName),
            Self::Positional => Err(RuntimeErrorKind::Positional),
            Self::Short | Self::Separator => Err(RuntimeErrorKind::UnknownOption),
        }
    }
}

/// The short flags of `podman run` that take a value, `-e` among them.
const VALUE_SHORT_FLAGS: &[u8] = b"acehlmpuvw";

/// Where an environment option keeps its `NAME=value` assignment.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum EnvironmentArgument<'a> {
    /// In the same element: `--env=NAME=value`, `-eNAME=value`, `-e=NAME=value`.
    Attached(&'a str),
    /// In the next element: `--env`, `-e`.
    Next,
}

impl<'a> EnvironmentArgument<'a> {
    /// `None` for any argument that is not an environment option.
    pub(super) fn classify(element: &'a str) -> Option<Self> {
        if let Some(long) = element.strip_prefix("--") {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            return matches!(name, "env" | "env-merge")
                .then(|| value.map_or(Self::Next, Self::Attached));
        }
        // Podman accepts `-e` after any boolean short flags in one cluster,
        // such as `-itqe`. A flag that takes a value ends the cluster with
        // that value. Every other letter is passed over, known to Podman or
        // not: withholding too much only shortens a diagnostic.
        let cluster = element.strip_prefix('-')?;
        let flag = cluster
            .bytes()
            .position(|flag| !flag.is_ascii_alphabetic() || VALUE_SHORT_FLAGS.contains(&flag))?;
        let value = cluster.get(flag..)?.strip_prefix('e')?;
        Some(if value.is_empty() {
            Self::Next
        } else {
            Self::Attached(value.strip_prefix('=').unwrap_or(value))
        })
    }
}

fn capability(value: &str) -> Result<GrantableCapability, RuntimeErrorKind> {
    // Inspect all tokens before rejecting syntax: Podman accepts comma lists.
    if let Some(setting) = forbidden_capability(value) {
        return Err(RuntimeErrorKind::Forbidden(setting));
    }
    if value.contains("${") {
        return Err(RuntimeErrorKind::CapabilityVariable);
    }
    GrantableCapability::parse(value).ok_or(RuntimeErrorKind::InvalidCapability)
}

/// Validate one `capAdd` property element, from a project or a Feature.
pub(super) fn property_capability(value: &str) -> Result<GrantableCapability, RuntimeErrorKind> {
    // Forbidden aliases retain precedence even for oversized entries.
    match capability(value) {
        Err(kind @ RuntimeErrorKind::Forbidden(_)) => Err(kind),
        _ if value.len() > MAX_ELEMENT_BYTES => Err(RuntimeErrorKind::CapAddTooLong),
        option => option,
    }
}

/// Validate one `securityOpt` property element, from a project or a Feature.
pub(super) fn property_security_option(value: &str) -> Result<SecurityOption, RuntimeErrorKind> {
    if value.len() > MAX_ELEMENT_BYTES {
        Err(RuntimeErrorKind::SecurityOptTooLong)
    } else if value.is_empty() {
        Err(RuntimeErrorKind::EmptyValue("securityOpt"))
    } else {
        SecurityOption::parse(value)
    }
}

impl RuntimeOptionsTemplate {
    pub(super) fn parse(
        args: &[String],
        property_init: Option<bool>,
        property_security_opt: &[String],
        property_cap_add: &[String],
    ) -> Result<Self, Vec<RuntimeOptionError>> {
        let mut template = Self {
            init: property_init.unwrap_or(false),
            ..Self::default()
        };
        let mut errors = Vec::new();
        for (index, value) in property_cap_add.iter().enumerate() {
            match property_capability(value) {
                Ok(option) => template.cap_add.push(option),
                Err(kind) => errors.push(RuntimeOptionError::property(
                    format!("/capAdd/{index}"),
                    value,
                    kind,
                )),
            }
        }
        for (index, value) in property_security_opt.iter().enumerate() {
            match property_security_option(value) {
                Ok(option) => template.security_options.push(option),
                Err(kind) => errors.push(RuntimeOptionError::property(
                    format!("/securityOpt/{index}"),
                    value,
                    kind,
                )),
            }
        }
        template.parse_arguments(args, property_init, &mut errors);
        if errors.is_empty() {
            template
                .security_options
                .sort_unstable_by_key(|option| option.as_str());
            template.security_options.dedup();
            template
                .cap_add
                .sort_unstable_by_key(|capability| capability.as_str());
            template.cap_add.dedup();
            Ok(template)
        } else {
            Err(errors)
        }
    }

    fn parse_arguments(
        &mut self,
        args: &[String],
        property_init: Option<bool>,
        errors: &mut Vec<RuntimeOptionError>,
    ) {
        let mut first_namespace = None;
        let mut first_init = None;
        let mut first_network = None;
        let mut elements = args.iter().enumerate().peekable();
        while let Some((index, element)) = elements.next() {
            let error = |kind| RuntimeOptionError::new(index, element, kind);
            // An environment option is rejected below, alone or in a cluster
            // that is refused for another flag first. Podman takes the next
            // element as its assignment whatever it looks like, so it must not
            // be reported on its own, where nothing would mark the value as
            // one to withhold. Take it before any diagnostic can return.
            if EnvironmentArgument::classify(element) == Some(EnvironmentArgument::Next) {
                elements.next();
            }
            if let Some(result) =
                self.parse_isolation_argument(index, element, &mut elements, &mut first_network)
            {
                if let Err(error) = result {
                    errors.push(error);
                }
                continue;
            }
            if element.len() > MAX_ELEMENT_BYTES {
                errors.push(error(RuntimeErrorKind::TooLong));
                continue;
            }
            // This compatibility slot has a fixed identity before substitution.
            // It can never select a newly supported option.
            if args.len() == 1
                && element
                    .split_once("${")
                    .is_some_and(|(prefix, _)| "--userns=".starts_with(prefix))
            {
                match NamespaceSlot::deferred(
                    element,
                    Origin {
                        option_index: index,
                        value_index: None,
                        element: element.clone(),
                    },
                    true,
                ) {
                    Ok(slot) => self.user_namespace = Some(slot),
                    Err(error) => errors.push(error),
                }
                continue;
            }
            let (name, attached) = match Token::classify(element).into_long() {
                Ok(option) => option,
                Err(kind) => {
                    errors.push(error(kind));
                    continue;
                }
            };
            let (name, first_occurrence) = match name {
                "--userns" => ("--userns", &mut first_namespace),
                "--init" => ("--init", &mut first_init),
                _ => {
                    match RawRunArgTemplate::parse(element, index, &self.raw_run_args) {
                        Ok(option) => self.raw_run_args.push(option),
                        Err(error) => errors.push(error),
                    }
                    continue;
                }
            };
            if let Some(first) = *first_occurrence {
                errors.push(error(RuntimeErrorKind::Repeated {
                    option: name,
                    first,
                }));
            } else {
                *first_occurrence = Some(index);
            }
            if name == "--init" {
                if attached.is_some() {
                    errors.push(error(RuntimeErrorKind::UnexpectedInitValue));
                } else if property_init == Some(false) {
                    errors.push(error(RuntimeErrorKind::InitConflict));
                } else {
                    self.init = true;
                }
                continue;
            }
            let (value, value_index, original) = if let Some(value) = attached {
                (value, None, element)
            } else {
                let Some((value_index, value)) =
                    elements.next_if(|(_, value)| !value.starts_with('-'))
                else {
                    errors.push(error(RuntimeErrorKind::MissingValue("--userns")));
                    continue;
                };
                (value.as_str(), Some(value_index), value)
            };
            let origin = Origin {
                option_index: index,
                value_index,
                element: original.clone(),
            };
            match NamespaceSlot::parse(value, origin) {
                Ok(slot) => self.user_namespace = Some(slot),
                Err(error) => errors.push(error),
            }
        }
    }

    fn parse_isolation_argument(
        &mut self,
        index: usize,
        element: &str,
        remaining: &mut Peekable<Enumerate<Iter<'_, String>>>,
        first_network: &mut Option<usize>,
    ) -> Option<Result<(), RuntimeOptionError>> {
        let name = element.split('=').next().unwrap_or_default();
        let forbidden = if name == "--privileged" {
            Some(RuntimeErrorKind::Forbidden("privileged"))
        } else if matches!(name, "--publish" | "--publish-all")
            || name.strip_prefix('-').is_some_and(|cluster| {
                cluster
                    .trim_start_matches(['i', 't', 'd'])
                    .starts_with(['p', 'P'])
            })
        {
            Some(RuntimeErrorKind::Forbidden("port publishing"))
        } else if name == "--net" {
            if element == "--net" {
                remaining.next_if(|(_, value)| !value.starts_with('-'));
            }
            Some(RuntimeErrorKind::NetworkAlias)
        } else {
            None
        };
        if let Some(kind) = forbidden {
            return Some(Err(RuntimeOptionError::new(index, element, kind)));
        }
        if let Some(option) = network_argument(index, element, remaining, first_network) {
            return Some(option.map(|mode| self.network_mode = Some(mode)));
        }
        if let Some(option) = capability_argument(index, element, remaining) {
            return Some(option.map(|option| self.cap_add.push(option)));
        }
        security_argument(index, element, remaining)
            .map(|option| option.map(|option| self.security_options.push(option)))
    }

    pub(crate) fn security_options(&self) -> &[SecurityOption] {
        &self.security_options
    }

    pub(crate) fn raw_run_args(&self) -> &[RawRunArgTemplate] {
        &self.raw_run_args
    }

    pub(crate) fn cap_add(&self) -> &[GrantableCapability] {
        &self.cap_add
    }

    pub(crate) const fn network_mode(&self) -> Option<NetworkMode> {
        self.network_mode
    }

    pub(crate) fn published_ports(&self) -> &[AppPortMapping] {
        &self.published_ports
    }

    pub(super) fn with_published_ports(self, published_ports: Vec<AppPortMapping>) -> Self {
        Self {
            published_ports,
            ..self
        }
    }

    pub(crate) fn needs_resolution(&self) -> bool {
        matches!(self.user_namespace, Some(NamespaceSlot::Deferred { .. }))
            || self
                .raw_run_args
                .iter()
                .any(|arg| matches!(arg, RawRunArgTemplate::Pending { .. }))
    }

    /// The values [`Self::resolve_with`] passes to its resolver, in order,
    /// with the `runArgs` index each error names.
    pub(crate) fn pending_values(&self) -> impl Iterator<Item = (usize, &str)> {
        let namespace = self.user_namespace.as_ref().and_then(|slot| match slot {
            NamespaceSlot::Literal(_) => None,
            NamespaceSlot::Deferred { value, origin, .. } => Some((origin.index(), value.as_str())),
        });
        namespace.into_iter().chain(
            self.raw_run_args
                .iter()
                .filter_map(RawRunArgTemplate::pending_value),
        )
    }

    pub(crate) fn resolve_with(
        &self,
        mut resolve: impl FnMut(&str) -> anyhow::Result<String>,
    ) -> Result<RuntimeOptions, Vec<RuntimeOptionError>> {
        let user_namespace = match &self.user_namespace {
            None => None,
            Some(NamespaceSlot::Literal(namespace)) => Some(namespace.clone()),
            Some(NamespaceSlot::Deferred {
                value,
                origin,
                whole_argument,
            }) => {
                let resolved = resolve(value).map_err(|source| {
                    let mut error = origin.error(RuntimeErrorKind::ResolutionFailed);
                    error.resolution_source = Some(std::sync::Arc::new(source));
                    vec![error]
                })?;
                if resolved.len() > MAX_ELEMENT_BYTES {
                    return Err(vec![origin.error(RuntimeErrorKind::TooLong)]);
                }
                let namespace = if *whole_argument {
                    resolved.strip_prefix("--userns=")
                } else {
                    Some(resolved.as_str())
                }
                .and_then(UserNamespace::parse);
                let Some(namespace) = namespace else {
                    return Err(vec![origin.error(if *whole_argument {
                        RuntimeErrorKind::InvalidLegacyValue
                    } else {
                        RuntimeErrorKind::InvalidValue { resolved: true }
                    })]);
                };
                Some(namespace)
            }
        };
        let mut raw_run_args = Vec::with_capacity(self.raw_run_args.len());
        for slot in &self.raw_run_args {
            raw_run_args.push(
                slot.resolve(&mut resolve, &raw_run_args)
                    .map_err(|error| vec![error])?,
            );
        }
        Ok(RuntimeOptions {
            user_namespace,
            init: self.init,
            security_options: self.security_options.clone(),
            cap_add: self.cap_add.clone(),
            network_mode: self.network_mode,
            raw_run_args,
            published_ports: self.published_ports.clone(),
        })
    }
}

fn network_argument(
    index: usize,
    element: &str,
    remaining: &mut Peekable<Enumerate<Iter<'_, String>>>,
    first: &mut Option<usize>,
) -> Option<Result<NetworkMode, RuntimeOptionError>> {
    let Token::Long {
        name: "--network",
        value: attached,
    } = Token::classify(element)
    else {
        return None;
    };
    let previous = first.replace(index);
    let (value_index, original, value) = if let Some(value) = attached {
        (index, element, Some(value))
    } else if let Some((value_index, value)) =
        remaining.next_if(|(_, value)| !value.starts_with('-'))
    {
        (value_index, value.as_str(), Some(value.as_str()))
    } else {
        (index, element, None)
    };
    let option = if let Some(first_index) = previous {
        *first = Some(first_index);
        Err(RuntimeErrorKind::Repeated {
            option: "--network",
            first: first_index,
        })
    } else if original.len() > MAX_ELEMENT_BYTES {
        Err(RuntimeErrorKind::TooLong)
    } else {
        match value {
            None => Err(RuntimeErrorKind::MissingValue("--network")),
            Some("") => Err(RuntimeErrorKind::EmptyValue("--network")),
            Some("host") => Ok(NetworkMode::Host),
            Some(_) => Err(RuntimeErrorKind::UnsupportedNetwork),
        }
    };
    Some(option.map_err(|kind| RuntimeOptionError::new(value_index, original, kind)))
}

fn capability_argument(
    index: usize,
    element: &str,
    remaining: &mut Peekable<Enumerate<Iter<'_, String>>>,
) -> Option<Result<GrantableCapability, RuntimeOptionError>> {
    let Token::Long {
        name: "--cap-add",
        value: attached,
    } = Token::classify(element)
    else {
        return None;
    };
    let (value_index, original, value) = if let Some(value) = attached {
        (index, element, value)
    } else if let Some((value_index, value)) =
        remaining.next_if(|(_, value)| !value.starts_with('-'))
    {
        (value_index, value.as_str(), value.as_str())
    } else {
        return Some(Err(RuntimeOptionError::new(
            index,
            element,
            RuntimeErrorKind::MissingValue("--cap-add"),
        )));
    };
    let option = match capability(value) {
        Err(kind @ RuntimeErrorKind::Forbidden(_)) => Err(kind),
        _ if original.len() > MAX_ELEMENT_BYTES => Err(RuntimeErrorKind::TooLong),
        _ if value.is_empty() => Err(RuntimeErrorKind::EmptyValue("--cap-add")),
        option => option,
    };
    Some(option.map_err(|kind| RuntimeOptionError::new(value_index, original, kind)))
}

fn security_argument(
    index: usize,
    element: &str,
    remaining: &mut Peekable<Enumerate<Iter<'_, String>>>,
) -> Option<Result<SecurityOption, RuntimeOptionError>> {
    let Token::Long {
        name: "--security-opt",
        value: attached,
    } = Token::classify(element)
    else {
        return None;
    };
    let (value_index, original, value) = if let Some(value) = attached {
        (index, element, value)
    } else if let Some((value_index, value)) =
        remaining.next_if(|(_, value)| !value.starts_with('-'))
    {
        (value_index, value.as_str(), value.as_str())
    } else {
        return Some(Err(RuntimeOptionError::new(
            index,
            element,
            RuntimeErrorKind::MissingValue("--security-opt"),
        )));
    };
    let option = if original.len() > MAX_ELEMENT_BYTES {
        Err(RuntimeErrorKind::TooLong)
    } else if value.is_empty() {
        Err(RuntimeErrorKind::EmptyValue("--security-opt"))
    } else {
        SecurityOption::parse(value)
    };
    Some(option.map_err(|kind| RuntimeOptionError::new(value_index, original, kind)))
}

#[cfg(test)]
mod tests;

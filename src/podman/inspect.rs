use std::{collections::BTreeMap, sync::LazyLock, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::provider::{Bounded, CommandOutput, Executor, Provider, ProviderUnavailable};

/// Bounds an ownership or existence query, which may wait for an SSH prompt.
pub(super) const QUERY_DEADLINE: Duration = Duration::from_secs(60);
const QUERY_OUTPUT_LIMIT: usize = 64 * 1024;

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspection {
    id: String,
    #[serde(default)]
    image: String,
    state: State,
    config: Config,
}

#[derive(Deserialize)]
struct State {
    #[serde(rename = "Status")]
    status: String,
    #[serde(rename = "StartedAt", default)]
    started_at: Option<String>,
    #[serde(rename = "HealthStatus", default)]
    health_status: Option<String>,
}

#[derive(Deserialize)]
struct Config {
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

pub(crate) struct ManagedContainer {
    /// Creation intent only; delivery independently verifies the tmpfs.
    pub(crate) secret_user: Option<String>,
    pub(crate) agent_generation: Option<String>,
    pub(crate) id: String,
    image: String,
    pub(crate) status: String,
    /// Podman's start time, which identifies the running instance.
    pub(crate) started_at: Option<String>,
    pub(crate) health: Option<String>,
    pub(crate) fingerprint: Option<String>,
    pub(crate) creation_details: Option<String>,
    pub(crate) subdir_identity: Option<String>,
    pub(crate) folder: Option<String>,
    pub(crate) image_metadata: Option<String>,
    pub(crate) image_defaults: Option<crate::devcontainer::image_metadata::DefaultsRecord>,
    pub(crate) mapping: Option<crate::identity::Mapping>,
    /// The Feature runtime settings recorded at creation for this fingerprint.
    pub(crate) feature_runtime: Option<crate::devcontainer::feature_metadata::FeatureRuntime>,
    pub(crate) rebuild_token: Option<String>,
    pub(crate) compose_project: Option<String>,
}

impl ManagedContainer {
    pub(crate) fn image(&self) -> &str {
        &self.image
    }

    pub(crate) fn is_stopped(&self) -> bool {
        matches!(
            self.status.as_str(),
            "created" | "configured" | "exited" | "stopped"
        )
    }
}

/// The occupant of a container name, as seen by one workspace target.
pub(crate) enum ContainerLookup {
    Absent,
    /// Unmanaged, or labeled for another workspace or provider.
    Foreign,
    Owned(Box<ManagedContainer>),
}

pub(crate) fn managed_container(
    executor: &Executor,
    name: &str,
    workspace: &str,
) -> Result<Option<ManagedContainer>> {
    match inspect(executor, name, workspace, None)? {
        ContainerLookup::Absent => Ok(None),
        ContainerLookup::Foreign => Err(foreign(name)),
        ContainerLookup::Owned(container) => Ok(Some(*container)),
    }
}

/// Inspect a name whose occupant may legitimately belong to another target.
pub(crate) fn lookup_container(
    executor: &Executor,
    name: &str,
    workspace: &str,
) -> Result<ContainerLookup> {
    inspect(executor, name, workspace, None)
}

fn foreign(name: &str) -> anyhow::Error {
    anyhow::anyhow!("container {name:?} is unmanaged or belongs to another workspace/provider")
}

/// During an interrupted create, Podman may have allocated the name before
/// sshpod recorded the new ID. Only this transaction's label permits cleanup.
pub(crate) fn staged_container(
    executor: &Executor,
    name: &str,
    workspace: &str,
    token: &str,
) -> Result<Option<ManagedContainer>> {
    match inspect(executor, name, workspace, Some(token))? {
        ContainerLookup::Absent => Ok(None),
        ContainerLookup::Foreign => Err(foreign(name)),
        ContainerLookup::Owned(container) => Ok(Some(*container)),
    }
}

/// A container label the lookup reads, and the value length above which the
/// projection omits it.
struct Label {
    key: &'static str,
    limit: Option<usize>,
}

impl Label {
    const fn any(key: &'static str) -> Self {
        Self { key, limit: None }
    }

    const fn bounded(key: &'static str, limit: usize) -> Self {
        Self {
            key,
            limit: Some(limit),
        }
    }
}

/// The longest `sshpod.creation-details` label value sshpod writes or reads.
pub(crate) const CREATION_DETAILS_LIMIT: usize = 12 * 1024;

/// Every label `inspect` reads, in the order it destructures them. The
/// projection is built from this list, so the parser cannot read a label the
/// projection omits: a missing one silently reads as absent, which once
/// disabled every agent generation on a real provider.
const LABELS: [Label; 14] = [
    Label::any("sshpod.managed"),
    Label::any("sshpod.provider"),
    Label::any("sshpod.workspace"),
    Label::any("sshpod.folder"),
    Label::any("sshpod.fingerprint"),
    Label::bounded("sshpod.creation-details", CREATION_DETAILS_LIMIT),
    Label::any("sshpod.subdir-identity"),
    Label::any("sshpod.rebuild"),
    Label::any("com.docker.compose.project"),
    Label::bounded("sshpod.image-metadata", 1024),
    Label::bounded("sshpod.user-mapping", 512),
    Label::bounded("sshpod.feature-runtime", 2048),
    Label::bounded("sshpod.agent-generation", 16),
    Label::bounded("sshpod.secret-user", 256),
];

// Avoid transferring the container environment and unrelated inspect data
// over SSH for status and ownership checks.
pub(super) static FORMAT: LazyLock<String> = LazyLock::new(|| {
    let selected: String = LABELS
        .iter()
        .map(|label| match label.limit {
            None => format!(r#" (eq $k "{}")"#, label.key),
            Some(limit) => format!(r#" (and (eq $k "{}") (le (len $v) {limit}))"#, label.key),
        })
        .collect();
    [
        r#"[{"Id":{{json .ID}},"Image":{{json .Image}},"State":{"Status":{{json .State.Status}},"StartedAt":{{json .State.StartedAt}},"HealthStatus":{{if .State.Health}}{{json .State.Health.Status}}{{else}}null{{end}}},"Config":{"Labels":{ "#,
        r#"{{$sep := ""}}{{range $k, $v := .Config.Labels}}{{if or"#,
        &selected,
        r#"}}{{$sep}}{{json $k}}:{{json $v}}{{$sep = ","}}{{end}}{{end}} }}}]"#,
    ]
    .concat()
});

fn inspect(
    executor: &Executor,
    name: &str,
    workspace: &str,
    token: Option<&str>,
) -> Result<ContainerLookup> {
    // Bounded: a running container's inspection can be its first liveness sample.
    let output = bounded_query(
        executor,
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            FORMAT.as_str().into(),
            name.into(),
        ],
        "podman container inspect",
    )?;
    if !output.status.success() {
        // A failed inspect can mean either absence or a broken runtime. Only
        // probe existence on this path; a running workspace needs one request.
        if output.status.code() == Some(125) && !container_exists(executor, name)? {
            return Ok(ContainerLookup::Absent);
        }
        return query_failure(executor, "podman container inspect", &output);
    }
    // The parser's message can quote provider-controlled values, so the
    // failure is reported without it.
    let [inspection]: [Inspection; 1] = serde_json::from_str(&output.stdout).map_err(|_| {
        anyhow!(
            "podman container inspect returned invalid output on provider {:?}; check Podman on the provider and retry",
            executor.provider_name()
        )
    })?;
    let mut labels = inspection.config.labels.unwrap_or_default();
    let [
        managed,
        provider,
        workspace_label,
        folder,
        fingerprint,
        creation_details,
        subdir_identity,
        rebuild_token,
        compose_project,
        image_metadata,
        user_mapping,
        feature_runtime,
        agent_generation,
        secret_user,
    ] = LABELS.map(|label| labels.remove(label.key));
    if token.is_some_and(|expected| rebuild_token.as_deref() != Some(expected)) {
        return Ok(ContainerLookup::Absent);
    }
    let owned = [
        (managed, "true"),
        (workspace_label, workspace),
        (provider, executor.provider_name()),
    ]
    .into_iter()
    .all(|(label, value)| label.as_deref() == Some(value));
    if !owned {
        return Ok(ContainerLookup::Foreign);
    }
    ensure!(valid_id(&inspection.id), "invalid Podman container ID");
    // Callers echo the status in messages.
    ensure!(
        plain_status(&inspection.state.status),
        "Podman returned an invalid state for container {name:?} on provider {:?}",
        executor.provider_name()
    );
    let compose_project = compose_project.filter(|s| !s.is_empty());
    let metadata_record = image_metadata.as_deref().zip(fingerprint.as_deref());
    let (image_defaults, image_metadata) = image_record(metadata_record);
    let feature_runtime = feature_runtime
        .as_deref()
        .zip(fingerprint.as_deref())
        .and_then(|(record, fp)| {
            crate::devcontainer::feature_metadata::FeatureRuntime::recorded(record, fp)
        });
    Ok(ContainerLookup::Owned(Box::new(ManagedContainer {
        secret_user: secret_user.filter(|user| !user.is_empty()),
        // A claim only: callers trust it with an observed bind or a record.
        agent_generation: agent_generation
            .filter(|name| crate::provider::agent::valid_generation(name)),
        mapping: user_mapping
            .as_deref()
            .zip(fingerprint.as_deref())
            .and_then(|(label, fp)| crate::identity::Mapping::recorded(label, fp)),
        id: inspection.id,
        image: inspection.image,
        status: inspection.state.status,
        started_at: inspection.state.started_at,
        health: inspection
            .state
            .health_status
            .filter(|value| !value.is_empty()),
        fingerprint,
        creation_details: creation_details
            .filter(|details| !details.is_empty() && details.len() <= CREATION_DETAILS_LIMIT),
        subdir_identity,
        folder: folder.filter(|folder| valid_folder(folder)),
        image_metadata,
        image_defaults,
        feature_runtime,
        rebuild_token,
        compose_project,
    })))
}

/// Recovery trusts only creation-supplied labels. Older versions did not
/// prevent an image from supplying these labels, so inspect the immutable image
/// ID from the owned container, never a mutable tag or repository reference.
pub(crate) fn recovery_labels_are_owned(
    executor: &Executor,
    container: &ManagedContainer,
) -> Result<bool> {
    let image = container.image();
    let id = image.strip_prefix("sha256:").unwrap_or(image);
    if !valid_id(id) {
        return Ok(false);
    }
    let output = bounded_query(executor, &[
        "image".into(), "inspect".into(), "--format".into(),
        r#"[{{json .ID}},{{ $found := false }}{{range $k, $v := .Config.Labels}}{{if eq $k "sshpod.fingerprint" "sshpod.user-mapping" "sshpod.folder"}}{{$found = true}}{{end}}{{end}}{{$found}}]"#.into(),
        image.into(),
    ], "podman recovery image inspect")?;
    if !output.status.success() {
        return Ok(false);
    }
    let Ok((observed, inherited)) = serde_json::from_str::<(String, bool)>(&output.stdout) else {
        return Ok(false);
    };
    Ok(!inherited && observed.strip_prefix("sha256:").unwrap_or(&observed) == id)
}

/// Run a read-only Podman query within its bound and output limit.
fn image_record(
    record: Option<(&str, &str)>,
) -> (
    Option<crate::devcontainer::image_metadata::DefaultsRecord>,
    Option<String>,
) {
    use crate::devcontainer::image_metadata::{recorded_defaults, recorded_user};
    let Some((record, fingerprint)) = record else {
        return (None, None);
    };
    match recorded_defaults(record, fingerprint) {
        Some((defaults, user)) => (Some(defaults), Some(user.to_owned())),
        None => (None, recorded_user(record, fingerprint).map(str::to_owned)),
    }
}

fn bounded_query(executor: &Executor, args: &[String], operation: &str) -> Result<CommandOutput> {
    let timeout = super::time_limit(QUERY_DEADLINE);
    match executor.bounded_probe(
        &executor.provider().podman(),
        args,
        operation,
        QUERY_OUTPUT_LIMIT,
        timeout,
    )? {
        Bounded::Completed(output) => Ok(output),
        Bounded::TimedOut => bail!(
            "{operation} on provider {:?} did not finish within {} seconds; check the provider and retry",
            executor.provider_name(),
            timeout.as_secs()
        ),
    }
}

pub(crate) fn container_exists(executor: &Executor, name: &str) -> Result<bool> {
    let output = bounded_query(
        executor,
        &["container".to_owned(), "exists".to_owned(), name.to_owned()],
        "podman container exists",
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => query_failure(executor, "podman container exists", &output),
    }
}

/// A failed ownership or existence query. Podman's diagnostic can echo
/// provider-controlled names and labels, so only the operation, provider,
/// and status are reported. A dropped SSH connection already failed in
/// [`bounded_query`].
fn query_failure<T>(executor: &Executor, operation: &str, output: &CommandOutput) -> Result<T> {
    if matches!(executor.provider(), Provider::Ssh { .. }) && output.status.code() == Some(127) {
        bail!(
            "Podman is not installed or the configured executable cannot be found on provider {:?}",
            executor.provider_name()
        );
    }
    bail!(
        "{operation} failed on provider {:?} ({}); check Podman on the provider and retry",
        executor.provider_name(),
        output.status
    )
}

/// A recorded workspace folder that can be a working directory as is:
/// absolute and free of control characters. Any other label is treated as
/// unrecorded.
fn valid_folder(folder: &str) -> bool {
    folder.starts_with('/') && !folder.chars().any(char::is_control)
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A status that is safe to echo: one short lowercase word.
pub(super) fn plain_status(status: &str) -> bool {
    (1..=16).contains(&status.len()) && status.bytes().all(|byte| byte.is_ascii_lowercase())
}

pub(crate) fn environment(executor: &Executor, id: &str) -> Result<Vec<String>> {
    let output = executor.run(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            "{{json .Config.Env}}".into(),
            id.into(),
        ],
    )?;
    serde_json::from_str(&output).context("invalid Podman container environment")
}

/// Display labels never include provider-controlled network names or paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObservedNetworkMode {
    Host,
    NamespacePath,
    AnotherContainer,
    Pod,
    Pasta,
    Slirp4netns,
    Bridge,
    Private,
    None,
    Default,
    Other,
}

impl ObservedNetworkMode {
    fn parse(value: &str) -> Self {
        if value.eq_ignore_ascii_case("host") {
            Self::Host
        } else if value.starts_with("ns:") {
            Self::NamespacePath
        } else if value.starts_with("container:") {
            Self::AnotherContainer
        } else if value == "pod" || value.starts_with("pod:") {
            Self::Pod
        } else {
            match value {
                "pasta" => Self::Pasta,
                "slirp4netns" => Self::Slirp4netns,
                "bridge" => Self::Bridge,
                "private" => Self::Private,
                "none" => Self::None,
                "default" => Self::Default,
                _ => Self::Other,
            }
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::NamespacePath => "namespace path",
            Self::AnotherContainer => "another container",
            Self::Pod => "pod",
            Self::Pasta => "pasta",
            Self::Slirp4netns => "slirp4netns",
            Self::Bridge => "bridge",
            Self::Private => "private",
            Self::None => "none",
            Self::Default => "default",
            Self::Other => "other network",
        }
    }

    /// Whether the container has its own network namespace, which relays
    /// require.
    pub(crate) const fn is_separate(self) -> bool {
        !matches!(
            self,
            Self::Host | Self::NamespacePath | Self::AnotherContainer | Self::Pod
        )
    }

    /// Whether `--publish` takes effect in this mode. Stricter than the relay
    /// policy: `none` has no port forwarder, and an unrecognized mode is
    /// never assumed to publish only what was requested.
    pub(crate) const fn publishes(self) -> bool {
        matches!(
            self,
            Self::Pasta | Self::Slirp4netns | Self::Bridge | Self::Private | Self::Default
        )
    }
}

const NETWORK_MODE_FORMAT: &str = r#"{"NetworkMode":{{json .HostConfig.NetworkMode}}}"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkModeAnswer {
    #[serde(rename = "NetworkMode")]
    network_mode: String,
}

/// Exactly one `NetworkMode` string: contradictory duplicates, in either
/// order, leave the mode unverified rather than letting the last one win.
fn parse_network_mode(output: &str) -> Option<ObservedNetworkMode> {
    let super::strict_json::Object(answer) =
        serde_json::from_str::<super::strict_json::Object<NetworkModeAnswer>>(output).ok()?;
    (!answer.network_mode.is_empty()).then(|| ObservedNetworkMode::parse(&answer.network_mode))
}

/// The effective network mode of a container whose ID the caller verified,
/// bounded like the ownership query. `None` means unverified: a failed,
/// late, oversized, or malformed answer. Only a dropped SSH connection is an
/// error, so a caller can keep the container for a retry.
pub(crate) fn network_mode(executor: &Executor, id: &str) -> Result<Option<ObservedNetworkMode>> {
    let output = executor.bounded_probe(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            NETWORK_MODE_FORMAT.into(),
            id.into(),
        ],
        "podman container inspect",
        QUERY_OUTPUT_LIMIT,
        super::time_limit(QUERY_DEADLINE),
    );
    Ok(match output {
        Ok(Bounded::Completed(output)) if output.status.success() => {
            parse_network_mode(&output.stdout)
        }
        Err(error) if error.is::<ProviderUnavailable>() => return Err(error),
        Ok(_) | Err(_) => None,
    })
}

#[derive(Default)]
pub(crate) struct RuntimeObservation {
    pub(crate) tmpfs: Option<Vec<String>>,
    pub(crate) agent_source: Option<String>,
    pub(crate) agent_mount: Option<bool>,
    pub(crate) security_options: Option<Vec<String>>,
    pub(crate) cap_add: Option<Vec<String>>,
    pub(crate) network_mode: Option<ObservedNetworkMode>,
    pub(crate) userns_mode: Option<String>,
    pub(crate) recorded_raw_run_args: Option<Vec<&'static str>>,
}

impl RuntimeObservation {
    fn parse(output: &[u8]) -> Self {
        let Ok(serde_json::Value::Object(fields)) = serde_json::from_slice(output) else {
            return Self::default();
        };
        let strings = |key| {
            fields
                .get(key)?
                .as_array()?
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        };
        let label = |key| fields.get(key).and_then(serde_json::Value::as_str);
        let (agent_mount, agent_source) = match fields
            .get("AgentSources")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
        {
            Some([serde_json::Value::Null]) => (Some(false), None),
            Some([serde_json::Value::String(source), serde_json::Value::Null]) => {
                (Some(true), Some(source.clone()))
            }
            _ => (None, None),
        };
        Self {
            tmpfs: fields.get("Tmpfs").and_then(super::secrets::destinations),
            recorded_raw_run_args: label("RawRunArgs")
                .zip(label("Fingerprint"))
                .and_then(|(manifest, fingerprint)| raw_run_args_manifest(manifest, fingerprint)),
            agent_mount,
            agent_source,
            security_options: strings("SecurityOpt"),
            userns_mode: label("UsernsMode")
                .map(|mode| observed_userns(mode, fields.get("IDMappings"))),
            cap_add: strings("CapAdd"),
            network_mode: fields
                .get("NetworkMode")
                .and_then(serde_json::Value::as_str)
                .filter(|mode| !mode.is_empty())
                .map(ObservedNetworkMode::parse),
        }
    }
}

/// Best-effort observation only: failures must not imply an empty option set.
/// The caller supplies an ID verified by managed-container inspection or
/// returned by the create call that made the container.
pub(crate) fn runtime_observation(executor: &Executor, id: &str) -> Result<RuntimeObservation> {
    observe_runtime(executor, id, false)
}

pub(crate) fn observe_runtime(
    executor: &Executor,
    id: &str,
    secrets: bool,
) -> Result<RuntimeObservation> {
    let mut format = String::from(
        r#"{"SecurityOpt":{{json .HostConfig.SecurityOpt}},"CapAdd":{{json .HostConfig.CapAdd}},"NetworkMode":{{json .HostConfig.NetworkMode}},"UsernsMode":{{json .HostConfig.UsernsMode}},"IDMappings":{{json .HostConfig.IDMappings}},"RawRunArgs":{{json (index .Config.Labels "sshpod.raw-run-args")}},"Fingerprint":{{json (index .Config.Labels "sshpod.fingerprint")}},"AgentSources":[{{range .Mounts}}{{if and (eq .Destination "/run/sshpod-agent") (eq .Type "bind")}}{{json .Source}},{{end}}{{end}}null]}"#,
    );
    if secrets {
        format.pop();
        format.push_str(r#","Tmpfs":"#);
        format.push_str(super::secrets::DESTINATIONS);
        format.push('}');
    }
    // Separate inspection keeps ownership's format strict and this observation best-effort.
    let output = executor.run_bytes(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            format,
            id.into(),
        ],
    );
    let output = match output {
        Ok(output) => output,
        Err(error) if error.is::<ProviderUnavailable>() => return Err(error),
        // Status keeps unavailable observation distinct without exposing output.
        Err(_) => return Ok(RuntimeObservation::default()),
    };
    Ok(RuntimeObservation::parse(&output))
}

fn observed_userns(mode: &str, mappings: Option<&Value>) -> String {
    // Older Podman versions report the keep-id options directly.
    if let Some(options) = mode.strip_prefix("keep-id:") {
        let mut uid = None;
        let mut gid = None;
        for field in options.split(',') {
            match field.split_once('=') {
                Some(("uid", v)) if uid.is_none() => uid = v.parse::<u32>().ok(),
                Some(("gid", v)) if gid.is_none() => gid = v.parse::<u32>().ok(),
                _ => return "keep-id".into(),
            }
        }
        if let (Some(u), Some(g)) = (uid, gid) {
            return format!("keep-id:uid={u},gid={g}");
        }
        return "keep-id".into();
    }

    if let Some(maps) = mappings.filter(|maps| !maps.is_null()) {
        return match (
            mapped_session_id(&maps["UidMap"]),
            mapped_session_id(&maps["GidMap"]),
        ) {
            (Some(uid), Some(gid)) => format!("keep-id:uid={uid},gid={gid}"),
            _ => "unknown".into(),
        };
    }
    match mode {
        "" => "default".into(),
        "private" => "unknown".into(),
        "default" | "host" | "auto" | "nomap" | "keep-id" => mode.into(),
        _ => "other".into(),
    }
}

/// In the rootless intermediate namespace, host ID zero is the invoking user.
fn mapped_session_id(map: &Value) -> Option<u32> {
    let entries = map.as_array()?;
    if entries.len() > 340 {
        // Linux's maximum number of extents per UID or GID map.
        return None;
    }
    let mut mapped = None;
    for entry in entries {
        let mut fields = entry.as_str()?.split(':');
        let mut decimal = || {
            let field = fields.next()?;
            if !field.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            field.parse::<u32>().ok()
        };
        let (container, host, size) = (decimal()?, decimal()?, decimal()?);
        if fields.next().is_some() || size == 0 {
            return None;
        }
        if host == 0 && size == 1 && mapped.replace(container).is_some() {
            return None;
        }
    }
    mapped
}

fn raw_run_args_manifest(value: &str, fingerprint: &str) -> Option<Vec<&'static str>> {
    use crate::devcontainer::RawRunArgName;

    if value.len() > 256 || fingerprint.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    let (embedded, names) = value.strip_prefix("v1:")?.rsplit_once(':')?;
    if embedded != fingerprint {
        return None;
    }
    let mut recorded = Vec::new();
    if names.is_empty() {
        return Some(recorded);
    }
    for name in names.split(',') {
        let option = RawRunArgName::parse(name)?;
        let limit = if option == RawRunArgName::Ulimit {
            2
        } else {
            1
        };
        if recorded.len() == 8
            || recorded
                .iter()
                .filter(|&&previous| previous == name)
                .count()
                == limit
        {
            return None;
        }
        recorded.push(option.as_str());
    }
    Some(recorded)
}

#[derive(Debug)]
pub(crate) enum RelayNetworkError {
    Unavailable,
    LocalHost,
    RemoteHost,
    Shared,
}

impl std::fmt::Display for RelayNetworkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "cannot relay ports: container network mode is unavailable; inspect the Podman host before retrying",
            Self::LocalHost => "cannot relay ports for host-network containers; services listen on the Podman host directly. A relay would reach this host's own loopback. Use direct reachability",
            Self::RemoteHost => "cannot relay ports for host-network containers; services listen on the Podman host directly. Over SSH a relay would reach the remote host's own loopback, including its SSH daemon. Use direct reachability or a separately configured SSH tunnel",
            Self::Shared => "cannot relay ports: the container shares another network namespace; sshpod cannot relay safely",
        })
    }
}

impl std::error::Error for RelayNetworkError {}

/// Relays must remain inside an observed, separate container network namespace.
pub(crate) fn require_relay_network(
    executor: &Executor,
    container: &ManagedContainer,
) -> Result<()> {
    let network = runtime_observation(executor, &container.id)?.network_mode;
    match network {
        None => Err(RelayNetworkError::Unavailable.into()),
        Some(ObservedNetworkMode::Host) => Err(match executor.provider() {
            Provider::Local { .. } => RelayNetworkError::LocalHost,
            Provider::Ssh { .. } => RelayNetworkError::RemoteHost,
        }
        .into()),
        Some(mode) if !mode.is_separate() => Err(RelayNetworkError::Shared.into()),
        Some(_) => Ok(()),
    }
}

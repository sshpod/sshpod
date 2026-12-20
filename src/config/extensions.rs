//! Keep new target metadata outside the strict legacy workspace bindings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    model::{
        AgentGeneration, ComposeState, Config, Dotfiles, Hook, PostStartRecord, SecretMapping,
        WorkspaceTarget,
    },
    subdir::WorkspaceSubdir,
};

pub(super) type TargetOptions = BTreeMap<String, BTreeMap<String, TargetExtension>>;

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TargetExtension {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agent_generations: Vec<AgentGeneration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    secret_mappings: Vec<SecretMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dotfiles: Option<Dotfiles>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    inherit_dotfiles: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dotfiles_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post_start: Option<PostStartRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compose: Option<ComposeState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    container_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subdir: Option<WorkspaceSubdir>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    physical_subdir: Option<WorkspaceSubdir>,
}

impl std::fmt::Debug for TargetExtension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TargetExtension").finish_non_exhaustive()
    }
}

impl Config {
    pub(super) fn apply_target_options(&mut self) {
        for (workspace, targets) in std::mem::take(&mut self.target_options) {
            for (provider, options) in targets {
                if let Some(target) = self
                    .workspaces
                    .get_mut(&workspace)
                    .and_then(|w| w.targets.get_mut(&provider))
                {
                    options.apply(target);
                }
            }
        }
    }

    pub(super) fn with_target_options(&self) -> Self {
        let mut config = self.clone();
        config.target_options = self
            .workspaces
            .iter()
            .filter_map(|(workspace, binding)| {
                let targets = binding
                    .targets
                    .iter()
                    .filter_map(|(provider, target)| {
                        let options = TargetExtension::from_target(target);
                        (options != TargetExtension::default()).then(|| (provider.clone(), options))
                    })
                    .collect::<BTreeMap<_, _>>();
                (!targets.is_empty()).then(|| (workspace.clone(), targets))
            })
            .collect();
        for target in config
            .workspaces
            .values_mut()
            .flat_map(|w| w.targets.values_mut())
        {
            if target.pending_hook == Some(Hook::Dotfiles) {
                target.pending_hook = None;
            }
        }
        config
    }
}

impl TargetExtension {
    fn from_target(target: &WorkspaceTarget) -> Self {
        Self {
            agent_generations: target.agent_generations.clone(),
            secret_mappings: target.secret_mappings.clone(),
            git_ref: target.git_ref.clone(),
            dotfiles: target.dotfiles.clone(),
            inherit_dotfiles: target.inherit_dotfiles,
            dotfiles_pending: target.pending_hook == Some(Hook::Dotfiles),
            post_start: target.post_start.clone(),
            compose: target.compose.clone(),
            container_name: target.container_name.clone(),
            checkout: target.checkout.clone(),
            subdir: target.subdir.clone(),
            physical_subdir: target.physical_subdir.clone(),
        }
    }

    fn apply(self, target: &mut WorkspaceTarget) {
        target.agent_generations = self.agent_generations;
        target.secret_mappings = self.secret_mappings;
        // Inline values were accepted by earlier development builds and can
        // still be supplied as explicit overrides by an operator.
        target.git_ref = target.git_ref.take().or(self.git_ref);
        target.dotfiles = target.dotfiles.take().or(self.dotfiles);
        target.inherit_dotfiles |= self.inherit_dotfiles;
        if self.dotfiles_pending && target.pending_hook.is_none() {
            target.pending_hook = Some(Hook::Dotfiles);
        }
        target.post_start = self.post_start;
        target.compose = target.compose.take().or(self.compose);
        target.container_name = self.container_name;
        target.checkout = self.checkout;
        target.subdir = self.subdir;
        target.physical_subdir = self.physical_subdir;
    }
}

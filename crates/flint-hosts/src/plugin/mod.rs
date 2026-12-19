//! Unified HostPlugin manifest, capabilities, artifact assembly, registry, and export resolution.

mod assemble;
mod capabilities;
mod export;
mod manifest;
mod registry;

use crate::runtime::{HostRuntime, PrepareEnvOutcome};
use anyhow::{Context, Result, bail, ensure};
use flint_contracts::config::StateDir;
use manifest::{AttachManifest, CompanionManifest, HostSource, is_valid_identifier, validate_host_id};
use std::ffi::OsStr;

pub use assemble::Attach;
pub use capabilities::HostCapabilities;
pub use manifest::{HostManifest, SHELL_HOST_ID};
pub use registry::{AttachLookupError, HostRegistry};

#[derive(Clone)]
pub struct HostPlugin {
    manifest: HostManifest,
    capabilities: HostCapabilities,
    source: HostSource,
}

impl HostPlugin {
    fn from_source(source: HostSource) -> Result<Self> {
        let bytes = source.read_file("host.toml")?;
        let text = std::str::from_utf8(&bytes).context("host.toml is not UTF-8")?;
        let manifest: HostManifest = toml::from_str(text).context("invalid host.toml")?;
        validate_host_id(&manifest.id)?;
        if let Some(target) = manifest.install.as_ref().and_then(|install| install.target.as_deref()) {
            ensure!(
                is_valid_identifier(target),
                "export target {target:?} must contain only lowercase ASCII letters, digits, '_' or '-'"
            );
        }
        ensure!(
            !manifest.display_name.trim().is_empty(),
            "host {} display_name must not be empty",
            manifest.id
        );
        let capabilities = capabilities::compute_capabilities(&manifest);
        Ok(Self {
            manifest,
            capabilities,
            source,
        })
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    pub fn display_name(&self) -> &str {
        &self.manifest.display_name
    }

    pub fn capabilities(&self) -> HostCapabilities {
        self.capabilities
    }

    pub fn export_target(&self) -> Option<&str> {
        self.manifest
            .install
            .as_ref()
            .map(|install| install.target.as_deref().unwrap_or(self.manifest.id.as_str()))
    }

    pub fn excludes_same_host_children(&self) -> bool {
        self.manifest.excludes_same_host_children
    }

    pub fn matches_executable(&self, name: &OsStr) -> bool {
        let Some(name) = name.to_str() else {
            return false;
        };
        self.manifest
            .executables
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(name))
    }

    pub fn runtime(&self) -> Option<HostRuntime> {
        match self.manifest.attach.as_ref()? {
            AttachManifest::Companion(CompanionManifest::Python { packages, .. }) => Some(HostRuntime::Python {
                packages: packages.clone(),
            }),
            AttachManifest::Inject(_) => None,
        }
    }

    pub fn prepare_env(&self, state: &StateDir) -> Result<PrepareEnvOutcome> {
        let Some(runtime) = self.runtime() else {
            bail!(
                "host {:?} does not use a managed companion environment",
                self.manifest.id
            );
        };
        runtime.prepare(state, &self.manifest.id)
    }
}

#[cfg(test)]
mod tests;

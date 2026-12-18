//! The .NET platform: a host entry that attaches the Bridge,
//! entered through the platform's `Flint.Bridge.Attach.Initialize`.

use crate::layout::{CORE, DOTNET_BINDING, Layout, NATIVE_CORE, join};
use anyhow::Result;
use flint_contracts::{
    attach::{MonoPlan, RuntimePlan},
    host_settings::HostSettings,
};
use std::path::Path;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Entry {
    /// The host assembly, compiled with the platform binding.
    pub assembly: String,
    /// The host type exposing Attach and Restore.
    pub entry: String,
    /// Target Mono scripting domain.
    pub domain: String,
    /// Assemblies the entry's Restore needs in a reloaded domain, which is
    /// entered before the host finishes loading it.
    pub reload_assemblies: Option<Vec<String>>,
}

pub(super) fn library(root: &str) -> Result<Layout> {
    Layout::default()
        .tree(root, DOTNET_BINDING)?
        .file(&join(root, CORE), NATIVE_CORE)
}

pub(super) fn plan(entry: &Entry, root: &Path, settings: HostSettings) -> RuntimePlan {
    RuntimePlan::Mono(MonoPlan {
        assembly: root.join(&entry.assembly),
        domain: entry.domain.clone(),
        entry: entry.entry.clone(),
        reload_assemblies: entry.reload_assemblies.clone(),
        native_library: root.join(CORE),
        settings,
    })
}

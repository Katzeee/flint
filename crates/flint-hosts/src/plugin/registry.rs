//! Runtime registry of built-in and external host plugins for one Flint node.

use super::{
    HostPlugin,
    assemble::Attach,
    manifest::{HostSource, is_platform_name},
};
use crate::layout::BUILTIN_HOSTS;
use flint_contracts::config::StateDir;
use std::{collections::BTreeMap, ffi::OsStr, fs, path::PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum AttachLookupError {
    #[error("unknown host {0:?}")]
    UnknownHost(String),
    #[error("attach is not supported for host {0:?} on this platform")]
    Unsupported(String),
    #[error(transparent)]
    InvalidPlugin(#[from] anyhow::Error),
}

/// Runtime registry of built-in and external host plugins for one Flint node.
#[derive(Clone)]
pub struct HostRegistry {
    pub(super) hosts: BTreeMap<String, HostPlugin>,
    pub(super) exports: BTreeMap<String, String>,
}

impl HostRegistry {
    /// Loads only built-in hosts embedded in this binary.
    pub fn builtin() -> Self {
        let mut hosts = BTreeMap::new();
        let mut exports = BTreeMap::new();
        for (id, files) in BUILTIN_HOSTS {
            let plugin = HostPlugin::from_source(HostSource::Builtin(files))
                .unwrap_or_else(|e| panic!("invalid built-in host plugin {id}: {e:#}"));
            assert_eq!(plugin.id(), *id, "built-in host id mismatch for {id}");
            if let Some(target) = plugin.export_target() {
                assert!(
                    exports.insert(target.to_owned(), plugin.id().to_owned()).is_none(),
                    "duplicate built-in export target {target}"
                );
            }
            assert!(
                hosts.insert(plugin.id().to_owned(), plugin).is_none(),
                "duplicate built-in host {id}"
            );
        }
        Self { hosts, exports }
    }

    /// Loads built-in hosts plus valid external plugins under `state.host_plugins()`.
    /// Broken or conflicting external plugins are logged and skipped rather than crashing the node.
    pub fn load(state: &StateDir) -> Self {
        let mut registry = Self::builtin();
        let dir = state.host_plugins();
        let Ok(entries) = fs::read_dir(&dir) else {
            return registry;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("host.toml").is_file())
            .collect();
        dirs.sort();
        for plugin_dir in dirs {
            match HostPlugin::from_source(HostSource::External(plugin_dir.clone())) {
                Ok(plugin) => {
                    if registry.hosts.contains_key(plugin.id()) {
                        eprintln!(
                            "ignoring external host plugin {} in {}: duplicate host id",
                            plugin.id(),
                            plugin_dir.display()
                        );
                        continue;
                    }
                    if let Some(target) = plugin.export_target() {
                        if registry.exports.contains_key(target) || is_platform_name(target) {
                            eprintln!(
                                "ignoring external host plugin {} in {}: conflicting export target {target:?}",
                                plugin.id(),
                                plugin_dir.display()
                            );
                            continue;
                        }
                        registry.exports.insert(target.to_owned(), plugin.id().to_owned());
                    }
                    registry.hosts.insert(plugin.id().to_owned(), plugin);
                }
                Err(error) => {
                    eprintln!("ignoring invalid host plugin in {}: {error:#}", plugin_dir.display());
                }
            }
        }
        registry
    }

    pub fn get(&self, id: &str) -> Option<&HostPlugin> {
        self.hosts.get(id)
    }

    pub fn hosts(&self) -> impl Iterator<Item = &HostPlugin> {
        self.hosts.values()
    }

    pub fn display_name(&self, id: &str) -> Option<&str> {
        self.hosts.get(id).map(HostPlugin::display_name)
    }

    pub fn classify_executable(&self, name: &OsStr) -> Option<&HostPlugin> {
        self.hosts.values().find(|host| host.matches_executable(name))
    }

    pub fn attachment(&self, id: &str) -> std::result::Result<Attach, AttachLookupError> {
        let plugin = self
            .hosts
            .get(id)
            .ok_or_else(|| AttachLookupError::UnknownHost(id.to_owned()))?;
        plugin
            .materialize_attach()
            .map_err(AttachLookupError::InvalidPlugin)?
            .ok_or_else(|| AttachLookupError::Unsupported(id.to_owned()))
    }
}

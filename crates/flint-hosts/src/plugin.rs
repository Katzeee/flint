//! Unified HostPlugin manifest, loader, and runtime HostRegistry.
//!
//! Built-in hosts (`bridges/hosts/*/host.toml`) and external plugins
//! (`<state_dir>/plugins/hosts/*/host.toml`) share the exact same manifest
//! schema, Python layout assembly (`flint_bridge/<id>/`), attach strategies
//! (`inject` and `companion`), and archive export logic.

use crate::{
    attach::InjectAttach,
    companion::CompanionAttach,
    layout::{BUILTIN_HOSTS, CORE, Format, Layout, NATIVE_CORE, join, validate_relative_path, write_archive},
    platform::{Platform, PlatformEntry, dotnet, python},
    runtime::python::{PrepareEnvOutcome, prepare_host_env},
};
use anyhow::{Context, Result, bail, ensure};
use flint_contracts::config::StateDir;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};
use strum::IntoEnumIterator;

pub const SHELL_HOST_ID: &str = "shell";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostManifest {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub executables: Vec<String>,
    #[serde(default)]
    pub excludes_same_host_children: bool,
    #[serde(default)]
    pub attach: Option<AttachManifest>,
    #[serde(default)]
    pub install: Option<InstallManifest>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AttachManifest {
    Inject(InjectManifest),
    Companion(CompanionManifest),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "runtime", rename_all = "snake_case", deny_unknown_fields)]
pub enum InjectManifest {
    Cpython {
        #[serde(default)]
        platforms: Vec<String>,
        python_dir: String,
    },
    Mono {
        #[serde(default)]
        platforms: Vec<String>,
        assembly: String,
        entry: String,
        domain: String,
        #[serde(default)]
        reload_assemblies: Option<Vec<String>>,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "runtime", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompanionManifest {
    Python {
        #[serde(default)]
        platforms: Vec<String>,
        python_dir: String,
        #[serde(default)]
        packages: Vec<String>,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallManifest {
    #[serde(default)]
    pub target: Option<String>,
    pub format: Format,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub python_library: Option<String>,
    #[serde(default)]
    pub dotnet_library: Option<String>,
    #[serde(default)]
    pub native_core_dir: Option<String>,
    #[serde(default)]
    pub versioned: Vec<String>,
    #[serde(default)]
    pub files: Vec<InstallCopy>,
    #[serde(default)]
    pub trees: Vec<InstallCopy>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallCopy {
    pub source: String,
    pub dest: String,
}

/// Pure static capabilities computed once from a plugin's manifest for this platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCapabilities {
    pub attachable: bool,
    pub exportable: bool,
}

#[derive(Clone)]
enum HostSource {
    Builtin(&'static [(&'static str, &'static [u8])]),
    External(PathBuf),
}

impl HostSource {
    fn read_file(&self, rel: &str) -> Result<Vec<u8>> {
        let normalized = validate_relative_path(rel)?;
        match self {
            Self::Builtin(entries) => entries
                .iter()
                .find(|(path, _)| *path == normalized)
                .map(|(_, bytes)| bytes.to_vec())
                .with_context(|| format!("missing embedded host file {normalized}")),
            Self::External(root) => {
                let full = root.join(&normalized);
                ensure!(full.is_file(), "missing plugin file {}", full.display());
                fs::read(&full).with_context(|| format!("cannot read plugin file {}", full.display()))
            }
        }
    }

    fn collect_dir(&self, rel_dir: &str, only_py: bool) -> Result<Vec<(String, Vec<u8>)>> {
        let normalized = validate_relative_path(rel_dir)?;
        let prefix = format!("{normalized}/");
        match self {
            Self::Builtin(entries) => {
                let mut found = Vec::new();
                for (path, bytes) in *entries {
                    if let Some(rest) = path.strip_prefix(&prefix) {
                        if only_py && !rest.ends_with(".py") {
                            continue;
                        }
                        found.push((rest.to_owned(), bytes.to_vec()));
                    }
                }
                ensure!(!found.is_empty(), "host directory {normalized} contains no files");
                Ok(found)
            }
            Self::External(root) => {
                let dir = root.join(&normalized);
                ensure!(dir.is_dir(), "missing plugin directory {}", dir.display());
                let mut found = Vec::new();
                collect_external_dir(&dir, &dir, only_py, &mut found)?;
                found.sort_by(|a, b| a.0.cmp(&b.0));
                ensure!(
                    !found.is_empty(),
                    "plugin directory {} contains no files",
                    dir.display()
                );
                Ok(found)
            }
        }
    }
}

fn collect_external_dir(root: &Path, dir: &Path, only_py: bool, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .with_context(|| format!("cannot read {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name == "__pycache__" {
                continue;
            }
            collect_external_dir(root, &path, only_py, out)?;
        } else if path.is_file() {
            if only_py && path.extension().is_none_or(|ext| ext != "py") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            validate_relative_path(&rel)?;
            out.push((rel, fs::read(&path)?));
        }
    }
    Ok(())
}

fn platform_matches(platforms: &[String]) -> bool {
    if platforms.is_empty() {
        return true;
    }
    let os = std::env::consts::OS;
    let current = format!("{os}-{}", std::env::consts::ARCH);
    platforms.iter().any(|p| p == os || p == &current)
}

fn is_valid_identifier(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn is_platform_name(name: &str) -> bool {
    Platform::iter().any(|platform| platform.name() == name)
}

fn validate_host_id(id: &str) -> Result<()> {
    ensure!(
        is_valid_identifier(id),
        "host id {id:?} must contain only lowercase ASCII letters, digits, '_' or '-'"
    );
    ensure!(
        !is_platform_name(id),
        "host id {id:?} is reserved for a language platform export"
    );
    Ok(())
}

fn compute_capabilities(manifest: &HostManifest) -> HostCapabilities {
    let attachable = match manifest.attach.as_ref() {
        Some(AttachManifest::Inject(
            InjectManifest::Cpython { platforms, .. } | InjectManifest::Mono { platforms, .. },
        )) => cfg!(windows) && platform_matches(platforms),
        Some(AttachManifest::Companion(CompanionManifest::Python { platforms, .. })) => platform_matches(platforms),
        None => false,
    };
    let exportable = manifest
        .install
        .as_ref()
        .is_some_and(|install| platform_matches(&install.platforms));
    HostCapabilities { attachable, exportable }
}

pub enum Attach {
    Inject(InjectAttach),
    Companion(CompanionAttach),
}

pub(crate) struct ExportSpec {
    pub format: Format,
    pub layout: Layout,
}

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
        let capabilities = compute_capabilities(&manifest);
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

    pub fn is_attachable(&self) -> bool {
        self.capabilities.attachable
    }

    pub fn is_exportable(&self) -> bool {
        self.capabilities.exportable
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

    fn python_dir_for_host(&self) -> Option<&str> {
        match self.manifest.attach.as_ref()? {
            AttachManifest::Inject(InjectManifest::Cpython { python_dir, .. })
            | AttachManifest::Companion(CompanionManifest::Python { python_dir, .. }) => Some(python_dir.as_str()),
            AttachManifest::Inject(InjectManifest::Mono { .. }) => None,
        }
    }

    /// Assembles the core Python platform library plus this host's Python files under `flint_bridge/<id>/`.
    fn assemble_python_layout(&self, root: &str, python_dir: &str) -> Result<Layout> {
        let mut layout = Platform::Python.library(root)?;
        let host_files = self.source.collect_dir(python_dir, true)?;
        let host_pkg_prefix = join(root, &python::host_dir(&self.manifest.id));
        let mut has_init = false;
        for (rel, bytes) in host_files {
            if rel == "__init__.py" {
                has_init = true;
            }
            layout = layout.owned_file(&join(&host_pkg_prefix, &rel), bytes)?;
        }
        ensure!(
            has_init,
            "Python host {} is missing __init__.py under {python_dir}",
            self.manifest.id
        );
        Ok(layout)
    }

    /// Materializes attach artifacts (staged layout + entry/companion spec). Only called when attaching.
    pub fn materialize_attach(&self) -> Result<Option<Attach>> {
        if !self.capabilities.attachable {
            return Ok(None);
        }
        let Some(attach) = &self.manifest.attach else {
            return Ok(None);
        };
        match attach {
            AttachManifest::Inject(InjectManifest::Cpython { python_dir, .. }) => {
                let layout = self.assemble_python_layout("", python_dir)?;
                Ok(Some(Attach::Inject(InjectAttach {
                    layout,
                    entry: PlatformEntry::Python(python::Entry {
                        host: self.manifest.id.clone(),
                    }),
                })))
            }
            AttachManifest::Inject(InjectManifest::Mono {
                assembly,
                entry,
                domain,
                reload_assemblies,
                ..
            }) => {
                let assembly_bytes = self.source.read_file(assembly)?;
                let layout = Layout::default()
                    .owned_file(assembly, assembly_bytes)?
                    .file(CORE, NATIVE_CORE)?;
                Ok(Some(Attach::Inject(InjectAttach {
                    layout,
                    entry: PlatformEntry::Dotnet(dotnet::Entry {
                        assembly: assembly.clone(),
                        entry: entry.clone(),
                        domain: domain.clone(),
                        reload_assemblies: reload_assemblies.clone(),
                    }),
                })))
            }
            AttachManifest::Companion(CompanionManifest::Python {
                python_dir, packages, ..
            }) => {
                let layout = self.assemble_python_layout("", python_dir)?;
                Ok(Some(Attach::Companion(CompanionAttach {
                    host_id: self.manifest.id.clone(),
                    layout,
                    module: python::host_module(&self.manifest.id),
                    packages: packages.clone(),
                })))
            }
        }
    }

    pub(crate) fn materialize_export(&self) -> Result<Option<ExportSpec>> {
        if !self.capabilities.exportable {
            return Ok(None);
        }
        let Some(install) = &self.manifest.install else {
            return Ok(None);
        };
        let mut layout = Layout::default();
        for copy in &install.trees {
            for (rel, bytes) in self.source.collect_dir(&copy.source, false)? {
                layout = layout.owned_file(&join(&copy.dest, &rel), bytes)?;
            }
        }
        for copy in &install.files {
            let bytes = self.source.read_file(&copy.source)?;
            layout = layout.owned_file(&copy.dest, bytes)?;
        }
        if let Some(py_root) = &install.python_library {
            let py_layout = if let Some(py_dir) = self.python_dir_for_host() {
                self.assemble_python_layout(py_root, py_dir)?
            } else {
                Platform::Python.library(py_root)?
            };
            layout = layout.merge(py_layout)?;
        }
        if let Some(dotnet_root) = &install.dotnet_library {
            layout = layout.merge(Platform::Dotnet.library(dotnet_root)?)?;
        }
        if let Some(core_dir) = &install.native_core_dir {
            layout = layout.file(&join(core_dir, CORE), NATIVE_CORE)?;
        }
        for path in &install.versioned {
            layout = layout.versioned(path)?;
        }
        Ok(Some(ExportSpec {
            format: install.format,
            layout,
        }))
    }

    pub fn prepare_env(&self, state: &StateDir) -> Result<PrepareEnvOutcome> {
        match self.manifest.attach.as_ref() {
            Some(AttachManifest::Companion(CompanionManifest::Python { packages, .. })) => {
                prepare_host_env(state, &self.manifest.id, packages)
            }
            _ => bail!(
                "host {:?} does not use a managed companion environment",
                self.manifest.id
            ),
        }
    }
}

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
    hosts: BTreeMap<String, HostPlugin>,
    exports: BTreeMap<String, String>,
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

    pub fn export_targets(&self) -> Vec<String> {
        self.exports
            .iter()
            .filter(|(_, host_id)| self.hosts.get(*host_id).is_some_and(HostPlugin::is_exportable))
            .map(|(target, _)| target.clone())
            .collect()
    }

    pub fn export(&self, target: &str, output: Option<&Path>) -> Result<PathBuf> {
        let Some(host_id) = self.exports.get(target) else {
            let available = self.export_targets().join(", ");
            bail!("unknown export target {target:?}; available: {available}");
        };
        let host = self
            .hosts
            .get(host_id)
            .with_context(|| format!("missing export provider {host_id} for {target}"))?;
        let spec = host
            .materialize_export()?
            .with_context(|| format!("{target} has no export on this platform"))?;
        let extension = spec.format.extension();
        let output = output.map_or_else(
            || PathBuf::from(format!("flint-{target}.{extension}")),
            Path::to_path_buf,
        );
        ensure!(
            output.extension().is_some_and(|value| value == extension),
            "expected a .{extension} output file"
        );
        write_archive(&spec.layout, spec.format, &output)?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests;

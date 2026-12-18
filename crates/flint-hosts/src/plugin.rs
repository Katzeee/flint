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
pub const SHELL_DISPLAY_NAME: &str = "Shell";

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
#[serde(tag = "runtime", rename_all = "snake_case")]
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
#[serde(tag = "runtime", rename_all = "snake_case")]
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
    pub format: Format,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub python_library: Option<String>,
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

fn validate_host_id(id: &str) -> Result<()> {
    ensure!(!id.is_empty(), "host id must not be empty");
    ensure!(id != SHELL_HOST_ID, "host id {SHELL_HOST_ID:?} is reserved");
    ensure!(
        id.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'),
        "host id {id:?} must contain only lowercase ASCII letters, digits, '_' or '-'"
    );
    Ok(())
}

pub enum Attach {
    Inject(InjectAttach),
    Companion(CompanionAttach),
}

pub(crate) struct Install {
    pub format: Format,
    pub layout: Layout,
}

#[derive(Clone)]
pub struct HostPlugin {
    manifest: HostManifest,
    source: HostSource,
}

impl HostPlugin {
    fn from_source(source: HostSource) -> Result<Self> {
        let bytes = source.read_file("host.toml")?;
        let text = std::str::from_utf8(&bytes).context("host.toml is not UTF-8")?;
        let manifest: HostManifest = toml::from_str(text).context("invalid host.toml")?;
        validate_host_id(&manifest.id)?;
        ensure!(
            !manifest.display_name.trim().is_empty(),
            "host {} display_name must not be empty",
            manifest.id
        );
        Ok(Self { manifest, source })
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    pub fn display_name(&self) -> &str {
        &self.manifest.display_name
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
        let host_pkg_prefix = join(root, &format!("flint_bridge/{}", self.manifest.id));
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

    pub fn is_attachable(&self) -> bool {
        self.attach().ok().flatten().is_some()
    }

    pub fn attach(&self) -> Result<Option<Attach>> {
        let Some(attach) = &self.manifest.attach else {
            return Ok(None);
        };
        match attach {
            AttachManifest::Inject(InjectManifest::Cpython { platforms, python_dir }) => {
                if !cfg!(windows) || !platform_matches(platforms) {
                    return Ok(None);
                }
                let layout = self.assemble_python_layout("", python_dir)?;
                Ok(Some(Attach::Inject(InjectAttach {
                    layout,
                    entry: PlatformEntry::Python(python::Entry {
                        host: self.manifest.id.clone(),
                    }),
                })))
            }
            AttachManifest::Inject(InjectManifest::Mono {
                platforms,
                assembly,
                entry,
                domain,
                reload_assemblies,
            }) => {
                if !cfg!(windows) || !platform_matches(platforms) {
                    return Ok(None);
                }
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
                platforms,
                python_dir,
                packages,
            }) => {
                if !platform_matches(platforms) {
                    return Ok(None);
                }
                let layout = self.assemble_python_layout("", python_dir)?;
                Ok(Some(Attach::Companion(CompanionAttach {
                    host_id: self.manifest.id.clone(),
                    layout,
                    module: format!("flint_bridge.{}", self.manifest.id),
                    packages: packages.clone(),
                })))
            }
        }
    }

    pub fn is_exportable(&self) -> bool {
        self.manifest
            .install
            .as_ref()
            .is_some_and(|install| platform_matches(&install.platforms))
    }

    pub(crate) fn install(&self) -> Result<Option<Install>> {
        let Some(install) = &self.manifest.install else {
            return Ok(None);
        };
        if !platform_matches(&install.platforms) {
            return Ok(None);
        }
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
        if let Some(core_dir) = &install.native_core_dir {
            layout = layout.file(&join(core_dir, CORE), NATIVE_CORE)?;
        }
        for path in &install.versioned {
            layout = layout.versioned(path)?;
        }
        Ok(Some(Install {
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
}

impl HostRegistry {
    /// Loads only built-in hosts embedded in this binary.
    pub fn builtin() -> Self {
        let mut hosts = BTreeMap::new();
        for (id, files) in BUILTIN_HOSTS {
            let plugin = HostPlugin::from_source(HostSource::Builtin(files))
                .unwrap_or_else(|e| panic!("invalid built-in host plugin {id}: {e:#}"));
            assert_eq!(plugin.id(), *id, "built-in host id mismatch for {id}");
            assert!(
                hosts.insert(plugin.id().to_owned(), plugin).is_none(),
                "duplicate built-in host {id}"
            );
        }
        Self { hosts }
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
        if id == SHELL_HOST_ID {
            return Some(SHELL_DISPLAY_NAME);
        }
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
            .attach()
            .map_err(AttachLookupError::InvalidPlugin)?
            .ok_or_else(|| AttachLookupError::Unsupported(id.to_owned()))
    }

    pub fn export_targets(&self) -> Vec<String> {
        let mut targets: Vec<String> = self
            .hosts
            .values()
            .filter(|host| host.is_exportable())
            .map(|host| host.id().to_owned())
            .collect();
        for platform in Platform::iter() {
            if platform.install().ok().flatten().is_some() {
                targets.push(platform.name().to_owned());
            }
        }
        targets
    }

    pub fn export(&self, target: &str, output: Option<&Path>) -> Result<PathBuf> {
        let install = if let Some(host) = self.hosts.get(target) {
            host.install()?
                .with_context(|| format!("{target} has no export on this platform"))?
        } else if let Ok(platform) = target.parse::<Platform>() {
            let mut install = platform
                .install()?
                .with_context(|| format!("{target} has no export on this platform"))?;
            if platform == Platform::Python {
                if let Some(standalone) = self.hosts.get("standalone_python") {
                    if let Some(py_dir) = standalone.python_dir_for_host() {
                        install.layout = standalone.assemble_python_layout("", py_dir)?;
                    }
                }
            }
            install
        } else {
            let available = self.export_targets().join(", ");
            bail!("unknown export target {target:?}; available: {available}");
        };
        let extension = install.format.extension();
        let output = output.map_or_else(
            || PathBuf::from(format!("flint-{target}.{extension}")),
            Path::to_path_buf,
        );
        ensure!(
            output.extension().is_some_and(|value| value == extension),
            "expected a .{extension} output file"
        );
        write_archive(&install.layout, install.format, &output)?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests;

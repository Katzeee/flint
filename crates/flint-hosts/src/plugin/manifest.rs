//! Host plugin manifest schema (`host.toml`) and built-in/external file reading.

use crate::{
    companion::{CompanionEnv, TargetProbe},
    layout::{Format, validate_relative_path},
    platform::Platform,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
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
#[serde(tag = "env", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompanionManifest {
    Python {
        #[serde(default)]
        platforms: Vec<String>,
        python_dir: String,
        #[serde(default)]
        packages: Vec<String>,
        #[serde(default)]
        probes: Vec<TargetProbe>,
    },
}

impl CompanionManifest {
    pub(super) fn platforms(&self) -> &[String] {
        match self {
            Self::Python { platforms, .. } => platforms,
        }
    }

    pub(super) fn probes(&self) -> &[TargetProbe] {
        match self {
            Self::Python { probes, .. } => probes,
        }
    }

    pub(super) fn python_dir(&self) -> Option<&str> {
        match self {
            Self::Python { python_dir, .. } => Some(python_dir.as_str()),
        }
    }

    pub(super) fn to_env(&self) -> CompanionEnv {
        match self {
            Self::Python { packages, .. } => CompanionEnv::Python {
                packages: packages.clone(),
            },
        }
    }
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

#[derive(Clone)]
pub(super) enum HostSource {
    Builtin(&'static [(&'static str, &'static [u8])]),
    External(PathBuf),
}

impl HostSource {
    pub(super) fn read_file(&self, rel: &str) -> Result<Vec<u8>> {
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

    pub(super) fn collect_dir(&self, rel_dir: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let normalized = validate_relative_path(rel_dir)?;
        let prefix = format!("{normalized}/");
        match self {
            Self::Builtin(entries) => {
                let mut found = Vec::new();
                for (path, bytes) in *entries {
                    if let Some(rest) = path.strip_prefix(&prefix) {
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
                collect_external_dir(&dir, &dir, &mut found)?;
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

fn collect_external_dir(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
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
            collect_external_dir(root, &path, out)?;
        } else if path.is_file() {
            if path.extension().is_some_and(|ext| ext == "pyc") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            validate_relative_path(&rel)?;
            out.push((rel, fs::read(&path)?));
        }
    }
    Ok(())
}

pub(super) fn platform_matches(platforms: &[String]) -> bool {
    if platforms.is_empty() {
        return true;
    }
    let os = std::env::consts::OS;
    let current = format!("{os}-{}", std::env::consts::ARCH);
    platforms.iter().any(|p| p == os || p == &current)
}

pub(super) fn is_valid_identifier(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

pub(super) fn is_platform_name(name: &str) -> bool {
    Platform::iter().any(|platform| platform.name() == name)
}

pub(super) fn validate_host_id(id: &str) -> Result<()> {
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

//! Artifact materialization for host attach and archive export layouts.

use super::{
    HostPlugin,
    manifest::{AttachManifest, CompanionManifest, InjectManifest},
};
use crate::{
    attach::InjectAttach,
    companion::CompanionAttach,
    layout::{CORE, Format, Layout, NATIVE_CORE, join},
    platform::{Platform, PlatformEntry, dotnet, python},
    runtime::HostRuntime,
};
use anyhow::{Result, ensure};

pub enum Attach {
    Inject(InjectAttach),
    Companion(CompanionAttach),
}

pub(crate) struct ExportSpec {
    pub format: Format,
    pub layout: Layout,
}

impl HostPlugin {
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
                    runtime: HostRuntime::Python {
                        packages: packages.clone(),
                    },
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
}

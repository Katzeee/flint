//! In-process attach: start a Bridge inside a running host by injecting the bootstrap.

use crate::{
    layout::{Layout, stage},
    platform::PlatformEntry,
};
use anyhow::Result;
use flint_contracts::{
    attach::{BootstrapRequest, read_report},
    config::StateDir,
    host_settings::HostSettings,
};
use std::path::{Path, PathBuf};

pub struct InjectAttach {
    pub(crate) layout: Layout,
    pub(crate) entry: PlatformEntry,
}

/// Whether the attach attempt associated with `report_path` connected its Bridge, or why not;
/// None while the injected side is still working.
pub fn attach_outcome(report_path: &Path) -> Option<Result<(), String>> {
    read_report(report_path)
}

impl InjectAttach {
    /// Inject the Bridge bootstrap into `pid` using a unique per-request report path.
    pub fn inject(self, pid: u32, request_id: &str, state: &StateDir, settings: HostSettings) -> Result<PathBuf> {
        let report_path = state.attach_report_path(pid, request_id);
        let root = stage(&state.attach_staging(), &self.layout)?;
        let plan = self.entry.plan(&root, settings);
        std::fs::create_dir_all(report_path.parent().expect("attach report has a parent directory"))?;
        match std::fs::remove_file(&report_path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        os::inject(
            pid,
            state,
            &BootstrapRequest {
                plan,
                report_path: report_path.clone(),
            },
        )?;
        Ok(report_path)
    }
}

#[cfg(not(windows))]
mod os {
    pub fn inject(_pid: u32, _state: &super::StateDir, _request: &super::BootstrapRequest) -> anyhow::Result<()> {
        anyhow::bail!("in-process attach is unsupported on this platform")
    }
}
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

//! The Python platform: a host module whose `manager` attaches the Bridge,
//! entered through the platform's `flint_bridge.attach.start`.

use crate::layout::{CORE, Layout, NATIVE_CORE, PYTHON_LIBRARY, join};
use anyhow::Result;
use flint_contracts::{
    attach::{CpythonPlan, RuntimePlan},
    host_settings::HostSettings,
};
use std::path::Path;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Entry {
    pub host: String,
}

impl Entry {
    pub(crate) fn module(&self) -> String {
        format!("flint_bridge.{}", self.host)
    }
}

pub(super) fn library(root: &str) -> Result<Layout> {
    Layout::default()
        .tree(root, PYTHON_LIBRARY)?
        .file(&join(root, &format!("flint_bridge/{CORE}")), NATIVE_CORE)
}

pub(super) fn plan(entry: &Entry, root: &Path, settings: HostSettings) -> RuntimePlan {
    RuntimePlan::Cpython(CpythonPlan {
        import_root: root.to_path_buf(),
        module: entry.module(),
        settings,
    })
}

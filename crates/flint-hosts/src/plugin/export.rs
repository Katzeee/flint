//! Unified export target resolution and archive writing across all registered plugins.

use super::HostRegistry;
use crate::layout::write_archive;
use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};

impl HostRegistry {
    pub fn export_targets(&self) -> Vec<String> {
        self.exports
            .iter()
            .filter(|(_, host_id)| self.hosts.get(*host_id).is_some_and(|h| h.capabilities().exportable))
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

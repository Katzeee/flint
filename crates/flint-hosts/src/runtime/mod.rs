//! Runtime provisioning slot for out-of-process Companion host adapters.

pub mod python;

use anyhow::Result;
use flint_contracts::config::StateDir;
use std::path::{Path, PathBuf};

pub use python::{EnvError, PrepareEnvOutcome};

/// Resolved command-line invocation ready for the backend Companion supervisor to spawn.
#[derive(Debug, Clone)]
pub struct CompanionCommand {
    pub executable: PathBuf,
    pub args: Vec<String>,
}

/// Runtime slot declared by a Companion host plugin (`prepare` + `resolve_command`).
#[derive(Debug, Clone)]
pub enum HostRuntime {
    Python { packages: Vec<String> },
}

impl HostRuntime {
    pub fn prepare(&self, state: &StateDir, host_id: &str) -> Result<PrepareEnvOutcome> {
        match self {
            Self::Python { packages } => python::prepare_host_env(state, host_id, packages),
        }
    }

    pub fn resolve_command(
        &self,
        state: &StateDir,
        host_id: &str,
        staged_root: &Path,
    ) -> Result<CompanionCommand, EnvError> {
        match self {
            Self::Python { packages } => {
                let env = python::resolve_prepared_env(state, host_id, packages)?;
                Ok(CompanionCommand {
                    executable: env.python.executable,
                    args: vec![
                        "-I".into(),
                        "-c".into(),
                        "import sys; sys.path.insert(0, sys.argv[1]); (sys.path.insert(1, sys.argv[2]) if sys.argv[2] else None); import flint_bridge.companion as _c; _c.main()".into(),
                        staged_root.to_string_lossy().into_owned(),
                        env.packages_dir
                            .as_deref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ],
                })
            }
        }
    }
}

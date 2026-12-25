//! Managed environment provisioning slot for out-of-process Companion host adapters.

use super::python;
use anyhow::Result;
use flint_contracts::config::StateDir;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Summary returned by `flint host prepare <host>` after verifying or materializing a Companion environment.
#[derive(Debug, Clone, Serialize)]
pub struct PrepareEnvOutcome {
    pub host: String,
    pub env: String,
    pub executable: String,
    pub version: String,
    pub env_dir: Option<PathBuf>,
    pub already_prepared: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    #[error("host {host:?} environment is not prepared; run `flint host prepare {host}` first")]
    NotPrepared { host: String },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Resolved command-line invocation ready for the backend Companion supervisor to spawn.
#[derive(Debug, Clone)]
pub struct CompanionCommand {
    pub executable: PathBuf,
    pub args: Vec<String>,
}

/// Managed environment slot declared by a Companion host plugin (`prepare` + `resolve_command`).
#[derive(Debug, Clone)]
pub enum CompanionEnv {
    Python { packages: Vec<String> },
}

impl CompanionEnv {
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
                        "import sys; sys.path.insert(0, sys.argv[1]); (sys.path.insert(1, sys.argv[2]) if sys.argv[2] else None); import flint_bridge.companion as _c; _c.main(sys.argv[3])".into(),
                        staged_root.to_string_lossy().into_owned(),
                        env.packages_dir
                            .as_deref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        crate::platform::python::host_module(host_id),
                    ],
                })
            }
        }
    }
}

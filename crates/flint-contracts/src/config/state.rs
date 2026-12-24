//! The layout of a backend's state directory and the runtime resources within it.
use crate::lock::FileLock;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Active ports published by the running backend while it holds its backend lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeEndpoints {
    pub control: u16,
    pub bridge: u16,
    /// Directory containing the running `flint` executable, used by Bridges to locate bundled runtimes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct StateDir(PathBuf);

impl StateDir {
    pub fn new(root: PathBuf) -> Self {
        Self(root)
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    pub fn workflows(&self) -> PathBuf {
        self.0.join("workflows")
    }

    pub fn runtime(&self) -> Runtime {
        Runtime(self.0.join("runtime"))
    }

    pub fn attach_report_path(&self, pid: u32, request_id: &str) -> PathBuf {
        self.runtime()
            .0
            .join("attach")
            .join(format!("{pid}-{request_id}.report"))
    }

    pub fn attach_staging(&self) -> PathBuf {
        self.0.join("cache").join("attach")
    }

    pub fn host_plugins(&self) -> PathBuf {
        self.0.join("plugins").join("hosts")
    }

    pub fn managed_runtime_dir(&self, name: &str) -> PathBuf {
        self.0.join("runtimes").join(name)
    }

    /// Candidate directories for a managed runtime in priority order:
    /// sibling to the current executable, sibling to the running backend's `tool_dir`, then this state directory.
    pub fn managed_runtime_roots(&self, name: &str) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        let mut push = |dir: PathBuf| {
            if !roots.contains(&dir) {
                roots.push(dir);
            }
        };
        if let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("runtimes").join(name)))
        {
            push(dir);
        }
        if let Some(dir) = self
            .runtime()
            .endpoints()
            .ok()
            .flatten()
            .and_then(|ep| ep.tool_dir)
            .map(|dir| dir.join("runtimes").join(name))
        {
            push(dir);
        }
        push(self.managed_runtime_dir(name));
        roots
    }

    pub fn host_envs(&self) -> PathBuf {
        self.0.join("hosts")
    }
}

/// Files the backend and its control clients coordinate the backend's lifetime through.
#[derive(Debug, Clone)]
pub struct Runtime(PathBuf);

impl Runtime {
    pub fn log_path(&self) -> PathBuf {
        self.0.join("backend.log")
    }

    /// Held by the backend for its entire serving lifetime.
    pub fn claim_backend(&self) -> io::Result<Option<FileLock>> {
        FileLock::try_acquire(&self.0.join("backend.lock"))
    }

    /// Held by control clients throughout a start, stop, or restart operation.
    pub fn try_lifecycle(&self) -> io::Result<Option<FileLock>> {
        FileLock::try_acquire(&self.0.join("lifecycle.lock"))
    }

    /// Briefly tries the backend lease. Call while holding the lifecycle lock
    /// so the probe does not compete with another client's backend startup.
    pub fn backend_running(&self) -> io::Result<bool> {
        Ok(self.claim_backend()?.is_none())
    }

    fn endpoints_path(&self) -> PathBuf {
        self.0.join("endpoints.json")
    }

    /// Reads the running backend's published ports without creating runtime files.
    pub fn endpoints(&self) -> io::Result<Option<RuntimeEndpoints>> {
        let bytes = match fs::read(self.endpoints_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let endpoints: RuntimeEndpoints =
            serde_json::from_slice(&bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if endpoints.control == 0 || endpoints.bridge == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "runtime endpoints must use nonzero ports",
            ));
        }
        Ok(Some(endpoints))
    }

    /// Atomically publishes the backend's bound ports. Call only while holding the backend lease.
    pub fn publish_endpoints(&self, endpoints: RuntimeEndpoints) -> io::Result<()> {
        fs::create_dir_all(&self.0)?;
        let path = self.endpoints_path();
        let staged = self.0.join(format!("endpoints.{}.tmp", Uuid::new_v4().simple()));
        let bytes = serde_json::to_vec(&endpoints).expect("RuntimeEndpoints is serializable");
        fs::write(&staged, bytes)?;
        if let Err(error) = fs::rename(&staged, &path) {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
        Ok(())
    }

    /// Removes the published endpoints file when the backend stops or a stale file is discovered.
    pub fn clear_endpoints(&self) -> io::Result<()> {
        match fs::remove_file(self.endpoints_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    /// Returns the running backend's published Bridge port, or [`super::DEFAULT_BRIDGE_PORT`] when absent/unreadable.
    pub fn bridge_port(&self) -> u16 {
        self.endpoints()
            .ok()
            .flatten()
            .map(|endpoints| endpoints.bridge)
            .unwrap_or(super::DEFAULT_BRIDGE_PORT)
    }
}

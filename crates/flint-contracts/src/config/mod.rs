//! Runtime configuration, default Bridge port, and the backend's state directory.
pub mod bridge_token;
mod state;
#[cfg(feature = "test-runtime")]
use anyhow::Context;
use anyhow::Result;
pub use state::{Runtime, RuntimeEndpoints, StateDir};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};

/// Single source of truth for Flint's default Bridge listen port.
pub const DEFAULT_BRIDGE_PORT: u16 = 26321;

/// How the backend binds its Bridge listener; the control listener always binds loopback port 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeListen {
    /// Bind the preferred address, falling back to an OS-assigned port on the same IP if unavailable.
    Preferred(SocketAddr),
    /// Bind this exact address (or an OS-assigned port when port is 0) without fallback.
    Exact(SocketAddr),
}

#[derive(Debug, Clone)]
pub struct Config {
    pub bridge_listen: BridgeListen,
    pub timeout: Duration,
    pub state: StateDir,
}

impl Config {
    pub fn load() -> Result<Self> {
        #[cfg(not(feature = "test-runtime"))]
        let (root, bridge_listen) = (
            user_directory()?,
            BridgeListen::Preferred((Ipv4Addr::UNSPECIFIED, DEFAULT_BRIDGE_PORT).into()),
        );
        #[cfg(feature = "test-runtime")]
        let (root, bridge_listen) = test_runtime()?;

        Ok(Self {
            bridge_listen,
            timeout: Duration::from_secs(30),
            state: StateDir::new(root),
        })
    }
}

/// Where a Bridge on this machine connects; a wildcard listen address is not a target.
pub fn bridge_target(listen: SocketAddr) -> SocketAddr {
    if listen.ip().is_unspecified() {
        (Ipv4Addr::LOCALHOST, listen.port()).into()
    } else {
        listen
    }
}

/// Resolves this machine's Bridge port from the running backend's published endpoints,
/// falling back to [`DEFAULT_BRIDGE_PORT`] while no backend is running.
pub fn local_bridge_port() -> u16 {
    user_directory()
        .ok()
        .map(|root| StateDir::new(root).runtime().bridge_port())
        .unwrap_or(DEFAULT_BRIDGE_PORT)
}

#[cfg(feature = "test-runtime")]
fn test_runtime() -> Result<(PathBuf, BridgeListen)> {
    let root = PathBuf::from(std::env::var_os("FLINT_TEST_ROOT").context("test build requires FLINT_TEST_ROOT")?);
    anyhow::ensure!(
        root.is_absolute() && root.is_dir(),
        "FLINT_TEST_ROOT must be an existing absolute directory"
    );
    let bridge_port = std::env::var("FLINT_TEST_BRIDGE_PORT")
        .context("test build requires FLINT_TEST_BRIDGE_PORT")?
        .parse::<u16>()?;
    anyhow::ensure!(
        bridge_port != 0 && bridge_port != DEFAULT_BRIDGE_PORT,
        "invalid isolated test port: FLINT_TEST_BRIDGE_PORT"
    );
    // Isolated runtimes stay on loopback: no firewall prompt and no exposure to the network.
    Ok((root, BridgeListen::Exact((Ipv4Addr::LOCALHOST, bridge_port).into())))
}

fn user_directory() -> io::Result<PathBuf> {
    dirs::data_local_dir()
        .map(|root| root.join("flint"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cannot locate the user's local data directory"))
}

/// All Bridge copies in a host share this location, independent of the backend
/// endpoint and isolated test runtime. Ownership is scoped to the host PID.
pub fn claim_directory() -> io::Result<PathBuf> {
    Ok(user_directory()?.join("runtime").join("claims"))
}

/// Resolves the out-of-process C# compiler in priority order:
/// `FLINT_CSHARP_COMPILER` -> managed runtimes (`<tool_dir>/runtimes/csharp-compiler/`, `state_dir/runtimes/csharp-compiler/`) -> `PATH`.
pub fn resolve_csharp_compiler() -> Result<PathBuf> {
    const EXECUTABLE: &str = if cfg!(windows) {
        "flint-csharp-compiler.exe"
    } else {
        "flint-csharp-compiler"
    };
    if let Some(explicit) = std::env::var_os("FLINT_CSHARP_COMPILER").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        anyhow::ensure!(
            path.is_file(),
            "FLINT_CSHARP_COMPILER does not exist: {}",
            path.display()
        );
        return Ok(path);
    }
    let mut searched = Vec::new();
    if let Ok(root) = user_directory() {
        for dir in StateDir::new(root).managed_runtime_roots("csharp-compiler") {
            let candidate = dir.join(EXECUTABLE);
            if candidate.is_file() {
                return Ok(candidate);
            }
            searched.push(candidate.display().to_string());
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(EXECUTABLE);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    anyhow::bail!(
        "Flint C# compiler ({EXECUTABLE}) was not found; place it under runtimes/csharp-compiler next to flint or in Flint's local data directory, or set FLINT_CSHARP_COMPILER (checked: {})",
        searched.join(", ")
    )
}

#[cfg(test)]
mod tests;

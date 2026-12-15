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

#[derive(Debug, Clone)]
pub struct Config {
    /// Preferred Bridge listen address. The control listener always binds loopback port 0.
    pub bridge_listen: SocketAddr,
    /// When true, binding the preferred Bridge port falls back to an OS-assigned port if unavailable.
    pub allow_bridge_port_fallback: bool,
    pub timeout: Duration,
    pub state: StateDir,
}

impl Config {
    pub fn load() -> Result<Self> {
        #[cfg(not(feature = "test-runtime"))]
        let (root, bridge_listen, allow_bridge_port_fallback) = (
            user_directory()?,
            (Ipv4Addr::UNSPECIFIED, DEFAULT_BRIDGE_PORT).into(),
            true,
        );
        #[cfg(feature = "test-runtime")]
        let (root, bridge_listen, allow_bridge_port_fallback) = {
            let (root, bridge_listen) = test_runtime()?;
            (root, bridge_listen, false)
        };

        Ok(Self {
            bridge_listen,
            allow_bridge_port_fallback,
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
        .map(StateDir::new)
        .map(|state| local_bridge_port_in(&state))
        .unwrap_or(DEFAULT_BRIDGE_PORT)
}

fn local_bridge_port_in(state: &StateDir) -> u16 {
    state
        .runtime()
        .endpoints()
        .ok()
        .flatten()
        .map(|endpoints| endpoints.bridge)
        .unwrap_or(DEFAULT_BRIDGE_PORT)
}

#[cfg(feature = "test-runtime")]
fn test_runtime() -> Result<(PathBuf, SocketAddr)> {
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
    Ok((root, (Ipv4Addr::LOCALHOST, bridge_port).into()))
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

#[cfg(test)]
mod tests;

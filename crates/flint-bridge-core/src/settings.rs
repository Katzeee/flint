pub(crate) use flint_contracts::host_settings::HostSettings;
use flint_contracts::instance::TargetProcess;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InitialSessionState {
    Starting,
    #[default]
    Ready,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BridgeOptions {
    host: String,
    runtime_version: String,
    settings: HostSettings,
    #[serde(default)]
    target: Option<TargetProcess>,
    #[serde(default)]
    initial_session_state: InitialSessionState,
}

impl BridgeOptions {
    pub(crate) fn into_parts(self) -> anyhow::Result<(Identity, HostSettings)> {
        let settings = self.settings;
        if self.host.trim().is_empty() {
            anyhow::bail!("the host is empty");
        }
        if !settings.valid() {
            anyhow::bail!("the address and instance name must be set and the port nonzero");
        }
        if let Some(target) = &self.target {
            if target.pid == 0 {
                anyhow::bail!("target.pid must be nonzero");
            }
            if target.instance_id.trim().is_empty() {
                anyhow::bail!("target.instance_id must not be empty");
            }
        }
        let pid = self.target.as_ref().map_or_else(std::process::id, |t| t.pid);
        Ok((
            Identity {
                host: self.host,
                runtime_version: self.runtime_version,
                pid,
                target: self.target,
                initial_session_state: self.initial_session_state,
            },
            settings,
        ))
    }
}

pub(crate) struct Identity {
    pub(crate) host: String,
    pub(crate) runtime_version: String,
    pub(crate) pid: u32,
    pub(crate) target: Option<TargetProcess>,
    pub(crate) initial_session_state: InitialSessionState,
}

// A revision identifies a settings application, including A -> B -> A changes.
// Registration may publish its state only while its snapshot is still current.
pub(crate) struct SettingsSnapshot {
    pub(crate) revision: u64,
    pub(crate) settings: HostSettings,
}

#[derive(Debug, PartialEq)]
#[repr(u32)]
pub(crate) enum ApplyResult {
    Applied = 0,
    Busy = 1,
    Invalid = 2,
    Stopped = 3,
}

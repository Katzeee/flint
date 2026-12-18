pub(crate) use flint_contracts::host_settings::HostSettings;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BridgeOptions {
    host: String,
    runtime_version: String,
    settings: HostSettings,
    #[serde(default)]
    target_pid: Option<u32>,
    #[serde(default)]
    expected_instance_id: Option<String>,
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
        if self.target_pid == Some(0) {
            anyhow::bail!("target_pid must be nonzero");
        }
        if let Some(expected) = &self.expected_instance_id {
            if expected.trim().is_empty() {
                anyhow::bail!("expected_instance_id must not be empty");
            }
        }
        Ok((
            Identity {
                host: self.host,
                runtime_version: self.runtime_version,
                pid: self.target_pid.unwrap_or_else(std::process::id),
                expected_instance_id: self.expected_instance_id,
            },
            settings,
        ))
    }
}

pub(crate) struct Identity {
    pub(crate) host: String,
    pub(crate) runtime_version: String,
    pub(crate) pid: u32,
    pub(crate) expected_instance_id: Option<String>,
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

//! Host settings shared by Bridge creation, reconfiguration, and external attach.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HostSettings {
    pub address: String,
    /// Absent or null selects this machine's Bridge port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub name: String,
    /// Empty selects this machine's Bridge token.
    #[serde(default)]
    pub token: String,
}

impl HostSettings {
    pub fn valid(&self) -> bool {
        !self.address.trim().is_empty() && self.port.is_none_or(|port| port != 0) && !self.name.trim().is_empty()
    }
}

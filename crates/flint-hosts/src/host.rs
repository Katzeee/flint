//! Built-in host integrations, distinct from open Bridge registration identifiers.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use strum::{Display, EnumIter, EnumString, IntoStaticStr};

/// A host integration Flint knows by name. This does not promise that the host
/// is discoverable, attachable, or ready to execute on the current platform.
/// Standalone variants identify their language-specific integration; application
/// hosts choose their runtime inside their own implementation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, Display, EnumString, IntoStaticStr, EnumIter)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum HostKind {
    Maya,
    Max,
    Blender,
    Houdini,
    Unity,
    StandalonePython,
    StandaloneCsharp,
    Shell,
}

impl HostKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Maya => "Maya",
            Self::Max => "3ds Max",
            Self::Blender => "Blender",
            Self::Houdini => "Houdini",
            Self::Unity => "Unity",
            Self::StandalonePython => "Python",
            Self::StandaloneCsharp => "C#",
            Self::Shell => "Shell",
        }
    }

    pub(crate) fn matches_executable(self, name: &str) -> bool {
        match self {
            Self::Maya => matches!(name, "maya.exe" | "maya"),
            Self::Max => name == "3dsmax.exe",
            Self::Blender => matches!(name, "blender.exe" | "blender"),
            Self::Houdini => matches!(
                name,
                "houdini.exe" | "houdinifx.exe" | "houdinicore.exe" | "houdini" | "houdinifx" | "houdinicore"
            ),
            Self::Unity => name == "unity.exe",
            Self::StandalonePython | Self::StandaloneCsharp | Self::Shell => false,
        }
    }

    pub(crate) fn matches_process(self, name: &str, command: &[OsString]) -> bool {
        if !self.matches_executable(name) {
            return false;
        }
        match self {
            // Asset import workers share the editor executable; batch-mode editors remain hosts.
            Self::Unity => !is_unity_import_worker(command),
            _ => true,
        }
    }

    pub(crate) fn excludes_same_host_children(self) -> bool {
        matches!(self, Self::Unity)
    }
}

fn is_unity_import_worker(command: &[OsString]) -> bool {
    command
        .iter()
        .skip(1)
        .any(|arg| arg.eq_ignore_ascii_case("-assetImportWorker"))
        || command.windows(2).any(|pair| {
            pair[0].eq_ignore_ascii_case("-name")
                && pair[1]
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("assetimportworker")
        })
}

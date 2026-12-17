//! Built-in host integrations, distinct from open Bridge registration identifiers.

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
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
    Unreal,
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
            Self::Unreal => "Unreal Engine",
            Self::StandalonePython => "Python",
            Self::StandaloneCsharp => "C#",
            Self::Shell => "Shell",
        }
    }

    pub(crate) fn from_executable(name: &OsStr) -> Option<Self> {
        if name.eq_ignore_ascii_case("maya.exe") || name.eq_ignore_ascii_case("maya") {
            Some(Self::Maya)
        } else if name.eq_ignore_ascii_case("3dsmax.exe") {
            Some(Self::Max)
        } else if name.eq_ignore_ascii_case("blender.exe") || name.eq_ignore_ascii_case("blender") {
            Some(Self::Blender)
        } else if name.eq_ignore_ascii_case("houdini.exe")
            || name.eq_ignore_ascii_case("houdinifx.exe")
            || name.eq_ignore_ascii_case("houdinicore.exe")
            || name.eq_ignore_ascii_case("houdini")
            || name.eq_ignore_ascii_case("houdinifx")
            || name.eq_ignore_ascii_case("houdinicore")
        {
            Some(Self::Houdini)
        } else if name.eq_ignore_ascii_case("unity.exe") {
            Some(Self::Unity)
        } else if name.eq_ignore_ascii_case("unrealeditor.exe")
            || name.eq_ignore_ascii_case("unrealeditor-win64-debuggame.exe")
            || name.eq_ignore_ascii_case("ue4editor.exe")
        {
            Some(Self::Unreal)
        } else {
            None
        }
    }

    pub(crate) fn excludes_same_host_children(self) -> bool {
        matches!(self, Self::Unity | Self::Unreal)
    }
}

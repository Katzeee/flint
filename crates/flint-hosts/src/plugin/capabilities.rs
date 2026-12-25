//! Pure static capability evaluation for host plugins on the current platform.

use super::manifest::{AttachManifest, HostManifest, InjectManifest, platform_matches};

/// Static capabilities computed once from a plugin's manifest for this platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCapabilities {
    pub attachable: bool,
    pub exportable: bool,
}

pub(super) fn compute_capabilities(manifest: &HostManifest) -> HostCapabilities {
    let attachable = match manifest.attach.as_ref() {
        Some(AttachManifest::Inject(
            InjectManifest::Cpython { platforms, .. } | InjectManifest::Mono { platforms, .. },
        )) => cfg!(windows) && platform_matches(platforms),
        Some(AttachManifest::Companion(companion)) => platform_matches(companion.platforms()),
        None => false,
    };
    let exportable = manifest
        .install
        .as_ref()
        .is_some_and(|install| platform_matches(&install.platforms));
    HostCapabilities { attachable, exportable }
}

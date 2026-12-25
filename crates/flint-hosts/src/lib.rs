mod attach;
mod companion;
mod discovery;
mod layout;
pub mod os;
mod platform;
mod plugin;

pub use attach::{InjectAttach, attach_outcome};
pub use companion::{
    CompanionAttach, CompanionCommand, CompanionEnv, CompanionLaunch, CompanionPrepareError, CompanionTarget, EnvError,
    PrepareEnvOutcome, TargetProbe,
};
pub use discovery::{HostCandidate, candidate, discover, process_executable};
pub use os::window::{CandidateInfo, WindowInfo, WindowPreview, allow_focus, candidate_info, focus_application};
pub use platform::Platform;
pub use plugin::{Attach, AttachLookupError, HostCapabilities, HostPlugin, HostRegistry, SHELL_HOST_ID};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("process {0} is not a recognized host")]
    NotAHost(u32),
    #[error(transparent)]
    Platform(#[from] anyhow::Error),
}

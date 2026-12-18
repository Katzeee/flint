mod attach;
pub mod companion;
mod discovery;
pub mod job;
mod layout;
pub mod net;
mod platform;
mod plugin;
pub mod runtime;
pub mod shell;
mod window;

pub use attach::{InjectAttach, attach_outcome};
pub use companion::{CompanionAttach, CompanionError, CompanionProcess};
pub use discovery::{HostCandidate, candidate, discover};
pub use platform::Platform;
pub use plugin::{Attach, AttachLookupError, HostPlugin, HostRegistry, SHELL_DISPLAY_NAME, SHELL_HOST_ID};
pub use runtime::python::{EnvError, PrepareEnvOutcome};
pub use window::{CandidateInfo, WindowInfo, WindowPreview, allow_focus, candidate_info, focus_application};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("process {0} is not a recognized host")]
    NotAHost(u32),
    #[error(transparent)]
    Platform(#[from] anyhow::Error),
}

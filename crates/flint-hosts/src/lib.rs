mod attach;
mod bridge;
mod discovery;
mod host;
mod layout;
mod platform;
pub mod shell;
mod window;

pub use attach::{Unsupported, attach_outcome, attachment};
pub use bridge::{Attach, ExportTarget, export};
pub use discovery::{HostCandidate, candidate, discover};
pub use host::HostKind;
pub use platform::Platform;
pub use window::{CandidateInfo, WindowInfo, WindowPreview, allow_focus, candidate_info, focus_application};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("process {0} is not a recognized host")]
    NotAHost(u32),
    #[error(transparent)]
    Platform(#[from] anyhow::Error),
}

//! Language-neutral messages and length-prefixed transport framing.
pub mod failure;
pub mod framing;
pub use failure::{FailureCode, format_lost_reason};
pub mod generated;
pub mod timing;
pub use framing::{
    EnvelopeCodec, MAX_FRAME_BYTES, PROTOCOL_VERSION, envelope, first_message, first_message_limited, framed,
    framed_with_limit, read_envelope,
};
pub const DEFAULT_WORKFLOW_ID: &str = "default";
pub const DEFAULT_WORKFLOW_NAME: &str = "Quick Run";

pub use generated::*;

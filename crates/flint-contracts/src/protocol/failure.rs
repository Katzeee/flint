//! Built-in failure codes and their default descriptions. The wire code stays open to host extensions.
use super::{Failure, SessionState};
use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr, strum::EnumString)]
#[strum(serialize_all = "snake_case")]
pub enum FailureCode {
    InternalError,
    UnknownRequest,
    InvalidArguments,
    WorkflowNotFound,
    WorkflowUnreadable,
    ExecutionNotFound,
    InstanceOffline,
    InstanceBusy,
    BackendBusy,
    BackendStopping,
    BackendLocked,
    BackendUnavailable,
    ConnectionFailed,
    ConnectionRefused,
    ConnectionTimeout,
    TlsIdentityMismatch,
    TlsHandshakeFailed,
    AddressPolicyBlocked,
    RegistrationRejected,
    ExecutionDisconnected,
    ExecutionInterrupted,
    HostSessionLost,
    ResultPersistenceFailed,
    PreparationFailed,
    ExecutionFailed,
    BridgeStopped,
    SchedulingRejected,
    CommandFailed,
    Interrupted,
    AttachFailed,
    AttachTimeout,
    NodeNotFound,
    InviteInvalid,
    InviteExpired,
    IncompatiblePeer,
    PeerPaused,
    PeerOffline,
    PeerClosed,
    PeerCredentialInvalid,
    PeerCapabilityDenied,
    RemoteSessionConflict,
}

impl FailureCode {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// Lower rank means higher diagnostic signal when summarizing multi-address dial failures.
    pub fn dial_signal_rank(self) -> u8 {
        match self {
            Self::InviteInvalid | Self::InviteExpired | Self::IncompatiblePeer => 0,
            Self::TlsIdentityMismatch => 1,
            Self::TlsHandshakeFailed => 2,
            Self::ConnectionRefused => 3,
            Self::ConnectionTimeout => 4,
            Self::AddressPolicyBlocked => 5,
            Self::ConnectionFailed => 6,
            _ => 7,
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::InternalError => "internal operation failed",
            Self::UnknownRequest => "not a supported request",
            Self::InvalidArguments => "invalid arguments",
            Self::WorkflowNotFound => "workflow not found",
            Self::WorkflowUnreadable => "workflow record cannot be read",
            Self::ExecutionNotFound => "execution not found",
            Self::InstanceOffline => "host is offline",
            Self::InstanceBusy => "instance is busy",
            Self::BackendBusy => "executions are still active",
            Self::BackendStopping => "backend is stopping",
            Self::BackendLocked => "another backend owns this runtime",
            Self::BackendUnavailable => "the backend is not running or did not respond",
            Self::ConnectionFailed => "connection failed",
            Self::ConnectionRefused => "connection refused; remote Flint is not listening on this port",
            Self::ConnectionTimeout => "connection timed out; route unreachable or blocked by firewall",
            Self::TlsIdentityMismatch => "TLS identity mismatch; server fingerprint does not match invite",
            Self::TlsHandshakeFailed => "TLS handshake failed",
            Self::AddressPolicyBlocked => "address is outside allowed private or Tailscale network ranges",
            Self::RegistrationRejected => "the backend rejected the Bridge registration",
            Self::ExecutionDisconnected => "host disconnected; execution outcome is unknown",
            Self::ExecutionInterrupted => "backend interrupted; host execution outcome is unknown",
            Self::HostSessionLost => "host execution session was lost",
            Self::ResultPersistenceFailed => "could not persist the execution result",
            Self::PreparationFailed => "host preparation failed",
            Self::ExecutionFailed => "host execution failed",
            Self::BridgeStopped => "Bridge stopped before host execution",
            Self::SchedulingRejected => "host rejected execution scheduling",
            Self::CommandFailed => "command failed",
            Self::Interrupted => "stopped waiting; submitted host code may still be running",
            Self::AttachFailed => "could not attach the Bridge",
            Self::AttachTimeout => "the injected Bridge did not register before the timeout",
            Self::NodeNotFound => "node not found",
            Self::InviteInvalid => "remote invite is invalid or already consumed",
            Self::InviteExpired => "remote invite has expired",
            Self::IncompatiblePeer => "remote peer protocol or capabilities are incompatible",
            Self::PeerPaused => "remote peer has paused assistance",
            Self::PeerOffline => "remote peer is currently offline",
            Self::PeerClosed => "remote assistance session has ended",
            Self::PeerCredentialInvalid => "remote peer credential is invalid or revoked",
            Self::PeerCapabilityDenied => "remote peer did not authorize this capability",
            Self::RemoteSessionConflict => "an inbound remote assistance session is already active",
        }
    }
}

impl Failure {
    pub fn new(code: FailureCode) -> Self {
        Self::with_message(code, code.description())
    }

    pub fn with_message(code: FailureCode, message: impl Into<String>) -> Self {
        Self {
            code: code.as_str().into(),
            message: message.into(),
        }
    }

    /// Describes the failure by the error and each of its causes.
    pub fn caused_by(code: FailureCode, error: &(dyn Error + 'static)) -> Self {
        let mut message = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Self::with_message(code, message)
    }

    pub fn is(&self, code: FailureCode) -> bool {
        self.code == code.as_str()
    }

    pub fn known_code(&self) -> Option<FailureCode> {
        self.code.parse().ok()
    }
}

impl From<FailureCode> for Failure {
    fn from(code: FailureCode) -> Self {
        Self::new(code)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl Error for Failure {}

/// Formats a `Lost` session's reason without duplicating the default `host_session_lost` code.
pub fn format_lost_reason(reason: Option<&Failure>) -> String {
    match reason {
        Some(reason) if !reason.message.is_empty() => {
            if reason.code.is_empty() || reason.code == FailureCode::HostSessionLost.as_str() {
                reason.message.clone()
            } else {
                format!("{} ({})", reason.message, reason.code)
            }
        }
        Some(reason) if !reason.code.is_empty() => reason.code.clone(),
        _ => FailureCode::HostSessionLost.description().to_owned(),
    }
}

impl SessionState {
    /// Checks whether a new execution can be admitted in this session state.
    pub fn check_execution_admissible(self, reason: Option<&Failure>) -> Result<(), Failure> {
        match self {
            Self::Ready => Ok(()),
            Self::Busy => Err(Failure::new(FailureCode::InstanceBusy)),
            Self::Starting => Err(Failure::with_message(
                FailureCode::InstanceOffline,
                "execution session is starting",
            )),
            Self::Closed => Err(Failure::with_message(
                FailureCode::InstanceOffline,
                "execution session is closed",
            )),
            Self::Lost => Err(Failure::with_message(
                FailureCode::HostSessionLost,
                format_lost_reason(reason),
            )),
        }
    }
}

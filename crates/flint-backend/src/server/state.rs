use crate::server::{StateNotifier, executions::ExecutionSink};
use flint_contracts::protocol::{Envelope, Failure, RegisterInstance, SessionState, SessionStateUpdate, StateTopic};
use std::{collections::HashMap, sync::Arc, time::Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) struct Session {
    pub(super) registration: RegisterInstance,
    pub(super) cancel: CancellationToken,
    pub(super) sender: Option<mpsc::Sender<Envelope>>,
    pub(super) heartbeat: Instant,
    pub(super) session_state: SessionState,
    pub(super) session_reason: Option<Failure>,
}

impl Session {
    pub(super) fn execution_ready(&self) -> bool {
        self.sender.is_some() && matches!(self.session_state, SessionState::Ready | SessionState::Busy)
    }
}

pub(super) struct Job {
    pub(super) session_id: String,
    pub(super) sink: ExecutionSink,
}

pub(super) struct State {
    pub(super) sessions: HashMap<String, Session>,
    pub(super) jobs: HashMap<String, Job>,
    pub(super) stopping: bool,
    events: Arc<StateNotifier>,
}

impl State {
    pub(super) fn new(events: Arc<StateNotifier>) -> Self {
        Self {
            sessions: HashMap::new(),
            jobs: HashMap::new(),
            stopping: false,
            events,
        }
    }

    pub(super) fn session_for_instance(&self, instance_id: &str) -> Option<(&String, &Session)> {
        self.sessions
            .iter()
            .find(|(_, session)| session.registration.instance_id == instance_id)
    }

    /// Retire the previous session and its jobs before publishing its replacement.
    pub(super) fn register(&mut self, registration: RegisterInstance) -> (String, CancellationToken, Vec<Job>) {
        let previous = self
            .session_for_instance(&registration.instance_id)
            .map(|(id, _)| id.clone());
        let jobs = previous.map(|id| self.remove_session(&id)).unwrap_or_default();
        let session_id = Uuid::new_v4().simple().to_string();
        let cancel = CancellationToken::new();
        let session_state = SessionState::try_from(registration.session_state).unwrap_or(SessionState::Starting);
        let session_reason = registration.session_reason.clone();
        self.sessions.insert(
            session_id.clone(),
            Session {
                registration,
                cancel: cancel.clone(),
                sender: None,
                heartbeat: Instant::now(),
                session_state,
                session_reason,
            },
        );
        self.events.notify(&[StateTopic::Apps]);
        (session_id, cancel, jobs)
    }

    pub(super) fn update_session_state(
        &mut self,
        session_id: &str,
        update: SessionStateUpdate,
    ) -> (SessionState, Option<Failure>, Vec<Job>) {
        let next_state = SessionState::try_from(update.state).unwrap_or(SessionState::Starting);
        let Some(session) = self.sessions.get_mut(session_id) else {
            return (next_state, None, Vec::new());
        };
        session.session_state = next_state;
        session.session_reason = update.reason.clone();
        if let Some(runtime_version) = update.runtime_version.filter(|v| !v.trim().is_empty()) {
            session.registration.runtime_version = runtime_version;
        }
        let orphaned_jobs = if matches!(next_state, SessionState::Lost | SessionState::Closed) {
            let requests: Vec<_> = self
                .jobs
                .iter()
                .filter(|(_, job)| job.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect();
            requests.into_iter().filter_map(|id| self.jobs.remove(&id)).collect()
        } else {
            Vec::new()
        };
        self.events.notify(&[StateTopic::Apps]);
        (next_state, update.reason, orphaned_jobs)
    }

    pub(super) fn remove_session(&mut self, session_id: &str) -> Vec<Job> {
        let Some(session) = self.sessions.remove(session_id) else {
            return Vec::new();
        };
        session.cancel.cancel();
        let requests: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.session_id == session_id)
            .map(|(id, _)| id.clone())
            .collect();
        self.events.notify(&[StateTopic::Apps]);
        requests.into_iter().filter_map(|id| self.jobs.remove(&id)).collect()
    }
}

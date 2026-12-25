//! Coordinates execution through the host execution binding, never calling it
//! from the network thread.
use crate::{
    execution::{ExecutionFailure, Stage},
    execution_binding::{ExecutionBinding, OwnedExecutionBinding},
    state::BridgeState,
};
use std::{
    collections::BTreeMap,
    ffi::CString,
    ptr,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
};

pub(crate) struct ExecutionCoordinator {
    execution_binding: Mutex<Option<Arc<OwnedExecutionBinding>>>,
    state: Arc<Mutex<BridgeState>>,
    schedule: Mutex<Option<mpsc::Sender<u64>>>,
}

/// One use of an execution owed by the host.
pub(crate) struct Step {
    execution_coordinator: Arc<ExecutionCoordinator>,
    execution_id: u64,
}

/// Shared registry for steps issued by this library.
/// Destroying a core removes its entries, so stale step numbers resolve to nothing.
static STEPS: Mutex<Steps> = Mutex::new(Steps {
    next: 1,
    issued: BTreeMap::new(),
});

struct Steps {
    next: usize,
    issued: BTreeMap<usize, Step>,
}

impl Steps {
    fn issue(&mut self, step: Step) -> usize {
        let number = self.next;
        self.next = self.next.checked_add(1).expect("step numbers exhausted");
        self.issued.insert(number, step);
        number
    }
}

enum Action {
    Prepare(CString),
    Run(usize),
    Cancel,
}

impl ExecutionCoordinator {
    /// Returns the execution coordinator and the sender the network runtime uses to schedule
    /// admitted executions. The dispatcher thread ends after both senders close.
    pub(crate) fn start(
        execution_binding: OwnedExecutionBinding,
        state: Arc<Mutex<BridgeState>>,
    ) -> std::io::Result<(Arc<Self>, mpsc::Sender<u64>, JoinHandle<()>)> {
        let (schedule, scheduled) = mpsc::channel();
        let execution_coordinator = Arc::new(Self {
            execution_binding: Mutex::new(Some(Arc::new(execution_binding))),
            state,
            schedule: Mutex::new(Some(schedule.clone())),
        });
        let dispatch_execution_coordinator = execution_coordinator.clone();
        let thread = thread::Builder::new()
            .name("flint-execution-dispatch".into())
            .spawn(move || {
                for execution_id in scheduled {
                    dispatch_execution_coordinator.post(execution_id);
                }
            })
            .inspect_err(|_| {
                execution_coordinator.revoke();
            })?;
        Ok((execution_coordinator, schedule, thread))
    }

    fn call<R>(&self, call: impl FnOnce(&ExecutionBinding) -> R) -> Option<R> {
        let execution_binding = self.execution_binding.lock().unwrap().as_ref()?.clone();
        Some(call(&execution_binding.0))
    }

    /// Rejects new calls; release follows the last call already admitted.
    pub(crate) fn revoke(&self) {
        self.schedule.lock().unwrap().take();
        let execution_binding = self.execution_binding.lock().unwrap().take();
        // Release may call back into the core, so drop outside the lock.
        drop(execution_binding);
    }

    /// Ends every step the host still holds, including those it lost, so later use has no effect.
    pub(crate) fn forget_steps(&self) {
        STEPS
            .lock()
            .unwrap()
            .issued
            .retain(|_, step| !ptr::eq(Arc::as_ptr(&step.execution_coordinator), self));
    }

    pub(crate) fn apply_transition(&self, effect: crate::state::TransitionEffect) {
        if effect.invalidate_steps {
            self.forget_steps();
        }
        if let Some(result_id) = effect.discard_result_id {
            self.call(|execution_binding| unsafe { (execution_binding.discard)(execution_binding.context, result_id) });
        }
    }

    fn schedule(&self, execution_id: u64) {
        if let Some(schedule) = self.schedule.lock().unwrap().as_ref() {
            let _ = schedule.send(execution_id);
        }
    }

    fn issue(self: &Arc<Self>, execution_id: u64) -> usize {
        STEPS.lock().unwrap().issue(Step {
            execution_coordinator: self.clone(),
            execution_id,
        })
    }

    fn post(self: &Arc<Self>, execution_id: u64) {
        let step = self.issue(execution_id);
        let posted =
            self.call(|execution_binding| unsafe { (execution_binding.post)(execution_binding.context, step) });
        if posted != Some(true) {
            Step::take(step);
            self.cancel(
                execution_id,
                if posted.is_none() {
                    ExecutionFailure::Stopped
                } else {
                    ExecutionFailure::SchedulingRejected
                },
            );
        }
    }

    /// Ends an execution whose code has not started and discards its prepared result.
    fn cancel(&self, execution_id: u64, error: ExecutionFailure) {
        let discard = {
            let mut state = self.state.lock().unwrap();
            let discard = match state.execution_mut(execution_id).map(|execution| execution.stage) {
                Some(Stage::Scheduled) => None,
                Some(Stage::Prepared { result_id }) => Some(result_id),
                _ => return,
            };
            state.finish_execution(execution_id, Err(error));
            discard
        };
        if let Some(result_id) = discard {
            self.call(|execution_binding| unsafe { (execution_binding.discard)(execution_binding.context, result_id) });
        }
    }

    pub(crate) fn cancel_unstarted(&self) {
        let active = self
            .state
            .lock()
            .unwrap()
            .execution
            .as_ref()
            .map(|execution| execution.id);
        if let Some(execution_id) = active {
            self.cancel(execution_id, ExecutionFailure::Stopped);
        }
    }

    fn advance(self: &Arc<Self>, execution_id: u64) {
        loop {
            let action = {
                let mut state = self.state.lock().unwrap();
                let stopped = state.stopped();
                let Some(execution) = state.execution_mut(execution_id) else {
                    return;
                };
                let stage = execution.stage;
                match stage {
                    Stage::Scheduled | Stage::Prepared { .. } if stopped => Action::Cancel,
                    Stage::Scheduled => {
                        execution.stage = Stage::Preparing;
                        Action::Prepare(
                            CString::new(serde_json::to_string(&execution.request).unwrap()).expect("JSON escapes NUL"),
                        )
                    }
                    Stage::Prepared { result_id } => {
                        execution.stage = Stage::Running;
                        Action::Run(result_id)
                    }
                    _ => return,
                }
            };
            match action {
                Action::Cancel => return self.cancel(execution_id, ExecutionFailure::Stopped),
                Action::Prepare(request) => {
                    let step = self.issue(execution_id);
                    let called = self.call(|execution_binding| unsafe {
                        (execution_binding.prepare)(execution_binding.context, request.as_ptr(), step)
                    });
                    if called.is_none() {
                        Step::take(step);
                        self.state
                            .lock()
                            .unwrap()
                            .finish_execution(execution_id, Err(ExecutionFailure::Stopped));
                        return;
                    }
                    let mut state = self.state.lock().unwrap();
                    match state.execution_mut(execution_id) {
                        Some(execution) if matches!(execution.stage, Stage::Prepared { .. }) => {}
                        Some(execution) => {
                            if execution.stage == Stage::Preparing {
                                execution.stage = Stage::Awaiting;
                            }
                            return;
                        }
                        None => return,
                    }
                }
                Action::Run(result_id) => {
                    let step = self.issue(execution_id);
                    let called = self.call(|execution_binding| unsafe {
                        (execution_binding.run)(execution_binding.context, result_id, step)
                    });
                    if called.is_none() {
                        Step::take(step);
                        self.state
                            .lock()
                            .unwrap()
                            .finish_execution(execution_id, Err(ExecutionFailure::Stopped));
                    }
                    return;
                }
            }
        }
    }

    fn complete(&self, execution_id: u64, outcome: Result<usize, ExecutionFailure>) {
        let (stopped, resume) = {
            let mut state = self.state.lock().unwrap();
            let stopped = state.stopped();
            let Some(execution) = state.execution_mut(execution_id) else {
                return;
            };
            match (execution.stage, outcome) {
                (stage @ (Stage::Preparing | Stage::Awaiting), Ok(result_id)) => {
                    execution.stage = Stage::Prepared { result_id };
                    (stopped, stage == Stage::Awaiting)
                }
                (_, outcome) => {
                    state.finish_execution(execution_id, outcome.map(|_| ()));
                    return;
                }
            }
        };
        if stopped {
            self.cancel(execution_id, ExecutionFailure::Stopped);
        } else if resume {
            self.schedule(execution_id);
        }
    }
}

impl Step {
    fn take(step: usize) -> Option<Self> {
        STEPS.lock().unwrap().issued.remove(&step)
    }

    pub(crate) fn run(step: usize) {
        if let Some(step) = Self::take(step) {
            step.execution_coordinator.advance(step.execution_id);
        }
    }

    pub(crate) fn output(step: usize, stdout: &str, stderr: &str) -> bool {
        let Some((execution_coordinator, execution_id)) = STEPS
            .lock()
            .unwrap()
            .issued
            .get(&step)
            .map(|step| (step.execution_coordinator.clone(), step.execution_id))
        else {
            return false;
        };
        let mut state = execution_coordinator.state.lock().unwrap();
        state.buffer_output(execution_id, stdout, stderr)
    }

    pub(crate) fn succeed(step: usize, result_id: usize) {
        if let Some(step) = Self::take(step) {
            step.execution_coordinator.complete(step.execution_id, Ok(result_id));
        }
    }

    pub(crate) fn fail(step: usize, code: Option<String>, message: Option<String>, traceback: Option<String>) {
        if let Some(step) = Self::take(step) {
            step.execution_coordinator.complete(
                step.execution_id,
                Err(ExecutionFailure::Host {
                    code,
                    message,
                    traceback,
                }),
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

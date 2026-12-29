use crate::server::StateNotifier;
use anyhow::Context;
use chrono::Utc;
use flint_contracts::protocol::{
    DEFAULT_WORKFLOW_ID, DEFAULT_WORKFLOW_NAME, Execution, ExecutionStatus, Failure, FailureCode, StateTopic, Workflow,
    WorkflowSummary,
};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("invalid workflow id {0:?}")]
    InvalidWorkflowId(String),
    #[error("workflow {0} does not exist")]
    WorkflowNotFound(String),
    #[error("execution {execution_id} does not exist in workflow {workflow_id}")]
    ExecutionNotFound { workflow_id: String, execution_id: String },
    #[error("cannot read workflow {}", .path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: anyhow::Error,
    },
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        let code = match error {
            StoreError::InvalidWorkflowId(_) => FailureCode::InvalidArguments,
            StoreError::WorkflowNotFound(_) => FailureCode::WorkflowNotFound,
            StoreError::ExecutionNotFound { .. } => FailureCode::ExecutionNotFound,
            StoreError::Unreadable { .. } => FailureCode::WorkflowUnreadable,
            StoreError::Storage(_) => FailureCode::InternalError,
        };
        Failure::caused_by(code, &error)
    }
}

type Result<T> = std::result::Result<T, StoreError>;

pub fn now() -> String {
    Utc::now().to_rfc3339()
}

fn decode(path: &Path, bytes: io::Result<Vec<u8>>) -> Result<Workflow> {
    let decode = || -> anyhow::Result<Workflow> {
        let workflow: Workflow = serde_json::from_slice(&bytes?)?;
        anyhow::ensure!(
            workflow
                .execs
                .iter()
                .filter_map(|entry| entry.error.as_ref())
                .all(|failure| !failure.code.trim().is_empty()),
            "a recorded failure has no code"
        );
        Ok(workflow)
    };
    decode().map_err(|source| StoreError::Unreadable {
        path: path.into(),
        source,
    })
}

fn is_record(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()) == Some("json")
}

pub struct Store {
    root: PathBuf,
    gate: Mutex<()>,
    events: Option<Arc<StateNotifier>>,
}
impl Store {
    /// Marks executions interrupted by the previous backend. Unreadable records stay
    /// untouched and fail only the operations that need them.
    pub fn open(root: PathBuf) -> Result<Self> {
        Self::open_internal(root, None)
    }

    pub(crate) fn open_with_notifier(root: PathBuf, events: Arc<StateNotifier>) -> Result<Self> {
        Self::open_internal(root, Some(events))
    }

    fn open_internal(root: PathBuf, events: Option<Arc<StateNotifier>>) -> Result<Self> {
        fs::create_dir_all(&root).with_context(|| format!("cannot create workflow directory {}", root.display()))?;
        let store = Self {
            root,
            gate: Mutex::new(()),
            events,
        };
        for path in store.records()? {
            let mut workflow = match decode(&path, fs::read(&path)) {
                Ok(workflow) => workflow,
                Err(error) => {
                    eprintln!("{:#}", anyhow::Error::from(error));
                    continue;
                }
            };
            let mut changed = false;
            for entry in &mut workflow.execs {
                if entry.status() == ExecutionStatus::Running {
                    entry.set_status(ExecutionStatus::Failed);
                    entry.error = Some(Failure::new(FailureCode::ExecutionInterrupted));
                    entry.finished_at = Some(now());
                    entry.updated_at = entry.finished_at.clone();
                    changed = true;
                }
            }
            if changed {
                store.write(&path, &workflow)?;
            }
        }
        Ok(store)
    }
    fn records(&self) -> Result<Vec<PathBuf>> {
        let list = || -> io::Result<Vec<PathBuf>> {
            fs::read_dir(&self.root)?
                .map(|item| Ok(item?.path()))
                .filter(|path| path.as_ref().map_or(true, |path| is_record(path)))
                .collect()
        };
        Ok(list().with_context(|| format!("cannot list workflows in {}", self.root.display()))?)
    }
    fn path(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty() || id.len() > 180 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
            return Err(StoreError::InvalidWorkflowId(id.into()));
        }
        Ok(self.root.join(format!("{id}.json")))
    }
    fn write(&self, path: &Path, workflow: &Workflow) -> Result<()> {
        let write = || -> anyhow::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
            file.write_all(&serde_json::to_vec_pretty(workflow)?)?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            Ok(())
        };
        write().with_context(|| format!("cannot write workflow {}", path.display()))?;
        if let Some(events) = &self.events {
            events.notify(&[StateTopic::Workflows]);
        }
        Ok(())
    }
    pub fn load(&self, id: &str) -> Result<Workflow> {
        let path = self.path(id)?;
        match fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(StoreError::WorkflowNotFound(id.into())),
            bytes => decode(&path, bytes),
        }
    }
    /// Lists readable workflows; an unreadable record is reported when it is opened.
    pub fn list(&self) -> Result<Vec<WorkflowSummary>> {
        let _guard = self.gate.lock().unwrap();
        let mut summaries = Vec::new();
        for path in self.records()? {
            let Ok(workflow) = decode(&path, fs::read(&path)) else {
                continue;
            };
            let updated_at = workflow
                .execs
                .iter()
                .flat_map(|entry| {
                    [
                        Some(entry.started_at.as_str()),
                        entry.updated_at.as_deref(),
                        entry.finished_at.as_deref(),
                    ]
                })
                .flatten()
                .chain(std::iter::once(workflow.created_at.as_str()))
                .max()
                .unwrap()
                .to_owned();
            let mut instance_ids = Vec::new();
            for execution in &workflow.execs {
                if !instance_ids.contains(&execution.instance_id) {
                    instance_ids.push(execution.instance_id.clone());
                }
            }
            let count = |status| workflow.execs.iter().filter(|e| e.status() == status).count() as u64;
            summaries.push(WorkflowSummary {
                running_count: count(ExecutionStatus::Running),
                failed_count: count(ExecutionStatus::Failed),
                workflow_id: workflow.workflow_id,
                name: workflow.name,
                description: workflow.description,
                updated_at,
                execution_count: workflow.execs.len() as u64,
                instance_ids,
            });
        }
        summaries.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.workflow_id.cmp(&b.workflow_id))
        });
        Ok(summaries)
    }
    pub fn create(&self, name: String, description: String) -> Result<String> {
        let _guard = self.gate.lock().unwrap();
        let id = Uuid::new_v4().simple().to_string();
        self.write(
            &self.path(&id)?,
            &Workflow {
                workflow_id: id.clone(),
                name,
                description,
                created_at: now(),
                execs: vec![],
            },
        )?;
        Ok(id)
    }
    /// Appends an execution to `workflow_id`, or lazily creates and appends to the built-in default
    /// workflow when `workflow_id` is empty. Returns `(resolved_workflow_id, execution_id)`.
    pub fn append(&self, workflow_id: &str, instance_id: &str, code: String, name: String) -> Result<(String, String)> {
        let _guard = self.gate.lock().unwrap();
        let (resolved_id, mut workflow) = if workflow_id.is_empty() {
            let workflow = match self.load(DEFAULT_WORKFLOW_ID) {
                Ok(existing) => existing,
                Err(StoreError::WorkflowNotFound(_)) => Workflow {
                    workflow_id: DEFAULT_WORKFLOW_ID.into(),
                    name: DEFAULT_WORKFLOW_NAME.into(),
                    description: String::new(),
                    created_at: now(),
                    execs: vec![],
                },
                Err(error) => return Err(error),
            };
            (DEFAULT_WORKFLOW_ID.to_string(), workflow)
        } else {
            (workflow_id.to_string(), self.load(workflow_id)?)
        };
        let execution_id = format!("{:04}", workflow.execs.len() + 1);
        workflow.execs.push(Execution {
            execution_id: execution_id.clone(),
            instance_id: instance_id.into(),
            name,
            code: Some(code),
            started_at: now(),
            ..Default::default()
        });
        self.write(&self.path(&resolved_id)?, &workflow)?;
        Ok((resolved_id, execution_id))
    }
    pub fn update<T>(
        &self,
        workflow_id: &str,
        execution_id: &str,
        change: impl FnOnce(&mut Execution) -> T,
    ) -> Result<T> {
        let _guard = self.gate.lock().unwrap();
        let mut workflow = self.load(workflow_id)?;
        let entry = workflow
            .execs
            .iter_mut()
            .find(|e| e.execution_id == execution_id)
            .ok_or_else(|| missing_execution(workflow_id, execution_id))?;
        let value = change(entry);
        entry.updated_at = Some(now());
        self.write(&self.path(workflow_id)?, &workflow)?;
        Ok(value)
    }
    pub fn execution(&self, workflow_id: &str, execution_id: &str) -> Result<Execution> {
        self.load(workflow_id)?
            .execs
            .into_iter()
            .find(|e| e.execution_id == execution_id)
            .ok_or_else(|| missing_execution(workflow_id, execution_id))
    }
}

fn missing_execution(workflow_id: &str, execution_id: &str) -> StoreError {
    StoreError::ExecutionNotFound {
        workflow_id: workflow_id.into(),
        execution_id: execution_id.into(),
    }
}

#[cfg(test)]
mod tests;

//! Host applications: registrations joined with the host candidates discovered on this machine by instance ID.
use super::{companion::CompanionProcess, *};
use flint_contracts::{
    host_settings::HostSettings,
    instance::{TargetProcess, id_for_process},
    remote::{LOCAL_NODE_ID, NodeTarget, parse_node_target},
};
use flint_hosts::{Attach, AttachLookupError, HostCandidate, HostError, HostRegistry, WindowPreview};
use std::path::PathBuf;

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Failure::caused_by(FailureCode::InternalError, &error))
}

fn host_failure(error: HostError) -> Failure {
    let code = match error {
        HostError::NotAHost(_) => FailureCode::InvalidArguments,
        HostError::Platform(_) => FailureCode::CommandFailed,
    };
    Failure::caused_by(code, &error)
}

impl BackendHandle {
    pub(crate) fn registered(&self) -> Vec<App> {
        let state = self.0.state.lock().unwrap();
        let mut apps: Vec<_> = state
            .sessions
            .values()
            .map(|session| {
                let registration = &session.registration;
                App {
                    instance_id: registration.instance_id.clone(),
                    host: registration.host.clone(),
                    pid: registration.pid,
                    registration: Some(Registration {
                        name: registration.name.clone(),
                        runtime_version: registration.runtime_version.clone(),
                        bridge_version: registration.bridge_version.clone(),
                        execution_ready: session.sender.is_some(),
                    }),
                    ..Default::default()
                }
            })
            .collect();
        apps.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        apps
    }
}

/// Processes whose instance ID cannot be derived have exited since discovery.
fn identify(candidates: Vec<HostCandidate>) -> Vec<(String, HostCandidate)> {
    candidates
        .into_iter()
        .filter_map(|candidate| Some((id_for_process(candidate.pid).ok()?, candidate)))
        .collect()
}

fn is_local(app: &App) -> bool {
    id_for_process(app.pid).is_ok_and(|id| id == app.instance_id)
}

pub(super) fn is_local_registration(registration: &RegisterInstance) -> bool {
    id_for_process(registration.pid).is_ok_and(|id| id == registration.instance_id)
}

fn discovered_as(candidate: HostCandidate) -> Candidate {
    Candidate {
        executable: candidate.executable,
        attachable: candidate.attachable,
    }
}

fn join(
    registered: Vec<App>,
    mut discovered: Vec<(String, HostCandidate)>,
    is_local: impl Fn(&App) -> bool,
) -> Vec<App> {
    let mut apps = Vec::with_capacity(registered.len() + discovered.len());
    for mut app in registered {
        let candidate = discovered
            .iter()
            .position(|(id, _)| *id == app.instance_id)
            .map(|index| discovered.swap_remove(index).1);
        app.local = candidate.is_some() || is_local(&app);
        app.candidate = candidate.map(discovered_as);
        apps.push(app);
    }
    apps.extend(discovered.into_iter().map(|(instance_id, candidate)| App {
        instance_id,
        host: candidate.host.clone(),
        pid: candidate.pid,
        local: true,
        registration: None,
        host_display_name: None,
        candidate: Some(discovered_as(candidate)),
        node_id: String::new(),
        node_name: String::new(),
    }));
    apps
}

fn populate_local_metadata(apps: &mut [App], node_name: &str, registry: &HostRegistry) {
    for app in apps {
        if app.local {
            app.node_id = LOCAL_NODE_ID.to_string();
            app.node_name = node_name.to_string();
        }
        app.host_display_name = registry.display_name(&app.host).map(str::to_owned);
    }
}

pub(super) async fn list_local_node(
    backend: &BackendHandle,
    host: Option<String>,
    include_direct_remote_bridges: bool,
) -> Result<Vec<App>, Failure> {
    let registered = backend.registered();
    let shell_app = backend.0.shell.app();
    let node_name = backend.0.shell.node_name().to_string();
    let registry = backend.0.hosts.clone();
    blocking(move || {
        let mut apps = join(registered, identify(flint_hosts::discover(&registry)), is_local);
        if !include_direct_remote_bridges {
            apps.retain(|app| app.local);
        }
        if let Some(shell) = shell_app {
            apps.insert(0, shell);
        }
        populate_local_metadata(&mut apps, &node_name, &registry);
        // A registration and its process can name different hosts; the joined app names one.
        apps.retain(|app| host.as_ref().is_none_or(|host| *host == app.host));
        apps
    })
    .await
}

pub(super) async fn list(
    backend: &BackendHandle,
    host: Option<String>,
    node_id: Option<String>,
) -> Result<Vec<App>, Failure> {
    match parse_node_target(node_id.as_deref()) {
        NodeTarget::Local => return list_local_node(backend, host, false).await,
        NodeTarget::Peer(target) => return peer::initiator::list_apps(backend, target, host).await,
        NodeTarget::Omitted => {}
    }

    let peer_ids = backend.0.peers.connected_peer_ids();
    let local_fut = list_local_node(backend, host.clone(), true);
    if peer_ids.is_empty() {
        return local_fut.await;
    }

    let mut peer_tasks = JoinSet::new();
    for peer_id in peer_ids {
        let backend_clone = backend.clone();
        let host_clone = host.clone();
        peer_tasks.spawn(async move { peer::initiator::list_apps(&backend_clone, &peer_id, host_clone).await });
    }
    let mut apps = local_fut.await?;
    while let Some(joined) = peer_tasks.join_next().await {
        if let Ok(Ok(remote_apps)) = joined {
            apps.extend(remote_apps);
        }
    }
    Ok(apps)
}

pub(super) async fn info(backend: &BackendHandle, request: GetAppInfoRequest) -> Result<GetAppInfoResponse, Failure> {
    if let NodeTarget::Peer(node_id) = parse_node_target(request.node_id.as_deref()) {
        return peer::initiator::app_info(backend, node_id, request.pid, request.preview).await;
    }
    info_local(backend, request.pid, request.preview).await
}

pub(super) async fn info_local(
    backend: &BackendHandle,
    pid: u32,
    preview: bool,
) -> Result<GetAppInfoResponse, Failure> {
    if pid == backend.0.shell.pid() {
        if let Some(mut shell) = backend.0.shell.app() {
            populate_local_metadata(
                std::slice::from_mut(&mut shell),
                backend.0.shell.node_name(),
                &backend.0.hosts,
            );
            return Ok(GetAppInfoResponse {
                app: Some(shell),
                window: None,
                preview: preview.then(|| {
                    get_app_info_response::Preview::UnavailableReason("Built-in system shell has no window".to_string())
                }),
            });
        }
    }
    let registry = backend.0.hosts.clone();
    let info = flint_hosts::candidate_info(registry.clone(), pid, preview)
        .await
        .map_err(host_failure)?;
    let registered = backend.registered();
    let node_name = backend.0.shell.node_name().to_string();
    let app = blocking(move || {
        let instance_id = id_for_process(info.candidate.pid).ok()?;
        let registered = registered
            .into_iter()
            .filter(|app| app.instance_id == instance_id)
            .collect();
        let mut joined = join(registered, vec![(instance_id, info.candidate)], is_local);
        populate_local_metadata(&mut joined, &node_name, &registry);
        joined.pop()
    })
    .await?
    .ok_or_else(|| Failure::with_message(FailureCode::InvalidArguments, format!("process {pid} has exited")))?;
    Ok(GetAppInfoResponse {
        app: Some(app),
        window: info.window.map(|window| WindowInfo {
            title: window.title,
            minimized: window.minimized,
        }),
        preview: info.preview.map(|preview| match preview {
            WindowPreview::Png(png) => get_app_info_response::Preview::Png(png),
            WindowPreview::Unavailable(reason) => get_app_info_response::Preview::UnavailableReason(reason),
        }),
    })
}

pub(super) async fn focus(backend: &BackendHandle, request: FocusAppRequest) -> Result<(), Failure> {
    if let NodeTarget::Peer(node_id) = parse_node_target(request.node_id.as_deref()) {
        return peer::initiator::focus_app(backend, node_id, request.pid).await;
    }
    focus_local(backend, request.pid).await
}

pub(super) async fn focus_local(backend: &BackendHandle, pid: u32) -> Result<(), Failure> {
    let registry = backend.0.hosts.clone();
    blocking(move || flint_hosts::focus_application(&registry, pid))
        .await?
        .map_err(host_failure)
}

/// An in-flight attach transaction awaiting registration confirmation on the backend.
enum PendingAttach {
    Inject { report_path: PathBuf, accepted: bool },
    Companion { process: Arc<Mutex<CompanionProcess>> },
}

async fn confirm_attach(
    backend: &BackendHandle,
    mut pending: PendingAttach,
    target: &TargetProcess,
    expected_name: &str,
    deadline: tokio::time::Instant,
) -> Result<App, Failure> {
    loop {
        let accepted = match &mut pending {
            PendingAttach::Inject { report_path, accepted } => {
                if !*accepted {
                    if let Some(result) = flint_hosts::attach_outcome(report_path) {
                        let _ = std::fs::remove_file(&*report_path);
                        match result {
                            Ok(()) => *accepted = true,
                            Err(reason) => return Err(Failure::with_message(FailureCode::AttachFailed, reason)),
                        }
                    }
                }
                *accepted
            }
            PendingAttach::Companion { process } => {
                let mut proc = process.lock().unwrap();
                if !proc.is_alive() {
                    let stderr = proc.stderr_summary();
                    drop(proc);
                    backend.0.companions.evict(&target.instance_id);
                    return Err(Failure::with_message(
                        FailureCode::AttachFailed,
                        format!("companion process exited before registering{stderr}"),
                    ));
                }
                true
            }
        };

        if accepted {
            // Confirming on `(instance_id, name)` relies on `name` being the only HostSettings
            // field that changes across attaches to one backend lifetime (endpoint is fixed per
            // backend process, and identical-settings re-attach is a no-op once accepted).
            if let Some(app) = backend.registered().into_iter().find(|app| {
                app.instance_id == target.instance_id
                    && app.registration.as_ref().is_some_and(|reg| reg.name == expected_name)
            }) {
                return Ok(app);
            }
        }

        if tokio::time::Instant::now() >= deadline {
            match &pending {
                PendingAttach::Inject { report_path, .. } => {
                    let _ = std::fs::remove_file(report_path);
                }
                PendingAttach::Companion { .. } => {
                    // Reclaim an unregistered Companion if startup/reconfiguration timed out.
                    if !backend
                        .registered()
                        .iter()
                        .any(|app| app.instance_id == target.instance_id)
                    {
                        backend.0.companions.evict(&target.instance_id);
                    }
                }
            }
            return Err(Failure::new(FailureCode::AttachTimeout));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Attaches a Bridge (via in-process injection or supervised Companion) and answers once connected.
pub(super) async fn attach(backend: &BackendHandle, request: AttachRequest) -> Result<App, Failure> {
    if let NodeTarget::Peer(node_id) = parse_node_target(request.node_id.as_deref()) {
        return peer::initiator::attach(backend, node_id, request.pid, request.host_kind, request.name).await;
    }
    attach_local(backend, request.pid, request.host_kind, request.name).await
}

pub(super) async fn attach_local(
    backend: &BackendHandle,
    pid: u32,
    host_kind: Option<String>,
    name: Option<String>,
) -> Result<App, Failure> {
    let registry = backend.0.hosts.clone();
    let registry_for_candidate = registry.clone();
    let candidate = blocking(move || flint_hosts::candidate(&registry_for_candidate, pid)).await?;

    let host_id = match (host_kind, &candidate) {
        (Some(kind), _) => kind,
        (None, Some(candidate)) => candidate.host.clone(),
        (None, None) => {
            return Err(Failure::with_message(
                FailureCode::InvalidArguments,
                format!("process {pid} is not a recognized host; specify its host kind"),
            ));
        }
    };
    let attach = registry.attachment(&host_id).map_err(|error| match error {
        AttachLookupError::UnknownHost(_) | AttachLookupError::Unsupported(_) => {
            Failure::caused_by(FailureCode::InvalidArguments, &error)
        }
        AttachLookupError::InvalidPlugin(err) => Failure::caused_by(FailureCode::AttachFailed, err.as_ref()),
    })?;

    let target = blocking(move || TargetProcess::resolve(pid))
        .await?
        .map_err(|error| Failure::caused_by(FailureCode::AttachFailed, error.as_ref()))?;

    // Serialize concurrent attaches targeting the same process lifetime.
    let instance_lock = backend.0.companions.lock_for(&target.instance_id);
    let _guard = instance_lock.lock().await;

    let expected_name = name.unwrap_or_else(|| host_id.clone());
    let bridge_endpoint = flint_contracts::config::bridge_target(backend.0.bound_bridge);
    let settings = HostSettings {
        address: bridge_endpoint.ip().to_string(),
        port: Some(bridge_endpoint.port()),
        name: expected_name.clone(),
        token: String::new(),
    };
    let request_id = Uuid::new_v4().simple().to_string();
    let state = backend.0.state_dir.clone();
    let deadline = tokio::time::Instant::now() + backend.0.timeout;

    let pending = match attach {
        Attach::Inject(inject) => {
            let report_path = blocking(move || inject.inject(pid, &request_id, &state, settings))
                .await?
                .map_err(|error| {
                    Failure::caused_by(
                        FailureCode::AttachFailed,
                        error.context("cannot inject the Bridge").as_ref(),
                    )
                })?;
            PendingAttach::Inject {
                report_path,
                accepted: false,
            }
        }
        Attach::Companion(companion) => {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let process = backend
                .0
                .companions
                .start_or_configure(companion, &target, &request_id, &state, settings, remaining)
                .await?;
            PendingAttach::Companion { process }
        }
    };

    let app = confirm_attach(backend, pending, &target, &expected_name, deadline).await?;
    let discovered = candidate
        .map(|candidate| (target.instance_id, candidate))
        .into_iter()
        .collect();
    let node_name = backend.0.shell.node_name().to_string();
    blocking(move || {
        let mut joined = join(vec![app], discovered, is_local);
        populate_local_metadata(&mut joined, &node_name, &registry);
        joined.remove(0)
    })
    .await
}

#[cfg(test)]
mod tests;

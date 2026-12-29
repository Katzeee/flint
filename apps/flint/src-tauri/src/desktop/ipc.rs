//! Desktop IPC commands and the registry used by both Tauri and binding generation.
use crate::application::{
    App, Application, ApplicationInfo, BackendStopped, CreateRemoteInviteResponse, DetachResponse, ExecuteRequest,
    ExecuteResponse, Execution, ExecutionView, Failure, GetAppInfoResponse, ListPeersResponse, NodeInfo,
    PeerSessionInfo, PendingInboundInvite, PingResponse, RemoteActivityEntry, Snapshot, StateTopic, Workflow,
    WorkflowSummary,
};
use std::sync::Arc;
use tauri_plugin_decoration::WebviewWindowExt;
use tokio::sync::Notify;

#[derive(Default)]
pub(super) struct WatcherNudge(Arc<Notify>);

impl WatcherNudge {
    pub(super) fn notify(&self) {
        self.0.notify_one();
    }

    #[cfg(feature = "desktop")]
    pub(super) fn handle(&self) -> Arc<Notify> {
        self.0.clone()
    }
}

#[derive(serde::Serialize, specta::Type)]
#[serde(rename_all = "snake_case")]
enum TitleBarMode {
    Custom,
    Native,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
pub(super) struct DesktopOpened;

#[derive(Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
pub(super) struct BackendStateChanged {
    pub(super) revision: u64,
    pub(super) running: bool,
    pub(super) topics: Vec<StateTopic>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event)]
pub(super) struct TrayActionError {
    pub(super) action: String,
    pub(super) message: String,
}

#[tauri::command]
#[specta::specta]
async fn app_info(
    state: tauri::State<'_, Application>,
    pid: u32,
    preview: bool,
    node_id: Option<String>,
) -> Result<GetAppInfoResponse, Failure> {
    state.app_info(pid, preview, node_id).await
}

#[tauri::command]
#[specta::specta]
async fn focus_app(state: tauri::State<'_, Application>, pid: u32, node_id: Option<String>) -> Result<(), Failure> {
    state.focus_app(pid, node_id).await
}

// A failed activation restores the native frame before it resolves, so either mode leaves a usable window.
#[tauri::command]
#[specta::specta]
async fn activate_title_bar(window: tauri::WebviewWindow) -> TitleBarMode {
    if let Err(error) = window.activate_decoration().await {
        eprintln!("custom title bar unavailable: {error}");
        return TitleBarMode::Native;
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = window.set_traffic_lights_inset(16.0, 12.0).await {
        eprintln!("custom title bar unavailable: {error}");
        let _ = window.restore_decoration().await;
        return TitleBarMode::Native;
    }
    TitleBarMode::Custom
}

#[tauri::command]
#[specta::specta]
async fn snapshot(state: tauri::State<'_, Application>) -> Result<Snapshot, Failure> {
    state.snapshot().await
}

#[tauri::command]
#[specta::specta]
async fn attach(
    state: tauri::State<'_, Application>,
    pid: u32,
    node_id: Option<String>,
    force: bool,
) -> Result<App, Failure> {
    state.attach(pid, None, None, node_id, force).await
}

#[tauri::command]
#[specta::specta]
async fn detach(
    state: tauri::State<'_, Application>,
    instance_id: String,
    node_id: Option<String>,
) -> Result<DetachResponse, Failure> {
    state.detach(instance_id, node_id).await
}

#[tauri::command]
#[specta::specta]
async fn workflows(state: tauri::State<'_, Application>) -> Result<Vec<WorkflowSummary>, Failure> {
    state.workflows().await
}

#[tauri::command]
#[specta::specta]
async fn workflow(state: tauri::State<'_, Application>, id: String) -> Result<Workflow, Failure> {
    state.workflow(id).await
}

#[tauri::command]
#[specta::specta]
async fn execution(
    state: tauri::State<'_, Application>,
    workflow_id: String,
    execution_id: String,
    view: ExecutionView,
) -> Result<Execution, Failure> {
    state.execution(workflow_id, execution_id, view).await
}

#[tauri::command]
#[specta::specta]
async fn execute(
    state: tauri::State<'_, Application>,
    instance_id: String,
    code: String,
    node_id: Option<String>,
) -> Result<ExecuteResponse, Failure> {
    state
        .execute(ExecuteRequest {
            instance_id,
            code,
            workflow_id: String::new(),
            name: String::new(),
            filename: None,
            detach: true,
            timeout_ms: None,
            node_id,
        })
        .await
}

#[tauri::command]
#[specta::specta]
fn desktop_info(state: tauri::State<'_, Application>) -> ApplicationInfo {
    state.info()
}

#[tauri::command]
#[specta::specta]
async fn bridge_token(state: tauri::State<'_, Application>) -> Result<String, Failure> {
    state.bridge_token().await
}

#[tauri::command]
#[specta::specta]
async fn start_backend(
    state: tauri::State<'_, Application>,
    nudge: tauri::State<'_, WatcherNudge>,
) -> Result<PingResponse, Failure> {
    let ping = state.start_backend().await?;
    nudge.notify();
    Ok(ping)
}

#[tauri::command]
#[specta::specta]
async fn stop_backend(
    state: tauri::State<'_, Application>,
    nudge: tauri::State<'_, WatcherNudge>,
) -> Result<BackendStopped, Failure> {
    let stopped = state.stop_backend().await?;
    nudge.notify();
    Ok(stopped)
}

#[tauri::command]
#[specta::specta]
async fn nodes(state: tauri::State<'_, Application>) -> Result<Vec<NodeInfo>, Failure> {
    state.nodes().await
}

#[tauri::command]
#[specta::specta]
async fn list_peers(state: tauri::State<'_, Application>) -> Result<ListPeersResponse, Failure> {
    state.list_peers().await
}

#[tauri::command]
#[specta::specta]
async fn create_remote_invite(
    state: tauri::State<'_, Application>,
    name: String,
    ttl_ms: Option<u64>,
) -> Result<CreateRemoteInviteResponse, Failure> {
    state.create_remote_invite(name, ttl_ms).await
}

#[tauri::command]
#[specta::specta]
async fn revoke_peer(state: tauri::State<'_, Application>, peer_id: String) -> Result<PeerSessionInfo, Failure> {
    state.revoke_peer(peer_id).await
}

#[tauri::command]
#[specta::specta]
async fn inspect_remote_invite(
    state: tauri::State<'_, Application>,
    invite: String,
) -> Result<PendingInboundInvite, Failure> {
    state.inspect_remote_invite(invite).await
}

#[tauri::command]
#[specta::specta]
async fn cancel_pending_inbound(state: tauri::State<'_, Application>) -> Result<bool, Failure> {
    state.cancel_pending_inbound().await
}

#[tauri::command]
#[specta::specta]
async fn approve_pending_inbound(
    state: tauri::State<'_, Application>,
    peer_id: String,
    node_name: String,
) -> Result<PeerSessionInfo, Failure> {
    state.approve_pending_inbound(peer_id, node_name).await
}

#[tauri::command]
#[specta::specta]
async fn join_remote_session(
    state: tauri::State<'_, Application>,
    invite: String,
    node_name: String,
) -> Result<PeerSessionInfo, Failure> {
    state.join_remote_session(invite, node_name).await
}

#[tauri::command]
#[specta::specta]
async fn set_inbound_assist_paused(
    state: tauri::State<'_, Application>,
    paused: bool,
) -> Result<PeerSessionInfo, Failure> {
    state.set_inbound_assist_paused(paused).await
}

#[tauri::command]
#[specta::specta]
async fn leave_inbound_assist(state: tauri::State<'_, Application>) -> Result<PeerSessionInfo, Failure> {
    state.leave_inbound_assist().await
}

#[tauri::command]
#[specta::specta]
async fn inbound_activity(
    state: tauri::State<'_, Application>,
    limit: u32,
) -> Result<Vec<RemoteActivityEntry>, Failure> {
    state.inbound_activity(limit).await
}

/// The command and event catalog shared by the desktop and `cargo codegen`.
pub(super) fn bindings() -> tauri_specta::Builder<tauri::Wry> {
    tauri_specta::Builder::new()
        .commands(tauri_specta::collect_commands![
            activate_title_bar,
            snapshot,
            attach,
            detach,
            workflows,
            workflow,
            execution,
            execute,
            desktop_info,
            bridge_token,
            app_info,
            focus_app,
            start_backend,
            stop_backend,
            nodes,
            list_peers,
            create_remote_invite,
            revoke_peer,
            inspect_remote_invite,
            cancel_pending_inbound,
            approve_pending_inbound,
            join_remote_session,
            set_inbound_assist_paused,
            leave_inbound_assist,
            inbound_activity
        ])
        .events(tauri_specta::collect_events![
            DesktopOpened,
            BackendStateChanged,
            TrayActionError
        ])
        .error_handling(tauri_specta::ErrorHandlingMode::Throw)
        // Workflow counts cross JSON as numbers, matching their Serde representation.
        .dangerously_cast_bigints_to_number()
}

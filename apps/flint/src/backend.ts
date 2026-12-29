import {
  commands,
  events,
  type BackendStateChanged,
  type ExecutionView,
  type Failure,
  type Snapshot_Serialize,
  type TrayActionError,
} from "./generated/bindings.js";

export type {
  AddressAttempt_Serialize as AddressAttempt,
  App_Serialize as App,
  BackendStateChanged,
  CreateRemoteInviteResponse,
  DetachResponse,
  DialStage,
  ExecuteResponse_Serialize as ExecuteResponse,
  ExecutionStatus,
  ExecutionView,
  Failure,
  InspectRemoteInviteResponse_Serialize as InspectRemoteInviteResponse,
  ListPeersResponse_Serialize as PeersState,
  LocalReachability_Serialize as LocalReachability,
  NetworkAddress_Serialize as NetworkAddress,
  NetworkAddressKind,
  NodeInfo_Serialize as NodeInfo,
  PeerSessionInfo_Serialize as PeerSession,
  PeerState,
  PendingInboundInviteInfo_Serialize as PendingInboundInvite,
  PingResponse_Serialize as BackendStatus,
  RemoteActivityEntry,
  RemoteDiagnosticEvent_Serialize as RemoteDiagnosticEvent,
  SessionState,
  Snapshot_Serialize as Snapshot,
  StateTopic,
  TrayActionError,
  GetAppInfoResponse_Serialize as AppInfo,
  Execution_Serialize as Execution,
  Workflow_Serialize as Workflow,
  WorkflowSummary,
} from "./generated/bindings.js";

export class FailureError extends Error {
  readonly code: string;

  constructor({ code, message }: Failure) {
    super(message);
    this.name = "FailureError";
    this.code = code;
  }
}

function isFailure(value: unknown): value is Failure {
  return (
    typeof value === "object" &&
    value !== null &&
    "code" in value &&
    typeof value.code === "string" &&
    "message" in value &&
    typeof value.message === "string"
  );
}

// Generated commands preserve Tauri rejections; views receive diagnostic Errors.
async function withFailure<T>(result: Promise<T>): Promise<T> {
  try {
    return await result;
  } catch (error) {
    throw isFailure(error) ? new FailureError(error) : error;
  }
}

export function readWorkflows() {
  return withFailure(commands.workflows());
}

export function readWorkflow(id: string) {
  return withFailure(commands.workflow(id));
}

export function readExecution(workflowId: string, executionId: string, view: ExecutionView = "summary") {
  return withFailure(commands.execution(workflowId, executionId, view));
}

export function executeCode(instanceId: string, code: string, nodeId: string | null = null) {
  return withFailure(commands.execute(instanceId, code, nodeId));
}

export function readDesktopInfo() {
  return withFailure(commands.desktopInfo());
}

export function readBridgeToken() {
  return withFailure(commands.bridgeToken());
}

export function readAppInfo(pid: number, preview = false, nodeId: string | null = null) {
  return withFailure(commands.appInfo(pid, preview, nodeId));
}

export function focusApp(pid: number, nodeId: string | null = null) {
  return withFailure(commands.focusApp(pid, nodeId));
}

export function attachApp(pid: number, nodeId: string | null = null, force = false) {
  return withFailure(commands.attach(pid, nodeId, force));
}

export function detachApp(instanceId: string, nodeId: string | null = null) {
  return withFailure(commands.detach(instanceId, nodeId));
}

export function readNodes() {
  return withFailure(commands.nodes());
}

export function readPeers() {
  return withFailure(commands.listPeers());
}

export function createRemoteInvite(name = "", ttlMs: number | null = null) {
  return withFailure(commands.createRemoteInvite(name, ttlMs));
}

export function revokePeer(peerId: string) {
  return withFailure(commands.revokePeer(peerId));
}

export function inspectRemoteInvite(invite: string) {
  return withFailure(commands.inspectRemoteInvite(invite));
}

export function cancelPendingInbound() {
  return withFailure(commands.cancelPendingInbound());
}

export function joinRemoteSession(
  invite: string,
  nodeName = "",
  expectedPeerId: string | null = null,
  acceptedCapabilities: string[] = [],
) {
  return withFailure(commands.joinRemoteSession(invite, nodeName, expectedPeerId, acceptedCapabilities));
}

export function setInboundAssistPaused(paused: boolean) {
  return withFailure(commands.setInboundAssistPaused(paused));
}

export function leaveInboundAssist() {
  return withFailure(commands.leaveInboundAssist());
}

export function readInboundActivity(limit = 50) {
  return withFailure(commands.inboundActivity(limit));
}

// Launching flint while the desktop runs reopens this window instead of starting another desktop.
export function onDesktopOpened(handler: () => void): () => void {
  const unlisten = events.desktopOpened.listen(handler);
  return () => void unlisten.then((stop) => stop());
}

export function onBackendStateChanged(handler: (event: BackendStateChanged) => void): () => void {
  const unlisten = events.backendStateChanged.listen((event) => handler(event.payload));
  return () => void unlisten.then((stop) => stop());
}

export function onTrayActionError(handler: (event: TrayActionError) => void): () => void {
  const unlisten = events.trayActionError.listen((event) => handler(event.payload));
  return () => void unlisten.then((stop) => stop());
}

export function activateTitleBar() {
  return withFailure(commands.activateTitleBar());
}

let previousSnapshot: Snapshot_Serialize | undefined;

export async function readSnapshot(): Promise<Snapshot_Serialize> {
  const next = await withFailure(commands.snapshot());
  // Unchanged global status must not rerender every page on each heartbeat poll.
  if (previousSnapshot && JSON.stringify(previousSnapshot) === JSON.stringify(next)) return previousSnapshot;
  previousSnapshot = next;
  return next;
}

export function startBackend() {
  return withFailure(commands.startBackend());
}

export function stopBackend() {
  return withFailure(commands.stopBackend());
}

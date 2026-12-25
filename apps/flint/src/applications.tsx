import {
  Badge,
  Box,
  Button,
  Card,
  EmptyState,
  Flex,
  Grid,
  Heading,
  Icon,
  Image,
  List,
  Page,
  PageBar,
  Spinner,
  Status,
  Text,
  TextArea,
} from "@cairn/ui";
import { AppWindow, Play, RefreshCw, RotateCw, SquareArrowOutUpRight, Terminal, Unplug, Zap } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import {
  attachApp,
  detachApp,
  executeCode,
  focusApp,
  readExecution,
  readWorkflows,
  type App,
  type AppInfo,
  type Snapshot,
} from "./backend.js";
import { connectionOf, sessionLostReasonOf, type Connection } from "./connection-status.js";
import { ExecutionOutput, ExecutionStatusBadge } from "./execution.js";
import { appPath, executionPath, navigate, workflowPath, type Route } from "./navigation.js";
import { messageOf, useResource } from "./resource.js";
import { ErrorNotice, Loading, formatDuration } from "./shared.js";
import { loadWindowPreview } from "./window-preview.js";

function hostDisplayName(app: App): string {
  return app.host_display_name ?? app.host;
}
// eslint-disable-next-line cairn/no-raw-visual-values -- Preview tile minimum width is a Flint layout choice.
const cardColumns = "repeat(auto-fill, minmax(min(100%, 220px), 1fr))";

const connectionTone: Readonly<Record<Connection, "success" | "warning" | "danger" | "neutral">> = {
  ready: "success",
  connecting: "warning",
  session_lost: "danger",
  not_connected: "neutral",
};
const remotePreviewReason = "Running on another machine";

function remoteNodeIdOf(app: App | undefined): string | null {
  if (!app?.node_id || app.node_id === "local") return null;
  return app.node_id;
}

function supportsPreview(app: App | undefined): boolean {
  if (!app || app.host === "shell") return false;
  return app.local || Boolean(app.node_id);
}

function previewImage(info: AppInfo | null | undefined) {
  const png = info?.preview?.png;
  return png ? `data:image/png;base64,${png}` : undefined;
}

function useWindowPreview(app: App | undefined, revision = 0) {
  const nodeId = remoteNodeIdOf(app);
  return useResource(
    supportsPreview(app) ? `preview:${nodeId ?? "local"}:${app!.host}:${app!.pid}` : null,
    (signal) => loadWindowPreview(app!.pid, nodeId, signal),
    10000,
    revision,
  );
}

function ApplicationCard({
  app,
  revision,
  onAttached,
  onAttachError,
}: Readonly<{
  app: App;
  revision: number;
  onAttached: (app: App) => void;
  onAttachError: (message: string) => void;
}>) {
  const path = appPath(app.instance_id);
  const preview = useWindowPreview(app, revision);
  const [attaching, setAttaching] = useState(false);
  const hostName = hostDisplayName(app);
  const title = preview.data?.window?.title || app.registration?.name || hostName;
  const connection = connectionOf(app);
  const lostReason = sessionLostReasonOf(app);
  const isShell = app.host === "shell";
  const remoteNodeName = !app.local && app.node_id ? app.node_name || app.node_id : null;
  const attachable = (!app.registration || connection === "session_lost") && Boolean(app.candidate?.attachable);
  const nodeId = remoteNodeIdOf(app);
  const attach = async () => {
    onAttachError("");
    setAttaching(true);
    try {
      onAttached(await attachApp(app.pid, nodeId));
    } catch (error) {
      onAttachError(messageOf(error));
    } finally {
      setAttaching(false);
    }
  };
  return (
    <Card as="article" size="sm">
      <Card.Media>
        <Image
          src={previewImage(preview.data)}
          alt=""
          aspectRatio="16/9"
          fit="contain"
          fallback={
            <>
              <Icon glyph={isShell ? Terminal : AppWindow} size="lg" />
              <Text size="label" tone="muted">
                {isShell
                  ? app.registration?.runtime_version || "Built-in system shell"
                  : !supportsPreview(app)
                    ? remotePreviewReason
                    : preview.loading
                      ? "Loading preview"
                      : preview.data?.preview?.unavailable_reason || preview.error || "No preview"}
              </Text>
            </>
          }
        />
      </Card.Media>
      <Flex direction="column" gap="1" minWidth="0">
        <Heading as="h3" size="body" truncate title={title}>
          <Card.Link href={`#/${path}`}>{title}</Card.Link>
        </Heading>
        <Flex align="center" justify="between" gap="2" minWidth="0">
          <Status
            tone={connectionTone[connection]}
            title={
              connection === "session_lost"
                ? lostReason
                  ? `Session lost: ${lostReason}`
                  : "Session lost"
                : { ready: "Ready", connecting: "Connecting", not_connected: "Not connected" }[connection]
            }
          >
            {connection === "connecting"
              ? `Connecting · ${hostName}`
              : connection === "session_lost"
                ? `Session lost · ${hostName}`
                : `${hostName} · PID ${app.pid}`}
          </Status>
          {remoteNodeName ? (
            <Flex minWidth="0" maxWidth="45%">
              <Badge size="sm" title={remoteNodeName}>
                {remoteNodeName}
              </Badge>
            </Flex>
          ) : attachable ? (
            <Button size="sm" variant="secondary" loading={attaching} onClick={() => void attach()}>
              {connection === "session_lost" ? "Reconnect" : "Attach"}
            </Button>
          ) : null}
        </Flex>
      </Flex>
    </Card>
  );
}

function ApplicationGroup({
  title,
  count,
  loading,
  children,
}: Readonly<{
  title: string;
  count: number;
  loading: boolean;
  children: ReactNode;
}>) {
  return (
    <Flex as="section" direction="column" gap="3">
      <Flex align="center" gap="3">
        <Heading size="title-small">{title}</Heading>
        <Badge>{count}</Badge>
        {loading ? <Spinner size="sm" aria-label={`Updating ${title.toLowerCase()}`} /> : null}
      </Flex>
      <Grid columns={cardColumns} gap="3">
        {children}
      </Grid>
    </Flex>
  );
}

// One labelled fact in a record's summary, beside its preview.
function Fact({ label, children }: Readonly<{ label: string; children: ReactNode }>) {
  return (
    <Flex direction="column" gap="1" minWidth="0">
      <Text size="label" tone="muted">
        {label}
      </Text>
      <Text wrap="pretty">{children}</Text>
    </Flex>
  );
}

function QuickRun({
  app,
  onChange,
}: Readonly<{
  app: App;
  onChange: () => void;
}>) {
  const [code, setCode] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState("");
  const [lastRun, setLastRun] = useState<{ workflowId: string; executionId: string } | null>(null);
  const [runRevision, setRunRevision] = useState(0);
  const [polling, setPolling] = useState(false);
  const execution = useResource(
    lastRun ? `execution:${lastRun.workflowId}:${lastRun.executionId}` : null,
    () => readExecution(lastRun!.workflowId, lastRun!.executionId, "summary"),
    polling ? 400 : 0,
    runRevision,
  );
  const record = execution.data;
  const completed = Boolean(record && record.status !== "running");
  useEffect(() => {
    if (polling && completed) {
      setPolling(false);
      onChange();
    }
  }, [polling, completed, onChange]);
  const canRun = code.trim().length > 0 && !submitting;
  const run = async () => {
    if (!canRun) return;
    setSubmitError("");
    setSubmitting(true);
    try {
      const response = await executeCode(app.instance_id, code, app.node_id || null);
      setLastRun({ workflowId: response.workflow_id, executionId: response.execution_id });
      setPolling(true);
      setRunRevision((value) => value + 1);
      onChange();
    } catch (error) {
      setSubmitError(messageOf(error));
    } finally {
      setSubmitting(false);
    }
  };
  const duration = record ? formatDuration(record.started_at, record.finished_at) : null;
  return (
    <List.Section title="Quick Run">
      <List.Content>
        <Flex direction="column" gap="3" minWidth="0">
          <TextArea
            aria-label="Code"
            monospaced
            rows={4}
            value={code}
            placeholder={app.host === "shell" ? "Enter a command…" : "Enter code…"}
            onChange={(event) => setCode(event.target.value)}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
                event.preventDefault();
                void run();
              }
            }}
          />
          <Flex align="center" justify="between" gap="2" wrap="wrap">
            {lastRun ? (
              <Flex align="center" gap="2" wrap="wrap">
                <ExecutionStatusBadge status={record?.status ?? "running"} />
                {duration ? (
                  <Text size="caption" tone="muted">
                    {duration}
                  </Text>
                ) : null}
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => navigate(executionPath(lastRun.workflowId, lastRun.executionId))}
                >
                  Open record
                </Button>
              </Flex>
            ) : (
              <Box />
            )}
            <Button onClick={() => void run()} disabled={!canRun} loading={submitting}>
              <Icon glyph={Play} size="sm" />
              Run
            </Button>
          </Flex>
          <ErrorNotice error={submitError} />
          {lastRun ? <ErrorNotice error={execution.error} retry={execution.reload} /> : null}
          {record ? (
            <ExecutionOutput execution={record} />
          ) : lastRun && !execution.error ? (
            <Text tone="muted">Running…</Text>
          ) : null}
        </Flex>
      </List.Content>
    </List.Section>
  );
}

function ApplicationDetail({
  app,
  loading,
  onAttached,
  onRefresh,
}: Readonly<{
  app?: App;
  loading: boolean;
  onAttached: (app: App) => void;
  onRefresh: () => void;
}>) {
  const preview = useWindowPreview(app);
  const [actionError, setActionError] = useState("");
  const [busyAction, setBusyAction] = useState<"attach" | "force" | "detach" | null>(null);
  const registration = app?.registration;
  const connection = app ? connectionOf(app) : "not_connected";
  const lostReason = app ? sessionLostReasonOf(app) : null;
  const connected = Boolean(registration);
  const isShell = app?.host === "shell";
  const attachable = Boolean(app?.candidate?.attachable);
  const canDetach = connected && !isShell;
  const nodeId = remoteNodeIdOf(app);
  const focus = async () => {
    if (app === undefined) return;
    setActionError("");
    try {
      await focusApp(app.pid, nodeId);
    } catch (error) {
      setActionError(messageOf(error));
    }
  };
  const attach = async (force = false) => {
    if (app === undefined) return;
    setActionError("");
    setBusyAction(force ? "force" : "attach");
    try {
      onAttached(await attachApp(app.pid, nodeId, force));
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusyAction(null);
    }
  };
  const detach = async () => {
    if (app === undefined) return;
    setActionError("");
    setBusyAction("detach");
    try {
      await detachApp(app.instance_id, nodeId);
      onRefresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusyAction(null);
    }
  };
  const related = useResource(connected ? "workflows" : null, readWorkflows, 5000);
  const records = related.data?.filter((item) => app && item.instance_ids.includes(app.instance_id)) ?? [];
  const hostWindow = preview.data?.window;
  const application = app ? hostDisplayName(app) : "Application";
  const name = registration?.name || application;
  const executable = app?.candidate?.executable;
  const remoteNodeLabel = nodeId
    ? app?.node_name && app.node_name !== nodeId
      ? `${app.node_name} (${nodeId})`
      : app?.node_name || nodeId
    : null;
  const hasDetails = connected || Boolean(remoteNodeLabel) || Boolean(executable);
  return (
    <Page.Root>
      <PageBar.Root>
        <PageBar.Back label="Back to applications" onSelect={() => navigate("apps")} />
        <PageBar.Title>{app === undefined ? name : `${name} · PID ${app.pid}`}</PageBar.Title>
        {hostWindow?.title ? <PageBar.Subtitle>{hostWindow.title}</PageBar.Subtitle> : null}
        {supportsPreview(app) ? (
          <PageBar.Action
            icon={RefreshCw}
            label="Refresh preview"
            onSelect={preview.reload}
            disabled={preview.loading}
          />
        ) : null}
        {hostWindow ? (
          <PageBar.Action
            icon={SquareArrowOutUpRight}
            label="Switch to application"
            onSelect={() => void focus()}
            priority="primary"
          />
        ) : null}
      </PageBar.Root>
      <Page.Content>
        {loading && !app ? <Loading /> : null}
        {!loading && !app ? (
          <EmptyState>
            <EmptyState.Title>Application no longer available</EmptyState.Title>
          </EmptyState>
        ) : null}
        {app ? (
          <Flex direction="column" gap="6" minWidth="0">
            <Flex gap="5" wrap="wrap" align="start">
              {/* eslint-disable-next-line cairn/no-raw-visual-values -- Matches the application cards' preview width. */}
              <Box width="280px" maxWidth="100%" flexShrink="0">
                <Image
                  key={app.instance_id}
                  src={previewImage(preview.data)}
                  alt={`Window preview of ${hostWindow?.title || name}`}
                  aspectRatio="16/9"
                  fit="contain"
                  loading="eager"
                  fallback={
                    <>
                      <Icon glyph={app.host === "shell" ? Terminal : AppWindow} size="lg" />
                      <Text size="label" tone="muted">
                        {app.host === "shell"
                          ? registration?.runtime_version || "Built-in system shell"
                          : !supportsPreview(app)
                            ? remotePreviewReason
                            : preview.loading
                              ? "Loading preview"
                              : preview.data?.preview?.unavailable_reason || "No preview"}
                      </Text>
                    </>
                  }
                />
              </Box>
              {/* eslint-disable-next-line cairn/no-raw-visual-values -- Below this width the summary moves under the preview. */}
              <Flex direction="column" gap="4" flexGrow="1" flexBasis="320px" minWidth="0" pt="1">
                <Grid columns="2" gapX="6" gapY="4">
                  <Fact label="Bridge">
                    <Status tone={connectionTone[connection]}>
                      {connection === "session_lost"
                        ? lostReason
                          ? `Session lost — ${lostReason}`
                          : "Session lost"
                        : {
                            ready: "Ready to execute",
                            connecting: "Connecting",
                            not_connected: "Not connected",
                          }[connection]}
                    </Status>
                  </Fact>
                  <Fact label="Application">{application}</Fact>
                  {registration ? (
                    <>
                      <Fact label="Runtime">{registration.runtime_version || "—"}</Fact>
                      <Fact label="Bridge version">{registration.bridge_version}</Fact>
                    </>
                  ) : null}
                </Grid>
                {(!connected && attachable) || connection === "session_lost" || canDetach ? (
                  <Flex align="center" gap="2" wrap="wrap">
                    {(!connected || connection === "session_lost") && attachable ? (
                      <Button onClick={() => void attach(false)} disabled={busyAction !== null}>
                        {busyAction === "attach" ? <Spinner size="sm" /> : <Icon glyph={Zap} size="sm" />}
                        {busyAction === "attach"
                          ? "Attaching…"
                          : connection === "session_lost"
                            ? "Reconnect"
                            : "Attach Bridge"}
                      </Button>
                    ) : null}
                    {connected && attachable && !isShell ? (
                      <Button variant="secondary" onClick={() => void attach(true)} disabled={busyAction !== null}>
                        {busyAction === "force" ? <Spinner size="sm" /> : <Icon glyph={RotateCw} size="sm" />}
                        Force reconnect
                      </Button>
                    ) : null}
                    {canDetach ? (
                      <Button variant="secondary" onClick={() => void detach()} disabled={busyAction !== null}>
                        {busyAction === "detach" ? <Spinner size="sm" /> : <Icon glyph={Unplug} size="sm" />}
                        Detach
                      </Button>
                    ) : null}
                  </Flex>
                ) : !connected ? (
                  <Text as="p" size="label" tone="muted">
                    Load the Bridge inside {application}.
                  </Text>
                ) : null}
              </Flex>
            </Flex>
            <ErrorNotice error={preview.error} retry={preview.reload} />
            <ErrorNotice error={actionError} />

            {connection === "ready" ? <QuickRun app={app} onChange={related.reload} /> : null}

            {hasDetails ? (
              <List.Section title="Details">
                {connected ? <List.Item trailing={app.instance_id}>Instance ID</List.Item> : null}
                {remoteNodeLabel ? <List.Item trailing={remoteNodeLabel}>Node</List.Item> : null}
                {executable ? <List.Item description={executable}>Executable</List.Item> : null}
              </List.Section>
            ) : null}

            {connected && (records.length > 0 || related.error) ? (
              <Flex direction="column" gap="3" minWidth="0">
                {records.length > 0 ? (
                  <List.Section title="Workflows">
                    {records.map((record) => (
                      <List.Item
                        key={record.workflow_id}
                        href={`#/${workflowPath(record.workflow_id)}`}
                        description={record.description || undefined}
                      >
                        {record.name || "Untitled workflow"}
                      </List.Item>
                    ))}
                  </List.Section>
                ) : null}
                <ErrorNotice error={related.error} retry={related.reload} />
              </Flex>
            ) : null}
          </Flex>
        ) : null}
      </Page.Content>
    </Page.Root>
  );
}

export function Applications({
  route,
  snapshot,
  loading,
  refresh,
  onAttached,
}: Readonly<{
  route: Route;
  snapshot: Snapshot | null;
  loading: boolean;
  refresh: () => void;
  onAttached: (app: App) => void;
}>) {
  const [previewRevision, setPreviewRevision] = useState(0);
  const [attachError, setAttachError] = useState("");
  const apps = snapshot?.apps ?? [];
  const connected = apps.filter((app) => app.registration);
  const available = apps.filter((app) => !app.registration);
  const reload = () => {
    setPreviewRevision((value) => value + 1);
    refresh();
  };
  if (route.id) {
    return (
      <ApplicationDetail
        key={route.id}
        app={apps.find((app) => app.instance_id === route.id)}
        loading={loading}
        onAttached={onAttached}
        onRefresh={reload}
      />
    );
  }
  const firstLoad = snapshot === null;
  const pageEmpty = apps.length === 0;
  return (
    <Page.Root>
      <PageBar.Root>
        <PageBar.Title>Applications</PageBar.Title>
        <PageBar.Action icon={RefreshCw} label="Refresh applications" onSelect={reload} disabled={loading} />
      </PageBar.Root>
      <Page.Content>
        <ErrorNotice error={attachError} />
        {pageEmpty ? (
          <EmptyState role="status">
            <EmptyState.Illustration>
              {firstLoad ? <Spinner size="sm" /> : <Icon glyph={AppWindow} size="lg" />}
            </EmptyState.Illustration>
            <EmptyState.Title>{firstLoad ? "Looking for applications…" : "No applications running"}</EmptyState.Title>
          </EmptyState>
        ) : (
          <>
            {connected.length > 0 ? (
              <ApplicationGroup title="Connected" count={connected.length} loading={loading}>
                {connected.map((app) => (
                  <ApplicationCard
                    key={app.instance_id}
                    app={app}
                    revision={previewRevision}
                    onAttached={onAttached}
                    onAttachError={setAttachError}
                  />
                ))}
              </ApplicationGroup>
            ) : null}
            {available.length > 0 ? (
              <ApplicationGroup title="Available" count={available.length} loading={loading}>
                {available.map((app) => (
                  <ApplicationCard
                    key={app.instance_id}
                    app={app}
                    revision={previewRevision}
                    onAttached={onAttached}
                    onAttachError={setAttachError}
                  />
                ))}
              </ApplicationGroup>
            ) : null}
          </>
        )}
      </Page.Content>
    </Page.Root>
  );
}
